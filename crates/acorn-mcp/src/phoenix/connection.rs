//! Unix socket RPC client for `libacorn.so` (see `crates/acorn-loader/src/server.rs`).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::mcp::CancelToken;
use crate::phoenix::discovery::Metadata;

const MAX_LINE: usize = 96 * 1024 * 1024;
const CLOSED_ERROR: &str = "Discord closed the connection; it may have quit";

/// what `hello` answers.
#[derive(Clone, Debug, Deserialize)]
pub struct Hello {
	/// Phoenix's data folder, which has each account's cache
	pub data_dir: PathBuf,
	#[serde(default)]
	pub acorn: Option<String>,
	#[serde(default)]
	pub ready: Option<bool>,
	#[serde(default)]
	pub error: Option<String>,
}

/// an account signed into Phoenix.
#[derive(Clone, Debug, Deserialize)]
pub struct Account {
	pub id: String,
	pub username: String,
	pub global_name: Option<String>,
}

/// what `accounts` answers.
#[derive(Clone, Debug, Deserialize)]
pub struct Accounts {
	pub accounts: Vec<Account>,
	/// the account in Phoenix's main window
	pub front: Option<String>,
}

/// Discord's reply to a GET.
#[derive(Clone, Debug, Deserialize)]
pub struct Reply {
	pub status: u16,
	pub body: String,
}

#[derive(Deserialize)]
struct ResponseLine {
	id: Option<u64>,
	result: Option<Value>,
	error: Option<String>,
}

/// a connection to one Phoenix process.
#[derive(Clone)]
pub struct Connection {
	inner: Arc<Inner>,
}

struct Inner {
	writer: Mutex<UnixStream>,
	pending: Mutex<HashMap<u64, mpsc::Sender<Result<Value>>>>,
	next_id: AtomicU64,
	closed: AtomicBool,
}

impl Connection {
	/// connects to a Phoenix process's Unix socket.
	pub fn connect(metadata: &Metadata) -> std::io::Result<Self> {
		let stream = UnixStream::connect(&metadata.socket)?;
		let reader_stream = stream.try_clone()?;
		let inner = Arc::new(Inner {
			writer: Mutex::new(stream),
			pending: Mutex::new(HashMap::new()),
			next_id: AtomicU64::new(1),
			closed: AtomicBool::new(false),
		});

		let reader_inner = inner.clone();
		thread::Builder::new()
			.name("acorn-sock-read".into())
			.spawn(move || read_loop(reader_stream, &reader_inner))?;

		Ok(Self { inner })
	}

	/// whether the socket has closed.
	pub fn is_closed(&self) -> bool {
		self.inner.closed.load(Ordering::Acquire)
	}

	/// closes the socket, failing all in-flight requests.
	pub fn close(&self) {
		self.inner.closed.store(true, Ordering::Release);
		if let Ok(writer) = self.inner.writer.lock() {
			let _ = writer.shutdown(Shutdown::Both);
		}
		fail_all(&self.inner, CLOSED_ERROR);
	}

	pub fn hello(&self) -> Result<Hello> {
		let value = self.call_inner("hello", json!({}), None, None)?;
		serde_json::from_value(value).context("invalid hello reply")
	}

	pub fn hello_timeout(&self, timeout: Duration) -> Result<Hello> {
		let value = self.call_inner("hello", json!({}), None, Some(timeout))?;
		serde_json::from_value(value).context("invalid hello reply")
	}

	pub fn accounts(&self) -> Result<Accounts> {
		let value = self.call_inner("accounts", json!({}), None, None)?;
		serde_json::from_value(value).context("invalid accounts reply")
	}

	pub fn accounts_timeout(&self, timeout: Duration) -> Result<Accounts> {
		let value = self.call_inner("accounts", json!({}), None, Some(timeout))?;
		serde_json::from_value(value).context("invalid accounts reply")
	}

	pub fn get(&self, account: &str, path: &str, cancel: Option<&CancelToken>) -> Result<Reply> {
		let value = self.call_inner("get", json!({ "account": account, "path": path }), cancel, None)?;
		serde_json::from_value(value).context("invalid get reply")
	}

