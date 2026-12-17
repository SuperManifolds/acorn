mod launcher;
mod sunbird;

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use acorn_platform::{Channel, LIBRARY_NAME, acorn_home, home_dir};
use anyhow::{Context, Result, bail};

use super::{InstallState, UntrackedProcess, format_shell_arg, installed_builds_in};
use crate::library;
use launcher::{Dirs, InstallOutcome, UninstallOutcome};
use sunbird::{Change, Sunbird};

/// the `install`/`uninstall` target for Sunbird's copy of Phoenix.
const SUNBIRD: &str = "sunbird";
// how `acorn install sunbird` runs from its LaunchAgent
const AGENT_FLAG: &str = "--agent";

pub fn install(args: &[String]) -> Result<ExitCode> {
	let dirs = Dirs::from_env()?;
	let library = library::locate()?;
	let agent = args.iter().any(|arg| arg == AGENT_FLAG);
	let wants_sunbird = args.iter().any(|arg| arg == SUNBIRD) || (args.is_empty() && Sunbird::find().is_some());
	let args: Vec<_> = args
		.iter()
		.filter(|arg| *arg != SUNBIRD && *arg != AGENT_FLAG)
		.cloned()
		.collect();
	let mut changed = false;
	if wants_sunbird {
		changed |= install_sunbird(&library, agent)?;
		if args.is_empty() {
			return Ok(ExitCode::SUCCESS);
		}
	}
	let targets: Vec<(Channel, Vec<PathBuf>)> = if args.is_empty() {
		let found: Vec<_> = Channel::ALL
			.into_iter()
			.filter_map(|channel| {
				let builds = installed_builds(channel).ok()?;
				(!builds.is_empty()).then_some((channel, builds))
			})
			.collect();
		if found.is_empty() {
			bail!(
				"no Discord Phoenix builds or Sunbird copy found in ~/Library/Application Support; use `acorn env` for manual setup"
			);
		}
		found
	} else {
		args.iter()
			.map(|arg| {
				let channel = Channel::parse(arg)?;
				Ok((channel, installed_builds(channel)?))
			})
			.collect::<Result<Vec<_>>>()?
	};

	for (channel, builds) in targets {
		let icon = builds
			.last()
			.and_then(|exe| exe.ancestors().nth(2))
			.map(|contents| contents.join("Resources/Discord.icns"));
		match launcher::install(&dirs, channel, &library, icon.as_deref())? {
			InstallOutcome::Installed(path) => {
				println!("installed  {}", path.display());
				changed = true;
			}
			InstallOutcome::Updated(path) => {
				println!("updated    {}", path.display());
				changed = true;
			}
			InstallOutcome::Unchanged(path) => {
				println!("unchanged  {}", path.display());
			}
		}
	}
	if changed {
		println!("quit Discord and open the launcher app to start with acorn");
		println!("note: the ad-hoc-signed copy uses the login keychain and may ask to sign in once");
	}
	Ok(ExitCode::SUCCESS)
}

pub fn uninstall(args: &[String]) -> Result<ExitCode> {
	let dirs = Dirs::from_env()?;
	let explicit = !args.is_empty();
	let mut touched = false;
	if !explicit || args.iter().any(|arg| arg == SUNBIRD) {
		touched |= uninstall_sunbird(explicit)?;
	}
	let args: Vec<_> = args.iter().filter(|arg| *arg != SUNBIRD).collect();
	if explicit && args.is_empty() {
		return Ok(ExitCode::SUCCESS);
	}
	let channels = if explicit {
		args.iter().map(|arg| Channel::parse(arg)).collect::<Result<Vec<_>>>()?
	} else {
		dirs.installed_channels()
	};

	for channel in channels {
		match launcher::uninstall(&dirs, channel)? {
			UninstallOutcome::Removed(path) => {
				println!("removed    {}", path.display());
				touched = true;
			}
			UninstallOutcome::Skipped(path) if explicit => {
				println!("skipped    {} (acorn not installed)", path.display());
				touched = true;
			}
			UninstallOutcome::Skipped(_) => {}
		}
	}
	if !touched {
		println!("acorn is not installed in any Discord launcher app");
	}
	Ok(ExitCode::SUCCESS)
}

