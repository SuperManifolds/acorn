//! creates and manages per-channel macOS launcher `.app` bundles that start an ad-hoc-signed APFS clone of Discord
//! Phoenix with `libacorn.dylib` inserted via `LSEnvironment.DYLD_INSERT_LIBRARIES`.

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use acorn_platform::{Channel, acorn_home, home_dir};
use anyhow::{Context, Result, ensure};

use super::super::format_shell_arg;

const LAUNCHER_BIN: &str = "acorn-launch";
const LIBRARY_MARKER: &str = "# acorn-library=";

pub struct Dirs {
	pub applications: PathBuf,
	pub app_support: PathBuf,
	pub acorn_apps: PathBuf,
}

pub enum InstallOutcome {
	Installed(PathBuf),
	Updated(PathBuf),
	Unchanged(PathBuf),
}

pub enum UninstallOutcome {
	Removed(PathBuf),
	Skipped(PathBuf),
}

impl Dirs {
	pub fn from_env() -> Result<Self> {
		let home = home_dir().context("no home folder")?;
		let acorn = acorn_home().context("no acorn home folder")?;
		Ok(Self {
			applications: home.join("Applications"),
			app_support: home.join("Library/Application Support"),
			acorn_apps: acorn.join("apps"),
		})
	}

	pub fn launcher_app(&self, channel: Channel) -> PathBuf {
		self.applications.join(launcher_app_name(channel))
	}

	pub fn launcher_script(&self, channel: Channel) -> PathBuf {
		self.launcher_app(channel).join("Contents/MacOS").join(LAUNCHER_BIN)
	}

	pub fn clone_dir(&self, channel: Channel) -> PathBuf {
		self.acorn_apps.join(channel.config_dir_name())
	}

	pub fn channel_dir(&self, channel: Channel) -> PathBuf {
		self.app_support.join(channel.config_dir_name())
	}

	pub fn installed_channels(&self) -> Vec<Channel> {
		Channel::ALL
			.into_iter()
			.filter(|&channel| self.launcher_script(channel).is_file())
			.collect()
	}
}

pub const fn discord_app_name(channel: Channel) -> &'static str {
	match channel {
		Channel::Stable => "Discord.app",
		Channel::Ptb => "Discord PTB.app",
		Channel::Canary => "Discord Canary.app",
	}
}

pub const fn discord_exe_name(channel: Channel) -> &'static str {
	match channel {
		Channel::Stable => "Discord",
		Channel::Ptb => "Discord PTB",
		Channel::Canary => "Discord Canary",
	}
}

pub const fn launcher_name(channel: Channel) -> &'static str {
	match channel {
		Channel::Stable => "Discord (Acorn)",
		Channel::Ptb => "Discord PTB (Acorn)",
		Channel::Canary => "Discord Canary (Acorn)",
	}
}

pub const fn launcher_app_name(channel: Channel) -> &'static str {
	match channel {
		Channel::Stable => "Discord (Acorn).app",
		Channel::Ptb => "Discord PTB (Acorn).app",
		Channel::Canary => "Discord Canary (Acorn).app",
	}
}

pub const fn bundle_id(channel: Channel) -> &'static str {
	match channel {
		Channel::Stable => "dev.acorn.launcher.discord",
		Channel::Ptb => "dev.acorn.launcher.discordptb",
		Channel::Canary => "dev.acorn.launcher.discordcanary",
	}
}

/// reads the configured `libacorn.dylib` path from an installed launcher app, if present.
pub fn installed_library(dirs: &Dirs, channel: Channel) -> Option<PathBuf> {
	let script = fs::read_to_string(dirs.launcher_script(channel)).ok()?;
	extract_library(&script)
}

fn extract_library(script: &str) -> Option<PathBuf> {
	script
		.lines()
		.find_map(|line| line.strip_prefix(LIBRARY_MARKER))
		.filter(|path| !path.is_empty())
		.map(PathBuf::from)
}

