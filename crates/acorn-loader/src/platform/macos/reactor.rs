//! interposes libSystem's `kevent` via `__DATA_CONST,__interpose` and registers a private `EVFILT_USER` event on
//! Phoenix's network kqueue so waking it drives acorn's tasks inside Phoenix's tokio runtime.

use std::cell::Cell;
use std::ffi::{c_int, c_void};
use std::panic;
use std::ptr;
use std::sync::atomic::{AtomicI32, Ordering};

use crate::{log, rest};

// kqueue fd shared by Phoenix's network threads, or -1 until discovered
static NETWORK: AtomicI32 = AtomicI32::new(-1);

thread_local! {
	static LAST_KQ: Cell<c_int> = const { Cell::new(-1) };
	static SENDS: Cell<bool> = const { Cell::new(false) };
}

#[repr(C)]
struct Interpose {
	replacement: *const c_void,
	original: *const c_void,
}

// SAFETY: immutable function pointers read only by dyld at load time
unsafe impl Sync for Interpose {}

#[used]
#[unsafe(link_section = "__DATA_CONST,__interpose")]
static INTERPOSE_KEVENT: Interpose = Interpose {
	replacement: hooked_kevent as *const c_void,
	original: libc::kevent as *const c_void,
};

/// `EVFILT_USER` ident for acorn's wakeup event; its static address cannot collide with Phoenix's tokens or fds.
fn token() -> usize {
	(&raw const NETWORK) as usize
}

/// marks the current thread as a Phoenix network thread and attaches acorn's `EVFILT_USER` event to its kqueue.
pub fn enter_network_thread() {
	SENDS.set(true);
	let kq = LAST_KQ.get();
	if kq != -1 {
		attach(kq);
	}
}

fn attach(kq: c_int) {
	if NETWORK.load(Ordering::Acquire) != -1 {
		return;
	}
	if NETWORK
		.compare_exchange(-1, kq, Ordering::AcqRel, Ordering::Acquire)
		.is_err()
	{
		return;
	}
	let register = libc::kevent {
		ident: token(),
		filter: libc::EVFILT_USER,
		flags: libc::EV_ADD | libc::EV_CLEAR,
		fflags: 0,
		data: 0,
		udata: ptr::null_mut(),
	};
	// SAFETY: `kq` is open, `register` is a valid single changelist entry; inside the interposing image `libc::kevent`
	// resolves directly to libSystem's real `kevent`
	if unsafe { libc::kevent(kq, &raw const register, 1, ptr::null_mut(), 0, ptr::null()) } < 0 {
		rest::give_up("can't wake its network threads");
		return;
	}
	wake_network_thread();
}

/// wakes a parked network thread to poll pending tasks.
pub fn wake_network_thread() {
	let kq = NETWORK.load(Ordering::Acquire);
	if kq == -1 {
		return;
	}
	let trigger = libc::kevent {
		ident: token(),
		filter: libc::EVFILT_USER,
		flags: 0,
		fflags: libc::NOTE_TRIGGER,
		data: 0,
		udata: ptr::null_mut(),
	};
	// SAFETY: `kq` is the registered kqueue, and `trigger` is a valid single changelist entry
	unsafe { libc::kevent(kq, &raw const trigger, 1, ptr::null_mut(), 0, ptr::null()) };
}

unsafe extern "C" fn hooked_kevent(
	kq: c_int,
	changelist: *const libc::kevent,
	nchanges: c_int,
	eventlist: *mut libc::kevent,
	nevents: c_int,
	timeout: *const libc::timespec,
) -> c_int {
	let is_wait = nevents > 0 && !eventlist.is_null();
	if super::is_claimed() {
		if is_wait {
			crate::now_running();
		}
		LAST_KQ.set(kq);
		if SENDS.get() {
			attach(kq);
		}
	}
	// SAFETY: passes on the caller's arguments to libSystem's real `kevent`
	let count = unsafe { libc::kevent(kq, changelist, nchanges, eventlist, nevents, timeout) };
	// mio duplicates the kqueue fd for its Registry vs Poll, so don't require `kq == NETWORK`; `token()` is unique
	if !is_wait || count <= 0 || NETWORK.load(Ordering::Acquire) == -1 {
		return count;
	}

	// SAFETY: the kernel just filled in `count` events
	let events = unsafe { std::slice::from_raw_parts_mut(eventlist, count as usize) };
	let Some(own) = events
		.iter()
		.position(|event| event.filter == libc::EVFILT_USER && event.ident == token())
	else {
		return count;
	};
	events.copy_within(own + 1.., own);
	if panic::catch_unwind(rest::poll_tasks).is_err() {
		log!("sending requests panicked");
	}
	count - 1
}
