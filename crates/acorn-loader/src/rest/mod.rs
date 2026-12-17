//! proxies GET requests to Discord's API through Phoenix's `ReqwestTransport`.
//!
//! replaces `ReqwestTransport::send` in its vtable to infer Phoenix's request layout and base headers, and
//! `SocketSink::start_send` to observe `IDENTIFY` credentials for silent background accounts. constructs GETs from
//! Phoenix's latest plain GET merged with the target account's headers. tokens never leave this module.

mod gateway;
mod headers;
mod runtime;
mod shape;
mod types;

use std::collections::HashMap;
use std::ffi::c_void;
use std::panic;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};

use acorn_locate::{Binary, Gateway, Transport};
use anyhow::{Context as _, Result, anyhow, ensure};

use crate::memory::{self, Swap};
use crate::{accounts, log};
use gateway::Identified;
use headers::{Header, List};
use runtime::Future;
#[cfg_attr(
	not(any(target_os = "linux", target_os = "macos")),
	expect(unused_imports, reason = "only Linux and macOS hook the event loop today")
)]
pub(crate) use runtime::poll_tasks;
use shape::{Sample, Shape};

/// maximum buffered response body size.
pub const LARGEST_REPLY: usize = 64 << 20;

/// a queued GET request to Discord's API.
pub struct Ask {
	id: u32,
	account: u64,
	/// path below the API base, including query string
	path: String,
}

/// buffered HTTP status and response body.
#[derive(Default)]
pub struct Answer {
	pub status: u16,
	pub body: Vec<u8>,
}

/// template captured from Phoenix's latest plain GET.
struct Plain {
	words: Vec<usize>,
	/// header intersection of the last two plain GETs, filtering out one-off per-request headers
	headers: Vec<Header>,
	latest: Vec<Header>,
}

/// per-account request state from that account's latest HTTP request or gateway `IDENTIFY`.
struct Sender {
	words: Vec<usize>,
	headers: Vec<Header>,
	/// API base URL, e.g. `https://discord.com/api/v9`
	base: String,
	/// `Arc`-retained `ReqwestTransport` pointer
	transport: usize,
	/// whether these headers were captured from a real HTTP request (safe to use as a template)
	from_http: bool,
}

#[derive(Default)]
struct State {
	/// initial requests buffered until `shape` is inferred
	samples: Vec<(Sample, usize)>,
	shape: Option<Shape>,
	usually_empty: Vec<bool>,
	plain: Option<Plain>,
	senders: HashMap<u64, Sender>,
	/// credentials observed from gateway `OP 2 IDENTIFY`, used until an account sends its own HTTP request
	identified: HashMap<u64, Identified>,
	/// transports already pinned with an extra `Arc` refcount
	transports: Vec<usize>,
	/// requests queued while waiting for their account's credentials or `shape`
	waiting: Vec<Ask>,
	/// sticky failure reason if REST proxying is disabled on this build
	broken: Option<String>,
}

