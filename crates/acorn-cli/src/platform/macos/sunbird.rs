//! adds `libacorn.dylib` to the preload list of Sunbird's copy of Discord Phoenix, beside Sunbird's own
//! `libphoenix.dylib`.
//!
//! Sunbird (<https://github.com/sunbird-tools/sunbird>) keeps an ad-hoc-signed copy of Phoenix whose `Info.plist`
//! inserts its loader through `LSEnvironment.DYLD_INSERT_LIBRARIES`, and rebuilds that copy from Phoenix whenever
//! Phoenix updates, which resets the list. A LaunchAgent runs `acorn install sunbird --agent` so acorn is added back
//! after each rebuild. the copy is only changed while Discord is closed, because Discord starts its helper processes
//! from inside the bundle.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use acorn_platform::{LIBRARY_NAME, acorn_home, current_uid, home_dir};
use anyhow::{Context, Result, bail, ensure};

const PRELOAD_KEY: &str = "LSEnvironment.DYLD_INSERT_LIBRARIES";
const SUNBIRD_LOADER: &str = "libphoenix.dylib";
const AGENT_LABEL: &str = "dev.acorn.sunbird";
// beside the copy, so the swap is a rename on one volume
const STAGING_PREFIX: &str = ".acorn-";
// seconds between agent runs; each one only reads a plist and the process list unless the copy was rebuilt
const AGENT_INTERVAL: u32 = 30;
// Sunbird's launcher waits about 10 s for its lock, then skips its rebuild
const LOCK_TRIES: u32 = 20;
const LSREGISTER: &str =
	"/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister";

/// Sunbird's copy of Phoenix.
pub struct Sunbird {
	/// `~/Library/Application Support/Sunbird`
	home: PathBuf,
	/// the path Sunbird's launcher opens (`<home>/Sunbird.app`), possibly a symlink
	linked: PathBuf,
	/// `linked` with symlinks resolved, which is what gets rebuilt
	copy: PathBuf,
}

pub enum Change {
	Changed,
	Unchanged,
	/// Discord is running, so the copy is left alone for now
	Deferred,
}

impl Sunbird {
	/// finds Sunbird's copy, if Sunbird is installed and has built one.
	pub fn find() -> Option<Self> {
		let home = home_dir()?.join("Library/Application Support/Sunbird");
		let linked = home.join("Sunbird.app");
		let copy = fs::canonicalize(&linked).ok()?;
		copy.join("Contents/Info.plist")
			.is_file()
			.then_some(Self { home, linked, copy })
	}

	pub fn app(&self) -> &Path {
		&self.linked
	}

	fn plist(&self) -> PathBuf {
		self.copy.join("Contents/Info.plist")
	}

	/// the copy's current preload list.
	pub fn preload(&self) -> Result<String> {
		let output = Command::new("/usr/bin/plutil")
			.args(["-extract", PRELOAD_KEY, "raw"])
			.arg(self.plist())
			.output()
			.context("can't run plutil")?;
		ensure!(output.status.success(), "Sunbird's copy has no {PRELOAD_KEY}");
		Ok(String::from_utf8_lossy(&output.stdout).trim_end().to_owned())
	}

	/// the acorn library in the copy's preload list, from wherever it was installed.
	pub fn acorn_library(&self) -> Option<PathBuf> {
		let preload = self.preload().ok()?;
		entries(&preload)
			.map(PathBuf::from)
			.find(|entry| entry.file_name().is_some_and(|name| name == LIBRARY_NAME))
	}

	/// whether a Discord from this copy is running, under either of its paths.
	pub fn is_running(&self) -> bool {
		let Ok(output) = Command::new("/bin/ps").args(["-axo", "comm="]).output() else {
			return true;
		};
		let ps = String::from_utf8_lossy(&output.stdout);
		ps.lines().any(|exe| {
			[&self.copy, &self.linked]
				.iter()
				.any(|app| Path::new(exe).starts_with(app.join("Contents")))
		})
	}

	/// adds `library` after Sunbird's loader.
	pub fn add(&self, library: &Path) -> Result<Change> {
		let library = library.to_str().context("non-UTF-8 library path")?;
		ensure!(!library.contains(':'), "library path cannot contain ':': {library}");
		self.rewrite(|preload| {
			if !entries(preload).any(|entry| Path::new(entry).file_name().is_some_and(|name| name == SUNBIRD_LOADER)) {
				bail!("Sunbird's copy doesn't load {SUNBIRD_LOADER} ({preload}); leaving it alone");
			}
			Ok(with_library(preload, library))
		})
	}

