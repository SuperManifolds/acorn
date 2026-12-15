//! Unix socket RPC server exposing Phoenix accounts and rate-limited GETs to `acorn mcp`.
//!
//! listens on `<pid>.sock` beside `<pid>.json` in the runtime directory, using newline-delimited JSON
//! (`{ id, method, params }` -> `{ id, result }` or `{ id, error }`):
//!
//! - `hello`: acorn and Phoenix versions, channel, data dir, PID, and readiness
//! - `accounts`: active signed-in accounts and the main-window account
//! - `get`: `{ account, path }` -> `{ status, body }` (GET only, >= 1 s spacing per account)
//! - `cancel`: `{ id }` (no reply)

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{accounts, log, rest};

const TIMEOUT: Duration = Duration::from_secs(60);
// minimum interval between requests for the same account
const SPACING: Duration = Duration::from_secs(1);
const LONGEST_LINE: usize = 1 << 20;

/// process metadata reported by `hello`.
pub struct About {
	/// Phoenix version, e.g. `2.0.101577`
	pub phoenix: Option<String>,
	/// `stable`, `ptb`, or `canary`
	pub channel: Option<String>,
	pub data_dir: PathBuf,
}

static ABOUT: OnceLock<About> = OnceLock::new();
static FILES: OnceLock<(PathBuf, PathBuf)> = OnceLock::new();
// earliest instant each account may send its next request
static NEXT_SEND: Mutex<Option<HashMap<u64, Instant>>> = Mutex::new(None);

/// binds `<pid>.sock`, writes `<pid>.json`, and spawns the accept loop.
pub fn start(about: About) -> Result<()> {
	let _ = ABOUT.set(about);
	let dir = runtime_dir()?;
	let pid = std::process::id();
	let socket = dir.join(format!("{pid}.sock"));
	let metadata = dir.join(format!("{pid}.json"));
	// clear stale files left by an earlier process with the same PID
	let _ = fs::remove_file(&socket);
	let _ = fs::remove_file(&metadata);
	let listener = UnixListener::bind(&socket).with_context(|| format!("can't listen on {}", socket.display()))?;
	fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
	let _ = FILES.set((socket.clone(), metadata.clone()));
	// SAFETY: `remove_files` can run at any time
	unsafe { libc::atexit(remove_files) };

	write_metadata(&metadata, &socket)?;
	thread::Builder::new().name("acorn-server".into()).spawn(move || {
		for stream in listener.incoming().flatten() {
			if !is_own_user(&stream) {
				continue;
			}
			let _ = thread::Builder::new()
				.name("acorn-client".into())
				.spawn(move || serve(stream));
		}
	})?;
	log!("listening on {}", socket.display());
	Ok(())
}

/// returns the user-private runtime directory (`$ACORN_RUNTIME_DIR`, `$XDG_RUNTIME_DIR/acorn`, or `/tmp/acorn-<uid>`).
fn runtime_dir() -> Result<PathBuf> {
	// SAFETY: `getuid` has no preconditions
	let uid = unsafe { libc::getuid() };
	// must match `runtime_dir` in `crates/acorn-mcp/src/phoenix/discovery.rs`
	let set = |name: &str| {
		std::env::var_os(name)
			.filter(|value| !value.is_empty())
			.map(PathBuf::from)
	};
	let dir = set("ACORN_RUNTIME_DIR")
		.or_else(|| Some(set("XDG_RUNTIME_DIR")?.join("acorn")))
		.unwrap_or_else(|| PathBuf::from(format!("/tmp/acorn-{uid}")));
	fs::create_dir_all(&dir)?;
	fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
	let found = fs::metadata(&dir)?;
	ensure!(
		found.uid() == uid && found.mode() & 0o077 == 0,
		"{} has to be this user's alone",
		dir.display()
	);
	Ok(dir)
}