struct Located {
	gateway: Result<Gateway>,
	transport: Result<Transport>,
	base: usize,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static REPLIES: Mutex<Option<HashMap<u32, SyncSender<Result<Answer>>>>> = Mutex::new(None);
static LOCATING: Mutex<Option<JoinHandle<Result<Located>>>> = Mutex::new(None);
// original `ReqwestTransport::send` (or another mod's hook wrapping it)
static SEND: AtomicUsize = AtomicUsize::new(0);
// sorted binary relocations and load base, used to bypass mod wrappers on `poll`
static POINTERS: OnceLock<(Vec<(usize, usize)>, usize)> = OnceLock::new();

/// returns the initial relocated pointer at `addr` from Phoenix's executable relocations.
fn original_pointer(addr: usize) -> Option<usize> {
	let (pointers, base) = POINTERS.get()?;
	Some(acorn_locate::pointer_at(pointers, addr.checked_sub(*base)?)? + base)
}

type Send = unsafe extern "C-unwind" fn(*const c_void, *mut c_void, usize, usize, usize, usize) -> Future;

const PROPERTIES: &str = "x-super-properties";
const MOST_SAMPLES: usize = 48;

fn with_state<T>(action: impl FnOnce(&mut State) -> T) -> Option<T> {
	// recover poisoned lock; the panicking path calls `give_up` afterwards
	let mut state = STATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
	Some(action(state.get_or_insert_default()))
}

/// locates `SocketSink::start_send` and `ReqwestTransport::send` on a background thread; swaps are deferred until
/// [`install_pending`].
pub fn start(binary: Binary, base: usize) {
	let find = move || {
		let located = panic::catch_unwind(panic::AssertUnwindSafe(|| {
			let (gateway, transport) = acorn_locate::locate(&binary);
			Located {
				gateway,
				transport,
				base,
			}
		}))
		.unwrap_or_else(|_| Located {
			gateway: Err(anyhow!("it panicked")),
			transport: Err(anyhow!("it panicked")),
			base,
		});
		let _ = POINTERS.set((binary.into_pointers(), base));
		Ok(located)
	};
	match thread::Builder::new().name("acorn-locate".into()).spawn(find) {
		Ok(handle) => {
			if let Ok(mut locating) = LOCATING.lock() {
				*locating = Some(handle);
			}
		}
		Err(error) => give_up(&error.to_string()),
	}
}

/// waits for hook discovery and installs both vtable swaps once Phoenix starts running.
///
/// deferring until the first `epoll_wait` lets mods scanning vtables during library load (like Sunbird) see Phoenix's
/// original pointers first, while still installing before any network handshake completes.
pub fn install_pending() {
	let Some(handle) = LOCATING.lock().ok().and_then(|mut locating| locating.take()) else {
		return;
	};
	let located = match handle.join() {
		Ok(Ok(located)) => located,
		Ok(Err(error)) => {
			give_up(&format!("{error:#}"));
			return;
		}
		Err(_) => {
			give_up("locating hooks panicked");
			return;
		}
	};
	match located
		.gateway
		.and_then(|gateway| gateway::install(&gateway, located.base))
	{
		Ok(()) => log!("watching the gateway for accounts"),
		Err(error) => log!("not watching the gateway: {error:#}"),
	}
	match located
		.transport
		.and_then(|transport| install_transport(&transport, located.base))
	{
		Ok(()) => log!("found where Phoenix sends requests"),
		Err(error) => give_up(&format!("{error:#}")),
	}
}

fn install_transport(transport: &Transport, base: usize) -> Result<()> {
	let mut swaps: Vec<_> = transport
		.slots
		.iter()
		.map(|slot| Swap {
			addr: base + slot,
			from: base + transport.send,
			to: send as *const () as usize,
		})
		.collect();
	memory::follow_others(&mut swaps);
	let original = swaps.first().context("no vtable has `send`")?.from;
	ensure!(
		swaps.iter().all(|swap| swap.from == original),
		"another mod replaced `send` in some vtables only"
	);
	SEND.store(original, Ordering::Release);
	// SAFETY: they're this executable's, and `send` does the same as what it replaces
	unsafe { memory::swap_pointers(&swaps) }
}

/// records credentials observed from an account's outgoing gateway `OP 2 IDENTIFY` frame.
fn identified(account: u64, cred: Identified) {
	let ready = with_state(|state| {
		if state.broken.is_some() {
			return Vec::new();
		}
		state.identified.insert(account, cred);
		state.sign_identified();
		state.take_ready()
	});
	ready.into_iter().flatten().for_each(runtime::start);
}

/// permanently disables REST proxying and fails all waiting requests.
pub(crate) fn give_up(reason: &str) {
	log!("acorn can't use Discord's API: {reason}");
	let waiting = with_state(|state| {
		state.broken = Some(reason.to_owned());
		state.samples.clear();
		state.plain = None;
		state.senders.clear();
		state.identified.clear();
		std::mem::take(&mut state.waiting)
	});
	for ask in waiting.unwrap_or_default() {
		answer(ask.id, Err(unavailable(reason)));
	}
}

fn unavailable(reason: &str) -> anyhow::Error {
	anyhow!("acorn can't use Discord's API on this version of Phoenix: {reason}")
}

fn answer(id: u32, result: Result<Answer>) {
	let reply = REPLIES
		.lock()
		.ok()
		.and_then(|mut replies| replies.as_mut()?.remove(&id));
	if let Some(reply) = reply {
		let _ = reply.send(result);
	}
}

// vtable hook for `ReqwestTransport::send`, running on Phoenix's network threads
unsafe extern "C-unwind" fn send(
	transport: *const c_void,
	request: *mut c_void,
	a: usize,
	b: usize,
	c: usize,
	d: usize,
) -> Future {
	runtime::enter();
	if panic::catch_unwind(|| observe(transport as usize, request as usize)).is_err() {
		give_up("reading its requests panicked");
	}
	// SAFETY: passes on the caller's arguments
	let future = unsafe { original_send()(transport, request, a, b, c, d) };
	runtime::observe(future);
	future
}

fn original_send() -> Send {
	let send = SEND.load(Ordering::Acquire);
	assert!(send != 0);
	// SAFETY: it was set before anything could call this
	unsafe { std::mem::transmute::<usize, Send>(send) }
}

fn observe(transport: usize, request: usize) {
	enum Next {
		Nothing,
		GiveUp(String),
		Send(Vec<Ask>),
	}

	let next = with_state(|state| {
		if state.broken.is_some() {
			return Next::Nothing;
		}
		if let Some(shape) = state.shape.clone() {
			if let Some(words) = memory::read_words(request, shape::WORDS) {
				state.keep(&shape, &words, transport);
			}
		} else {
			let Some(sample) = Sample::read(request) else {
				return Next::Nothing;
			};
			state.samples.push((sample, transport));
			match state.learn(request) {
				Ok(true) => log!("learned what Phoenix's requests look like: {:?}", state.shape),
				Ok(false) => return Next::Nothing,
				// transient mismatches can resolve once more requests arrive
				Err(_) if state.samples.len() < MOST_SAMPLES => return Next::Nothing,
				Err(error) => return Next::GiveUp(format!("{error:#}")),
			}
		}
		state.sign_identified();
		Next::Send(state.take_ready())
	});
	match next {
		Some(Next::Send(asks)) => asks.into_iter().for_each(runtime::start),
		Some(Next::GiveUp(reason)) => give_up(&reason),
		Some(Next::Nothing) | None => {}
	}
}

impl State {
	/// attempts to infer `Shape` from buffered samples, verifying allocator and header-table assumptions against the
	/// live `request` (earlier samples' heap allocations are already freed).
	fn learn(&mut self, request: usize) -> Result<bool> {
		let (samples, transports): (Vec<_>, Vec<_>) = std::mem::take(&mut self.samples).into_iter().unzip();
		let learned = Shape::learn(&samples);
		if let Ok(Some(shape)) = &learned {
			let words = memory::read_words(request, shape::WORDS).context("the request is gone")?;
			let list = List(&words[shape.headers..]);
			let table = headers::read_table(&words[shape.table..]).context("the headers have no table")?;
			ensure!(
				list.read().is_some_and(|headers| headers::fits(&table, &headers)),
				"headers are found in another way"
			);
			types::check(&[
				list.allocation(),
				(words[shape.table], table.len() * 4),
				(words[shape.url + 1], words[shape.url]),
			])?;
			self.usually_empty = shape::usually_empty(&samples);
			self.shape = Some(shape.clone());
			for (sample, transport) in samples.iter().zip(&transports) {
				if let Some((id, headers, base)) = &sample.sender {
					self.remember(shape, *id, &sample.words, headers.clone(), base.clone(), *transport);
				}
			}
			return Ok(true);
		}
		self.samples = samples.into_iter().zip(transports).collect();
		learned.map(|_| false)
	}

