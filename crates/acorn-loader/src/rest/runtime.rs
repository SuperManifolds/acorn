//! polls acorn's request futures on Phoenix's tokio network threads.
//!
//! interposes libc's `epoll_wait` and registers a private `eventfd` ([`WAKE`]) on Phoenix's network epoll instance so
//! waking [`WAKE`] drives acorn's tasks inside Phoenix's runtime.

use std::cell::Cell;
use std::ffi::{c_int, c_void};
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Wake, Waker};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use bytes::Bytes;
use libc::epoll_event;

use super::headers::{self, List};
use super::{Answer, Ask, LARGEST_REPLY, types};
use crate::log;
use crate::memory::{self, Swap};

/// raw fat pointer for Phoenix's `Pin<Box<dyn Future>>` or `Pin<Box<dyn Stream>>`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Future {
	data: usize,
	vtable: usize,
}

// Rust trait-object vtable layout; `poll` / `poll_next` is the first method
mod vtable {
	pub const DESTRUCTOR: usize = 0;
	pub const SIZE: usize = 1;
	pub const ALIGN: usize = 2;
	pub const POLL: usize = 3;
	pub const WORDS: usize = 4;
}

// epoll fd shared by Phoenix's network threads, or -1 until discovered
static NETWORK: AtomicI32 = AtomicI32::new(-1);
static WAKE: OnceLock<c_int> = OnceLock::new();

thread_local! {
	static LAST_EPOLL: Cell<c_int> = const { Cell::new(-1) };
	static SENDS: Cell<bool> = const { Cell::new(false) };
}

/// epoll user-data token for [`WAKE`]; its static address cannot collide with Phoenix's own tokens.
fn token() -> u64 {
	(&raw const WAKE) as u64
}

/// marks the current thread as a Phoenix network thread and attaches [`WAKE`] to its epoll instance.
pub fn enter() {
	SENDS.set(true);
	let epoll = LAST_EPOLL.get();
	if epoll != -1 {
		attach(epoll);
	}
}

fn attach(epoll: c_int) {
	if NETWORK.load(Ordering::Acquire) != -1 {
		return;
	}
	// SAFETY: no requirements
	let wake = *WAKE.get_or_init(|| unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) });
	if NETWORK
		.compare_exchange(-1, epoll, Ordering::AcqRel, Ordering::Acquire)
		.is_err()
	{
		return;
	}
	let mut event = epoll_event {
		events: libc::EPOLLIN as u32,
		u64: token(),
	};
	// SAFETY: both are open, and `epoll_wait` below keeps the event from Phoenix
	if unsafe { libc::epoll_ctl(epoll, libc::EPOLL_CTL_ADD, wake, &raw mut event) } != 0 {
		super::give_up("can't wake its network threads");
	}
	signal();
}

// wakes a parked network thread to poll pending tasks
fn signal() {
	if let Some(wake) = WAKE.get() {
		let one = 1u64;
		// SAFETY: `eventfd` takes an 8-byte counter increment
		unsafe { libc::write(*wake, (&raw const one).cast(), 8) };
	}
}

