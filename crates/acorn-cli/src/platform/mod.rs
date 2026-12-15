//! OS-specific CLI integrations: installing/uninstalling acorn, manual env setup, locating installed Phoenix builds,
//! and inspecting running Discord processes.

#[cfg(any(target_os = "linux", test))]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod linux;
#[cfg(not(target_os = "linux"))]
mod unsupported;

use std::path::PathBuf;

use acorn_platform::Channel;

#[cfg(target_os = "linux")]
pub use linux::{
	find_untracked_processes, inspect_install, install, installed_builds, library_search_paths, print_env, uninstall,
};
#[cfg(not(target_os = "linux"))]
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
#[cfg(any(target_os = "linux", test))]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn parse_build_version(name: &str) -> Option<Vec<u32>> {
	name.strip_prefix("phoenix-")?
		.split('.')
		.map(|part| part.parse().ok())
		.collect()
}
