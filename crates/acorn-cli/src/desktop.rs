//! installs and removes acorn's `LD_PRELOAD` entry in Discord `.desktop` overrides.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

const LIBRARY_NAME: &str = "libacorn.so";

/// a Discord release channel that ships a `.desktop` file on Linux.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Channel {
	Stable,
	Ptb,
	Canary,
}

impl Channel {
	pub const ALL: [Self; 3] = [Self::Stable, Self::Ptb, Self::Canary];

	pub fn parse(name: &str) -> Result<Self> {
		match name {
			"stable" => Ok(Self::Stable),
			"ptb" => Ok(Self::Ptb),
			"canary" => Ok(Self::Canary),
			_ => bail!("unknown channel `{name}` (expected stable, ptb, or canary)"),
		}
	}

	pub fn as_str(self) -> &'static str {
		match self {
			Self::Stable => "stable",
			Self::Ptb => "ptb",
			Self::Canary => "canary",
		}
	}

	pub fn desktop_file(self) -> &'static str {
		match self {
			Self::Stable => "discord.desktop",
			Self::Ptb => "discord-ptb.desktop",
			Self::Canary => "discord-canary.desktop",
		}
	}

	pub fn config_dir_name(self) -> &'static str {
		match self {
			Self::Stable => "discord",
			Self::Ptb => "discordptb",
			Self::Canary => "discordcanary",
		}
	}

	pub fn binary_name(self) -> &'static str {
		match self {
			Self::Stable => "discord",
			Self::Ptb => "discord-ptb",
			Self::Canary => "discord-canary",
		}
	}
}

/// outcome of `acorn install` on one channel's `.desktop` file.
#[derive(Debug, Eq, PartialEq)]
pub enum InstallOutcome {
	Installed(PathBuf),
	Updated(PathBuf),
	Unchanged(PathBuf),
}

/// outcome of `acorn uninstall` on one channel's `.desktop` file.
#[derive(Debug, Eq, PartialEq)]
pub enum UninstallOutcome {
	Removed(PathBuf),
	Updated(PathBuf),
	Skipped(PathBuf),
}

/// XDG application directories used to locate system and user `.desktop` files.
pub struct Dirs {
	pub user_apps: PathBuf,
	pub system_apps: Vec<PathBuf>,
}

impl Dirs {
	pub fn from_env() -> Result<Self> {
		let user_data = env::var_os("XDG_DATA_HOME")
			.filter(|dir| !dir.is_empty())
			.map(PathBuf::from)
			.or_else(|| {
				env::var_os("HOME")
					.filter(|dir| !dir.is_empty())
					.map(|home| PathBuf::from(home).join(".local/share"))
			})
			.context("no home folder")?;
		let user_apps = user_data.join("applications");

		let raw_system = env::var_os("XDG_DATA_DIRS").filter(|val| !val.is_empty());
		let system_roots: Vec<PathBuf> = match raw_system {
			Some(val) => env::split_paths(&val).filter(|p| !p.as_os_str().is_empty()).collect(),
			None => vec![PathBuf::from("/usr/local/share"), PathBuf::from("/usr/share")],
		};
		let system_apps = system_roots
			.into_iter()
			.map(|root| root.join("applications"))
			.filter(|dir| dir != &user_apps)
			.collect();

		Ok(Self { user_apps, system_apps })
	}

	pub fn user_entry(&self, channel: Channel) -> PathBuf {
		self.user_apps.join(channel.desktop_file())
	}

	pub fn system_entry(&self, channel: Channel) -> Option<PathBuf> {
		self.system_apps
			.iter()
			.map(|dir| dir.join(channel.desktop_file()))
			.find(|path| path.is_file())
	}

	/// returns all channels that have either a user override or a system `.desktop` file.
	pub fn available_channels(&self) -> Vec<Channel> {
		Channel::ALL
			.into_iter()
			.filter(|&channel| self.user_entry(channel).is_file() || self.system_entry(channel).is_some())
			.collect()
	}

	/// returns all channels that currently have a user `.desktop` override.
	pub fn overridden_channels(&self) -> Vec<Channel> {
		Channel::ALL
			.into_iter()
			.filter(|&channel| self.user_entry(channel).is_file())
			.collect()
	}
}

