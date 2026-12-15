//! serves MCP over stdio, reading Discord as signed-in Phoenix accounts via `libacorn.so`.

mod discord;
mod instances;
mod mcp;
mod phoenix;
mod status;
mod text;
mod tool;
mod tools;

use std::io::{self, BufReader};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Result;
use serde_json::{Map, Value, json};

use crate::discord::client::Client;
use crate::discord::media::cleanup_media_dir;
use crate::instances::{Instance, Instances, Selection, describe_instance};
use crate::mcp::{
	CallToolResult, CancelToken, ServerInfo, SessionHandle, ToolAnnotations, ToolHost, ToolInfo, error_result,
	run_session,
};
use crate::tool::ToolRegistry;
use crate::tools::create_discord_tools;

pub use crate::status::{AccountStatus, ProcessStatus, Status, status};

const POLL_INTERVAL: Duration = Duration::from_secs(1);
const INITIAL_CONNECT_WAIT: Duration = Duration::from_secs(3);
const REQUEST_WAIT: Duration = Duration::from_secs(30);

/// startup options for `acorn mcp`.
#[derive(Default)]
pub struct Options {
	pub account: Option<String>,
	pub channel: Option<String>,
	pub dir: Option<PathBuf>,
}

struct State {
	instances: Instances,
	connected: Mutex<Option<Instance>>,
	connecting: AtomicBool,
	session: OnceLock<SessionHandle>,
}

impl State {
	fn set_connected(&self, instance: Option<Instance>) {
		let changed = {
			let mut guard = self.connected.lock().unwrap_or_else(|e| e.into_inner());
			let changed = guard.is_none() != instance.is_none();
			*guard = instance;
			changed
		};
		if changed && let Some(handle) = self.session.get() {
			handle.notify_tools_changed();
		}
	}

	fn is_connected(&self) -> bool {
		self.connected.lock().unwrap_or_else(|e| e.into_inner()).is_some()
	}

	fn connect(&self) -> Result<Instance> {
		match self.instances.current() {
			Ok(instance) => {
				self.set_connected(Some(instance.clone()));
				Ok(instance)
			}
			Err(err) => {
				self.set_connected(None);
				Err(err)
			}
		}
	}

	fn try_connect(&self) {
		{
			let guard = self.connected.lock().unwrap_or_else(|e| e.into_inner());
			if let Some(inst) = guard.as_ref()
				&& !inst.process.connection.is_closed()
			{
				return;
			}
		}
		if self.connecting.swap(true, Ordering::AcqRel) {
			return;
		}
		let _ = self.connect();
		self.connecting.store(false, Ordering::Release);
	}

	// a call can come before an instance is ready, like right after Discord restarts
	fn wait_for_instance(&self, cancel: &CancelToken) -> Result<Instance> {
		let deadline = Instant::now() + REQUEST_WAIT;
		loop {
			match self.connect() {
				Ok(instance) => return Ok(instance),
				Err(err) => {
					if Instant::now() + POLL_INTERVAL > deadline {
						return Err(err);
					}
				}
			}
			cancel.sleep(POLL_INTERVAL)?;
		}
	}
}

struct Host {
	state: Arc<State>,
	instance_tools: ToolRegistry<State>,
	discord_tools: ToolRegistry<Client>,
}

impl Host {
	fn new(state: Arc<State>) -> Self {
		let mut instance_tools = ToolRegistry::new();

		instance_tools.define(
			"list_instances",
			"List the available Discord instances (signed-in accounts) and which one is selected.",
			Some(ToolAnnotations {
				read_only_hint: Some(true),
				..Default::default()
			}),
			json!({ "type": "object", "properties": {} }),
			|_args, state: &State, _| {
				let all = state.instances.list();
				if all.is_empty() {
					return Ok(format!(
						"No Discord is running with acorn, or it hasn't signed into an account yet (looked in {}).",
						state.instances.dir.display()
					));
				}

				let current = state.connect().ok().map(|inst| inst.id);
				let lines: Vec<String> = all
					.iter()
					.map(|inst| {
						let marker = if current.as_deref() == Some(inst.id.as_str()) {
							"* "
						} else {
							"  "
						};
						format!("{marker}{}", describe_instance(inst))
					})
					.collect();
				Ok(lines.join("\n"))
			},
		);

		instance_tools.define(
			"select_instance",
			"Select the Discord instance that the other tools read as.",
			None,
			json!({
				"type": "object",
				"properties": {
					"id": {
						"type": "string",
						"default": "",
						"description": "Instance ID from list_instances; empty selects the account in Discord's main window now",
					},
				},
			}),
			|args, state: &State, _| {
				let id = args.opt_str("id")?.unwrap_or("");
				let previous = state.instances.selection();
				let next = if id.is_empty() {
					None
				} else {
					Some(Selection::Id(id.to_owned()))
				};
				state.instances.set_selection(next);
				let instance = match state.instances.current() {
					Ok(inst) => inst,
					Err(err) => {
						state.instances.set_selection(previous);
						return Err(err);
					}
				};
				state.set_connected(Some(instance.clone()));
				Ok(format!("Selected {}", describe_instance(&instance)))
			},
		);

		Self {
			state,
			instance_tools,
			discord_tools: create_discord_tools(),
		}
	}
}

