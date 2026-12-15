use std::path::{Path, PathBuf};

use crate::{BuildInfo, home_dir};

pub fn default_acorn_home() -> Option<PathBuf> {
	Some(home_dir()?.join(".config/acorn"))
}

pub fn default_phoenix_data_dir(_exe: &Path) -> Option<PathBuf> {
	None
}

pub fn build_of(_exe: &Path) -> BuildInfo {
	BuildInfo::default()
}

pub fn is_phoenix_exe(_exe: &Path) -> bool {
	false
}