/// adds acorn to Sunbird's copy and installs the LaunchAgent that keeps it there, returning whether anything changed.
/// from the agent, it stays quiet unless it changes the copy.
fn install_sunbird(library: &Path, agent: bool) -> Result<bool> {
	let Some(sunbird) = Sunbird::find() else {
		if agent {
			return Ok(false);
		}
		bail!("Sunbird hasn't made its copy of Discord yet; open Sunbird once, then run `acorn install sunbird` again");
	};
	let change = sunbird.add(library)?;
	// after the change, so the agent's first run finds nothing left to do
	if !agent {
		sunbird::install_agent()?;
	}
	let app = sunbird.app().display();
	match change {
		Change::Changed => {
			println!("installed  {app} (Sunbird)");
			Ok(true)
		}
		Change::Unchanged => {
			if !agent {
				println!("unchanged  {app} (Sunbird)");
			}
			Ok(false)
		}
		Change::Deferred => {
			if agent {
				sunbird::notify_deferred(&sunbird);
			} else {
				println!("waiting    {app} (Sunbird): quit Discord and acorn is added within a minute");
			}
			Ok(false)
		}
	}
}

/// removes the LaunchAgent and takes acorn out of Sunbird's copy, returning whether there was anything to do.
fn uninstall_sunbird(explicit: bool) -> Result<bool> {
	let had_agent = sunbird::remove_agent()?;
	let Some(sunbird) = Sunbird::find() else {
		if had_agent {
			println!("removed    acorn's Sunbird LaunchAgent");
		}
		return Ok(had_agent || explicit);
	};
	let app = sunbird.app().display();
	let Some(library) = sunbird.acorn_library() else {
		if had_agent || explicit {
			println!("skipped    {app} (acorn not installed)");
		}
		return Ok(had_agent || explicit);
	};
	match sunbird.remove(&library)? {
		Change::Changed => println!("removed    {app} (Sunbird)"),
		Change::Unchanged => println!("skipped    {app} (acorn not installed)"),
		Change::Deferred => {
			println!("waiting    {app} (Sunbird): quit Discord, then run `acorn uninstall sunbird` again");
		}
	}
	Ok(true)
}

pub fn print_env() -> Result<ExitCode> {
	let library = library::locate()?;
	let lib = library
		.to_str()
		.with_context(|| format!("non-UTF-8 library path: {}", library.display()))?;
	let shell_preload = format_shell_arg(&format!("DYLD_INSERT_LIBRARIES={lib}"));

	println!("DYLD_INSERT_LIBRARIES={lib}");
	println!();
	println!("manual setup (requires an ad-hoc-signed copy of Discord Phoenix without Hardened Runtime):");
	println!("  shell:       {shell_preload} '/path/to/Discord Canary.app/Contents/MacOS/Discord Canary'");
	println!("  with a mod:  DYLD_INSERT_LIBRARIES=/path/to/mod.dylib:{lib}");
	Ok(ExitCode::SUCCESS)
}

/// returns installed macOS Phoenix executables for `channel`, sorted oldest first.
pub fn installed_builds(channel: Channel) -> Result<Vec<PathBuf>> {
	let home = home_dir().context("no home folder")?;
	let dir = home.join("Library/Application Support").join(channel.config_dir_name());
	let relative = PathBuf::from(launcher::discord_app_name(channel))
		.join("Contents/MacOS")
		.join(launcher::discord_exe_name(channel));
	Ok(installed_builds_in(&dir, &relative))
}

pub fn library_search_paths() -> Vec<PathBuf> {
	let mut paths = Vec::new();
	if let Some(home) = acorn_home() {
		paths.push(home.join(LIBRARY_NAME));
	}
	if let Some(home) = home_dir() {
		paths.push(home.join(".local/lib/acorn").join(LIBRARY_NAME));
	}
	paths.push(PathBuf::from("/opt/homebrew/lib/acorn").join(LIBRARY_NAME));
	paths.push(PathBuf::from("/opt/homebrew/lib").join(LIBRARY_NAME));
	paths.push(PathBuf::from("/usr/local/lib/acorn").join(LIBRARY_NAME));
	paths.push(PathBuf::from("/usr/local/lib").join(LIBRARY_NAME));
	paths
}

