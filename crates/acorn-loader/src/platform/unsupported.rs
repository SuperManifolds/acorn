//! placeholder loader platform implementation for OSes that aren't supported yet.

use std::os::unix::net::UnixStream;
use std::path::PathBuf;

#[cfg(not(unix))]
use anyhow::{Result, bail};

pub const MALLOC_SLACK: usize = 0;

/// # Safety
///
/// see the platform contract in [`super`].
pub unsafe fn claim_process() -> Option<PathBuf> {
	None
}

pub fn image_base() -> usize {
	0
}

pub fn read_memory(_addr: usize, _len: usize) -> Option<Vec<u8>> {
	None
}

pub fn is_executable(_addr: usize) -> bool {
	false
}

/// # Safety
///
/// see the platform contract in [`super`].
#[cfg(not(unix))]
pub unsafe fn with_writable(_addrs: &[usize], _write: impl FnOnce()) -> Result<()> {
	bail!("acorn's loader isn't supported on this OS yet")
}

pub fn is_image(_addr: usize) -> bool {
	false
}

pub fn is_code(_addr: usize) -> bool {
	false
}

pub fn is_own_stack(_addr: usize) -> bool {
	false
}

pub fn malloc_size(_addr: usize) -> Option<usize> {
	None
}

pub fn enter_network_thread() {}

pub fn wake_network_thread() {}

pub fn is_own_user(_stream: &UnixStream) -> bool {
	false
}
