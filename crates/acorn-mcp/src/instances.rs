//! manages Phoenix process connections and active instance selection.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::{Result, bail};
use sha2::{Digest, Sha256};

use crate::phoenix::connection::{Account, Connection, Hello};
use crate::phoenix::discovery::{Metadata, list_processes, remove_files, runtime_dir};

/// a Phoenix process acorn is connected to.
pub struct Process {
	pub metadata: Metadata,
	pub connection: Connection,
	pub hello: Hello,
}

/// an account in a Phoenix process.
#[derive(Clone)]
pub struct Instance {
	/// short hash identifying this account in this process
	pub id: String,
	/// whether it's in Phoenix's main window
	pub front: bool,
	pub account: Account,
	pub process: Arc<Process>,
}

/// which instance to use.
#[derive(Clone, Debug)]
pub enum Selection {
	Id(String),
	Account(String),
}

fn instance_id(pid: u32, started_at: u64, account_id: &str) -> String {
	let hash = Sha256::digest(format!("{pid}:{started_at}:{account_id}").as_bytes());
	format!("{:02x}{:02x}{:02x}{:02x}", hash[0], hash[1], hash[2], hash[3])
}

/// discovers and connects to Phoenix instances.
pub struct Instances {
	pub dir: PathBuf,
	channel: Option<String>,
	processes: Mutex<HashMap<u32, Arc<Process>>>,
	selection: Mutex<Option<Selection>>,
}

impl Instances {
	pub fn new(dir: Option<PathBuf>, channel: Option<String>, account: Option<String>) -> Self {
		Self {
			dir: dir.unwrap_or_else(runtime_dir),
			channel,
			processes: Mutex::new(HashMap::new()),
			selection: Mutex::new(account.map(Selection::Account)),
		}
	}

	pub fn selection(&self) -> Option<Selection> {
		self.selection.lock().unwrap_or_else(|e| e.into_inner()).clone()
	}

	pub fn set_selection(&self, selection: Option<Selection>) {
		*self.selection.lock().unwrap_or_else(|e| e.into_inner()) = selection;
	}

	/// discovers and connects to running Phoenix processes, newest first.
	pub fn processes(&self) -> Vec<Arc<Process>> {
		let found: Vec<Metadata> = list_processes(&self.dir)
			.into_iter()
			.filter(|m| self.channel.as_deref().is_none_or(|c| m.channel.as_deref() == Some(c)))
			.collect();

		// close connections to processes that have exited
		{
			let mut map = self.processes.lock().unwrap_or_else(|e| e.into_inner());
			let stale: Vec<u32> = map
				.keys()
				.copied()
				.filter(|pid| !found.iter().any(|m| m.pid == *pid))
				.collect();
			for pid in stale {
				if let Some(process) = map.remove(&pid) {
					process.connection.close();
				}
			}
		}

		found.into_iter().filter_map(|m| self.connect(m).ok()).collect()
	}

	/// lists all instances across running processes, newest process and front account first.
	pub fn list(&self) -> Vec<Instance> {
		self.instances_of(&self.processes())
	}

	/// finds the selected instance, or returns an error explaining what to do.
	pub fn current(&self) -> Result<Instance> {
		let processes = self.processes();
		if processes.is_empty() {
			bail!(
				"Discord isn't running with acorn (looked in {}). Launch Discord with {} preloaded (e.g. via `acorn install`), then try again.",
				self.dir.display(),
				acorn_platform::LIBRARY_NAME,
			);
		}

		let instances = self.instances_of(&processes);
		if instances.is_empty() {
			bail!("Discord hasn't signed into any account yet; try again in a moment");
		}

		let selection = self.selection();
		let Some(selection) = selection else {
			let chosen = instances[0].clone();
			// pin the initial account so switching in Discord doesn't silently change it
			self.set_selection(Some(Selection::Account(chosen.account.id.clone())));
			return Ok(chosen);
		};

		match selection {
			Selection::Id(id) => instances
				.into_iter()
				.find(|inst| inst.id == id)
				.ok_or_else(|| anyhow::anyhow!("No running instance with id {id}; use list_instances")),
			Selection::Account(account) => {
				let needle = account.to_lowercase();
				instances
					.into_iter()
					.find(|inst| inst.account.id == account || inst.account.username.to_lowercase() == needle)
					.ok_or_else(|| anyhow::anyhow!("Discord hasn't signed into {account}; use list_instances"))
			}
		}
	}