	fn keep(&mut self, shape: &Shape, words: &[usize], transport: usize) {
		let sender = shape::read_string(&words[shape.url..])
			.and_then(|url| shape::split_url(&url).map(|(base, _)| base.to_owned()))
			.and_then(|base| {
				let headers = List(&words[shape.headers..]).read()?;
				Some((shape::account_of(&headers)?, headers, base))
			});
		if let Some((id, headers, base)) = sender {
			self.remember(shape, id, words, headers, base, transport);
		}
	}

	fn remember(
		&mut self,
		shape: &Shape,
		id: u64,
		words: &[usize],
		headers: Vec<Header>,
		base: String,
		transport: usize,
	) {
		if !self.hold(transport) {
			return;
		}
		if shape.is_plain_get(words, &self.usually_empty) {
			let shared = match &self.plain {
				Some(last) => headers
					.iter()
					.filter(|header| last.latest.iter().any(|other| other.has_same_name(header)))
					.cloned()
					.collect(),
				None => headers.clone(),
			};
			self.plain = Some(Plain {
				words: words.to_vec(),
				headers: shared,
				latest: headers.clone(),
			});
		}
		let sender = Sender {
			words: words.to_vec(),
			headers,
			base,
			transport,
			from_http: true,
		};
		self.senders.insert(id, sender);
	}

