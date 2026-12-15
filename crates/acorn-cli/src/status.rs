//! checks whether a running Discord Phoenix instance has `libacorn.so` loaded and ready.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use acorn_mcp::{AccountStatus, Status};
use anyhow::{Context, Result, bail};

use crate::desktop::{self, Channel, Dirs};

const STATUS_USAGE: &str = "\
usage: acorn status [options]

checks for running Discord instances with acorn loaded.

options:
  --channel <name>  only check Discord processes of this release channel (stable, ptb, canary)
  --dir <path>      acorn's runtime folder (default: $ACORN_RUNTIME_DIR, $XDG_RUNTIME_DIR/acorn
                    or /tmp/acorn-<uid>)
  -h, --help        show this help
";

/// a running `discord-phoenix` process found in `/proc` without an active socket in the runtime folder.
#[derive(Clone, Debug, Eq, PartialEq)]
struct UntrackedProcess {
	pid: u32,
	channel: Option<Channel>,
	phoenix: Option<String>,
	library_loaded: bool,
}

/// `.desktop` override state used for actionable hints when no working instance is running.
#[derive(Default)]
struct DesktopState {
	installed: Vec<PathBuf>,
	missing_libs: Vec<(PathBuf, PathBuf)>,
	installed_channels: Vec<Channel>,
}

/// parses options and executes `acorn status`.
pub fn run(args: &[String]) -> Result<ExitCode> {
	let mut channel = None;
	let mut dir = None;
	let mut i = 0;

	while i < args.len() {
		let arg = &args[i];
		let next_value = |i: &mut usize, flag: &str| -> Result<String> {
			*i += 1;
			args.get(*i)
				.cloned()
				.with_context(|| format!("missing value for {flag}"))
		};
		match arg.as_str() {
			"-h" | "--help" => {
				io::stdout().write_all(STATUS_USAGE.as_bytes())?;
				return Ok(ExitCode::SUCCESS);
			}
			"--channel" => {
				let val = next_value(&mut i, "--channel")?;
				channel = (!val.is_empty()).then(|| Channel::parse(&val)).transpose()?;
			}
			"--dir" => {
				let val = next_value(&mut i, "--dir")?;
				dir = (!val.is_empty()).then(|| PathBuf::from(val));
			}
			_ if let Some(val) = arg.strip_prefix("--channel=") => {
				channel = (!val.is_empty()).then(|| Channel::parse(val)).transpose()?;
			}
			_ if let Some(val) = arg.strip_prefix("--dir=") => {
				dir = (!val.is_empty()).then(|| PathBuf::from(val));
			}
			other => bail!("unknown option for `acorn status`: {other}"),
		}
		i += 1;
	}

	let custom_dir = dir.is_some();
	let status = acorn_mcp::status(dir, channel.map(Channel::as_str));
	let known_pids: Vec<u32> = status.processes.iter().map(|process| process.pid).collect();
	let untracked = if custom_dir {
		Vec::new()
	} else {
		find_untracked_processes(Path::new("/proc"), &known_pids, channel)
	};
	let desktop_state = if custom_dir {
		None
	} else {
		Some(inspect_desktop(channel))
	};
	let log_path = acorn_log_path();

	let mut stdout = io::stdout().lock();
	render(
		&mut stdout,
		&status,
		&untracked,
		channel,
		desktop_state.as_ref(),
		env!("CARGO_PKG_VERSION"),
		log_path.as_deref(),
	)
}