	/// removes `library` from the preload list.
	pub fn remove(&self, library: &Path) -> Result<Change> {
		let library = library.to_str().context("non-UTF-8 library path")?;
		self.rewrite(|preload| Ok(without_library(preload, library)))
	}

	/// replaces the preload list with what `change` makes of it, if anything. the list is read and the copy swapped
	/// while holding Sunbird's rebuild lock, and only while no Discord runs from the copy.
	fn rewrite(&self, change: impl Fn(&str) -> Result<Option<String>>) -> Result<Change> {
		if change(&self.preload()?)?.is_none() {
			return Ok(Change::Unchanged);
		}
		if self.is_running() {
			return Ok(Change::Deferred);
		}
		// Sunbird's launcher holds this lock while it rebuilds the copy
		let lock = self.home.join("rebuild.lock");
		if !(0..LOCK_TRIES).any(|attempt| {
			if attempt > 0 {
				std::thread::sleep(std::time::Duration::from_secs(1));
			}
			fs::create_dir(&lock).is_ok()
		}) {
			return Ok(Change::Deferred);
		}
		let result = self.preload().and_then(|preload| match change(&preload)? {
			Some(next) => self.swap(&next),
			None => Ok(Change::Unchanged),
		});
		let _ = fs::remove_dir(&lock);
		result
	}

	fn swap(&self, preload: &str) -> Result<Change> {
		let parent = self.copy.parent().context("Sunbird's copy has no parent folder")?;
		// staging folders left by an interrupted run; only one run holds the lock
		if let Ok(entries) = fs::read_dir(parent) {
			for entry in entries.flatten() {
				if entry.file_name().to_string_lossy().starts_with(STAGING_PREFIX) {
					let _ = fs::remove_dir_all(entry.path());
				}
			}
		}
		let staging = parent.join(format!("{STAGING_PREFIX}{}", std::process::id()));
		fs::create_dir(&staging).with_context(|| format!("can't create {}", staging.display()))?;
		let result = self.stage(&staging, preload);
		let _ = fs::remove_dir_all(&staging);
		let change = result?;
		if let Change::Changed = change {
			// Launch Services caches `LSEnvironment` per registered path
			for app in [&self.copy, &self.linked] {
				let _ = Command::new(LSREGISTER).arg("-f").arg(app).output();
			}
		}
		Ok(change)
	}

	/// builds the changed copy in `staging` and moves it into place, leaving the old one in `staging`.
	fn stage(&self, staging: &Path, preload: &str) -> Result<Change> {
		let new = staging.join("Sunbird.app");
		// an APFS clone, so the copy takes no space
		run(Command::new("/bin/cp").arg("-cR").arg(&self.copy).arg(&new))?;
		run(Command::new("/usr/bin/plutil")
			.args(["-replace", PRELOAD_KEY, "-string", preload])
			.arg(new.join("Contents/Info.plist")))?;
		// only the outer bundle; the helpers inside keep Discord's own signatures
		run(Command::new("/usr/bin/codesign")
			.args(["--force", "--sign", "-"])
			.arg(&new))?;
		// Discord may have started while the copy was being signed
		if self.is_running() {
			return Ok(Change::Deferred);
		}
		fs::rename(&self.copy, staging.join("old.app"))?;
		fs::rename(&new, &self.copy)?;
		Ok(Change::Changed)
	}
}

fn run(command: &mut Command) -> Result<()> {
	let output = command.output().with_context(|| format!("can't run {command:?}"))?;
	ensure!(
		output.status.success(),
		"{command:?} failed: {}",
		String::from_utf8_lossy(&output.stderr).trim()
	);
	Ok(())
}

fn entries(preload: &str) -> impl Iterator<Item = &str> {
	preload.split(':').filter(|entry| !entry.is_empty())
}

/// `preload` with `library` appended, or `None` if it's already there.
fn with_library(preload: &str, library: &str) -> Option<String> {
	if entries(preload).any(|entry| entry == library) {
		return None;
	}
	Some(entries(preload).chain([library]).collect::<Vec<_>>().join(":"))
}

/// `preload` without `library`, or `None` if it isn't there.
fn without_library(preload: &str, library: &str) -> Option<String> {
	if !entries(preload).any(|entry| entry == library) {
		return None;
	}
	Some(
		entries(preload)
			.filter(|&entry| entry != library)
			.collect::<Vec<_>>()
			.join(":"),
	)
}

