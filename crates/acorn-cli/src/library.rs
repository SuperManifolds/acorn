//! locates `libacorn.so` across development, tarball, user, and system installs.

use std::env;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail, ensure};

const FILENAME: &str = "libacorn.so";

/// resolves the path to `libacorn.so`.
pub fn locate() -> Result<PathBuf> {
	if let Some(explicit) = env::var_os("ACORN_LIB").filter(|val| !val.is_empty()) {
		let path = PathBuf::from(explicit);
		ensure!(path.is_file(), "ACORN_LIB points to a missing file: {}", path.display());
		return Ok(path);
	}

	let candidates = candidates();
	for path in &candidates {
		if path.is_file() {
			return Ok(path.clone());
		}
	}

	bail!("can't find {FILENAME}; set ACORN_LIB to its path");
}

fn candidates() -> Vec<PathBuf> {
	let mut paths = Vec::new();

	if let Some(dir) = option_env!("ACORN_LIB_DIR").filter(|dir| !dir.is_empty()) {
		paths.push(Path::new(dir).join(FILENAME));
	}

	if let Ok(exe) = env::current_exe()
		&& let Some(bin_dir) = exe.parent()
	{
		// next to the executable (e.g. `target/release/` or a flat archive)
		paths.push(bin_dir.join(FILENAME));
		// FHS prefix layout (`<prefix>/bin/acorn` -> `<prefix>/lib/acorn/libacorn.so`)
		if let Some(prefix) = bin_dir.parent() {
			paths.push(prefix.join("lib/acorn").join(FILENAME));
			paths.push(prefix.join("lib").join(FILENAME));
		}
	}

	if let Some(data_home) = env::var_os("XDG_DATA_HOME")
		.filter(|dir| !dir.is_empty())
		.map(PathBuf::from)
		.or_else(|| home_dir().map(|home| home.join(".local/share")))
	{
		paths.push(data_home.join("acorn").join(FILENAME));
	}

	if let Some(home) = home_dir() {
		paths.push(home.join(".local/lib/acorn").join(FILENAME));
	}

	paths.push(PathBuf::from("/usr/local/lib/acorn").join(FILENAME));
	paths.push(PathBuf::from("/usr/lib/acorn").join(FILENAME));
	paths.push(PathBuf::from("/usr/local/lib").join(FILENAME));
	paths.push(PathBuf::from("/usr/lib").join(FILENAME));

	paths
}

fn home_dir() -> Option<PathBuf> {
	env::var_os("HOME").filter(|dir| !dir.is_empty()).map(PathBuf::from)
}