/// installs or updates the macOS launcher `.app` bundle for `channel`.
pub fn install(dirs: &Dirs, channel: Channel, library: &Path, icon_source: Option<&Path>) -> Result<InstallOutcome> {
	let lib_str = library
		.to_str()
		.with_context(|| format!("non-UTF-8 library path: {}", library.display()))?;
	ensure!(
		!lib_str.contains(':'),
		"library path cannot contain ':': {}",
		library.display()
	);

	let app = dirs.launcher_app(channel);
	let macos_dir = app.join("Contents/MacOS");
	let resources_dir = app.join("Contents/Resources");
	let script_path = dirs.launcher_script(channel);
	let plist_path = app.join("Contents/Info.plist");

	let script = render_script(channel, dirs, lib_str)?;
	let icon = icon_source.filter(|path| path.is_file());
	let plist = render_plist(channel, icon.is_some());

	let existing_script = fs::read_to_string(&script_path).ok();
	let existed = existing_script.is_some();
	let same_script = existing_script.as_deref() == Some(script.as_str());
	let same_plist = fs::read_to_string(&plist_path).ok().as_deref() == Some(plist.as_str());
	if same_script && same_plist {
		return Ok(InstallOutcome::Unchanged(app));
	}

	fs::create_dir_all(&macos_dir)?;
	fs::create_dir_all(&resources_dir)?;
	if let Some(icon) = icon {
		let _ = fs::copy(icon, resources_dir.join("Discord.icns"));
	}

	let tmp_script = script_path.with_extension("new");
	fs::write(&tmp_script, script.as_bytes())?;
	fs::set_permissions(&tmp_script, fs::Permissions::from_mode(0o755))?;
	fs::rename(&tmp_script, &script_path)?;

	let tmp_plist = plist_path.with_extension("plist.new");
	fs::write(&tmp_plist, plist.as_bytes())?;
	fs::rename(&tmp_plist, &plist_path)?;

	ad_hoc_sign(&app);
	register_bundle(&app);

	Ok(if existed {
		InstallOutcome::Updated(app)
	} else {
		InstallOutcome::Installed(app)
	})
}

/// removes the macOS launcher `.app` bundle and its cached ad-hoc-signed clone for `channel`.
pub fn uninstall(dirs: &Dirs, channel: Channel) -> Result<UninstallOutcome> {
	let app = dirs.launcher_app(channel);
	let clone_dir = dirs.clone_dir(channel);
	let removed_app = remove_dir_if_present(&app)?;
	let removed_clone = remove_dir_if_present(&clone_dir)?;
	if removed_app || removed_clone {
		Ok(UninstallOutcome::Removed(app))
	} else {
		Ok(UninstallOutcome::Skipped(app))
	}
}

fn remove_dir_if_present(path: &Path) -> Result<bool> {
	match fs::remove_dir_all(path) {
		Ok(()) => Ok(true),
		Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
		Err(err) => Err(err.into()),
	}
}

fn ad_hoc_sign(bundle: &Path) {
	let _ = Command::new("/usr/bin/codesign")
		.args(["--force", "--sign", "-"])
		.arg(bundle)
		.output();
}

fn register_bundle(bundle: &Path) {
	let _ = Command::new(
		"/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister",
	)
	.args(["-f"])
	.arg(bundle)
	.output();
}

