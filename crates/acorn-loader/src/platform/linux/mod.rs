mod memory;
mod reactor;

use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

pub use memory::{MALLOC_SLACK, image_base, is_code, is_executable, is_image, is_own_stack, malloc_size, read_memory};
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
	if !acorn_platform::is_phoenix_exe(&exe) {
		return None;
	}
	// SAFETY: passed on to the caller
	unsafe { super::leave_preload("LD_PRELOAD", |byte| matches!(byte, b':' | b' ')) };
	Some(exe)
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
