//! probes running Phoenix processes with `libacorn.so` loaded.

use std::io::ErrorKind;
use std::path::PathBuf;
use std::time::Duration;

use crate::phoenix::connection::Connection;
use crate::phoenix::discovery::{list_processes, remove_files, runtime_dir};

const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// snapshot of running Phoenix processes discovered in acorn's runtime folder.
#[derive(Clone, Debug)]
pub struct Status {
	pub dir: PathBuf,
	pub processes: Vec<ProcessStatus>,
}

/// runtime status of one Phoenix process discovered in acorn's runtime folder.
#[derive(Clone, Debug)]
pub struct ProcessStatus {
	pub pid: u32,
	pub channel: Option<String>,
	pub phoenix: Option<String>,
	pub acorn: Option<String>,
	pub ready: Option<bool>,
	pub error: Option<String>,
	pub accounts: Vec<AccountStatus>,
}

/// a signed-in account inside a running Phoenix process.
#[derive(Clone, Debug)]
pub struct AccountStatus {
	pub id: String,
	pub username: String,
	pub global_name: Option<String>,
	pub front: bool,
}

/// probes running Phoenix processes with `libacorn.so` loaded.
pub fn status(dir: Option<PathBuf>, channel: Option<&str>) -> Status {
	let dir = dir.unwrap_or_else(runtime_dir);
	let found = list_processes(&dir)
		.into_iter()
		.filter(|metadata| channel.is_none_or(|want| metadata.channel.as_deref() == Some(want)));

	let mut processes = Vec::new();
	for metadata in found {
		let connection = match Connection::connect(&metadata) {
			Ok(connection) => connection,
			Err(err) => {
				if matches!(err.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) {
					remove_files(&dir, metadata.pid);
					continue;
				}
				processes.push(ProcessStatus {
					pid: metadata.pid,
					channel: metadata.channel,
					phoenix: metadata.phoenix,
					acorn: metadata.acorn,
					ready: Some(false),
					error: Some(format!("couldn't connect to socket: {err}")),
					accounts: Vec::new(),
				});
				continue;
			}
		};

		let hello = match connection.hello_timeout(PROBE_TIMEOUT) {
			Ok(hello) => hello,
			Err(err) => {
				connection.close();
				processes.push(ProcessStatus {
					pid: metadata.pid,
					channel: metadata.channel,
					phoenix: metadata.phoenix,
					acorn: metadata.acorn,
					ready: Some(false),
					error: Some(format!("{err:#}")),
					accounts: Vec::new(),
				});
				continue;
			}
		};

		let acorn = hello.acorn.or(metadata.acorn);
		if let Some(error) = hello.error {
			connection.close();
			processes.push(ProcessStatus {
				pid: metadata.pid,
				channel: metadata.channel,
				phoenix: metadata.phoenix,
				acorn,
				ready: Some(false),
				error: Some(error),
				accounts: Vec::new(),
			});
			continue;
		}

		let accounts_result = connection.accounts_timeout(PROBE_TIMEOUT);
		connection.close();

		match accounts_result {
			Ok(mut result) => {
				let front_id = result.front.as_deref();
				result
					.accounts
					.sort_by_key(|account| u8::from(Some(account.id.as_str()) != front_id));
				let accounts = result
					.accounts
					.into_iter()
					.map(|account| {
						let front = Some(account.id.as_str()) == front_id;
						AccountStatus {
							id: account.id,
							username: account.username,
							global_name: account.global_name,
							front,
						}
					})
					.collect();
				processes.push(ProcessStatus {
					pid: metadata.pid,
					channel: metadata.channel,
					phoenix: metadata.phoenix,
					acorn,
					ready: hello.ready,
					error: None,
					accounts,
				});
			}
			Err(err) => {
				processes.push(ProcessStatus {
					pid: metadata.pid,
					channel: metadata.channel,
					phoenix: metadata.phoenix,
					acorn,
					ready: Some(false),
					error: Some(format!("{err:#}")),
					accounts: Vec::new(),
				});
			}
		}
	}

	Status { dir, processes }
}

#[cfg(test)]
mod tests {
	use std::fs;
	use std::io::{BufRead, BufReader, Write};
	use std::os::unix::net::UnixListener;
	use std::thread;

	use serde_json::{Value, json};

	use super::*;

	#[test]
	fn probes_running_socket_and_cleans_stale_metadata() {
		let dir = std::env::temp_dir().join(format!("acorn-status-test-{}", std::process::id()));
		let _ = fs::remove_dir_all(&dir);
		fs::create_dir_all(&dir).unwrap();

		let pid = std::process::id();
		let sock_path = dir.join(format!("{pid}.sock"));
		let meta_path = dir.join(format!("{pid}.json"));

		// dead PID metadata should be cleaned up
		let stale_meta = dir.join("99999999.json");
		fs::write(
			&stale_meta,
			serde_json::to_vec(&json!({
				"pid": 99999999u32,
				"socket": dir.join("99999999.sock"),
				"started_at": 1u64,
			}))
			.unwrap(),
		)
		.unwrap();

		let listener = UnixListener::bind(&sock_path).unwrap();
		fs::write(
			&meta_path,
			serde_json::to_vec(&json!({
				"pid": pid,
				"socket": sock_path,
				"started_at": 2u64,
				"acorn": "0.1.0",
				"phoenix": "2.0.101605",
				"channel": "canary",
			}))
			.unwrap(),
		)
		.unwrap();

		let server = thread::spawn(move || {
			let (stream, _) = listener.accept().unwrap();
			let mut writer = stream.try_clone().unwrap();
			let reader = BufReader::new(stream);
			for line in reader.lines() {
				let Ok(line) = line else { break };
				let msg: Value = serde_json::from_str(&line).unwrap();
				let id = &msg["id"];
				let reply = match msg["method"].as_str().unwrap() {
					"hello" => json!({
						"id": id,
						"result": {
							"acorn": "0.1.0",
							"phoenix": "2.0.101605",
							"channel": "canary",
							"data_dir": "/tmp/phoenix",
							"pid": pid,
							"ready": true,
						}
					}),
					"accounts" => json!({
						"id": id,
						"result": {
							"accounts": [
								{ "id": "2", "username": "alt", "global_name": null },
								{ "id": "1", "username": "me", "global_name": "Me" },
							],
							"front": "1",
						}
					}),
					other => panic!("unexpected method {other}"),
				};
				writeln!(writer, "{reply}").unwrap();
				writer.flush().unwrap();
			}
		});

		let report = status(Some(dir.clone()), None);
		server.join().unwrap();

		assert!(!stale_meta.exists(), "stale metadata should be removed");
		assert_eq!(report.processes.len(), 1);
		let proc = &report.processes[0];
		assert_eq!(proc.pid, pid);
		assert_eq!(proc.channel.as_deref(), Some("canary"));
		assert_eq!(proc.phoenix.as_deref(), Some("2.0.101605"));
		assert_eq!(proc.acorn.as_deref(), Some("0.1.0"));
		assert_eq!(proc.ready, Some(true));
		assert_eq!(proc.error, None);
		assert_eq!(proc.accounts.len(), 2);
		assert_eq!(proc.accounts[0].id, "1");
		assert!(proc.accounts[0].front);
		assert_eq!(proc.accounts[1].id, "2");
		assert!(!proc.accounts[1].front);

		let filtered = status(Some(dir.clone()), Some("stable"));
		assert!(filtered.processes.is_empty());

		let _ = fs::remove_dir_all(&dir);
	}
}