fn render_script(channel: Channel, dirs: &Dirs, library: &str) -> Result<String> {
	let channel_dir = dirs
		.channel_dir(channel)
		.to_str()
		.context("non-UTF-8 Application Support path")?
		.to_owned();
	let clone_dir = dirs
		.clone_dir(channel)
		.to_str()
		.context("non-UTF-8 acorn apps path")?
		.to_owned();
	let app_name = discord_app_name(channel);
	let exe_name = discord_exe_name(channel);
	let display = launcher_name(channel);

	Ok(format!(
		"\
#!/bin/sh
{LIBRARY_MARKER}{library}
set -eu

channel_dir={channel_dir}
clone_dir={clone_dir}
library={library_q}
app_name={app_name}
exe_name={exe_name}
display={display}
copy=\"$clone_dir/$display.app\"
data=\"$channel_dir/phoenix\"
brand=2

fail() {{
	/usr/bin/osascript -e 'on run argv' -e 'display alert \"acorn\" message (item 1 of argv)' -e 'end run' -- \"$1\" >/dev/null 2>&1 || true
	printf '%s\\n' \"$1\" >&2
	exit 1
}}

[ -f \"$library\" ] || fail \"libacorn.dylib is missing at $library. Re-run acorn install.\"

newest=$(
	for dir in \"$channel_dir\"/phoenix-[0-9]*.[0-9]*.[0-9]*; do
		[ -d \"$dir/$app_name\" ] || continue
		ver=${{dir##*/phoenix-}}
		case $ver in (*[!0-9.]* | *.*.*.*) continue ;; esac
		printf '%s\\n' \"$ver\"
	done | sort -t. -k1,1n -k2,2n -k3,3n | tail -n 1
)
[ -n \"$newest\" ] || fail \"No installed Discord Phoenix build found in $channel_dir.\"
source=\"$channel_dir/phoenix-$newest/$app_name\"

stamp=\"$(/usr/bin/stat -f '%m %z' \"$source/Contents/MacOS/$exe_name\") lib $library brand $brand\"
needs_rebuild() {{
	[ ! -d \"$copy\" ] ||
		[ \"$stamp\" != \"$(cat \"$clone_dir/stamp\" 2>/dev/null || true)\" ] ||
		! /usr/bin/codesign -dv \"$copy\" 2>&1 | grep -q 'Signature=adhoc'
}}

mkdir -p \"$clone_dir\"
if needs_rebuild; then
	lock=\"$clone_dir/rebuild.lock\"
	locked=
	for _ in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do
		if mkdir \"$lock\" 2>/dev/null; then
			locked=1
			trap 'rm -rf \"$lock\"' EXIT INT TERM
			break
		fi
		if [ -n \"$(/usr/bin/find \"$lock\" -maxdepth 0 -mmin +5 2>/dev/null)\" ]; then
			rm -rf \"$lock\"
			continue
		fi
		sleep 0.5
	done
	if [ -n \"$locked\" ] && needs_rebuild; then
		tmp=$(mktemp -d \"$clone_dir/build.XXXXXX\")
		new=\"$tmp/$display.app\"
		if ! /bin/cp -cR \"$source\" \"$new\" 2>/dev/null; then
			rm -rf \"$new\"
			/usr/bin/ditto \"$source\" \"$new\" || {{ rm -rf \"$tmp\"; fail \"Couldn't copy $app_name.\"; }}
		fi
		/usr/bin/xattr -cr \"$new\"
		plist=\"$new/Contents/Info.plist\"
		/usr/bin/plutil -replace CFBundleName -string \"$display\" \"$plist\" &&
			/usr/bin/plutil -replace CFBundleDisplayName -string \"$display\" \"$plist\" &&
			{{
				/usr/bin/plutil -extract LSEnvironment xml1 -o - \"$plist\" >/dev/null 2>&1 ||
					/usr/bin/plutil -insert LSEnvironment -xml '<dict/>' \"$plist\"
			}} &&
			/usr/bin/plutil -replace LSEnvironment.DYLD_INSERT_LIBRARIES -string \"$library\" \"$plist\" &&
			/usr/bin/plutil -replace LSEnvironment.LIBDISCORD_DATA_DIR -string \"$data\" \"$plist\" ||
			{{ rm -rf \"$tmp\"; fail \"Couldn't configure $display Info.plist.\"; }}
		if ! /usr/bin/codesign --force --sign - \"$new\" >/dev/null 2>&1; then
			rm -rf \"$tmp\"
			fail \"Couldn't sign the copy of $app_name.\"
		fi
		rm -rf \"$copy\" \"$clone_dir/$app_name\"
		mv \"$new\" \"$copy\"
		rmdir \"$tmp\"
		printf '%s\\n' \"$stamp\" > \"$clone_dir/stamp\"
		/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f \"$copy\" 2>/dev/null || true
	fi
	if [ -n \"$locked\" ]; then
		rm -rf \"$lock\"
		trap - EXIT INT TERM
	fi
fi

# warn if Discord for this channel is already running without acorn (a second launch would hand off to it)
unloaded=
for pid in $(/bin/ps -axo pid=,comm= | /usr/bin/awk -v src=\"$source/Contents/MacOS/$exe_name\" -v dst=\"$copy/Contents/MacOS/$exe_name\" '
	{{ pid = $1; sub(/^ *[0-9]+ /, \"\"); if ($0 == src || $0 == dst) print pid }}'); do
	if ! /usr/sbin/lsof -n -P -a -d txt -Fn -p \"$pid\" 2>/dev/null | grep -q '/libacorn\\.dylib$'; then
		unloaded=1
		break
	fi
done
if [ -n \"$unloaded\" ]; then
	fail \"$app_name is already running without acorn. Quit it first, then open $display again.\"
fi

exec /usr/bin/open -a \"$copy\" --args \"$@\"
",
		channel_dir = format_shell_arg(&channel_dir),
		clone_dir = format_shell_arg(&clone_dir),
		library_q = format_shell_arg(library),
		app_name = format_shell_arg(app_name),
		exe_name = format_shell_arg(exe_name),
		display = format_shell_arg(display),
	))
}

fn render_plist(channel: Channel, has_icon: bool) -> String {
	let name = launcher_name(channel);
	let id = bundle_id(channel);
	let icon = if has_icon {
		"\t<key>CFBundleIconFile</key><string>Discord</string>\n"
	} else {
		""
	};
	format!(
		"\
<?xml version=\"1.0\" encoding=\"UTF-8\"?>
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">
<plist version=\"1.0\">
<dict>
\t<key>CFBundleExecutable</key><string>{LAUNCHER_BIN}</string>
\t<key>CFBundleIdentifier</key><string>{id}</string>
\t<key>CFBundleName</key><string>{name}</string>
\t<key>CFBundleDisplayName</key><string>{name}</string>
{icon}\t<key>CFBundlePackageType</key><string>APPL</string>
\t<key>CFBundleShortVersionString</key><string>1.0</string>
\t<key>LSMinimumSystemVersion</key><string>13.0</string>
\t<key>LSUIElement</key><true/>
\t<key>LSArchitecturePriority</key><array><string>arm64</string><string>x86_64</string></array>
</dict>
</plist>
"
	)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn extracts_library_path_from_generated_script() {
		let dirs = Dirs {
			applications: PathBuf::from("/Users/mary/Applications"),
			app_support: PathBuf::from("/Users/mary/Library/Application Support"),
			acorn_apps: PathBuf::from("/Users/mary/Library/Application Support/acorn/apps"),
		};
		let lib = "/Users/mary/my dir/libacorn.dylib";
		let script = render_script(Channel::Canary, &dirs, lib).unwrap();
		assert_eq!(extract_library(&script), Some(PathBuf::from(lib)));
		assert!(script.contains("copy=\"$clone_dir/$display.app\""));
		assert!(script.contains("CFBundleName -string \"$display\""));
		assert!(script.contains("CFBundleDisplayName -string \"$display\""));
		assert!(script.contains("LSEnvironment.DYLD_INSERT_LIBRARIES"));
		assert!(script.contains("LSEnvironment.LIBDISCORD_DATA_DIR"));
		assert!(script.contains("discordcanary"));
		assert!(script.contains("data=\"$channel_dir/phoenix\""));
	}
}
