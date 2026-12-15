mod memory;
mod reactor;

use std::env;
use std::ffi::{OsStr, OsString};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

use acorn_platform::LIBRARY_NAME;

pub use memory::{image_base, is_code, is_executable, is_image, is_own_stack, malloc_size, read_memory, with_writable};
pub use reactor::{enter_network_thread, wake_network_thread};

#[used]
#[unsafe(link_section = ".init_array")]
static INIT: extern "C" fn() = crate::init;

/// checks whether this process is `discord-phoenix`, removes acorn from `LD_PRELOAD`, and returns the executable path.
///
/// # Safety
///
/// must be called during library initialization while no other thread is running.
pub unsafe fn claim_process() -> Option<PathBuf> {
	let exe = std::fs::read_link("/proc/self/exe").ok()?;
	if exe.file_name() != Some(OsStr::new("discord-phoenix")) {
		return None;
	}
	// SAFETY: passed on to the caller
	unsafe { leave_preload() };
	Some(exe)
}

/// removes `libacorn.so` from `LD_PRELOAD` so child processes don't inherit it.
///
/// # Safety
///
/// must be called while no other thread is running.
unsafe fn leave_preload() {
	let Some(preload) = env::var_os("LD_PRELOAD") else {
		return;
	};
	let kept: Vec<_> = preload
		.as_bytes()
		.split(|byte| matches!(byte, b':' | b' '))
		.filter(|path| Path::new(OsStr::from_bytes(path)).file_name() != Some(OsStr::new(LIBRARY_NAME)))
		.collect();
	// SAFETY: passed on to the caller
	unsafe {
		if kept.iter().all(|path| path.is_empty()) {
			env::remove_var("LD_PRELOAD");
		} else {
			env::set_var("LD_PRELOAD", OsString::from_vec(kept.join(&b':')));
		}
	}
}

/// returns whether the connecting Unix socket peer belongs to the current user.
pub fn is_own_user(stream: &UnixStream) -> bool {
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
	status == 0 && credentials.uid == acorn_platform::current_uid()
}
