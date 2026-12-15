//! `libacorn`: preloaded into Phoenix to observe accounts and proxy GET requests.

mod abi;
mod accounts;
mod log;
mod memory;
mod platform;
mod rest;
mod server;

use std::panic;
use std::path::Path;
use std::sync::Once;

use acorn_locate::Binary;
use anyhow::{Context, Result};

// runs from the OS-specific library constructor before Phoenix's `main`
#[cfg_attr(
	not(any(target_os = "linux", target_os = "macos")),
	expect(dead_code, reason = "only Linux and macOS install a library constructor today")
)]
pub(crate) extern "C" fn init() {
	// SAFETY: called during library init before Phoenix spawns threads
	let Some(exe) = (unsafe { platform::claim_process() }) else {
		return;
	};

	let _ = panic::catch_unwind(|| {
		if let Err(error) = start(&exe) {
			log!("not running: {error:#}");
		}
	});
}

fn start(exe: &Path) -> Result<()> {
	let home = acorn_platform::acorn_home().context("no home folder")?;
	log::open(&home);
	log!("starting in {}", exe.display());

	let data_dir = acorn_platform::phoenix_data_dir(exe).context("no data folder")?;
	accounts::init(data_dir.clone());

	let binary = Binary::open(exe)?;
	rest::start(binary, platform::image_base());
	let build = acorn_platform::build_of(exe);
	server::start(server::About {
		phoenix: build.phoenix,
		channel: build.channel.map(|channel| channel.as_str().to_owned()),
		data_dir,
	})
}

// installs deferred hooks on the first event-loop wait, after all preloaded libraries have initialized
static RUNNING: Once = Once::new();

/// marks Phoenix as running (called from the OS event-loop hook) and installs deferred vtable hooks.
#[cfg_attr(
	not(any(target_os = "linux", target_os = "macos")),
	expect(dead_code, reason = "only Linux and macOS hook the event loop today")
)]
pub(crate) fn now_running() {
	if !RUNNING.is_completed() {
		RUNNING.call_once(rest::install_pending);
	}
}
