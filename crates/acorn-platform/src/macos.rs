use std::path::{Path, PathBuf};

use crate::{BuildInfo, Channel, build_at_depth};

#[cfg(target_os = "macos")]
const CLIENTS: &[&str] = &[
	"Discord",
	"Discord PTB",
	"Discord Canary",
	"Discord Development",
	"Discord Phoenix",
];

#[cfg(target_os = "macos")]
pub fn default_acorn_home() -> Option<PathBuf> {
	Some(crate::home_dir()?.join("Library/Application Support/acorn"))
}

/// resolves Phoenix's data directory from `exe`: `<channel>/phoenix` for versioned installs, else `libdiscord`.
#[cfg(any(target_os = "macos", test))]
pub fn default_phoenix_data_dir(exe: &Path) -> Option<PathBuf> {
	// `<channel>/phoenix-<version>/Discord*.app/Contents/MacOS/<exe>` keeps its data in `<channel>/phoenix`
	if exe
		.ancestors()
		.nth(4)
		.and_then(|dir| dir.file_name()?.to_str())
		.is_some_and(|name| name.starts_with("phoenix-"))
		&& let Some(channel_dir) = exe.ancestors().nth(5)
	{
		return Some(channel_dir.join("phoenix"));
	}
	Some(crate::home_dir()?.join("Library/Application Support/libdiscord"))
}

/// returns whether `exe` is a macOS Phoenix client executable inside a non-Electron `.app` bundle.
#[cfg(target_os = "macos")]
pub fn is_phoenix_exe(exe: &Path) -> bool {
	let Some(name) = exe.file_name().and_then(|n| n.to_str()) else {
		return false;
	};
	if !CLIENTS.contains(&name) {
		return false;
	}
	let Some(macos_dir) = exe.parent() else {
		return false;
	};
	let Some(contents) = macos_dir.parent() else {
		return false;
	};
	macos_dir.file_name().is_some_and(|n| n == "MacOS")
		&& contents.file_name().is_some_and(|n| n == "Contents")
		&& !contents.join("Frameworks/Electron Framework.framework").exists()
}

/// extracts `(version, channel)` from a versioned Phoenix bundle or an acorn launcher clone.
pub fn build_of(exe: &Path) -> BuildInfo {
	let info = build_at_depth(exe, 4);
	if info.channel.is_some() {
		return info;
	}
	// `<acorn>/apps/<channel_dir>/Discord*.app/Contents/MacOS/<exe>`
	let name = |nth: usize| exe.ancestors().nth(nth)?.file_name()?.to_str();
	if name(5) == Some("apps")
		&& let Some(channel) = name(4).and_then(Channel::from_config_dir_name)
	{
		return BuildInfo {
			phoenix: info.phoenix,
			channel: Some(channel),
		};
	}
	info
}