/// installs acorn's `LD_PRELOAD` entry into `channel`'s user `.desktop` override.
pub fn install(dirs: &Dirs, channel: Channel, library: &Path) -> Result<InstallOutcome> {
	let lib = library
		.to_str()
		.with_context(|| format!("non-UTF-8 library path: {}", library.display()))?;
	let user_path = dirs.user_entry(channel);
	let existed = user_path.is_file();

	let source_path = if existed {
		user_path.clone()
	} else {
		dirs.system_entry(channel)
			.with_context(|| format!("no {} found in system applications directories", channel.desktop_file()))?
	};

	let original = fs::read_to_string(&source_path).with_context(|| format!("can't read {}", source_path.display()))?;
	let updated = edit_desktop_exec(&original, |exec| add_preload_to_exec(exec, lib))
		.with_context(|| format!("can't update Exec= in {}", source_path.display()))?;

	if existed && updated == original {
		return Ok(InstallOutcome::Unchanged(user_path));
	}

	fs::create_dir_all(&dirs.user_apps).with_context(|| format!("can't create {}", dirs.user_apps.display()))?;
	fs::write(&user_path, &updated).with_context(|| format!("can't write {}", user_path.display()))?;

	Ok(if existed {
		InstallOutcome::Updated(user_path)
	} else {
		InstallOutcome::Installed(user_path)
	})
}

/// removes acorn's `LD_PRELOAD` entry from `channel`'s user `.desktop` override, deleting the override
/// if the result matches the system `.desktop` file.
pub fn uninstall(dirs: &Dirs, channel: Channel) -> Result<UninstallOutcome> {
	let user_path = dirs.user_entry(channel);
	if !user_path.is_file() {
		return Ok(UninstallOutcome::Skipped(user_path));
	}

	let current = fs::read_to_string(&user_path).with_context(|| format!("can't read {}", user_path.display()))?;
	let mut changed = false;
	let cleaned = edit_desktop_exec(&current, |exec| match remove_preload_from_exec(exec)? {
		Some(next) => {
			changed = true;
			Ok(next)
		}
		None => Ok(exec.to_owned()),
	})
	.with_context(|| format!("can't update Exec= in {}", user_path.display()))?;

	if !changed {
		return Ok(UninstallOutcome::Skipped(user_path));
	}

	let matches_system = dirs
		.system_entry(channel)
		.and_then(|system_path| fs::read_to_string(system_path).ok())
		.is_some_and(|system| system == cleaned);

	if matches_system {
		fs::remove_file(&user_path).with_context(|| format!("can't remove {}", user_path.display()))?;
		Ok(UninstallOutcome::Removed(user_path))
	} else {
		fs::write(&user_path, &cleaned).with_context(|| format!("can't write {}", user_path.display()))?;
		Ok(UninstallOutcome::Updated(user_path))
	}
}

/// returns the configured `libacorn.so` path if `channel`'s user `.desktop` override preloads acorn.
pub fn installed_library(dirs: &Dirs, channel: Channel) -> Option<PathBuf> {
	let content = fs::read_to_string(dirs.user_entry(channel)).ok()?;
	let exec = find_desktop_exec(&content)?;
	let tokens = tokenize_exec(exec).ok()?;
	let prefix = parse_env_prefix(&tokens).ok()??;
	let idx = prefix.ld_preload_idx?;
	let current_val = tokens[idx]
		.value
		.strip_prefix("LD_PRELOAD=")
		.unwrap_or_default()
		.replace("%%", "%");
	split_preload(&current_val)
		.into_iter()
		.find(|entry| is_acorn_library(entry))
		.map(PathBuf::from)
}

