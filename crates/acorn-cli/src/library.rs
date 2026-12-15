//! locates acorn's shared library across development, archive, user, and system installs.

use std::env;
use std::path::{Path, PathBuf};

use acorn_platform::{LIBRARY_NAME, env_path};
use anyhow::{Result, bail, ensure};

use crate::platform;

/// resolves the path to acorn's shared library.
pub fn locate() -> Result<PathBuf> {
	if let Some(path) = env_path("ACORN_LIB") {
		ensure!(path.is_file(), "ACORN_LIB points to a missing file: {}", path.display());
		return Ok(path);
	}

	for path in candidates() {
		if path.is_file() {
			return Ok(path);
		}
	}

	bail!("can't find {LIBRARY_NAME}; set ACORN_LIB to its path");
}

fn candidates() -> Vec<PathBuf> {
	let mut paths = Vec::new();

	if let Some(dir) = option_env!("ACORN_LIB_DIR").filter(|dir| !dir.is_empty()) {
		paths.push(Path::new(dir).join(LIBRARY_NAME));
	}

	if let Ok(exe) = env::current_exe()
		&& let Some(bin_dir) = exe.parent()
	{
		// next to the executable (e.g. `target/release/` or a flat archive)
		paths.push(bin_dir.join(LIBRARY_NAME));
		// prefix layout (`<prefix>/bin/acorn` -> `<prefix>/lib/acorn/<lib>`)
		if let Some(prefix) = bin_dir.parent() {
			paths.push(prefix.join("lib/acorn").join(LIBRARY_NAME));
			paths.push(prefix.join("lib").join(LIBRARY_NAME));
		}
	}

	paths.extend(platform::library_search_paths());
	paths
}
