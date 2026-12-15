//! placeholder CLI platform implementation for OSes that aren't supported yet.

use std::path::PathBuf;
use std::process::ExitCode;

use acorn_platform::Channel;
use anyhow::{Result, bail};

use super::{InstallState, UntrackedProcess};

pub fn install(_args: &[String]) -> Result<ExitCode> {
	bail!("`acorn install` isn't supported on this OS yet")
}

pub fn uninstall(_args: &[String]) -> Result<ExitCode> {
	bail!("`acorn uninstall` isn't supported on this OS yet")
}

pub fn print_env() -> Result<ExitCode> {
	bail!("`acorn env` isn't supported on this OS yet")
}

pub fn installed_builds(_channel: Channel) -> Result<Vec<PathBuf>> {
	Ok(Vec::new())
}

#[expect(dead_code, reason = "only Linux install/env locates the library today")]
pub fn library_search_paths() -> Vec<PathBuf> {
	Vec::new()
}

pub fn inspect_install(_channel: Option<Channel>) -> Option<InstallState> {
	None
}

pub fn find_untracked_processes(_known_pids: &[u32], _channel: Option<Channel>) -> Vec<UntrackedProcess> {
	Vec::new()
}