	/// closes every open socket connection.
	pub fn close(&self) {
		let old = std::mem::take(&mut *self.processes.lock().unwrap_or_else(|e| e.into_inner()));
		for (_, process) in old {
			process.connection.close();
		}
	}

	fn instances_of(&self, processes: &[Arc<Process>]) -> Vec<Instance> {
		let mut instances = Vec::new();
		for process in processes {
			let Ok(mut result) = process.connection.accounts() else {
				continue;
			};
			let front_id = result.front.as_deref();
			result
				.accounts
				.sort_by_key(|account| u8::from(Some(account.id.as_str()) != front_id));
			let pid = process.metadata.pid;
			let started_at = process.metadata.started_at;
			for account in result.accounts {
				let front = Some(account.id.as_str()) == front_id;
				instances.push(Instance {
					id: instance_id(pid, started_at, &account.id),
					front,
					account,
					process: process.clone(),
				});
			}
		}
		instances
	}

	fn connect(&self, metadata: Metadata) -> Result<Arc<Process>> {
		{
			let mut map = self.processes.lock().unwrap_or_else(|e| e.into_inner());
			if let Some(known) = map.get(&metadata.pid) {
				// detect recycled PIDs by comparing start timestamps
				if !known.connection.is_closed() && known.metadata.started_at == metadata.started_at {
					return Ok(known.clone());
				}
				if let Some(old) = map.remove(&metadata.pid) {
					old.connection.close();
				}
			}
		}

		let connection = match Connection::connect(&metadata) {
			Ok(connection) => connection,
			Err(err) => {
				// metadata is written after the socket listens, so a missing socket means the process is gone
				if matches!(err.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) {
					remove_files(&self.dir, metadata.pid);
				}
				return Err(err.into());
			}
		};
		let hello = match connection.hello() {
			Ok(hello) => hello,
			Err(err) => {
				connection.close();
				return Err(err);
			}
		};
		let pid = metadata.pid;
		let process = Arc::new(Process {
			metadata,
			connection,
			hello,
		});
		let mut map = self.processes.lock().unwrap_or_else(|e| e.into_inner());
		if let Some(existing) = map.get(&pid)
			&& !existing.connection.is_closed()
			&& existing.metadata.started_at == process.metadata.started_at
		{
			process.connection.close();
			return Ok(existing.clone());
		}
		map.insert(pid, process.clone());
		Ok(process)
	}
}

/// describes an instance in one line, e.g. `a3f9c1e0: Mary (@mary, 1234…), canary 2.0.101577, in front`.
pub fn describe_instance(instance: &Instance) -> String {
	let name = match instance.account.global_name.as_deref() {
		Some(global) if !global.is_empty() => {
			format!("{global} (@{}, {})", instance.account.username, instance.account.id)
		}
		_ => format!("@{} ({})", instance.account.username, instance.account.id),
	};
	let mut version_parts = Vec::new();
	if let Some(channel) = instance.process.metadata.channel.as_deref()
		&& !channel.is_empty()
	{
		version_parts.push(channel);
	}
	if let Some(phoenix) = instance.process.metadata.phoenix.as_deref()
		&& !phoenix.is_empty()
	{
		version_parts.push(phoenix);
	}
	let version = version_parts.join(" ");

	let mut details = vec![name];
	if !version.is_empty() {
		details.push(version);
	}
	if instance.front {
		details.push("in front".into());
	}
	format!("{}: {}", instance.id, details.join(", "))
}
