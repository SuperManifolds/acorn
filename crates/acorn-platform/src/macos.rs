use std::path::Path;
#[cfg(target_os = "macos")]
use std::path::PathBuf;

use crate::{BuildInfo, build_at_depth};

#[cfg(target_os = "macos")]
pub fn default_acorn_home() -> Option<PathBuf> {
	Some(crate::home_dir()?.join("Library/Application Support/acorn"))
}

#[cfg(target_os = "macos")]
pub fn default_phoenix_data_dir(_exe: &Path) -> Option<PathBuf> {
	// macOS Phoenix keeps its data in `~/Library/Application Support/libdiscord`
	Some(crate::home_dir()?.join("Library/Application Support/libdiscord"))
}

/// extracts `(version, channel)` from `<channel>/phoenix-<version>/Discord*.app/Contents/MacOS/<exe>`.
pub fn build_of(exe: &Path) -> BuildInfo {
	build_at_depth(exe, 4)
}