/// installs (or refreshes) the LaunchAgent that re-adds acorn after Sunbird rebuilds its copy.
pub fn install_agent() -> Result<()> {
	let exe = std::env::current_exe().context("can't find acorn's own executable")?;
	let exe = exe.to_str().context("non-UTF-8 acorn path")?;
	let log = acorn_home().context("no acorn home folder")?.join("sunbird.log");
	let plist = render_agent(exe, log.to_str().context("non-UTF-8 acorn home")?);
	let path = agent_path()?;
	if fs::read_to_string(&path).ok().as_deref() == Some(plist.as_str()) {
		return Ok(());
	}
	fs::create_dir_all(path.parent().context("no LaunchAgents folder")?)?;
	fs::write(&path, plist)?;
	let domain = format!("gui/{}", current_uid());
	let _ = Command::new("/bin/launchctl")
		.args(["bootout", &format!("{domain}/{AGENT_LABEL}")])
		.output();
	run(Command::new("/bin/launchctl").args(["bootstrap", &domain]).arg(&path))
}

/// stops and removes the LaunchAgent, returning whether it was installed.
pub fn remove_agent() -> Result<bool> {
	let path = agent_path()?;
	if !path.exists() {
		return Ok(false);
	}
	let _ = Command::new("/bin/launchctl")
		.args(["bootout", &format!("gui/{}/{AGENT_LABEL}", current_uid())])
		.output();
	fs::remove_file(&path)?;
	Ok(true)
}

fn agent_path() -> Result<PathBuf> {
	Ok(home_dir()
		.context("no home folder")?
		.join("Library/LaunchAgents")
		.join(format!("{AGENT_LABEL}.plist")))
}

fn xml_escape(text: &str) -> String {
	text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn render_agent(exe: &str, log: &str) -> String {
	let (exe, log) = (xml_escape(exe), xml_escape(log));
	format!(
		"\
<?xml version=\"1.0\" encoding=\"UTF-8\"?>
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">
<plist version=\"1.0\">
<dict>
	<key>Label</key>
	<string>{AGENT_LABEL}</string>
	<key>ProgramArguments</key>
	<array>
		<string>{exe}</string>
		<string>install</string>
		<string>sunbird</string>
		<string>--agent</string>
	</array>
	<key>StartInterval</key>
	<integer>{AGENT_INTERVAL}</integer>
	<key>RunAtLoad</key>
	<true/>
	<key>LimitLoadToSessionType</key>
	<string>Aqua</string>
	<key>ProcessType</key>
	<string>Standard</string>
	<key>StandardOutPath</key>
	<string>{log}</string>
	<key>StandardErrorPath</key>
	<string>{log}</string>
</dict>
</plist>
"
	)
}

/// tells the user once per rebuild that Discord has to restart before acorn loads again.
pub fn notify_deferred(sunbird: &Sunbird) {
	let Some(home) = acorn_home() else { return };
	let marker = home.join("sunbird-notified");
	let rebuilt = fs::metadata(sunbird.plist())
		.and_then(|meta| meta.modified())
		.map(|time| format!("{time:?}"))
		.unwrap_or_default();
	if fs::read_to_string(&marker).ok().as_deref() == Some(rebuilt.as_str()) {
		return;
	}
	let _ = Command::new("/usr/bin/osascript")
		.args([
			"-e",
			"display notification \"Quit Discord and open it again in a minute to load acorn.\" with title \"acorn isn't loaded in Sunbird\"",
		])
		.output();
	let _ = fs::create_dir_all(&home);
	let _ = fs::write(marker, rebuilt);
}

#[cfg(test)]
mod tests {
	use super::*;

	const LOADER: &str = "/Users/a/Library/Application Support/Sunbird/libphoenix.dylib";
	const ACORN: &str = "/Users/a/Library/Application Support/acorn/libacorn.dylib";

	#[test]
	fn appends_acorn_after_the_loader_once() {
		let added = with_library(LOADER, ACORN).unwrap();
		assert_eq!(added, format!("{LOADER}:{ACORN}"));
		assert_eq!(with_library(&added, ACORN), None);
	}

	#[test]
	fn removes_only_acorn() {
		assert_eq!(
			without_library(&format!("{LOADER}:{ACORN}"), ACORN).as_deref(),
			Some(LOADER)
		);
		assert_eq!(without_library(LOADER, ACORN), None);
	}

	#[test]
	fn agent_runs_the_sunbird_install_and_escapes_paths() {
		let plist = render_agent("/opt/a&b/acorn", "/tmp/sunbird.log");
		assert!(plist.contains("<string>/opt/a&amp;b/acorn</string>"));
		assert!(plist.contains("<string>sunbird</string>\n\t\t<string>--agent</string>"));
		assert!(plist.contains(&format!("<integer>{AGENT_INTERVAL}</integer>")));
	}
}
