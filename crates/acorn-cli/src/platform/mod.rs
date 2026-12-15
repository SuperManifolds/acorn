//! OS-specific CLI integrations: installing/uninstalling acorn, manual env setup, locating installed Phoenix builds,
//! and inspecting running Discord processes.

#[cfg(any(target_os = "linux", test))]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod linux;
#[cfg(any(target_os = "macos", test))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod macos;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod unsupported;

#[cfg(any(target_os = "linux", target_os = "macos", test))]
use std::fs;
#[cfg(any(target_os = "linux", target_os = "macos", test))]
use std::path::Path;
use std::path::PathBuf;

use acorn_platform::Channel;

#[cfg(target_os = "linux")]
pub use linux::{
	find_untracked_processes, inspect_install, install, installed_builds, library_search_paths, print_env, uninstall,
};
#[cfg(target_os = "macos")]
pub use macos::{
	find_untracked_processes, inspect_install, install, installed_builds, library_search_paths, print_env, uninstall,
};
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub use unsupported::{
	find_untracked_processes, inspect_install, install, installed_builds, library_search_paths, print_env, uninstall,
};

/// a running Phoenix process detected on the system without an active socket in the runtime folder.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UntrackedProcess {
	pub pid: u32,
	pub channel: Option<Channel>,
	pub phoenix: Option<String>,
	pub library_loaded: bool,
}

/// platform launch-integration state used for actionable hints when no working instance is running.
#[derive(Clone, Debug, Default)]
pub struct InstallState {
	pub installed: Vec<PathBuf>,
	pub missing_libs: Vec<(PathBuf, PathBuf)>,
	pub installed_channels: Vec<Channel>,
	/// plural label used when multiple launch entries are installed (e.g. `.desktop entries`)
	pub entry_kind: &'static str,
}

/// parses a `phoenix-<version>` directory name into numeric version components for sorting.
#[cfg(any(target_os = "linux", target_os = "macos", test))]
pub(crate) fn parse_build_version(name: &str) -> Option<Vec<u32>> {
	name.strip_prefix("phoenix-")?
		.split('.')
		.map(|part| part.parse().ok())
		.collect()
}

/// lists installed `phoenix-<version>/<relative_exe>` executables under `dir`, sorted oldest first.
#[cfg(any(target_os = "linux", target_os = "macos", test))]
pub(crate) fn installed_builds_in(dir: &Path, relative_exe: &Path) -> Vec<PathBuf> {
	let Ok(entries) = fs::read_dir(dir) else {
		return Vec::new();
	};
	let mut builds: Vec<(Vec<u32>, PathBuf)> = entries
		.flatten()
		.filter_map(|entry| {
			let name = entry.file_name().into_string().ok()?;
			let version = parse_build_version(&name)?;
			let executable = entry.path().join(relative_exe);
			executable.is_file().then_some((version, executable))
		})
		.collect();
	builds.sort_unstable();
	builds.into_iter().map(|(_, executable)| executable).collect()
}

/// formats a value safely as a single POSIX shell argument.
#[cfg(any(target_os = "linux", target_os = "macos", test))]
pub(crate) fn format_shell_arg(value: &str) -> String {
	let safe = !value.is_empty()
		&& value
			.bytes()
			.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'-' | b'_' | b':' | b'=' | b'+'));
	if safe {
		return value.to_owned();
	}
	format!("'{}'", value.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn formats_shell_arguments_safely() {
		assert_eq!(format_shell_arg("/usr/lib/libacorn.so"), "/usr/lib/libacorn.so");
		assert_eq!(format_shell_arg("/tmp/a'b c"), "'/tmp/a'\\''b c'");
		assert_eq!(format_shell_arg(""), "''");
	}
}
