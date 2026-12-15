use std::path::Path;
#[cfg(target_os = "linux")]
use std::path::PathBuf;

use crate::{BuildInfo, build_at_depth};
#[cfg(target_os = "linux")]
use crate::{env_path, home_dir};

#[cfg(target_os = "linux")]
pub fn default_acorn_home() -> Option<PathBuf> {
	let config = env_path("XDG_CONFIG_HOME").or_else(|| Some(home_dir()?.join(".config")))?;
	Some(config.join("acorn"))
}

#[cfg(target_os = "linux")]
pub fn default_phoenix_data_dir(exe: &Path) -> Option<PathBuf> {
	// `<channel>/phoenix-<version>/bin/discord-phoenix` keeps its data in `<channel>/phoenix`
	Some(exe.ancestors().nth(3)?.join("phoenix"))
}

/// extracts `(version, channel)` from `<channel>/phoenix-<version>/bin/discord-phoenix`.
pub fn build_of(exe: &Path) -> BuildInfo {
	build_at_depth(exe, 2)
}

#[cfg(target_os = "linux")]
pub fn is_phoenix_exe(exe: &Path) -> bool {
	exe.file_name().is_some_and(|n| n == "discord-phoenix")
}
