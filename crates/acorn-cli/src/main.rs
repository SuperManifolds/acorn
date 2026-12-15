//! configures Discord `.desktop` entries for `libacorn.so` and checks Phoenix builds.

mod desktop;
mod library;
mod status;

use std::env;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use acorn_locate::Binary;
use anyhow::{Context, Result, bail};

use desktop::{Channel, Dirs, InstallOutcome, UninstallOutcome};

const USAGE: &str = "\
usage:
  acorn mcp [options]                     serve a read-only stdio MCP for Discord
  acorn install [stable|ptb|canary...]    add libacorn.so to Discord .desktop overrides (default: all installed)
  acorn uninstall [stable|ptb|canary...]  remove libacorn.so from Discord .desktop overrides (default: all overridden)
  acorn status [options]                  check for running Discord instances with acorn loaded
  acorn env                               print the LD_PRELOAD setting for manual setup
  acorn check [executable...]             test whether acorn can hook these builds (default: all installed)
";

const MCP_USAGE: &str = "\
usage: acorn mcp [options]

serves a read-only stdio MCP for Discord.

options:
  --account <account>  start with this account, by user ID or username (default: the one in front when
                       it connects)
  --channel <name>     only use Discord processes of this release channel (stable, ptb, canary)
  --dir <path>         acorn's runtime folder (default: $ACORN_RUNTIME_DIR, $XDG_RUNTIME_DIR/acorn
                       or /tmp/acorn-<uid>)
  -h, --help           show this help
";

fn main() -> Result<ExitCode> {
	let args: Vec<String> = env::args().skip(1).collect();
	match args.split_first() {
		Some((command, rest)) if command == "mcp" => mcp(rest),
		Some((command, rest)) if command == "install" => install(rest),
		Some((command, rest)) if command == "uninstall" => uninstall(rest),
		Some((command, rest)) if command == "status" => status::run(rest),
		Some((command, [])) if command == "env" => print_env(),
		Some((command, rest)) if command == "check" => check(rest),
		Some((flag, [])) if matches!(flag.as_str(), "-h" | "--help" | "help") => {
			io::stdout().write_all(USAGE.as_bytes())?;
			Ok(ExitCode::SUCCESS)
		}
		_ => {
			io::stderr().write_all(USAGE.as_bytes())?;
			Ok(ExitCode::from(2))
		}
	}
}

fn mcp(args: &[String]) -> Result<ExitCode> {
	let mut options = acorn_mcp::Options::default();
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
				io::stdout().write_all(MCP_USAGE.as_bytes())?;
				return Ok(ExitCode::SUCCESS);
			}
			"--account" => options.account = Some(next_value(&mut i, "--account")?).filter(|s| !s.is_empty()),
			"--channel" => options.channel = Some(next_value(&mut i, "--channel")?).filter(|s| !s.is_empty()),
			"--dir" => {
				options.dir = Some(next_value(&mut i, "--dir")?)
					.filter(|s| !s.is_empty())
					.map(PathBuf::from);
			}
			_ if let Some(val) = arg.strip_prefix("--account=") => {
				options.account = (!val.is_empty()).then(|| val.to_owned());
			}
			_ if let Some(val) = arg.strip_prefix("--channel=") => {
				options.channel = (!val.is_empty()).then(|| val.to_owned());
			}
			_ if let Some(val) = arg.strip_prefix("--dir=") => {
				options.dir = (!val.is_empty()).then(|| PathBuf::from(val));
			}
			other => bail!("unknown option for `acorn mcp`: {other}"),
		}
		i += 1;
	}
	acorn_mcp::run(options)?;
	Ok(ExitCode::SUCCESS)
}

fn install(args: &[String]) -> Result<ExitCode> {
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

fn uninstall(args: &[String]) -> Result<ExitCode> {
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

fn print_env() -> Result<ExitCode> {
	let library = library::locate()?;
	let lib = library
		.to_str()
		.with_context(|| format!("non-UTF-8 library path: {}", library.display()))?;
	let shell_preload = desktop::format_shell_arg(&format!("LD_PRELOAD={lib}"));
	let desktop_preload = desktop::format_exec_arg(&format!("LD_PRELOAD={lib}"));

	println!("LD_PRELOAD={lib}");
	println!();
	println!("manual setup:");
	println!("  shell:       {shell_preload} {}", Channel::Canary.binary_name());
	println!(
		"  .desktop:    Exec=env {desktop_preload} /usr/bin/{} --url -- %u",
		Channel::Canary.binary_name()
	);
	println!("  with a mod:  LD_PRELOAD=/path/to/mod.so:{lib}");
	Ok(ExitCode::SUCCESS)
}

fn check(args: &[String]) -> Result<ExitCode> {
	let mut builds: Vec<_> = args.iter().map(PathBuf::from).collect();
	if builds.is_empty() {
		for channel in Channel::ALL {
			builds.extend(installed(channel)?);
		}
	}
	if builds.is_empty() {
		bail!("no Phoenix builds are installed");
	}
	let mut status = ExitCode::SUCCESS;
	for build in builds {
		let found = Binary::open(&build).map(|binary| {
			let (gateway, transport) = acorn_locate::locate(&binary);
			(
				gateway.map(|_| "gateway identify".to_owned()),
				transport.map(|_| "Discord's API".to_owned()),
			)
		});
		let parts = match found {
			Ok((gateway, transport)) => vec![gateway, transport],
			Err(error) => vec![Err(error)],
		};
		println!("{}", build.display());
		for part in parts {
			match part {
				Ok(part) => println!("  ok    {part}"),
				Err(error) => {
					println!("  FAIL  {error:#}");
					status = ExitCode::FAILURE;
				}
			}
		}
	}
	Ok(status)
}

/// returns installed `discord-phoenix` executables for `channel`, sorted oldest first.
fn installed(channel: Channel) -> Result<Vec<PathBuf>> {
	let config = env::var_os("XDG_CONFIG_HOME")
		.filter(|dir| !dir.is_empty())
		.map(PathBuf::from)
		.or_else(|| Some(Path::new(&env::var_os("HOME")?).join(".config")))
		.context("no home folder")?;
	let dir = config.join(channel.config_dir_name());
	let Ok(entries) = std::fs::read_dir(dir) else {
		return Ok(Vec::new());
	};
	let mut builds: Vec<(Vec<u32>, PathBuf)> = entries
		.flatten()
		.filter_map(|entry| {
			let name = entry.file_name().into_string().ok()?;
			let version = name
				.strip_prefix("phoenix-")?
				.split('.')
				.map(str::parse)
				.collect::<Result<_, _>>()
				.ok()?;
			let executable = entry.path().join("bin/discord-phoenix");
			executable.is_file().then_some((version, executable))
		})
		.collect();
	builds.sort_unstable();
	Ok(builds.into_iter().map(|(_, executable)| executable).collect())
}