/// formats a single argument for a `.desktop` `Exec=` line per the Desktop Entry Specification.
pub fn format_exec_arg(value: &str) -> String {
	// `%` introduces field codes in `Exec=`, so literal `%` must be doubled
	let escaped_percent = value.replace('%', "%%");
	let needs_quotes = escaped_percent.is_empty()
		|| escaped_percent.chars().any(|ch| {
			matches!(
				ch,
				' ' | '\t'
					| '\n'
					| '"'
					| '\''
					| '\\'
					| '>'
					| '<'
					| '~'
					| '|'
					| '&'
					| ';'
					| '$'
					| '*'
					| '?'
					| '#'
					| '('
					| ')'
					| '`'
			)
		});
	if !needs_quotes {
		return escaped_percent;
	}
	let mut quoted = String::with_capacity(escaped_percent.len() + 2);
	quoted.push('"');
	for ch in escaped_percent.chars() {
		if matches!(ch, '"' | '`' | '$' | '\\') {
			quoted.push('\\');
		}
		quoted.push(ch);
	}
	quoted.push('"');
	quoted
}

/// formats a shell argument safely for display in `acorn env`.
pub fn format_shell_arg(value: &str) -> String {
	let safe = !value.is_empty()
		&& value
			.bytes()
			.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'-' | b'_' | b':' | b'='));
	if safe {
		return value.to_owned();
	}
	format!("'{}'", value.replace('\'', "'\\''"))
}

fn find_desktop_exec(content: &str) -> Option<&str> {
	let mut in_desktop_entry = false;
	for line in content.lines() {
		let trimmed = line.trim();
		if trimmed.starts_with('[') && trimmed.ends_with(']') {
			in_desktop_entry = trimmed == "[Desktop Entry]";
		} else if in_desktop_entry
			&& let Some((key, value)) = line.split_once('=')
			&& key.trim() == "Exec"
		{
			return Some(value.trim_start());
		}
	}
	None
}

fn edit_desktop_exec(content: &str, mut edit: impl FnMut(&str) -> Result<String>) -> Result<String> {
	let mut out = String::with_capacity(content.len() + 64);
	let mut in_desktop_entry = false;
	let mut edited = false;

	for segment in content.split_inclusive('\n') {
		let (line, ending) = match segment.strip_suffix("\r\n") {
			Some(line) => (line, "\r\n"),
			None => match segment.strip_suffix('\n') {
				Some(line) => (line, "\n"),
				None => (segment, ""),
			},
		};
		let trimmed = line.trim();
		if trimmed.starts_with('[') && trimmed.ends_with(']') {
			in_desktop_entry = trimmed == "[Desktop Entry]";
		} else if in_desktop_entry
			&& !edited
			&& let Some((key, value)) = line.split_once('=')
			&& key.trim() == "Exec"
		{
			let next = edit(value.trim_start())?;
			out.push_str(key);
			out.push('=');
			out.push_str(&next);
			out.push_str(ending);
			edited = true;
			continue;
		}
		out.push_str(segment);
	}

	if !edited {
		bail!("no Exec= entry found in [Desktop Entry]");
	}
	Ok(out)
}

#[derive(Debug)]
struct Token {
	start: usize,
	end: usize,
	value: String,
}

fn tokenize_exec(exec: &str) -> Result<Vec<Token>> {
	let bytes = exec.as_bytes();
	let mut tokens = Vec::new();
	let mut i = 0;

	while i < bytes.len() {
		while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
			i += 1;
		}
		if i >= bytes.len() {
			break;
		}
		let start = i;
		let mut value = String::new();
		let mut in_quotes = false;

		while i < bytes.len() {
			let b = bytes[i];
			if in_quotes {
				if b == b'"' {
					in_quotes = false;
					i += 1;
				} else if b == b'\\' && i + 1 < bytes.len() {
					let next = bytes[i + 1];
					if matches!(next, b'"' | b'`' | b'$' | b'\\') {
						value.push(next as char);
						i += 2;
					} else {
						value.push('\\');
						i += 1;
					}
				} else {
					let ch = exec[i..].chars().next().unwrap();
					value.push(ch);
					i += ch.len_utf8();
				}
			} else if matches!(b, b' ' | b'\t') {
				break;
			} else if b == b'"' {
				in_quotes = true;
				i += 1;
			} else {
				let ch = exec[i..].chars().next().unwrap();
				value.push(ch);
				i += ch.len_utf8();
			}
		}

		if in_quotes {
			bail!("unterminated quote in Exec=");
		}
		tokens.push(Token { start, end: i, value });
	}

	Ok(tokens)
}