fn write_metadata(path: &Path, socket: &Path) -> Result<()> {
	let about = ABOUT.get().context("nothing to say")?;
	let started = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
	let metadata = json!({
		"format_version": 1,
		"pid": std::process::id(),
		"socket": socket,
		"started_at": started,
		"acorn": env!("CARGO_PKG_VERSION"),
		"phoenix": about.phoenix,
		"channel": about.channel,
	});
	let partial = path.with_extension("json.partial");
	fs::write(&partial, serde_json::to_vec_pretty(&metadata)?)?;
	fs::set_permissions(&partial, fs::Permissions::from_mode(0o600))?;
	fs::rename(&partial, path)?;
	Ok(())
}

extern "C" fn remove_files() {
	if let Some((socket, metadata)) = FILES.get() {
		let _ = fs::remove_file(socket);
		let _ = fs::remove_file(metadata);
	}
}

fn is_own_user(stream: &UnixStream) -> bool {
	use std::os::fd::AsRawFd;

	let mut credentials = libc::ucred { pid: 0, uid: 0, gid: 0 };
	let mut len = size_of::<libc::ucred>() as libc::socklen_t;
	// SAFETY: `credentials` is as long as `len` says
	let status = unsafe {
		libc::getsockopt(
			stream.as_raw_fd(),
			libc::SOL_SOCKET,
			libc::SO_PEERCRED,
			(&raw mut credentials).cast(),
			&raw mut len,
		)
	};
	// SAFETY: no requirements
	status == 0 && credentials.uid == unsafe { libc::getuid() }
}

#[derive(Deserialize)]
struct Message {
	id: Option<Value>,
	method: String,
	#[serde(default)]
	params: Value,
}

#[derive(Deserialize)]
struct Get {
	account: String,
	path: String,
}

#[derive(Deserialize)]
struct Cancel {
	id: Value,
}

/// a connected socket client and its in-flight requests, keyed by serialized RPC request ID.
struct Client {
	writer: Mutex<UnixStream>,
	asked: Mutex<HashMap<String, u32>>,
}

// serializes directly from borrowed response bodies to avoid cloning large payloads
#[derive(Serialize)]
struct Answered<'a, T> {
	id: &'a Value,
	result: T,
}

#[derive(Serialize)]
struct Reply<'a> {
	status: u16,
	body: std::borrow::Cow<'a, str>,
}

impl Client {
	fn send(&self, message: &impl Serialize) {
		if let Ok(mut writer) = self.writer.lock() {
			let mut line = std::io::BufWriter::with_capacity(1 << 16, &mut *writer);
			if serde_json::to_writer(&mut line, message).is_ok() {
				let _ = line.write_all(b"\n");
				let _ = line.flush();
			}
		}
	}

	fn answer(&self, id: &Value, result: Result<impl Serialize>) {
		match result {
			Ok(result) => self.send(&Answered { id, result }),
			Err(error) => self.send(&json!({ "id": id, "error": format!("{error:#}") })),
		}
	}
}

fn serve(stream: UnixStream) {
	let Ok(writer) = stream.try_clone() else { return };
	let client = Arc::new(Client {
		writer: Mutex::new(writer),
		asked: Mutex::new(HashMap::new()),
	});
	let mut reader = BufReader::new(stream);
	let mut line = Vec::new();
	loop {
		line.clear();
		match reader.by_ref().take(LONGEST_LINE as u64).read_until(b'\n', &mut line) {
			Ok(0) | Err(_) => break,
			Ok(_) if line.last() != Some(&b'\n') => {
				client.send(&json!({ "id": null, "error": "a message is too long" }));
				break;
			}
			Ok(_) => {}
		}
		let message = match serde_json::from_slice::<Message>(&line) {
			Ok(message) => message,
			Err(error) => {
				client.send(&json!({ "id": null, "error": format!("can't read a message: {error}") }));
				continue;
			}
		};
		handle(&client, message);
	}
	// cancel any requests left in flight when the client disconnects
	let asked = client.asked.lock().map(|mut asked| std::mem::take(&mut *asked));
	for id in asked.unwrap_or_default().into_values() {
		rest::cancel(id);
	}
}

