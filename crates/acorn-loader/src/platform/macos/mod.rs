mod memory;
mod reactor;

use std::env;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

pub use memory::{MALLOC_SLACK, image_base, is_code, is_executable, is_image, is_own_stack, malloc_size, read_memory};
pub use reactor::{enter_network_thread, wake_network_thread};

// set once this process is claimed as the final Phoenix image so `kevent` interposition ignores other processes
static CLAIMED: AtomicBool = AtomicBool::new(false);

#[used]
#[unsafe(link_section = "__DATA,__mod_init_func")]
static INIT: extern "C" fn() = crate::init;

pub(super) fn is_claimed() -> bool {
	CLAIMED.load(Ordering::Acquire)
}

/// checks whether this process is the final macOS Phoenix image, removes acorn from `DYLD_INSERT_LIBRARIES`, and
/// returns the executable path.
///
/// # Safety
///
/// must be called during library initialization while no other thread is running.
pub unsafe fn claim_process() -> Option<PathBuf> {
	let exe = env::current_exe().ok()?;
	if !acorn_platform::is_phoenix_exe(&exe) {
		return None;
	}
	// Phoenix re-execs itself unless `DISCORD_DESKTOP_MALLOC_REEXEC` or its malloc settings (set by Launch Services
	// via `Info.plist`) are all present; keep `DYLD_INSERT_LIBRARIES` intact across that re-exec
	let has_malloc_env = [
		"MallocNanoZone",
		"MallocSpaceEfficient",
		"MallocAggressiveMadvise",
		"MallocMaxMagazines",
	]
	.iter()
	.all(|var| env::var_os(var).is_some());
	let is_final = env::var_os("DISCORD_DESKTOP_MALLOC_REEXEC").is_some() || has_malloc_env;
	if !is_final {
		return None;
	}
	// SAFETY: passed on to the caller
	unsafe { super::leave_preload("DYLD_INSERT_LIBRARIES", |byte| byte == b':') };
	CLAIMED.store(true, Ordering::Release);
	Some(exe)
}

/// returns whether the connecting Unix socket peer belongs to the current user.
pub fn is_own_user(stream: &UnixStream) -> bool {
	let mut uid: libc::uid_t = 0;
	let mut gid: libc::gid_t = 0;
	// SAFETY: `uid` and `gid` are valid out-pointers
	let status = unsafe { libc::getpeereid(stream.as_raw_fd(), &raw mut uid, &raw mut gid) };
	status == 0 && uid == acorn_platform::current_uid()
}