struct EnvPrefix {
	ld_preload_idx: Option<usize>,
	other_env_args: usize,
	double_dash_idx: Option<usize>,
	cmd_idx: usize,
}

fn parse_env_prefix(tokens: &[Token]) -> Result<Option<EnvPrefix>> {
	let Some(first) = tokens.first() else {
		return Ok(None);
	};
	if !matches!(first.value.as_str(), "env" | "/usr/bin/env" | "/bin/env") {
		return Ok(None);
	}

	let mut ld_preload_idx = None;
	let mut other_env_args = 0;
	let mut double_dash_idx = None;
	let mut i = 1;

	while i < tokens.len() {
		let tok = tokens[i].value.as_str();
		if tok == "--" {
			double_dash_idx = Some(i);
			i += 1;
			break;
		}
		if tok.starts_with('-') && tok.len() > 1 {
			if tok == "-S" || tok == "--split-string" || tok.starts_with("-S") || tok.starts_with("--split-string=") {
				bail!("`env -S` in Exec= is not supported; configure LD_PRELOAD manually (`acorn env`)");
			}
			if matches!(tok, "-u" | "--unset" | "-C" | "--chdir") {
				other_env_args += 1;
				i += if i + 1 < tokens.len() { 2 } else { 1 };
			} else {
				other_env_args += 1;
				i += 1;
			}
		} else if is_env_assignment(tok) {
			if tok.starts_with("LD_PRELOAD=") {
				ld_preload_idx = Some(i);
			} else {
				other_env_args += 1;
			}
			i += 1;
		} else {
			break;
		}
	}

	Ok(Some(EnvPrefix {
		ld_preload_idx,
		other_env_args,
		double_dash_idx,
		cmd_idx: i,
	}))
}