fn render(
	out: &mut impl Write,
	status: &Status,
	untracked: &[UntrackedProcess],
	channel: Option<Channel>,
	desktop_state: Option<&DesktopState>,
	cli_version: &str,
	log_path: Option<&Path>,
) -> Result<ExitCode> {
	let mut any_ok = false;
	let mut any_failed = false;

	for process in &status.processes {
		let label = format_build(process.channel.as_deref(), process.phoenix.as_deref());
		let mut details = format!("pid {}", process.pid);
		if let Some(acorn) = process.acorn.as_deref()
			&& !acorn.is_empty()
		{
			if acorn == cli_version {
				details.push_str(&format!(", acorn {acorn}"));
			} else {
				details.push_str(&format!(
					", acorn {acorn}; CLI is {cli_version}, restart Discord to update"
				));
			}
		}
		writeln!(out, "{label} ({details})")?;

		if let Some(error) = process.error.as_deref() {
			writeln!(out, "  FAIL  {error}")?;
			any_failed = true;
		} else if process.ready == Some(false) {
			writeln!(out, "  wait  learning Phoenix's requests")?;
			write_accounts(out, &process.accounts)?;
		} else if process.accounts.is_empty() {
			writeln!(out, "  wait  no signed-in accounts yet")?;
		} else {
			writeln!(out, "  ok    ready")?;
			write_accounts(out, &process.accounts)?;
			any_ok = true;
		}
	}

	for process in untracked {
		let label = format_build(process.channel.map(Channel::as_str), process.phoenix.as_deref());
		writeln!(out, "{label} (pid {})", process.pid)?;
		if process.library_loaded {
			any_failed = true;
			if let Some(log) = log_path {
				writeln!(
					out,
					"  FAIL  libacorn.so is loaded, but no socket found in {} (check {})",
					status.dir.display(),
					log.display()
				)?;
			} else {
				writeln!(
					out,
					"  FAIL  libacorn.so is loaded, but no socket found in {}",
					status.dir.display()
				)?;
			}
		} else {
			writeln!(out, "  off   running without acorn")?;
		}
	}

	if !any_ok {
		if status.processes.is_empty() && untracked.is_empty() {
			let target = match channel {
				Some(ch) => format!("Discord {} ", ch.as_str()),
				None => "Discord ".to_owned(),
			};
			writeln!(
				out,
				"no running {target}instance with acorn loaded (looked in {})",
				status.dir.display()
			)?;
			if let Some(desktop) = desktop_state {
				write_missing_lib_warnings(out, desktop)?;
				if desktop.missing_libs.is_empty() {
					match desktop.installed.as_slice() {
						[entry] => {
							writeln!(
								out,
								"acorn is installed in {}; launch Discord to start it",
								entry.display()
							)?;
						}
						[] => {
							writeln!(
								out,
								"run `acorn install` and launch Discord, or use `acorn env` for manual setup"
							)?;
						}
						entries => {
							writeln!(
								out,
								"acorn is installed in {} .desktop entries; launch Discord to start it",
								entries.len()
							)?;
						}
					}
				}
			}
		} else if status.processes.is_empty()
			&& let Some(desktop) = desktop_state
		{
			let has_unloaded = untracked.iter().any(|process| !process.library_loaded);
			if !desktop.missing_libs.is_empty() || has_unloaded {
				writeln!(out)?;
				write_missing_lib_warnings(out, desktop)?;
				if desktop.missing_libs.is_empty() && has_unloaded {
					let installed_for_running = untracked.iter().any(|process| {
						!process.library_loaded
							&& match process.channel {
								Some(ch) => desktop.installed_channels.contains(&ch),
								None => !desktop.installed_channels.is_empty(),
							}
					});
					if installed_for_running {
						writeln!(out, "restart Discord to load acorn")?;
					} else {
						writeln!(
							out,
							"run `acorn install` and restart Discord, or use `acorn env` for manual setup"
						)?;
					}
				}
			}
		}
	}

	if any_ok && !any_failed {
		Ok(ExitCode::SUCCESS)
	} else {
		Ok(ExitCode::FAILURE)
	}
}

fn write_accounts(out: &mut impl Write, accounts: &[AccountStatus]) -> Result<()> {
	for account in accounts {
		writeln!(out, "        {}", format_account(account))?;
	}
	Ok(())
}

fn write_missing_lib_warnings(out: &mut impl Write, desktop: &DesktopState) -> Result<()> {
	for (entry, lib) in &desktop.missing_libs {
		writeln!(
			out,
			"warning: {} points to missing {}; re-run `acorn install`",
			entry.display(),
			lib.display()
		)?;
	}
	Ok(())
}

fn format_build(channel: Option<&str>, phoenix: Option<&str>) -> String {
	match (channel.filter(|s| !s.is_empty()), phoenix.filter(|s| !s.is_empty())) {
		(Some(ch), Some(ver)) => format!("{ch} {ver}"),
		(Some(ch), None) => ch.to_owned(),
		(None, Some(ver)) => format!("discord-phoenix {ver}"),
		(None, None) => "discord-phoenix".to_owned(),
	}
}

fn format_account(account: &AccountStatus) -> String {
	let mut line = match account.global_name.as_deref() {
		Some(global) if !global.is_empty() => format!("{global} (@{}, {})", account.username, account.id),
		_ => format!("@{} ({})", account.username, account.id),
	};
	if account.front {
		line.push_str(", in front");
	}
	line
}

fn inspect_desktop(channel: Option<Channel>) -> DesktopState {
	let Ok(dirs) = Dirs::from_env() else {
		return DesktopState::default();
	};
	let channels: &[Channel] = match &channel {
		Some(ch) => std::slice::from_ref(ch),
		None => &Channel::ALL,
	};
	let mut state = DesktopState::default();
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
	state
}