pub fn inspect_install(channel: Option<Channel>) -> Option<InstallState> {
	let dirs = Dirs::from_env().ok()?;
	let channels: &[Channel] = match &channel {
		Some(ch) => std::slice::from_ref(ch),
		None => &Channel::ALL,
	};
	let mut state = InstallState {
		entry_kind: "launcher apps",
		..InstallState::default()
	};
	for &ch in channels {
		let Some(lib) = launcher::installed_library(&dirs, ch) else {
			continue;
		};
		let entry = dirs.launcher_app(ch);
		if lib.is_file() {
			state.installed.push(entry);
			state.installed_channels.push(ch);
		} else {
			state.missing_libs.push((entry, lib));
		}
	}
	if let Some(sunbird) = Sunbird::find()
		&& let Some(lib) = sunbird.acorn_library()
	{
		let entry = sunbird.app().to_path_buf();
		if lib.is_file() {
			state.installed.push(entry);
			// Sunbird's processes carry no channel in their path, and status only asks whether some install covers them
			state.installed_channels.push(Channel::Stable);
		} else {
			state.missing_libs.push((entry, lib));
		}
	}
	Some(state)
}

pub fn find_untracked_processes(known_pids: &[u32], channel: Option<Channel>) -> Vec<UntrackedProcess> {
	let Ok(output) = Command::new("/bin/ps").args(["-axo", "pid=,comm="]).output() else {
		return Vec::new();
	};
	if !output.status.success() {
		return Vec::new();
	}
	let ps = String::from_utf8_lossy(&output.stdout);
	let mut found = Vec::new();
	for (pid, exe) in parse_ps_output(&ps) {
		if known_pids.contains(&pid) {
			continue;
		}
		if !acorn_platform::is_phoenix_exe(&exe) {
			continue;
		}
		let build = acorn_platform::build_of(&exe);
		if channel.is_some() && build.channel != channel {
			continue;
		}
		// skip Phoenix's transient self-update relaunch helper
		if is_relaunch_helper(pid) {
			continue;
		}
		let library_loaded = process_has_acorn(pid);
		found.push(UntrackedProcess {
			pid,
			channel: build.channel,
			phoenix: build.phoenix,
			library_loaded,
		});
	}
	found.sort_by_key(|process| process.pid);
	found
}

fn parse_ps_output(ps: &str) -> Vec<(u32, PathBuf)> {
	ps.lines()
		.filter_map(|line| {
			let trimmed = line.trim_start();
			let split = trimmed.find(|ch: char| ch.is_ascii_whitespace())?;
			let pid = trimmed[..split].parse::<u32>().ok()?;
			let comm = trimmed[split..].trim();
			(!comm.is_empty()).then(|| (pid, PathBuf::from(comm)))
		})
		.collect()
}

fn is_relaunch_helper(pid: u32) -> bool {
	Command::new("/bin/ps")
		.args(["-p", &pid.to_string(), "-o", "args="])
		.output()
		.ok()
		.filter(|out| out.status.success())
		.is_some_and(|out| String::from_utf8_lossy(&out.stdout).contains("--phoenix-mac-relaunch"))
}

fn process_has_acorn(pid: u32) -> bool {
	Command::new("/usr/sbin/lsof")
		.args(["-n", "-P", "-a", "-d", "txt", "-Fn", "-p", &pid.to_string()])
		.output()
		.ok()
		.filter(|out| out.status.success())
		.is_some_and(|out| lsof_has_acorn(&String::from_utf8_lossy(&out.stdout)))
}

fn lsof_has_acorn(lsof: &str) -> bool {
	lsof.lines().any(|line| {
		line.strip_prefix('n')
			.is_some_and(|path| Path::new(path).file_name() == Some(OsStr::new("libacorn.dylib")))
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn parses_ps_comm_with_spaces() {
		let out = "  123 /Users/mary/Library/Application Support/discordcanary/phoenix-2.0.101718/Discord Canary.app/Contents/MacOS/Discord Canary\n  456 /usr/bin/zsh\n";
		let parsed = parse_ps_output(out);
		assert_eq!(parsed.len(), 2);
		assert_eq!(parsed[0].0, 123);
		assert_eq!(
			parsed[0].1,
			Path::new(
				"/Users/mary/Library/Application Support/discordcanary/phoenix-2.0.101718/Discord Canary.app/Contents/MacOS/Discord Canary"
			)
		);
		assert_eq!(parsed[1].1, Path::new("/usr/bin/zsh"));
	}

	#[test]
	fn detects_libacorn_in_lsof_output() {
		assert!(lsof_has_acorn(
			"p123\nftxt\nn/Users/mary/Library/Application Support/acorn/libacorn.dylib\n"
		));
		assert!(!lsof_has_acorn(
			"p123\nftxt\nn/Users/mary/Library/Application Support/Sunbird/libphoenix.dylib\n"
		));
	}
}
