//! `libacorn.so`: preloaded into `discord-phoenix` to observe accounts and proxy GET requests.

mod accounts;
mod log;
mod memory;
mod rest;
mod server;

use std::env;
use std::ffi::{OsStr, OsString, c_int, c_void};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::panic;
use std::path::{Path, PathBuf};
use std::sync::Once;

use acorn_locate::Binary;
use anyhow::{Context, Result};

#[used]
#[unsafe(link_section = ".init_array")]
static INIT: extern "C" fn() = init;

// runs via `.init_array` before Phoenix's `main`
extern "C" fn init() {
	let Ok(exe) = std::fs::read_link("/proc/self/exe") else {
		return;
	};
	if exe.file_name() != Some(OsStr::new("discord-phoenix")) {
		return;
	}
	// SAFETY: no other thread has started
	unsafe { leave_preload() };

	let _ = panic::catch_unwind(|| {
		if let Err(error) = start(&exe) {
			log!("not running: {error:#}");
		}
	});
}

fn start(exe: &Path) -> Result<()> {
	let home = env::var_os("ACORN_HOME")
		.map(PathBuf::from)
		.or_else(|| config_dir().map(|dir| dir.join("acorn")))
		.context("no home folder")?;
	log::open(&home);
	log!("starting in {}", exe.display());

	let data_dir = env::var_os("LIBDISCORD_DATA_DIR")
		.map(PathBuf::from)
		// <channel>/phoenix-<version>/bin/discord-phoenix keeps its data in <channel>/phoenix
		.or_else(|| Some(exe.ancestors().nth(3)?.join("phoenix")))
		.context("no data folder")?;
	accounts::init(data_dir.clone());

	let binary = Binary::open(exe)?;
	rest::start(binary, base());
	let (phoenix, channel) = build_of(exe);
	server::start(server::About {
		phoenix,
		channel,
		data_dir,
	})
}

/// extracts `(version, channel)` from Phoenix's install path (`<channel>/phoenix-<version>/bin/discord-phoenix`).
fn build_of(exe: &Path) -> (Option<String>, Option<String>) {
	let name = |nth: usize| exe.ancestors().nth(nth)?.file_name()?.to_str();
	let version = name(2)
		.and_then(|folder| folder.strip_prefix("phoenix-"))
		.map(str::to_owned);
	let channel = name(3).and_then(|folder| match folder.to_ascii_lowercase().as_str() {
		"discord" => Some("stable"),
		"discordptb" => Some("ptb"),
		"discordcanary" => Some("canary"),
		_ => None,
	});
	(version, channel.map(str::to_owned))
}

// installs deferred hooks on the first `epoll_wait`, after all preloaded libraries have initialized
static RUNNING: Once = Once::new();

/// marks Phoenix as running (called from `epoll_wait`) and installs deferred vtable hooks.
pub fn now_running() {
	if !RUNNING.is_completed() {
		RUNNING.call_once(rest::install_pending);
	}
}

fn config_dir() -> Option<PathBuf> {
	env::var_os("XDG_CONFIG_HOME")
		.filter(|dir| !dir.is_empty())
		.map(PathBuf::from)
		.or_else(|| Some(PathBuf::from(env::var_os("HOME")?).join(".config")))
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
		.filter(|path| Path::new(OsStr::from_bytes(path)).file_name() != Some(OsStr::new("libacorn.so")))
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

/// returns the executable's load base address.
fn base() -> usize {
	unsafe extern "C" fn first(info: *mut libc::dl_phdr_info, _: usize, base: *mut c_void) -> c_int {
		// SAFETY: `info` is valid, and `base` is the pointer given below
		unsafe { *base.cast::<u64>() = (*info).dlpi_addr };
		1
	}
	let mut base = 0u64;
	// SAFETY: `first` writes to `base` and stops at the first object, which is always the executable
	unsafe { libc::dl_iterate_phdr(Some(first), (&raw mut base).cast()) };
	base as usize
}