fn find_untracked_processes(proc_root: &Path, known_pids: &[u32], channel: Option<Channel>) -> Vec<UntrackedProcess> {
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
		let (phoenix, detected_channel) = build_of(&exe);
		if channel.is_some() && detected_channel != channel {
			continue;
		}
		let library_loaded = fs::read_to_string(proc_dir.join("maps"))
			.ok()
			.is_some_and(|maps| maps_has_acorn(&maps));
		found.push(UntrackedProcess {
			pid,
			channel: detected_channel,
			phoenix,
			library_loaded,
		});
	}
	found.sort_by_key(|process| process.pid);
	found
}

/// extracts `(version, channel)` from `<channel>/phoenix-<version>/bin/discord-phoenix`.
fn build_of(exe: &Path) -> (Option<String>, Option<Channel>) {
	let name = |nth: usize| exe.ancestors().nth(nth)?.file_name()?.to_str();
	let version = name(2)
		.and_then(|folder| folder.strip_prefix("phoenix-"))
		.map(str::to_owned);
	let channel = name(3).and_then(|folder| match folder.to_ascii_lowercase().as_str() {
		"discord" => Some(Channel::Stable),
		"discordptb" => Some(Channel::Ptb),
		"discordcanary" => Some(Channel::Canary),
		_ => None,
	});
	(version, channel)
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

fn acorn_log_path() -> Option<PathBuf> {
	let home = env::var_os("ACORN_HOME")
		.filter(|dir| !dir.is_empty())
		.map(PathBuf::from)
		.or_else(|| {
			let config = env::var_os("XDG_CONFIG_HOME")
				.filter(|dir| !dir.is_empty())
				.map(PathBuf::from)
				.or_else(|| {
					env::var_os("HOME")
						.filter(|dir| !dir.is_empty())
						.map(|home| PathBuf::from(home).join(".config"))
				})?;
			Some(config.join("acorn"))
		})?;
	Some(home.join("acorn.log"))
}

#[cfg(test)]
mod tests {
	use super::*;
	use acorn_mcp::ProcessStatus;

	fn render_to_string(
		status: &Status,
		untracked: &[UntrackedProcess],
		channel: Option<Channel>,
		desktop_state: Option<&DesktopState>,
		cli_version: &str,
		log_path: Option<&Path>,
	) -> (ExitCode, String) {
		let mut buf = Vec::new();
		let code = render(
			&mut buf,
			status,
			untracked,
			channel,
			desktop_state,
			cli_version,
			log_path,
		)
		.unwrap();
		(code, String::from_utf8(buf).unwrap())
	}

	#[test]
	fn healthy_instance_reports_ready_and_accounts() {
		let status = Status {
			dir: PathBuf::from("/run/user/1000/acorn"),
			processes: vec![ProcessStatus {
				pid: 1234,
				channel: Some("canary".into()),
				phoenix: Some("2.0.101605".into()),
				acorn: Some("0.1.0".into()),
				ready: Some(true),
				error: None,
				accounts: vec![
					AccountStatus {
						id: "100".into(),
						username: "mary".into(),
						global_name: Some("Mary".into()),
						front: true,
					},
					AccountStatus {
						id: "200".into(),
						username: "alt".into(),
						global_name: None,
						front: false,
					},
				],
			}],
		};
		let (code, out) = render_to_string(&status, &[], None, None, "0.1.0", None);
		assert_eq!(code, ExitCode::SUCCESS);
		assert_eq!(
			out,
			"\
canary 2.0.101605 (pid 1234, acorn 0.1.0)
  ok    ready
        Mary (@mary, 100), in front
        @alt (200)
"
		);
	}

	#[test]
	fn version_mismatch_warns_to_restart() {
		let status = Status {
			dir: PathBuf::from("/run/user/1000/acorn"),
			processes: vec![ProcessStatus {
				pid: 1234,
				channel: Some("canary".into()),
				phoenix: Some("2.0.101605".into()),
				acorn: Some("0.1.0".into()),
				ready: Some(true),
				error: None,
				accounts: vec![AccountStatus {
					id: "100".into(),
					username: "mary".into(),
					global_name: None,
					front: true,
				}],
			}],
		};
		let (code, out) = render_to_string(&status, &[], None, None, "0.2.0", None);
		assert_eq!(code, ExitCode::SUCCESS);
		assert!(out.contains("acorn 0.1.0; CLI is 0.2.0, restart Discord to update"));
	}

	#[test]
	fn failed_or_learning_or_empty_exits_nonzero() {
		let dir = PathBuf::from("/run/user/1000/acorn");

		let broken = Status {
			dir: dir.clone(),
			processes: vec![ProcessStatus {
				pid: 10,
				channel: Some("canary".into()),
				phoenix: None,
				acorn: Some("0.1.0".into()),
				ready: Some(false),
				error: Some("couldn't find ReqwestTransport::send".into()),
				accounts: Vec::new(),
			}],
		};
		let (code, out) = render_to_string(&broken, &[], None, None, "0.1.0", None);
		assert_eq!(code, ExitCode::FAILURE);
		assert!(out.contains("FAIL  couldn't find ReqwestTransport::send"));

		let learning = Status {
			dir: dir.clone(),
			processes: vec![ProcessStatus {
				pid: 11,
				channel: None,
				phoenix: None,
				acorn: Some("0.1.0".into()),
				ready: Some(false),
				error: None,
				accounts: Vec::new(),
			}],
		};
		let (code, out) = render_to_string(&learning, &[], None, None, "0.1.0", None);
		assert_eq!(code, ExitCode::FAILURE);
		assert!(out.contains("wait  learning Phoenix's requests"));

		let signed_out = Status {
			dir,
			processes: vec![ProcessStatus {
				pid: 12,
				channel: None,
				phoenix: None,
				acorn: Some("0.1.0".into()),
				ready: Some(true),
				error: None,
				accounts: Vec::new(),
			}],
		};
		let (code, out) = render_to_string(&signed_out, &[], None, None, "0.1.0", None);
		assert_eq!(code, ExitCode::FAILURE);
		assert!(out.contains("wait  no signed-in accounts yet"));
	}

	#[test]
	fn unloaded_running_discord_suggests_restart_when_installed() {
		let status = Status {
			dir: PathBuf::from("/run/user/1000/acorn"),
			processes: Vec::new(),
		};
		let untracked = vec![UntrackedProcess {
			pid: 5678,
			channel: Some(Channel::Canary),
			phoenix: Some("2.0.101605".into()),
			library_loaded: false,
		}];
		let installed = DesktopState {
			installed: vec![PathBuf::from(
				"/home/mary/.local/share/applications/discord-canary.desktop",
			)],
			missing_libs: Vec::new(),
			installed_channels: vec![Channel::Canary],
		};
		let (code, out) = render_to_string(&status, &untracked, None, Some(&installed), "0.1.0", None);
		assert_eq!(code, ExitCode::FAILURE);
		assert!(out.contains("off   running without acorn"));
		assert!(out.contains("restart Discord to load acorn"));

		let not_installed = DesktopState::default();
		let (code, out) = render_to_string(&status, &untracked, None, Some(&not_installed), "0.1.0", None);
		assert_eq!(code, ExitCode::FAILURE);
		assert!(out.contains("run `acorn install` and restart Discord"));
	}

	#[test]
	fn loaded_library_without_socket_reports_failure() {
		let status = Status {
			dir: PathBuf::from("/run/user/1000/acorn"),
			processes: Vec::new(),
		};
		let untracked = vec![UntrackedProcess {
			pid: 5678,
			channel: Some(Channel::Canary),
			phoenix: Some("2.0.101605".into()),
			library_loaded: true,
		}];
		let (code, out) = render_to_string(
			&status,
			&untracked,
			None,
			Some(&DesktopState::default()),
			"0.1.0",
			Some(Path::new("/home/mary/.config/acorn/acorn.log")),
		);
		assert_eq!(code, ExitCode::FAILURE);
		assert!(out.contains("FAIL  libacorn.so is loaded, but no socket found in /run/user/1000/acorn"));
		assert!(out.contains("check /home/mary/.config/acorn/acorn.log"));
	}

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

	#[test]
	fn extracts_build_from_exe_path() {
		assert_eq!(
			build_of(Path::new(
				"/home/mary/.config/discordcanary/phoenix-2.0.101605/bin/discord-phoenix"
			)),
			(Some("2.0.101605".into()), Some(Channel::Canary))
		);
		assert_eq!(
			build_of(Path::new(
				"/home/mary/.config/discord/phoenix-2.0.101321/bin/discord-phoenix (deleted)"
			)),
			(Some("2.0.101321".into()), Some(Channel::Stable))
		);
		assert_eq!(build_of(Path::new("/phoenix/bin/discord-phoenix")), (None, None));
	}
}