impl ToolHost for Host {
	fn instructions(&self) -> Option<String> {
		let deadline = Instant::now() + INITIAL_CONNECT_WAIT;
		while Instant::now() < deadline {
			if self.state.connect().is_ok() {
				return None;
			}
			thread::sleep(Duration::from_millis(250));
		}
		Some(
			"No Discord instance is running yet; tools appear once Discord starts with acorn and signs into an account."
				.into(),
		)
	}

	fn list_tools(&self) -> Vec<ToolInfo> {
		if !self.state.is_connected() {
			return self.instance_tools.list();
		}
		let mut tools = self.discord_tools.list();
		tools.extend(self.instance_tools.list());
		tools
	}

	fn has_tool(&self, name: &str) -> bool {
		self.instance_tools.has(name) || self.discord_tools.has(name)
	}

	fn call_tool(&self, name: &str, args: Map<String, Value>, cancel: &CancelToken) -> CallToolResult {
		if self.instance_tools.has(name) {
			return self.instance_tools.call(name, &args, &self.state, cancel);
		}
		let instance = match self.state.wait_for_instance(cancel) {
			Ok(inst) => inst,
			Err(err) => return error_result(format!("{err:#}")),
		};
		let client = Client::new(
			instance.process.connection.clone(),
			&instance.process.hello.data_dir,
			instance.account.id,
			cancel.clone(),
		);
		self.discord_tools.call(name, &args, &client, cancel)
	}
}

/// runs the stdio MCP server until stdin reaches EOF and all in-flight calls settle.
pub fn run(options: Options) -> Result<()> {
	struct Cleanup;
	impl Drop for Cleanup {
		fn drop(&mut self) {
			cleanup_media_dir();
		}
	}
	let _cleanup = Cleanup;

	let state = Arc::new(State {
		instances: Instances::new(options.dir, options.channel, options.account),
		connected: Mutex::new(None),
		connecting: AtomicBool::new(false),
		session: OnceLock::new(),
	});
	let host = Arc::new(Host::new(state.clone()));

	let stop = Arc::new((Mutex::new(false), Condvar::new()));
	let poller_state = state.clone();
	let poller_stop = stop.clone();

	let info = ServerInfo {
		name: "acorn".into(),
		version: env!("CARGO_PKG_VERSION").into(),
		title: Some("acorn".into()),
	};

	let mut poller = None;
	run_session(BufReader::new(io::stdin()), io::stdout(), info, host, |handle| {
		let _ = state.session.set(handle);
		poller = thread::Builder::new()
			.name("acorn-mcp-poll".into())
			.spawn(move || {
				poller_state.try_connect();
				let (lock, wake) = &*poller_stop;
				let mut stopped = lock.lock().unwrap_or_else(|e| e.into_inner());
				while !*stopped {
					let (next, _) = wake
						.wait_timeout(stopped, POLL_INTERVAL)
						.unwrap_or_else(|e| e.into_inner());
					stopped = next;
					if *stopped {
						break;
					}
					drop(stopped);
					poller_state.try_connect();
					stopped = lock.lock().unwrap_or_else(|e| e.into_inner());
				}
			})
			.ok();
	});

	{
		let (lock, wake) = &*stop;
		let mut stopped = lock.lock().unwrap_or_else(|e| e.into_inner());
		*stopped = true;
		wake.notify_all();
	}
	if let Some(handle) = poller {
		let _ = handle.join();
	}
	state.instances.close();
	Ok(())
}