// interposes libc's `epoll_wait` to steal [`WAKE`] events and poll acorn's tasks
#[unsafe(no_mangle)]
unsafe extern "C" fn epoll_wait(epoll: c_int, events: *mut epoll_event, most: c_int, timeout: c_int) -> c_int {
	type EpollWait = unsafe extern "C" fn(c_int, *mut epoll_event, c_int, c_int) -> c_int;
	static REAL: AtomicUsize = AtomicUsize::new(0);

	let mut real = REAL.load(Ordering::Relaxed);
	if real == 0 {
		// SAFETY: a C string. the next library's is libc's, or another that stands in for it in turn
		real = unsafe { libc::dlsym(libc::RTLD_NEXT, c"epoll_wait".as_ptr()) } as usize;
		assert!(real != 0, "libc has no epoll_wait");
		REAL.store(real, Ordering::Relaxed);
	}
	// SAFETY: it's libc's `epoll_wait`
	let real = unsafe { std::mem::transmute::<usize, EpollWait>(real) };

	crate::now_running();
	LAST_EPOLL.set(epoll);
	if SENDS.get() {
		attach(epoll);
	}
	// SAFETY: passes on the caller's arguments
	let count = unsafe { real(epoll, events, most, timeout) };
	if count <= 0 || NETWORK.load(Ordering::Acquire) != epoll {
		return count;
	}

	// SAFETY: the kernel just filled in this many
	let events = unsafe { std::slice::from_raw_parts_mut(events, count as usize) };
	let Some(own) = events.iter().position(|event| event.u64 == token()) else {
		return count;
	};
	events.copy_within(own + 1.., own);
	if let Some(wake) = WAKE.get() {
		let mut times = 0u64;
		// SAFETY: it's an eventfd, which gives 8 bytes
		unsafe { libc::read(*wake, (&raw mut times).cast(), 8) };
	}
	if panic::catch_unwind(run).is_err() {
		log!("sending requests panicked");
	}
	count - 1
}

struct Task {
	id: u32,
	stage: Stage,
	signal: Arc<Signal>,
}

enum Stage {
	Asked(Ask),
	Sending {
		future: Owned,
		/// previous single-word poll tag for [`NotYet::is`]
		last: Option<usize>,
	},
	Reading {
		answer: Answer,
		stream: Owned,
		/// previous single-word poll tag for [`NotYet::is`]
		last: Option<usize>,
	},
}

struct Signal(AtomicBool);

/// per-poll waker wrapper; strong count > 1 after polling indicates the future retained it.
struct OnePoll(Arc<Signal>);

impl Wake for OnePoll {
	fn wake(self: Arc<Self>) {
		self.0.0.store(true, Ordering::Release);
		signal();
	}
}

/// learns the compiler-chosen discriminant written for `Poll::Pending`.
///
/// both `Pending` and terminal empty variants (e.g. `Poll::Ready(None)`) write a single word; whichever single-word
/// tag is later followed by a different poll result must be `Pending`.
struct NotYet(OnceLock<usize>);

static NO_RESPONSE_YET: NotYet = NotYet(OnceLock::new());
static NO_CHUNK_YET: NotYet = NotYet(OnceLock::new());

impl NotYet {
	/// returns `Some(true)` if `poll` is `Pending`, `Some(false)` if ready, or `None` while the `Pending` tag is still
	/// unknown; updates `last` with the latest single-word tag.
	fn is(&self, poll: &Poll, last: &mut Option<usize>) -> Option<bool> {
		let tag = poll.tag();
		if let Some(last) = *last
			&& tag != Some(last)
		{
			let _ = self.0.set(last);
		}
		*last = tag;
		let Some(tag) = tag else { return Some(false) };
		if !poll.is_kept {
			return Some(false);
		}
		self.0.get().map(|not_yet| tag == *not_yet)
	}
}

static TASKS: Mutex<Vec<Task>> = Mutex::new(Vec::new());
static CANCELLED: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// schedules `ask` to run on Phoenix's network runtime (callable from any thread).
pub fn start(ask: Ask) {
	if let Ok(mut tasks) = TASKS.lock() {
		tasks.push(Task {
			id: ask.id,
			stage: Stage::Asked(ask),
			signal: Arc::new(Signal(AtomicBool::new(true))),
		});
	}
	signal();
}

/// marks request `id` for cancellation on the next network-thread wakeup (callable from any thread).
pub fn cancel(id: u32) {
	if let Ok(mut cancelled) = CANCELLED.lock() {
		cancelled.push(id);
	}
	signal();
}