fn is_env_assignment(token: &str) -> bool {
	let Some((name, _)) = token.split_once('=') else {
		return false;
	};
	let mut bytes = name.bytes();
	let Some(first) = bytes.next() else {
		return false;
	};
	(first.is_ascii_alphabetic() || first == b'_') && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn is_acorn_library(entry: &str) -> bool {
	Path::new(entry).file_name() == Some(OsStr::new(LIBRARY_NAME))
}

fn split_preload(value: &str) -> Vec<&str> {
	value.split([':', ' ']).filter(|entry| !entry.is_empty()).collect()
}

fn add_preload_to_exec(exec: &str, lib: &str) -> Result<String> {
	if lib.chars().any(|ch| matches!(ch, ':' | ' ' | '\t' | '\n' | '\r')) {
		bail!("library path `{lib}` contains spaces or colons, which LD_PRELOAD does not support");
	}
	let tokens = tokenize_exec(exec)?;
	if tokens.is_empty() {
		bail!("Exec= is empty");
	}

	let Some(prefix) = parse_env_prefix(&tokens)? else {
		let preload = format_exec_arg(&format!("LD_PRELOAD={lib}"));
		return Ok(format!("env {preload} {exec}"));
	};

	if let Some(idx) = prefix.ld_preload_idx {
		let current_val = tokens[idx]
			.value
			.strip_prefix("LD_PRELOAD=")
			.unwrap_or_default()
			.replace("%%", "%");
		let mut entries: Vec<&str> = Vec::new();
		let mut replaced = false;
		for entry in split_preload(&current_val) {
			if is_acorn_library(entry) {
				if !replaced {
					entries.push(lib);
					replaced = true;
				}
			} else {
				entries.push(entry);
			}
		}
		if !replaced {
			entries.push(lib);
		}
		let replacement = format_exec_arg(&format!("LD_PRELOAD={}", entries.join(":")));
		let mut out = String::with_capacity(exec.len() + replacement.len());
		out.push_str(&exec[..tokens[idx].start]);
		out.push_str(&replacement);
		out.push_str(&exec[tokens[idx].end..]);
		return Ok(out);
	}

	let insert_idx = prefix.double_dash_idx.unwrap_or(prefix.cmd_idx);
	let preload = format_exec_arg(&format!("LD_PRELOAD={lib}"));
	let mut out = String::with_capacity(exec.len() + preload.len() + 1);
	if insert_idx < tokens.len() {
		let pos = tokens[insert_idx].start;
		out.push_str(&exec[..pos]);
		out.push_str(&preload);
		out.push(' ');
		out.push_str(&exec[pos..]);
	} else {
		out.push_str(exec);
		out.push(' ');
		out.push_str(&preload);
	}
	Ok(out)
}

fn remove_preload_from_exec(exec: &str) -> Result<Option<String>> {
	let tokens = tokenize_exec(exec)?;
	let Some(prefix) = parse_env_prefix(&tokens)? else {
		return Ok(None);
	};
	let Some(idx) = prefix.ld_preload_idx else {
		return Ok(None);
	};

	let current_val = tokens[idx]
		.value
		.strip_prefix("LD_PRELOAD=")
		.unwrap_or_default()
		.replace("%%", "%");
	let entries = split_preload(&current_val);
	let kept: Vec<&str> = entries
		.iter()
		.copied()
		.filter(|entry| !is_acorn_library(entry))
		.collect();

	if kept.len() == entries.len() {
		return Ok(None);
	}

	if !kept.is_empty() {
		let replacement = format_exec_arg(&format!("LD_PRELOAD={}", kept.join(":")));
		let mut out = String::with_capacity(exec.len());
		out.push_str(&exec[..tokens[idx].start]);
		out.push_str(&replacement);
		out.push_str(&exec[tokens[idx].end..]);
		return Ok(Some(out));
	}

	// `LD_PRELOAD=` is now empty; drop the entire `env ` prefix if nothing else uses it
	if prefix.other_env_args == 0 && prefix.double_dash_idx.is_none() && prefix.cmd_idx < tokens.len() {
		return Ok(Some(exec[tokens[prefix.cmd_idx].start..].to_owned()));
	}

	// otherwise drop only the `LD_PRELOAD=` token and its separating whitespace
	let mut out = String::with_capacity(exec.len());
	if idx + 1 < tokens.len() {
		out.push_str(&exec[..tokens[idx].start]);
		out.push_str(&exec[tokens[idx + 1].start..]);
	} else {
		out.push_str(exec[..tokens[idx].start].trim_end_matches([' ', '\t']));
	}
	Ok(Some(out))
}

#[cfg(test)]
mod tests {
	use super::*;

	const SAMPLE_DESKTOP: &str = "\
[Desktop Entry]
Name=Discord Canary
Exec=/usr/bin/discord-canary --url -- %u
Icon=discord-canary
Type=Application
";

	#[test]
	fn roundtrip_plain_exec() {
		let lib = "/usr/lib/acorn/libacorn.so";
		let installed = add_preload_to_exec("/usr/bin/discord-canary --url -- %u", lib).unwrap();
		assert_eq!(
			installed,
			"env LD_PRELOAD=/usr/lib/acorn/libacorn.so /usr/bin/discord-canary --url -- %u"
		);
		// idempotent
		assert_eq!(add_preload_to_exec(&installed, lib).unwrap(), installed);
		// updates path when library moves
		let moved = add_preload_to_exec(&installed, "/home/mary/.local/lib/acorn/libacorn.so").unwrap();
		assert_eq!(
			moved,
			"env LD_PRELOAD=/home/mary/.local/lib/acorn/libacorn.so /usr/bin/discord-canary --url -- %u"
		);
		// uninstall returns exact original
		assert_eq!(
			remove_preload_from_exec(&moved).unwrap().as_deref(),
			Some("/usr/bin/discord-canary --url -- %u")
		);
	}

	#[test]
	fn coexists_with_other_preload() {
		let original = "env LD_PRELOAD=/usr/lib/libsunbird.so /usr/bin/discord-canary --url -- %u";
		let installed = add_preload_to_exec(original, "/usr/lib/acorn/libacorn.so").unwrap();
		assert_eq!(
			installed,
			"env LD_PRELOAD=/usr/lib/libsunbird.so:/usr/lib/acorn/libacorn.so /usr/bin/discord-canary --url -- %u"
		);
		assert_eq!(remove_preload_from_exec(&installed).unwrap().as_deref(), Some(original));
	}

	#[test]
	fn coexists_with_other_env_vars_and_flags() {
		let original = "env -u FOO BAR=baz /usr/bin/discord-canary --url -- %u";
		let installed = add_preload_to_exec(original, "/usr/lib/acorn/libacorn.so").unwrap();
		assert_eq!(
			installed,
			"env -u FOO BAR=baz LD_PRELOAD=/usr/lib/acorn/libacorn.so /usr/bin/discord-canary --url -- %u"
		);
		assert_eq!(remove_preload_from_exec(&installed).unwrap().as_deref(), Some(original));
	}

	#[test]
	fn quotes_library_path_with_special_chars() {
		let lib = "/home/mary/dir(1)/libacorn.so";
		let installed = add_preload_to_exec("/usr/bin/discord-canary", lib).unwrap();
		assert_eq!(
			installed,
			"env \"LD_PRELOAD=/home/mary/dir(1)/libacorn.so\" /usr/bin/discord-canary"
		);
		assert_eq!(
			remove_preload_from_exec(&installed).unwrap().as_deref(),
			Some("/usr/bin/discord-canary")
		);
	}

	#[test]
	fn handles_space_separated_preload_and_rejects_spaces_in_lib_path() {
		assert!(add_preload_to_exec("/usr/bin/discord-canary", "/tmp/my libs/libacorn.so").is_err());
		let spaced = "env \"LD_PRELOAD=/usr/lib/libsunbird.so /usr/lib/acorn/libacorn.so\" /usr/bin/discord-canary";
		assert_eq!(
			remove_preload_from_exec(spaced).unwrap().as_deref(),
			Some("env LD_PRELOAD=/usr/lib/libsunbird.so /usr/bin/discord-canary")
		);
	}

	#[test]
	fn uninstall_removes_unmodified_override_and_keeps_modified_one() {
		let root = env::temp_dir().join(format!("acorn-desktop-test-{}", std::process::id()));
		let _ = fs::remove_dir_all(&root);
		let system_apps = root.join("system/applications");
		let user_apps = root.join("user/applications");
		fs::create_dir_all(&system_apps).unwrap();
		fs::write(system_apps.join("discord-canary.desktop"), SAMPLE_DESKTOP).unwrap();

		let dirs = Dirs {
			user_apps: user_apps.clone(),
			system_apps: vec![system_apps],
		};
		let lib = Path::new("/usr/lib/acorn/libacorn.so");

		// install -> uninstall removes untouched override
		assert_eq!(installed_library(&dirs, Channel::Canary), None);
		assert_eq!(
			install(&dirs, Channel::Canary, lib).unwrap(),
			InstallOutcome::Installed(user_apps.join("discord-canary.desktop"))
		);
		assert_eq!(installed_library(&dirs, Channel::Canary), Some(lib.to_path_buf()));
		assert_eq!(
			install(&dirs, Channel::Canary, lib).unwrap(),
			InstallOutcome::Unchanged(user_apps.join("discord-canary.desktop"))
		);
		assert_eq!(
			uninstall(&dirs, Channel::Canary).unwrap(),
			UninstallOutcome::Removed(user_apps.join("discord-canary.desktop"))
		);
		assert!(!user_apps.join("discord-canary.desktop").exists());
		assert_eq!(installed_library(&dirs, Channel::Canary), None);

		// install -> user adds another flag -> uninstall keeps override without acorn
		install(&dirs, Channel::Canary, lib).unwrap();
		let override_path = user_apps.join("discord-canary.desktop");
		let modified = fs::read_to_string(&override_path)
			.unwrap()
			.replace("-- %u", "--enable-features=UseOzonePlatform -- %u");
		fs::write(&override_path, &modified).unwrap();

		assert_eq!(
			uninstall(&dirs, Channel::Canary).unwrap(),
			UninstallOutcome::Updated(override_path.clone())
		);
		let after = fs::read_to_string(&override_path).unwrap();
		assert!(after.contains("Exec=/usr/bin/discord-canary --url --enable-features=UseOzonePlatform -- %u"));
		assert!(!after.contains("libacorn.so"));

		let _ = fs::remove_dir_all(&root);
	}
}
