//! tracks signed-in Phoenix accounts from `accounts.json` and `device_prefs.json`.

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Account {
	pub id: String,
	pub username: String,
	#[serde(default)]
	pub global_name: Option<String>,
}

static DATA_DIR: OnceLock<PathBuf> = OnceLock::new();
static IDS: Mutex<Vec<u64>> = Mutex::new(Vec::new());

/// sets Phoenix's data directory.
pub fn init(data_dir: PathBuf) {
	let _ = DATA_DIR.set(data_dir);
}

/// returns the path to Phoenix's `accounts.json`.
fn list() -> Option<PathBuf> {
	Some(DATA_DIR.get()?.join("accounts.json"))
}

/// reads `accounts.json`, returning `None` if unreadable (e.g. while Phoenix rewrites it).
pub fn signed_in() -> Option<Vec<Account>> {
	serde_json::from_slice(&std::fs::read(list()?).ok()?).ok()
}

/// returns `desktop.main_account` from `device_prefs.json` (the main-window account).
pub fn front() -> Option<String> {
	let path = DATA_DIR.get()?.join("device_prefs.json");
	let prefs: serde_json::Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
	Some(prefs.get("desktop.main_account")?.as_str()?.to_owned())
}

/// returns whether `id` is currently listed in `accounts.json`.
pub fn is_signed_in(id: u64) -> bool {
	let Ok(ids) = IDS.lock() else { return false };
	if ids.contains(&id) {
		return true;
	}
	drop(ids);
	let Some(accounts) = signed_in() else { return false };
	let parsed: Vec<u64> = accounts.iter().filter_map(|account| account.id.parse().ok()).collect();
	let found = parsed.contains(&id);
	if let Ok(mut ids) = IDS.lock() {
		*ids = parsed;
	}
	found
}

/// reloads `accounts.json` and refreshes the cached signed-in user IDs.
pub fn refresh() -> Option<Vec<Account>> {
	let accounts = signed_in()?;
	let parsed: Vec<u64> = accounts.iter().filter_map(|account| account.id.parse().ok()).collect();
	if let Ok(mut ids) = IDS.lock() {
		*ids = parsed;
	}
	Some(accounts)
}
