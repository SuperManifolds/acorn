//! an account to read as: its SQLite cache on disk, and Discord's API through Phoenix.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result};
use rusqlite::{Connection as SqliteConnection, OpenFlags, params_from_iter};
use serde::de::DeserializeOwned;

use crate::mcp::CancelToken;
use crate::phoenix::connection::{Connection, Reply};

// caches stay open for the lifetime of this process; WAL mode lets Phoenix write meanwhile
static DATABASES: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<SqliteConnection>>>>> = OnceLock::new();
// serialize requests here too so parallel tool calls don't each hold a libacorn.so thread waiting on rate limits
static GET_LOCK: Mutex<()> = Mutex::new(());

/// Discord's reply to a GET.
pub struct Response {
	pub status: u16,
	pub body: String,
}

impl Response {
	pub fn ok(&self) -> bool {
		(200..300).contains(&self.status)
	}

	pub fn text(&self) -> &str {
		&self.body
	}

	pub fn json<T: DeserializeOwned>(&self) -> Result<T> {
		serde_json::from_str(&self.body).context("invalid JSON in Discord reply")
	}
}

/// one signed-in account.
pub struct Client {
	pub id: String,
	connection: Connection,
	cache_file: PathBuf,
	pub cancel: CancelToken,
}

impl Client {
	pub fn new(connection: Connection, data_dir: &Path, id: String, cancel: CancelToken) -> Self {
		let cache_file = data_dir.join("store").join(&id).join("cache.sqlite");
		Self {
			id,
			connection,
			cache_file,
			cancel,
		}
	}

	/// sends a GET to Discord's API as this account, through Phoenix.
	pub fn get(&self, api_path: &str) -> Result<Response> {
		self.cancel.check()?;
		let _turn = GET_LOCK.lock().unwrap_or_else(|e| e.into_inner());
		self.cancel.check()?;
		let Reply { status, body } = self.connection.get(&self.id, api_path, Some(&self.cancel))?;
		Ok(Response { status, body })
	}

	/// reads `(k, v)` string pairs from the account's cache.
	pub fn sql_kv(&self, query: &str, args: &[String]) -> Result<Vec<(String, String)>> {
		let db = open_cache(&self.cache_file).context("Can't open this account's cache")?;
		let conn = db.lock().unwrap_or_else(|e| e.into_inner());
		let mut stmt = conn.prepare(query)?;
		let rows = stmt.query_map(params_from_iter(args.iter()), |row| {
			Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
		})?;
		let mut out = Vec::new();
		for row in rows {
			out.push(row?);
		}
		Ok(out)
	}
}

fn open_cache(file: &Path) -> Result<Arc<Mutex<SqliteConnection>>> {
	let map = DATABASES.get_or_init(|| Mutex::new(HashMap::new()));
	let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
	if let Some(existing) = guard.get(file) {
		return Ok(existing.clone());
	}
	let conn = SqliteConnection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
	conn.busy_timeout(Duration::from_secs(5))?;
	let shared = Arc::new(Mutex::new(conn));
	guard.insert(file.to_path_buf(), shared.clone());
	Ok(shared)
}