	/// increments `transport`'s `Arc` strong count once to keep it alive for the process lifetime.
	fn hold(&mut self, transport: usize) -> bool {
		// `ArcInner` stores strong and weak counts (16 bytes) before the value
		const COUNTS: usize = 16;

		if self.transports.contains(&transport) {
			return true;
		}
		let counts = transport - COUNTS;
		if !shape::is_arc(counts) {
			return false;
		}
		// SAFETY: it's alive for as long as `send` runs, and looks like an `Arc`
		unsafe { AtomicUsize::from_ptr(counts as *mut usize) }.fetch_add(1, Ordering::Relaxed);
		self.transports.push(transport);
		true
	}

	/// synthesizes `Sender`s for any `IDENTIFY`-observed accounts that haven't sent an HTTP request yet.
	fn sign_identified(&mut self) {
		if self.plain.is_none() {
			return;
		}
		let Some((other_words, other_headers, other_base, other_transport, known_props)) =
			self.senders.values().find_map(|sender| {
				if !sender.from_http {
					return None;
				}
				let header = sender.headers.iter().find(|header| header.is_named(PROPERTIES))?;
				Some((
					sender.words.clone(),
					sender.headers.clone(),
					sender.base.clone(),
					sender.transport,
					header.value().to_vec(),
				))
			})
		else {
			return;
		};
		let missing: Vec<u64> = self
			.identified
			.keys()
			.copied()
			.filter(|id| !self.senders.contains_key(id))
			.collect();
		for account in missing {
			let Some(cred) = self.identified.get(&account) else {
				continue;
			};
			let Some(properties) = gateway::build_properties(&cred.properties, &known_props) else {
				continue;
			};
			let headers = other_headers
				.iter()
				.map(|header| {
					if shape::account_of_token(header.value()).is_some() {
						header.with_value(&cred.token)
					} else if header.is_named(PROPERTIES) {
						header.with_value(&properties)
					} else {
						header.clone()
					}
				})
				.collect();
			self.senders.insert(
				account,
				Sender {
					words: other_words.clone(),
					headers,
					base: other_base.clone(),
					transport: other_transport,
					from_http: false,
				},
			);
		}
	}

	fn take_ready(&mut self) -> Vec<Ask> {
		if self.plain.is_none() {
			return Vec::new();
		}
		let senders = &self.senders;
		self.waiting
			.extract_if(.., |ask| senders.contains_key(&ask.account))
			.collect()
	}
}

impl Ask {
	/// creates a GET request for `account` at `path` (below the API base, including any query string).
	///
	/// # Errors
	///
	/// returns an error if `path` could escape the API base.
	pub fn get(account: u64, path: String) -> Result<Self> {
		static NEXT: AtomicU32 = AtomicU32::new(1);

		check_path(&path)?;
		Ok(Self {
			id: NEXT.fetch_add(1, Ordering::Relaxed),
			account,
			path,
		})
	}

