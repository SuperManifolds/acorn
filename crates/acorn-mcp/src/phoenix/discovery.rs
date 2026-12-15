//! discovers running Phoenix processes with `libacorn.so` loaded from acorn's runtime folder.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// contents of `<pid>.json` in the runtime folder.
#[derive(Clone, Debug, Deserialize)]
pub struct Metadata {
	pub pid: u32,
	pub socket: PathBuf,
	pub started_at: u64,
	#[serde(default)]
	pub acorn: Option<String>,
	pub phoenix: Option<String>,
	pub channel: Option<String>,
}

/// resolves `$ACORN_RUNTIME_DIR`, `$XDG_RUNTIME_DIR/acorn`, or `/tmp/acorn-<uid>`.
/// must match `runtime_dir` in `crates/acorn-loader/src/server.rs`.
pub fn runtime_dir() -> PathBuf {
	let set = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
	// SAFETY: `getuid` has no preconditions
	let uid = unsafe { libc::getuid() };
	set("ACORN_RUNTIME_DIR")
		.or_else(|| Some(set("XDG_RUNTIME_DIR")?.join("acorn")))
		.unwrap_or_else(|| PathBuf::from(format!("/tmp/acorn-{uid}")))
}

fn is_alive(pid: u32) -> bool {
	let Ok(pid) = libc::pid_t::try_from(pid) else {
		return false;
	};
	// SAFETY: signal 0 only checks process existence
	if unsafe { libc::kill(pid, 0) } == 0 {
		return true;
	}
	io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// removes a process's socket and metadata, ignoring failures.
pub fn remove_files(dir: &Path, pid: u32) {
	let _ = fs::remove_file(dir.join(format!("{pid}.json")));
	let _ = fs::remove_file(dir.join(format!("{pid}.sock")));
}

/// lists running Phoenix processes, cleaning up files left by exited ones, newest first.
pub fn list_processes(dir: &Path) -> Vec<Metadata> {
	let Ok(entries) = fs::read_dir(dir) else {
		return Vec::new();
	};
	let mut found = Vec::new();
	for entry in entries.flatten() {
		let Some(name) = entry.file_name().into_string().ok() else {
			continue;
		};
		let Some(stem) = name.strip_suffix(".json") else {
			continue;
		};
		if stem.is_empty() || !stem.bytes().all(|b| b.is_ascii_digit()) {
			continue;
		}
		let Ok(bytes) = fs::read(entry.path()) else {
			continue;
		};
		let Ok(metadata) = serde_json::from_slice::<Metadata>(&bytes) else {
			continue;
		};
		if is_alive(metadata.pid) {
			found.push(metadata);
		} else {
			remove_files(dir, metadata.pid);
		}
	}
	found.sort_by_key(|m| std::cmp::Reverse(m.started_at));
	found
}