/// advances all signalled tasks; tokio parks only one thread in `epoll_wait` at a time, so this runs uncontended.
fn run() {
	if !matches!(CHECKED.get(), Some(Ok(()))) {
		return;
	}
	let cancelled = CANCELLED
		.lock()
		.map(|mut ids| std::mem::take(&mut *ids))
		.unwrap_or_default();
	let mut tasks = TASKS
		.lock()
		.map(|mut tasks| std::mem::take(&mut *tasks))
		.unwrap_or_default();
	tasks.retain(|task| !cancelled.contains(&task.id));
	let mut unfinished = Vec::new();
	for mut task in tasks {
		let mut result = Ok(None);
		while task.signal.0.swap(false, Ordering::AcqRel) {
			result = task.go_on();
			if !matches!(result, Ok(None)) {
				break;
			}
		}
		match result {
			Ok(None) => unfinished.push(task),
			Ok(Some(answer)) => super::answer(task.id, Ok(answer)),
			Err(error) => super::answer(task.id, Err(error)),
		}
	}
	if let Ok(mut tasks) = TASKS.lock() {
		tasks.append(&mut unfinished);
	}
}

impl Task {
	/// polls the task until pending, returning `Some(Answer)` once the body stream ends.
	fn go_on(&mut self) -> Result<Option<Answer>> {
		loop {
			match &mut self.stage {
				Stage::Asked(ask) => {
					let future = super::dispatch(ask)?;
					self.stage = Stage::Sending {
						future: Owned(future),
						last: None,
					};
				}
				Stage::Sending { future, last } => {
					let poll = future.poll(&self.signal);
					if NO_RESPONSE_YET.is(&poll, last).unwrap_or(true) {
						return Ok(None);
					}
					let (answer, stream) = poll.response()?;
					self.stage = Stage::Reading {
						answer,
						stream,
						last: None,
					};
				}
				Stage::Reading { answer, stream, last } => {
					let poll = stream.poll(&self.signal);
					let is_waiting = NO_CHUNK_YET.is(&poll, last).unwrap_or_else(|| !answer.is_complete());
					if is_waiting {
						return Ok(None);
					}
					if poll.tag().is_some() {
						return Ok(Some(std::mem::take(answer)));
					}
					let chunk = poll.chunk()?;
					ensure!(
						answer.body.len() + chunk.len() <= LARGEST_REPLY,
						"the reply is too large"
					);
					answer.body.extend_from_slice(&chunk);
				}
			}
		}
	}
}

/// returns Phoenix's original vtable function for `slot` if another mod replaced it.
///
/// mod `poll` wrappers (like Sunbird's) can copy the entire result buffer, obscuring which words Phoenix wrote; calling
/// the relocated original preserves our sentinel detection.
fn original_of(slot: usize) -> Option<usize> {
	let found = memory::read_words(slot, 1)?[0];
	if memory::is_code(found) {
		return None;
	}
	let original = super::original_pointer(slot)?;
	memory::is_code(original).then_some(original)
}

/// owns a Phoenix boxed `Future` or `Stream` and drops it via its vtable.
struct Owned(Future);

