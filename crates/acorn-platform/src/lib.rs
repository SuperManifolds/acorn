//! shared OS paths, Discord channels, and process helpers for acorn.

#[cfg(any(target_os = "linux", test))]
mod linux;
#[cfg(any(target_os = "macos", test))]
mod macos;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod unsupported;

use std::env;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

#[cfg(target_os = "linux")]
use linux as os;
#[cfg(target_os = "macos")]
use macos as os;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
use unsupported as os;

/// filename of the injected acorn shared library on this OS.
#[cfg(target_os = "linux")]
pub const LIBRARY_NAME: &str = "libacorn.so";
/// filename of the injected acorn shared library on this OS.
#[cfg(target_os = "macos")]
pub const LIBRARY_NAME: &str = "libacorn.dylib";
/// filename of the injected acorn shared library on this OS.
#[cfg(target_os = "windows")]
pub const LIBRARY_NAME: &str = "acorn.dll";
/// filename of the injected acorn shared library on this OS.
#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
pub const LIBRARY_NAME: &str = "libacorn.so";

/// a Discord release channel.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Channel {
	Stable,
	Ptb,
	Canary,
}

impl Channel {
	pub const ALL: [Self; 3] = [Self::Stable, Self::Ptb, Self::Canary];

	/// parses a CLI channel name (`stable`, `ptb`, or `canary`).
	///
	/// # Errors
	///
	/// returns an error if `name` is not a known channel.
	pub fn parse(name: &str) -> Result<Self> {
		match name {
			"stable" => Ok(Self::Stable),
			"ptb" => Ok(Self::Ptb),
			"canary" => Ok(Self::Canary),
			_ => bail!("unknown channel `{name}` (expected stable, ptb, or canary)"),
		}
	}

	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Stable => "stable",
			Self::Ptb => "ptb",
			Self::Canary => "canary",
		}
	}

	/// Discord's channel folder name (e.g. `discordcanary`).
	pub const fn config_dir_name(self) -> &'static str {
		match self {
			Self::Stable => "discord",
			Self::Ptb => "discordptb",
			Self::Canary => "discordcanary",
		}
	}

	/// maps a Discord channel folder name (case-insensitive) to a [`Channel`].
	pub fn from_config_dir_name(name: &str) -> Option<Self> {
		match name.to_ascii_lowercase().as_str() {
			"discord" => Some(Self::Stable),
			"discordptb" => Some(Self::Ptb),
			"discordcanary" => Some(Self::Canary),
			_ => None,
		}
	}
}

/// Phoenix version and release channel inferred from an executable's path.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BuildInfo {
	pub phoenix: Option<String>,
	pub channel: Option<Channel>,
}

/// returns `$HOME` when set and non-empty.
pub fn home_dir() -> Option<PathBuf> {
	env_path("HOME")
}

/// returns acorn's home directory (`$ACORN_HOME` or the OS config/app-support folder).
pub fn acorn_home() -> Option<PathBuf> {
	env_path("ACORN_HOME").or_else(os::default_acorn_home)
}

/// returns the path to acorn's loader log file (`acorn.log`).
pub fn log_path() -> Option<PathBuf> {
	Some(acorn_home()?.join("acorn.log"))
}

/// returns acorn's user-private runtime directory for `<pid>.sock` and `<pid>.json`.
pub fn runtime_dir() -> PathBuf {
	env_path("ACORN_RUNTIME_DIR").unwrap_or_else(default_runtime_dir)
}

#[cfg(unix)]
fn default_runtime_dir() -> PathBuf {
	env_path("XDG_RUNTIME_DIR")
		.map(|dir| dir.join("acorn"))
		.unwrap_or_else(|| PathBuf::from(format!("/tmp/acorn-{}", current_uid())))
}

#[cfg(not(unix))]
fn default_runtime_dir() -> PathBuf {
	std::env::temp_dir().join("acorn")
}

/// resolves Phoenix's data directory from `$LIBDISCORD_DATA_DIR` or `exe`'s install path.
pub fn phoenix_data_dir(exe: &Path) -> Option<PathBuf> {
	env_path("LIBDISCORD_DATA_DIR").or_else(|| os::default_phoenix_data_dir(exe))
}

/// extracts Phoenix's version and release channel from its executable path.
pub fn build_of(exe: &Path) -> BuildInfo {
	os::build_of(exe)
}