	pub const fn id(&self) -> u32 {
		self.id
	}
}

/// queues `ask` and returns a channel that receives its [`Answer`].
///
/// # Errors
///
/// returns an error if REST proxying is disabled on this build.
pub fn ask(ask: Ask) -> Result<Receiver<Result<Answer>>> {
	let (sender, receiver) = mpsc::sync_channel(1);
	REPLIES
		.lock()
		.map_err(|_| anyhow!("acorn's state is lost"))?
		.get_or_insert_default()
		.insert(ask.id, sender);
	let id = ask.id;
	let queued = queue(ask);
	if queued.is_err() {
		cancel(id);
	}
	queued.map(|()| receiver)
}

/// ensures `path` stays below the API base without traversal or whitespace.
fn check_path(path: &str) -> Result<()> {
	ensure!(
		path.starts_with('/') && path.bytes().all(|byte| byte.is_ascii_graphic()),
		"a path has to start with / and can't have spaces"
	);
	// reject encoded dots and backslashes that URL parsers normalize into traversal
	let lower = path.to_ascii_lowercase();
	ensure!(
		!lower.contains("%2e")
			&& !lower.contains('\\')
			&& !lower.contains("%5c")
			&& !path.split(['/', '?', '#']).any(|part| part == ".." || part == "."),
		"a path can't go up"
	);
	Ok(())
}

fn queue(ask: Ask) -> Result<()> {
	let ready = with_state(|state| {
		if let Some(reason) = &state.broken {
			return Err(unavailable(reason));
		}
		state.waiting.push(ask);
		state.sign_identified();
		Ok(state.take_ready())
	})
	.context("acorn's state is lost")??;
	ready.into_iter().for_each(runtime::start);
	Ok(())
}

/// cancels an in-flight or queued request if it hasn't finished.
pub fn cancel(id: u32) {
	with_state(|state| state.waiting.retain(|ask| ask.id != id));
	runtime::cancel(id);
	if let Ok(mut replies) = REPLIES.lock()
		&& let Some(replies) = replies.as_mut()
	{
		replies.remove(&id);
	}
}

/// returns whether acorn is still waiting to observe enough Phoenix requests before sending its own.
pub fn is_learning() -> bool {
	with_state(|state| state.broken.is_none() && state.plain.is_none()).unwrap_or(false)
}

/// returns the failure reason if REST proxying has been disabled on this build.
pub fn error() -> Option<String> {
	with_state(|state| state.broken.clone()).flatten()
}

/// returns whether `id` has been observed via gateway `IDENTIFY` or an HTTP request in this process.
pub fn has_account(id: u64) -> bool {
	with_state(|state| state.senders.contains_key(&id) || state.identified.contains_key(&id)).unwrap_or(false)
}

/// drops cached credentials for accounts no longer listed in `accounts.json`.
pub fn accounts_changed() {
	with_state(|state| {
		state.senders.retain(|id, _| accounts::is_signed_in(*id));
		state.identified.retain(|id, _| accounts::is_signed_in(*id));
	});
}

/// builds a Phoenix `Request` and submits it to `ReqwestTransport::send` (must run on Phoenix's network threads).
fn dispatch(ask: &Ask) -> Result<Future> {
	static SENT: AtomicUsize = AtomicUsize::new(0);
	// start far above Phoenix's own monotonic request sequence numbers
	const FIRST_SEQUENCE: usize = 1 << 48;

	let (shape, mut words, headers, url, transport) = with_state(|state| {
		let shape = state.shape.clone()?;
		let (plain, sender) = (state.plain.as_ref()?, state.senders.get(&ask.account)?);
		let mut words = plain.words.clone();
		for &at in &shape.account {
			words[at] = sender.words[at];
		}
		// override shared template headers with the target account's own (including authorization and super properties)
		let headers: Vec<_> = plain
			.headers
			.iter()
			.map(|header| {
				let own = sender.headers.iter().find(|own| own.has_same_name(header));
				own.unwrap_or(header).clone()
			})
			.collect();
		Some((
			shape,
			words,
			headers,
			format!("{}{}", sender.base, ask.path),
			sender.transport,
		))
	})
	.flatten()
	.context("the account signed out")?;

	let table = headers::write(&headers, words[shape.table + 1], &mut words[shape.headers..]);
	words[shape.table..][..2].copy_from_slice(&table);
	if let Some(mask) = shape.mask {
		words[mask] = table[1] - 1;
	}
	types::put::<_, { types::STRING_WORDS }>(&mut words[shape.url..], url);
	if let Some(copy) = shape.url_copy {
		words.copy_within(shape.url..shape.url + types::STRING_WORDS, copy);
	}
	words[shape.route..][..2].copy_from_slice(&types::raw_arc_str(&route_of(&ask.path)));
	words[shape.policy] = types::raw_arc(Arc::new(()));
	if let Some(sequence) = shape.sequence {
		words[sequence] = FIRST_SEQUENCE + SENT.fetch_add(1, Ordering::Relaxed);
	}

	// SAFETY: every owning field is freshly allocated, remaining fields are POD from a bodyless GET, and `State::hold`
	// keeps `transport` alive; `send` takes ownership of the request buffer
	Ok(unsafe { original_send()(transport as *const c_void, words.as_mut_ptr().cast(), 0, 0, 0, 0) })
}

/// normalizes snowflake path segments to `:id` (matching Phoenix's route templates).
fn route_of(path: &str) -> String {
	const SHORTEST_ID: usize = 15;

	let path = path.split('?').next().unwrap_or_default();
	let parts: Vec<_> = path
		.split('/')
		.map(|part| {
			let is_id = part.len() >= SHORTEST_ID && part.bytes().all(|byte| byte.is_ascii_digit());
			if is_id { ":id" } else { part }
		})
		.collect();
	parts.join("/")
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn describes_routes_without_ids() {
		assert_eq!(
			route_of("/channels/1400000000000000001/messages?limit=50"),
			"/channels/:id/messages"
		);
		assert_eq!(route_of("/users/@me/settings-proto/1"), "/users/@me/settings-proto/1");
	}
}