fn handle(client: &Arc<Client>, message: Message) {
	let Message { id, method, params } = message;
	match (method.as_str(), id) {
		("cancel", _) => {
			if let Ok(Cancel { id }) = serde_json::from_value(params)
				&& let Some(asked) = client
					.asked
					.lock()
					.ok()
					.and_then(|mut asked| asked.remove(&id.to_string()))
			{
				rest::cancel(asked);
			}
		}
		("hello", Some(id)) => client.answer(&id, hello()),
		("accounts", Some(id)) => client.answer(&id, list_accounts()),
		("get", Some(id)) => {
			let client = client.clone();
			let _ = thread::Builder::new().name("acorn-get".into()).spawn(move || {
				let result = serde_json::from_value(params)
					.context("a get needs an account and a path")
					.and_then(|get| send(&client, &id, get));
				match result {
					Ok(answer) => {
						let reply = Reply {
							status: answer.status,
							body: String::from_utf8_lossy(&answer.body),
						};
						client.answer(&id, Ok::<_, anyhow::Error>(reply));
					}
					Err(error) => client.answer(&id, Err::<(), _>(error)),
				}
			});
		}
		(_, Some(id)) => client.answer(&id, Err::<(), _>(anyhow::anyhow!("there's no method named {method}"))),
		(_, None) => {}
	}
}

fn hello() -> Result<Value> {
	let about = ABOUT.get().context("nothing to say")?;
	let error = rest::error();
	let ready = error.is_none() && !rest::is_learning();
	let mut reply = json!({
		"acorn": env!("CARGO_PKG_VERSION"),
		"phoenix": about.phoenix,
		"channel": about.channel,
		"data_dir": about.data_dir,
		"pid": std::process::id(),
		"ready": ready,
	});
	if let Some(error) = error {
		reply["error"] = json!(error);
	}
	Ok(reply)
}

fn list_accounts() -> Result<Value> {
	let signed_in = accounts::refresh().context("can't read Phoenix's list of accounts")?;
	rest::accounts_changed();
	let used: Vec<_> = signed_in
		.into_iter()
		.filter(|account| account.id.parse().is_ok_and(is_in_use))
		.collect();
	Ok(json!({ "accounts": used, "front": accounts::front() }))
}

/// returns whether Phoenix has actively signed into `id` in this process.
fn is_in_use(id: u64) -> bool {
	accounts::is_signed_in(id) && rest::has_account(id)
}

fn send(client: &Client, id: &Value, Get { account, path }: Get) -> Result<rest::Answer> {
	let account: u64 = account.parse().context("an account is its user ID")?;
	ensure!(is_in_use(account), "Phoenix hasn't signed into account {account}");
	let ask = rest::Ask::get(account, path)?;
	let asked = ask.id();
	// register before rate-limit waiting so `cancel` can abort it
	let key = id.to_string();
	if let Ok(mut map) = client.asked.lock() {
		map.insert(key.clone(), asked);
	}
	wait_turn(account);
	if client.asked.lock().map_or(true, |map| !map.contains_key(&key)) {
		bail!("cancelled");
	}
	let reply = rest::ask(ask).and_then(|reply| {
		reply.recv_timeout(TIMEOUT).map_err(|error| match error {
			std::sync::mpsc::RecvTimeoutError::Timeout => {
				rest::cancel(asked);
				if rest::is_learning() {
					anyhow::anyhow!(
						"acorn is still learning what Phoenix's requests look like; try again once Discord has loaded"
					)
				} else {
					anyhow::anyhow!("Discord didn't answer within {} seconds", TIMEOUT.as_secs())
				}
			}
			std::sync::mpsc::RecvTimeoutError::Disconnected => anyhow::anyhow!("cancelled"),
		})?
	});
	let was_cancelled = client.asked.lock().map_or(true, |mut map| map.remove(&key).is_none());
	if was_cancelled {
		bail!("cancelled");
	}
	reply
}

/// reserves the next rate-limit slot for `account` and sleeps until it arrives.
fn wait_turn(account: u64) {
	let wait = NEXT_SEND.lock().map_or(Duration::ZERO, |mut next| {
		let now = Instant::now();
		let next = next.get_or_insert_default().entry(account).or_insert(now);
		let at = (*next).max(now);
		*next = at + SPACING;
		at.saturating_duration_since(now)
	});
	thread::sleep(wait);
}