impl Owned {
	fn poll(&self, signal: &Arc<Signal>) -> Poll {
		type Function = unsafe extern "C-unwind" fn(*mut usize, usize, *mut Context<'_>) -> usize;

		let waker = Arc::new(OnePoll(signal.clone()));
		let mut result = Box::new([UNTOUCHED; RESULT_WORDS]);
		{
			let waker = Waker::from(waker.clone());
			let mut context = Context::from_waker(&waker);
			// SAFETY: the vtable was checked when this was made, `result` is larger than anything Phoenix writes, and
			// `check_context` made sure that it understands `context`
			unsafe {
				let slot = self.0.vtable + vtable::POLL * 8;
				let poll = original_of(slot).unwrap_or_else(|| (slot as *const usize).read());
				std::mem::transmute::<usize, Function>(poll)(result.as_mut_ptr(), self.0.data, &raw mut context);
			}
		}
		Poll {
			words: result,
			is_kept: Arc::strong_count(&waker) > 1,
		}
	}
}

impl Drop for Owned {
	fn drop(&mut self) {
		// SAFETY: `is_vtable` checked the vtable, and nothing else has the box. `types::check` made sure that Phoenix
		// allocates with `malloc`
		unsafe {
			let vtable = self.0.vtable as *const usize;
			let destructor = vtable.add(vtable::DESTRUCTOR).read();
			if destructor != 0 {
				std::mem::transmute::<usize, unsafe extern "C-unwind" fn(usize)>(destructor)(self.0.data);
			}
			if vtable.add(vtable::SIZE).read() != 0 {
				libc::free(self.0.data as *mut c_void);
			}
		}
	}
}

// sentinel byte prefilling poll output buffers so written words can be distinguished from untouched padding
const UNTOUCHED: usize = usize::from_ne_bytes([UNTOUCHED_BYTE; 8]);
const UNTOUCHED_BYTE: u8 = 0xa5;
// generously sized over observed poll results (~57 words)
const RESULT_WORDS: usize = 512;

/// raw result buffer of polling a Phoenix future or stream.
///
/// Rust writes minimally into the return buffer, so payloadless variants (`Pending`, `Ready(None)`) touch only one
/// word regardless of compiler layout.
struct Poll {
	words: Box<[usize; RESULT_WORDS]>,
	/// whether the future retained the waker (required when returning `Pending`)
	is_kept: bool,
}

impl Poll {
	/// returns the written word if the poll touched at most one word.
	fn tag(&self) -> Option<usize> {
		let mut written = self.words.iter().filter(|word| **word != UNTOUCHED);
		let first = written.next().copied().unwrap_or(UNTOUCHED);
		written.next().is_none().then_some(first)
	}

	/// extracts the HTTP status and body stream from a completed `send` poll, freeing the unused response headers.
	///
	/// # Errors
	///
	/// returns an error if the buffer doesn't contain a valid response (e.g. a transport error variant, which is left
	/// untouched and leaked rather than mis-dropped).
	fn response(&self) -> Result<(Answer, Owned)> {
		const FAILED: &str = "Phoenix couldn't send the request";

		let words = &self.words[..];
		// validate every field before freeing or taking ownership of anything
		let headers = (0..words.len() - List::WORDS)
			.find(|&at| List(&words[at..]).is_valid())
			.context(FAILED)?;
		let table = (headers.saturating_sub(12)..headers + 12)
			.find(|&at| headers::read_table(&words[at..]).is_some())
			.context(FAILED)?;
		// `http::Response` packs `StatusCode(u16)` and `Version(u8)` into the low 4 bytes, leaving the high 4 untouched
		let statuses: Vec<_> = words
			.iter()
			.map(|word| word.to_ne_bytes())
			.filter(|bytes| bytes[..2] != [UNTOUCHED_BYTE; 2] && bytes[4..] == [UNTOUCHED_BYTE; 4])
			.map(|bytes| u16::from_ne_bytes([bytes[0], bytes[1]]))
			.filter(|status| (100..600).contains(status))
			.collect();
		let streams: Vec<_> = words
			.windows(2)
			.filter(|pair| is_boxed(pair[0], pair[1]))
			.map(|pair| Future {
				data: pair[0],
				vtable: pair[1],
			})
			.collect();
		let (&[status], &[stream]) = (statuses.as_slice(), streams.as_slice()) else {
			bail!("acorn can't read Phoenix's reply");
		};

		// free response headers we don't need
		// SAFETY: validated as a moved `http::Response` owned by this poll buffer
		unsafe {
			List(&words[headers..]).free();
			libc::free(words[table] as *mut c_void);
		}
		let answer = Answer {
			status,
			..Answer::default()
		};
		Ok((answer, Owned(stream)))
	}