	fn call_inner(
		&self,
		method: &str,
		params: Value,
		cancel: Option<&CancelToken>,
		timeout: Option<Duration>,
	) -> Result<Value> {
		if self.is_closed() {
			bail!("{CLOSED_ERROR}");
		}
		if let Some(cancel) = cancel {
			cancel.check()?;
		}

		let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
		let (tx, rx) = mpsc::channel();
		{
			let mut pending = self.inner.pending.lock().unwrap_or_else(|e| e.into_inner());
			if self.is_closed() {
				bail!("{CLOSED_ERROR}");
			}
			pending.insert(id, tx);
		}

		let _guard = cancel.map(|token| {
			let inner = self.inner.clone();
			token.on_cancel(move || {
				let waiter = inner.pending.lock().ok().and_then(|mut map| map.remove(&id));
				send_line(&inner, &json!({ "method": "cancel", "params": { "id": id } }));
				if let Some(tx) = waiter {
					let _ = tx.send(Err(anyhow!("Cancelled")));
				}
			})
		});

		if !send_line(&self.inner, &json!({ "id": id, "method": method, "params": params })) {
			if let Ok(mut pending) = self.inner.pending.lock() {
				pending.remove(&id);
			}
			bail!("{CLOSED_ERROR}");
		}

		match timeout {
			Some(limit) => match rx.recv_timeout(limit) {
				Ok(result) => result,
				Err(mpsc::RecvTimeoutError::Timeout) => {
					if let Ok(mut pending) = self.inner.pending.lock() {
						pending.remove(&id);
					}
					bail!(
						"timed out waiting for {} after {}s",
						acorn_platform::LIBRARY_NAME,
						limit.as_secs()
					);
				}
				Err(mpsc::RecvTimeoutError::Disconnected) => bail!("{CLOSED_ERROR}"),
			},
			None => match rx.recv() {
				Ok(result) => result,
				Err(_) => bail!("{CLOSED_ERROR}"),
			},
		}
	}
}

fn send_line(inner: &Inner, message: &Value) -> bool {
	if inner.closed.load(Ordering::Acquire) {
		return false;
	}
	let Ok(mut writer) = inner.writer.lock() else {
		return false;
	};
	if inner.closed.load(Ordering::Acquire) {
		return false;
	}
	let ok = serde_json::to_writer(&mut *writer, message).is_ok()
		&& writer.write_all(b"\n").is_ok()
		&& writer.flush().is_ok();
	if !ok {
		inner.closed.store(true, Ordering::Release);
	}
	ok
}

fn read_loop(stream: UnixStream, inner: &Inner) {
	let mut reader = BufReader::new(stream);
	let mut line = Vec::new();
	loop {
		line.clear();
		match reader.by_ref().take(MAX_LINE as u64 + 1).read_until(b'\n', &mut line) {
			Ok(0) | Err(_) => break,
			Ok(_) if line.len() > MAX_LINE && line.last() != Some(&b'\n') => {
				fail_all(inner, "Phoenix sent a message that's too long");
				break;
			}
			Ok(_) => {}
		}

		let Ok(msg) = serde_json::from_slice::<ResponseLine>(&line) else {
			continue;
		};
		let Some(id) = msg.id else {
			continue;
		};
		let waiter = inner.pending.lock().ok().and_then(|mut map| map.remove(&id));
		if let Some(tx) = waiter {
			let reply = match msg.error {
				Some(err) => Err(anyhow!("{err}")),
				None => Ok(msg.result.unwrap_or(Value::Null)),
			};
			let _ = tx.send(reply);
		}
	}
	inner.closed.store(true, Ordering::Release);
	fail_all(inner, CLOSED_ERROR);
}

fn fail_all(inner: &Inner, message: &str) {
	let pending = inner
		.pending
		.lock()
		.map(|mut map| std::mem::take(&mut *map))
		.unwrap_or_default();
	for (_, tx) in pending {
		let _ = tx.send(Err(anyhow!("{message}")));
	}
}
