mod desktop;

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use acorn_platform::{Channel, LIBRARY_NAME, env_path, home_dir};
use anyhow::{Context, Result, bail};

use super::{InstallState, UntrackedProcess, parse_build_version};
use crate::library;
use desktop::{Dirs, InstallOutcome, UninstallOutcome};

pub fn install(args: &[String]) -> Result<ExitCode> {
	let dirs = Dirs::from_env()?;
	let library = library::locate()?;
	let channels = if args.is_empty() {
		let found = dirs.available_channels();
		if found.is_empty() {
			bail!("no Discord .desktop entries found; use `acorn env` for manual setup");
		}
		found
	} else {
		args.iter().map(|arg| Channel::parse(arg)).collect::<Result<Vec<_>>>()?
	};

	let mut changed = false;
	for channel in channels {
		match desktop::install(&dirs, channel, &library)? {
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
		println!("restart Discord for changes to take effect");
	}
	Ok(ExitCode::SUCCESS)
}

pub fn uninstall(args: &[String]) -> Result<ExitCode> {
	let dirs = Dirs::from_env()?;
	let explicit = !args.is_empty();
	let channels = if explicit {
		args.iter().map(|arg| Channel::parse(arg)).collect::<Result<Vec<_>>>()?
	} else {
		dirs.overridden_channels()
	};

	let mut touched = false;
	for channel in channels {
		match desktop::uninstall(&dirs, channel)? {
			UninstallOutcome::Removed(path) => {
				println!("removed    {}", path.display());
				touched = true;
			}
			UninstallOutcome::Updated(path) => {
				println!("updated    {} (kept other changes)", path.display());
				touched = true;
			}
			UninstallOutcome::Skipped(path) if explicit => {
				println!("skipped    {} (acorn not present)", path.display());
				touched = true;
			}
			UninstallOutcome::Skipped(_) => {}
		}
	}
	if !touched {
		println!("acorn is not installed in any Discord .desktop entry");
	}
	Ok(ExitCode::SUCCESS)
}

pub fn print_env() -> Result<ExitCode> {
	let library = library::locate()?;
	let lib = library
		.to_str()
		.with_context(|| format!("non-UTF-8 library path: {}", library.display()))?;
	let shell_preload = desktop::format_shell_arg(&format!("LD_PRELOAD={lib}"));
	let desktop_preload = desktop::format_exec_arg(&format!("LD_PRELOAD={lib}"));

	println!("LD_PRELOAD={lib}");
	println!();
	println!("manual setup:");
	println!(
		"  shell:       {shell_preload} {}",
		desktop::binary_name(Channel::Canary)
	);
	println!(
		"  .desktop:    Exec=env {desktop_preload} /usr/bin/{} --url -- %u",
		desktop::binary_name(Channel::Canary)
	);
	println!("  with a mod:  LD_PRELOAD=/path/to/mod.so:{lib}");
	Ok(ExitCode::SUCCESS)
}

pub(super) fn xdg_data_home() -> Option<PathBuf> {
	env_path("XDG_DATA_HOME").or_else(|| Some(home_dir()?.join(".local/share")))
}

/// returns installed `discord-phoenix` executables for `channel`, sorted oldest first.
pub fn installed_builds(channel: Channel) -> Result<Vec<PathBuf>> {
	let config = env_path("XDG_CONFIG_HOME")
		.or_else(|| Some(home_dir()?.join(".config")))
		.context("no home folder")?;
	let dir = config.join(channel.config_dir_name());
	let Ok(entries) = fs::read_dir(dir) else {
		return Ok(Vec::new());
	};
	let mut builds: Vec<(Vec<u32>, PathBuf)> = entries
		.flatten()
		.filter_map(|entry| {
			let name = entry.file_name().into_string().ok()?;
			let version = parse_build_version(&name)?;
			let executable = entry.path().join("bin/discord-phoenix");
			executable.is_file().then_some((version, executable))
		})
		.collect();
	builds.sort_unstable();
	Ok(builds.into_iter().map(|(_, executable)| executable).collect())
}

pub fn library_search_paths() -> Vec<PathBuf> {
	let mut paths = Vec::new();
	if let Some(data_home) = xdg_data_home() {
		paths.push(data_home.join("acorn").join(LIBRARY_NAME));
	}
	if let Some(home) = home_dir() {
		paths.push(home.join(".local/lib/acorn").join(LIBRARY_NAME));
	}
	paths.push(PathBuf::from("/usr/local/lib/acorn").join(LIBRARY_NAME));
	paths.push(PathBuf::from("/usr/lib/acorn").join(LIBRARY_NAME));
	paths.push(PathBuf::from("/usr/local/lib").join(LIBRARY_NAME));
	paths.push(PathBuf::from("/usr/lib").join(LIBRARY_NAME));
	paths
}

pub fn inspect_install(channel: Option<Channel>) -> Option<InstallState> {
	let dirs = Dirs::from_env().ok()?;
	let channels: &[Channel] = match &channel {
		Some(ch) => std::slice::from_ref(ch),
		None => &Channel::ALL,
	};
	let mut state = InstallState {
		entry_kind: ".desktop entries",
		..InstallState::default()
	};
	for &ch in channels {
		let Some(lib) = desktop::installed_library(&dirs, ch) else {
			continue;
		};
		let entry = dirs.user_entry(ch);
		if lib.is_file() {
			state.installed.push(entry);
			state.installed_channels.push(ch);
		} else {
			state.missing_libs.push((entry, lib));
		}
	}
	Some(state)
}

pub fn find_untracked_processes(known_pids: &[u32], channel: Option<Channel>) -> Vec<UntrackedProcess> {
	find_untracked_processes_in(Path::new("/proc"), known_pids, channel)
}

fn find_untracked_processes_in(
	proc_root: &Path,
	known_pids: &[u32],
	channel: Option<Channel>,
) -> Vec<UntrackedProcess> {
	let Ok(entries) = fs::read_dir(proc_root) else {
		return Vec::new();
	};
	let mut found = Vec::new();
	for entry in entries.flatten() {
		let Some(name) = entry.file_name().into_string().ok() else {
			continue;
		};
		let Ok(pid) = name.parse::<u32>() else {
			continue;
		};
		if known_pids.contains(&pid) {
			continue;
		}
		let proc_dir = entry.path();
		let Ok(exe) = fs::read_link(proc_dir.join("exe")) else {
			continue;
		};
		let Some(exe_name) = exe.file_name().and_then(OsStr::to_str) else {
			continue;
		};
		if exe_name.strip_suffix(" (deleted)").unwrap_or(exe_name) != "discord-phoenix" {
			continue;
		}
		// skip Phoenix's transient self-update relaunch helper
		if let Ok(cmdline) = fs::read(proc_dir.join("cmdline"))
			&& cmdline
				.split(|&byte| byte == 0)
				.any(|arg| arg == b"--phoenix-linux-relaunch")
		{
			continue;
		}
		let build = acorn_platform::build_of(&exe);
		if channel.is_some() && build.channel != channel {
			continue;
		}
		let library_loaded = fs::read_to_string(proc_dir.join("maps"))
			.ok()
			.is_some_and(|maps| maps_has_acorn(&maps));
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

fn maps_has_acorn(maps: &str) -> bool {
	maps.lines().any(|line| {
		// `/proc/<pid>/maps` has 5 fixed columns before the optional pathname
		let mut rest = line;
		for _ in 0..5 {
			rest = rest.trim_start();
			let Some(pos) = rest.find(|ch: char| ch.is_ascii_whitespace()) else {
				return false;
			};
			rest = &rest[pos..];
		}
		let path = rest.trim();
		let path = path.strip_suffix(" (deleted)").unwrap_or(path);
		Path::new(path).file_name() == Some(OsStr::new("libacorn.so"))
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn parses_proc_maps_for_libacorn() {
		assert!(maps_has_acorn(
			"7f0000-7f1000 r--p 00000000 00:25 123 /usr/lib/acorn/libacorn.so\n"
		));
		assert!(maps_has_acorn(
			"7f0000-7f1000 r--p 00000000 00:25 123 /home/mary/my dir/libacorn.so (deleted)\n"
		));
		assert!(!maps_has_acorn(
			"7f0000-7f1000 r--p 00000000 00:25 123 /usr/lib/libsunbird.so\n7f1000-7f2000 rw-p 00000000 00:00 0 [heap]\n"
		));
	}
}