	/// extracts a body chunk from a completed stream poll.
	fn chunk(&self) -> Result<Bytes> {
		let chunk = self
			.words
			.windows(types::BYTES_WORDS)
			.find(|words| types::is_bytes(words))
			.ok_or_else(|| anyhow!("the reply broke off"))?;
		// SAFETY: validated as a moved `Bytes` owned by this poll buffer
		Ok(unsafe { types::take::<Bytes>(chunk) })
	}
}

impl Answer {
	/// heuristic for detecting stream end on the first request before `NO_CHUNK_YET` is learned.
	fn is_complete(&self) -> bool {
		const NO_CONTENT: u16 = 204;

		self.status == NO_CONTENT || serde_json::from_slice::<serde::de::IgnoredAny>(&self.body).is_ok()
	}
}

/// returns whether `(data, vtable)` looks like a heap-allocated trait object.
fn is_boxed(data: usize, vtable: usize) -> bool {
	data != 0
		&& data.is_multiple_of(8)
		&& !memory::is_image(data)
		&& memory::read(data, 8).is_some()
		&& is_vtable(vtable)
}

/// returns whether `addr` looks like a Phoenix trait-object vtable (allowing another mod's `poll` hook).
fn is_vtable(addr: usize) -> bool {
	addr.is_multiple_of(8)
		&& memory::is_image(addr)
		&& memory::read_words(addr, vtable::WORDS).is_some_and(|words| {
			(words[vtable::DESTRUCTOR] == 0 || memory::is_any_code(words[vtable::DESTRUCTOR]))
				&& (1..1 << 16).contains(&words[vtable::SIZE])
				&& matches!(words[vtable::ALIGN], 1 | 2 | 4 | 8 | 16)
				&& memory::is_any_code(words[vtable::POLL])
		})
}

static CHECKED: OnceLock<Result<(), ()>> = OnceLock::new();
// `(vtable_slot, original_poll)` for the one-shot `Context` compatibility probe
static FIRST_POLL: OnceLock<(usize, usize)> = OnceLock::new();

/// temporarily hooks `future`'s `poll` once to verify `Context`/`Waker` ABI compatibility with Phoenix.
pub fn observe(future: Future) {
	if FIRST_POLL.get().is_some() {
		return;
	}
	let _ = panic::catch_unwind(AssertUnwindSafe(|| {
		if !is_vtable(future.vtable) {
			return;
		}
		let slot = future.vtable + vtable::POLL * 8;
		let Some(poll) = memory::read_words(slot, 1).map(|words| words[0]) else {
			return;
		};
		if FIRST_POLL.set((slot, poll)).is_err() {
			return;
		}
		let swap = Swap {
			addr: slot,
			from: poll,
			to: first_poll as *const () as usize,
		};
		// SAFETY: it's a vtable, and `first_poll` does the same as what it replaces
		if let Err(error) = unsafe { memory::swap_pointers(&[swap]) } {
			finish_check(Err(error));
		}
	}));
}

unsafe extern "C-unwind" fn first_poll(result: usize, future: usize, context: usize) -> usize {
	let &(slot, poll) = FIRST_POLL.get().expect("set before this can be called");
	if CHECKED.get().is_none() {
		let _ = panic::catch_unwind(|| {
			let swap = Swap {
				addr: slot,
				from: first_poll as *const () as usize,
				to: poll,
			};
			// SAFETY: it puts back what was there. if another thread just did that, this changes nothing
			let _ = unsafe { memory::swap_pointers(&[swap]) };
			finish_check(types::check_context(context));
		});
	}
	// SAFETY: passes on the caller's arguments
	unsafe {
		std::mem::transmute::<usize, unsafe extern "C-unwind" fn(usize, usize, usize) -> usize>(poll)(
			result, future, context,
		)
	}
}

fn finish_check(result: Result<()>) {
	let status = if result.is_ok() { Ok(()) } else { Err(()) };
	if CHECKED.set(status).is_ok() {
		match result {
			Ok(()) => signal(),
			Err(error) => super::give_up(&format!("{error:#}")),
		}
	}
}