/// returns whether `exe` is a Discord Phoenix client executable on this OS.
pub fn is_phoenix_exe(exe: &Path) -> bool {
	os::is_phoenix_exe(exe)
}

/// returns whether a process with `pid` currently exists.
#[cfg(unix)]
pub fn is_process_alive(pid: u32) -> bool {
	let Ok(pid) = libc::pid_t::try_from(pid) else {
		return false;
	};
	// SAFETY: signal 0 only checks process existence
	if unsafe { libc::kill(pid, 0) } == 0 {
		return true;
	}
	std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// returns whether a process with `pid` currently exists.
#[cfg(not(unix))]
pub fn is_process_alive(_pid: u32) -> bool {
	false
}

/// returns the current Unix user ID.
#[cfg(unix)]
pub fn current_uid() -> u32 {
	// SAFETY: `getuid` has no preconditions
	unsafe { libc::getuid() }
}

/// returns environment variable `name` as a [`PathBuf`] when set and non-empty.
pub fn env_path(name: &str) -> Option<PathBuf> {
	env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from)
}

/// extracts `(phoenix-<version>, <channel>)` from ancestor directories starting at `version_depth`.
#[cfg(any(target_os = "linux", target_os = "macos", test))]
pub(crate) fn build_at_depth(exe: &Path, version_depth: usize) -> BuildInfo {
	let name = |nth: usize| exe.ancestors().nth(nth)?.file_name()?.to_str();
	let phoenix = name(version_depth)
		.and_then(|folder| folder.strip_prefix("phoenix-"))
		.map(str::to_owned);
	let channel = name(version_depth + 1).and_then(Channel::from_config_dir_name);
	BuildInfo { phoenix, channel }
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn extracts_linux_build_from_exe_path() {
		assert_eq!(
			linux::build_of(Path::new(
				"/home/mary/.config/discordcanary/phoenix-2.0.101605/bin/discord-phoenix"
			)),
			BuildInfo {
				phoenix: Some("2.0.101605".into()),
				channel: Some(Channel::Canary),
			}
		);
		assert_eq!(
			linux::build_of(Path::new(
				"/home/mary/.config/discord/phoenix-2.0.101321/bin/discord-phoenix (deleted)"
			)),
			BuildInfo {
				phoenix: Some("2.0.101321".into()),
				channel: Some(Channel::Stable),
			}
		);
		assert_eq!(
			linux::build_of(Path::new("/phoenix/bin/discord-phoenix")),
			BuildInfo::default()
		);
	}

	#[test]
	fn extracts_macos_build_from_exe_path() {
		assert_eq!(
			macos::build_of(Path::new(
				"/Users/mary/Library/Application Support/discordcanary/phoenix-2.0.101605/Discord Canary.app/Contents/MacOS/Discord Canary"
			)),
			BuildInfo {
				phoenix: Some("2.0.101605".into()),
				channel: Some(Channel::Canary),
			}
		);
		assert_eq!(
			macos::build_of(Path::new(
				"/Users/mary/Library/Application Support/discord/phoenix-2.0.101321/Discord.app/Contents/MacOS/Discord"
			)),
			BuildInfo {
				phoenix: Some("2.0.101321".into()),
				channel: Some(Channel::Stable),
			}
		);
		assert_eq!(
			macos::build_of(Path::new(
				"/Users/mary/Library/Application Support/acorn/apps/discordcanary/Discord Canary (Acorn).app/Contents/MacOS/Discord Canary"
			)),
			BuildInfo {
				phoenix: None,
				channel: Some(Channel::Canary),
			}
		);
		assert_eq!(
			macos::build_of(Path::new("/Applications/Discord.app/Contents/MacOS/Discord")),
			BuildInfo::default()
		);
	}

	#[test]
	fn resolves_macos_phoenix_data_dir() {
		assert_eq!(
			macos::default_phoenix_data_dir(Path::new(
				"/Users/mary/Library/Application Support/discordcanary/phoenix-2.0.101605/Discord Canary.app/Contents/MacOS/Discord Canary"
			)),
			Some(PathBuf::from(
				"/Users/mary/Library/Application Support/discordcanary/phoenix"
			))
		);
		assert_eq!(
			macos::default_phoenix_data_dir(Path::new(
				"/Users/mary/Library/Application Support/discord/phoenix-2.0.101321/Discord.app/Contents/MacOS/Discord"
			)),
			Some(PathBuf::from("/Users/mary/Library/Application Support/discord/phoenix"))
		);
	}
}
