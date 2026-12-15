//! MCP initialization, tools, and cancellation over newline-delimited JSON-RPC 2.0.

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use serde::Serialize;
use serde_json::{Map, Value, json};

// newest first, used as the fallback during negotiation
const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const MAX_LINE_LENGTH: usize = 32 * 1024 * 1024;

/// JSON-RPC 2.0 error codes.
pub mod error_code {
	pub const PARSE_ERROR: i32 = -32700;
	pub const INVALID_REQUEST: i32 = -32600;
	pub const METHOD_NOT_FOUND: i32 = -32601;
	pub const INVALID_PARAMS: i32 = -32602;
}

/// identifies the server in the initialize handshake.
#[derive(Clone, Serialize)]
pub struct ServerInfo {
	pub name: String,
	pub version: String,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub title: Option<String>,
}

/// behavioral hints about a tool, as defined by MCP.
#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolAnnotations {
	#[serde(skip_serializing_if = "Option::is_none")]
	pub title: Option<String>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub read_only_hint: Option<bool>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub destructive_hint: Option<bool>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub idempotent_hint: Option<bool>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub open_world_hint: Option<bool>,
}

/// a tool as advertised in `tools/list`.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolInfo {
	pub name: String,
	pub description: String,
	pub input_schema: Value,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub annotations: Option<ToolAnnotations>,
}

/// a block in a tool result.
#[derive(Clone, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ContentBlock {
	Text {
		text: String,
	},
	Image {
		/// base64-encoded image data
		data: String,
		#[serde(rename = "mimeType")]
		mime_type: String,
	},
}

/// result of a `tools/call` request.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CallToolResult {
	pub content: Vec<ContentBlock>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub is_error: Option<bool>,
}

/// builds a tool result holding a single text block.
pub fn text_result(text: impl Into<String>) -> CallToolResult {
	CallToolResult {
		content: vec![ContentBlock::Text { text: text.into() }],
		is_error: None,
	}
}

/// builds an MCP tool error result.
pub fn error_result(message: impl Into<String>) -> CallToolResult {
	CallToolResult {
		content: vec![ContentBlock::Text { text: message.into() }],
		is_error: Some(true),
	}
}

/// thread-safe cancellation token for an in-flight MCP tool call.
#[derive(Clone)]
pub struct CancelToken {
	inner: Arc<CancelInner>,
}

struct CancelInner {
	state: Mutex<CancelState>,
	wake: Condvar,
	next_hook: AtomicU64,
}

struct CancelState {
	reason: Option<String>,
	hooks: HashMap<u64, Box<dyn FnOnce() + Send>>,
}

/// unregisters a cancel callback when dropped.
pub struct CancelGuard {
	inner: Arc<CancelInner>,
	id: Option<u64>,
}

impl Drop for CancelGuard {
	fn drop(&mut self) {
		if let Some(id) = self.id.take()
			&& let Ok(mut state) = self.inner.state.lock()
		{
			state.hooks.remove(&id);
		}
	}
}

impl CancelToken {
	pub fn new() -> Self {
		Self {
			inner: Arc::new(CancelInner {
				state: Mutex::new(CancelState {
					reason: None,
					hooks: HashMap::new(),
				}),
				wake: Condvar::new(),
				next_hook: AtomicU64::new(1),
			}),
		}
	}

	/// marks the token cancelled and invokes all registered callbacks.
	pub fn cancel(&self, reason: impl Into<String>) {
		let hooks = {
			let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
			if state.reason.is_some() {
				return;
			}
			state.reason = Some(reason.into());
			self.inner.wake.notify_all();
			std::mem::take(&mut state.hooks)
		};
		for (_, hook) in hooks {
			hook();
		}
	}

	/// returns an error if the token has been cancelled.
	pub fn check(&self) -> Result<()> {
		let state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
		if let Some(reason) = &state.reason {
			return Err(anyhow!("{reason}"));
		}
		Ok(())
	}

	/// sleeps for `duration`, waking early with an error if cancelled.
	pub fn sleep(&self, duration: Duration) -> Result<()> {
		let deadline = Instant::now() + duration;
		let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
		loop {
			if let Some(reason) = &state.reason {
				return Err(anyhow!("{reason}"));
			}
			let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
				return Ok(());
			};
			let (next, _) = self
				.inner
				.wake
				.wait_timeout(state, remaining)
				.unwrap_or_else(|e| e.into_inner());
			state = next;
		}
	}

	/// registers `hook` to run on cancellation; runs immediately if already cancelled.
	pub fn on_cancel(&self, hook: impl FnOnce() + Send + 'static) -> CancelGuard {
		let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
		if state.reason.is_some() {
			drop(state);
			hook();
			return CancelGuard {
				inner: self.inner.clone(),
				id: None,
			};
		}
		let id = self.inner.next_hook.fetch_add(1, Ordering::Relaxed);
		state.hooks.insert(id, Box::new(hook));
		CancelGuard {
			inner: self.inner.clone(),
			id: Some(id),
		}
	}
}

impl Default for CancelToken {
	fn default() -> Self {
		Self::new()
	}
}

/// provides the tools a session serves.
pub trait ToolHost: Send + Sync {
	/// instructions for the model, given when the client initializes.
	fn instructions(&self) -> Option<String>;
	/// the tools to advertise now.
	fn list_tools(&self) -> Vec<ToolInfo>;
	/// whether a tool can be called, even if it isn't advertised now.
	fn has_tool(&self, name: &str) -> bool;
	/// calls a tool with its arguments and a cancellation token.
	fn call_tool(&self, name: &str, args: Map<String, Value>, cancel: &CancelToken) -> CallToolResult;
}

/// handle for sending notifications on an active MCP session.
#[derive(Clone)]
pub struct SessionHandle {
	output: Arc<Mutex<Box<dyn Write + Send>>>,
	initialized: Arc<AtomicBool>,
}

impl SessionHandle {
	/// tells the client to refetch the tool list, once it has finished initializing.
	pub fn notify_tools_changed(&self) {
		if self.initialized.load(Ordering::Acquire) {
			self.send(&json!({
				"jsonrpc": "2.0",
				"method": "notifications/tools/list_changed",
			}));
		}
	}

	fn send(&self, message: &impl Serialize) {
		if let Ok(mut out) = self.output.lock()
			&& serde_json::to_writer(&mut *out, message).is_ok()
		{
			let _ = out.write_all(b"\n");
			let _ = out.flush();
		}
	}

	fn send_error(&self, id: &Value, code: i32, message: &str) {
		self.send(&json!({
			"jsonrpc": "2.0",
			"id": id,
			"error": { "code": code, "message": message },
		}));
	}
}

/// builds the result of an initialize request, negotiating protocol version.
fn initialize_result(requested_version: Option<&str>, info: &ServerInfo, instructions: Option<String>) -> Value {
	let protocol_version = requested_version
		.filter(|v| SUPPORTED_PROTOCOL_VERSIONS.contains(v))
		.unwrap_or(SUPPORTED_PROTOCOL_VERSIONS[0]);

	let mut result = json!({
		"protocolVersion": protocol_version,
		"capabilities": { "tools": { "listChanged": true } },
		"serverInfo": info,
	});
	if let Some(instructions) = instructions {
		result["instructions"] = Value::String(instructions);
	}
	result
}

/// serves MCP over a line-oriented input/output pair until input reaches EOF and all in-flight calls settle.
pub fn run_session<R: BufRead, W: Write + Send + 'static>(
	mut input: R,
	output: W,
	info: ServerInfo,
	host: Arc<dyn ToolHost>,
	on_handle: impl FnOnce(SessionHandle),
) {
	let initialized = Arc::new(AtomicBool::new(false));
	let handle = SessionHandle {
		output: Arc::new(Mutex::new(Box::new(output))),
		initialized: initialized.clone(),
	};
	on_handle(handle.clone());

	let in_flight: Arc<Mutex<HashMap<String, CancelToken>>> = Arc::new(Mutex::new(HashMap::new()));
	let active = Arc::new((AtomicUsize::new(0), Mutex::new(()), Condvar::new()));

	let mut buf = Vec::new();
	loop {
		buf.clear();
		match read_capped_line(&mut input, MAX_LINE_LENGTH, &mut buf) {
			LineRead::Eof => break,
			LineRead::Overflow => {
				handle.send_error(&Value::Null, error_code::INVALID_REQUEST, "Message too large");
				continue;
			}
			LineRead::Line => {}
		}

		let line = match std::str::from_utf8(&buf) {
			Ok(s) => s.trim(),
			Err(_) => {
				handle.send_error(&Value::Null, error_code::PARSE_ERROR, "Parse error");
				continue;
			}
		};
		if line.is_empty() {
			continue;
		}

		let message: Value = match serde_json::from_str(line) {
			Ok(v) => v,
			Err(_) => {
				handle.send_error(&Value::Null, error_code::PARSE_ERROR, "Parse error");
				continue;
			}
		};

		if message.is_array() {
			handle.send_error(&Value::Null, error_code::INVALID_REQUEST, "Batching is not supported");
			continue;
		}

		let Some(obj) = message.as_object() else {
			handle.send_error(&Value::Null, error_code::INVALID_REQUEST, "Invalid Request");
			continue;
		};

		let jsonrpc_ok = obj.get("jsonrpc").and_then(Value::as_str) == Some("2.0");
		let method = obj.get("method").and_then(Value::as_str);
		if !jsonrpc_ok || method.is_none() {
			// responses to server-to-client requests; we never send any
			if obj.contains_key("id") && (obj.contains_key("result") || obj.contains_key("error")) {
				continue;
			}
			let id = obj.get("id").unwrap_or(&Value::Null);
			handle.send_error(id, error_code::INVALID_REQUEST, "Invalid Request");
			continue;
		}
		let method = method.unwrap();
		let id = obj.get("id").filter(|v| !v.is_null()).cloned();
		let params = obj.get("params").cloned().unwrap_or_else(|| json!({}));

		let Some(id) = id else {
			match method {
				"notifications/initialized" => {
					initialized.store(true, Ordering::Release);
				}
				"notifications/cancelled" => {
					if let Some(req_id) = params.get("requestId") {
						let reason = params
							.get("reason")
							.and_then(Value::as_str)
							.unwrap_or("Cancelled")
							.to_owned();
						let key = req_id.to_string();
						let token = in_flight.lock().ok().and_then(|map| map.get(&key).cloned());
						if let Some(token) = token {
							token.cancel(reason);
						}
					}
				}
				_ => {}
			}
			continue;
		};

		match method {
			"initialize" => {
				let requested = params.get("protocolVersion").and_then(Value::as_str).map(str::to_owned);
				let host = host.clone();
				let info = info.clone();
				let handle = handle.clone();
				let active = active.clone();
				spawn_tracked(&active, move || {
					let instructions = host.instructions();
					let result = initialize_result(requested.as_deref(), &info, instructions);
					handle.send(&json!({ "jsonrpc": "2.0", "id": id, "result": result }));
				});
			}
			"ping" => {
				handle.send(&json!({ "jsonrpc": "2.0", "id": id, "result": {} }));
			}
			"tools/list" => {
				let tools = host.list_tools();
				handle.send(&json!({ "jsonrpc": "2.0", "id": id, "result": { "tools": tools } }));
			}
			"tools/call" => {
				let Some(name) = params.get("name").and_then(Value::as_str) else {
					handle.send_error(&id, error_code::INVALID_PARAMS, "Missing tool name");
					continue;
				};
				if !host.has_tool(name) {
					handle.send_error(&id, error_code::INVALID_PARAMS, &format!("Unknown tool: {name}"));
					continue;
				}
				let tool_name = name.to_owned();
				let tool_args = match params.get("arguments") {
					None | Some(Value::Null) => Map::new(),
					Some(Value::Object(map)) => map.clone(),
					Some(_) => {
						handle.send(&json!({
							"jsonrpc": "2.0",
							"id": id,
							"result": error_result("Invalid arguments: expected an object"),
						}));
						continue;
					}
				};

				let key = id.to_string();
				let cancel = CancelToken::new();
				if let Ok(mut map) = in_flight.lock() {
					map.insert(key.clone(), cancel.clone());
				}

				let host = host.clone();
				let handle = handle.clone();
				let in_flight = in_flight.clone();
				let active = active.clone();
				spawn_tracked(&active, move || {
					let result = host.call_tool(&tool_name, tool_args, &cancel);
					if let Ok(mut map) = in_flight.lock() {
						map.remove(&key);
					}
					handle.send(&json!({ "jsonrpc": "2.0", "id": id, "result": result }));
				});
			}
			_ => {
				handle.send_error(
					&id,
					error_code::METHOD_NOT_FOUND,
					&format!("Method not found: {method}"),
				);
			}
		}
	}

	// drain in-flight requests before returning
	let (count, lock, wake) = &*active;
	let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
	while count.load(Ordering::Acquire) > 0 {
		guard = wake.wait(guard).unwrap_or_else(|e| e.into_inner());
	}
}

fn spawn_tracked(active: &Arc<(AtomicUsize, Mutex<()>, Condvar)>, work: impl FnOnce() + Send + 'static) {
	active.0.fetch_add(1, Ordering::AcqRel);
	let active_clone = active.clone();
	let spawned = thread::Builder::new().name("acorn-mcp-req".into()).spawn(move || {
		struct Done(Arc<(AtomicUsize, Mutex<()>, Condvar)>);
		impl Drop for Done {
			fn drop(&mut self) {
				let (count, lock, wake) = &*self.0;
				let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
				if count.fetch_sub(1, Ordering::AcqRel) == 1 {
					wake.notify_all();
				}
			}
		}
		let _done = Done(active_clone);
		work();
	});
	if spawned.is_err() {
		let (count, lock, wake) = &**active;
		let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
		if count.fetch_sub(1, Ordering::AcqRel) == 1 {
			wake.notify_all();
		}
	}
}

enum LineRead {
	Line,
	Overflow,
	Eof,
}

/// reads a single `\n`-terminated line up to `max` bytes; drains the rest of an oversized line.
fn read_capped_line(reader: &mut impl BufRead, max: usize, out: &mut Vec<u8>) -> LineRead {
	let mut overflow = false;
	loop {
		let chunk = match reader.fill_buf() {
			Ok([]) => {
				return if overflow {
					LineRead::Overflow
				} else if out.is_empty() {
					LineRead::Eof
				} else {
					LineRead::Line
				};
			}
			Ok(buf) => buf,
			Err(_) => return LineRead::Eof,
		};

		if let Some(pos) = chunk.iter().position(|&b| b == b'\n') {
			if !overflow {
				if out.len() + pos <= max {
					out.extend_from_slice(&chunk[..pos]);
				} else {
					out.clear();
					overflow = true;
				}
			}
			reader.consume(pos + 1);
			return if overflow { LineRead::Overflow } else { LineRead::Line };
		}

		let len = chunk.len();
		if !overflow {
			if out.len() + len <= max {
				out.extend_from_slice(chunk);
			} else {
				out.clear();
				overflow = true;
			}
		}
		reader.consume(len);
	}
}

#[cfg(test)]
mod tests {
	use std::io::Cursor;

	use super::*;

	struct DummyHost;

	impl ToolHost for DummyHost {
		fn instructions(&self) -> Option<String> {
			None
		}
		fn list_tools(&self) -> Vec<ToolInfo> {
			vec![ToolInfo {
				name: "echo".into(),
				description: "Echo input".into(),
				input_schema: json!({ "type": "object", "properties": {} }),
				annotations: None,
			}]
		}
		fn has_tool(&self, name: &str) -> bool {
			name == "echo"
		}
		fn call_tool(&self, _name: &str, args: Map<String, Value>, _cancel: &CancelToken) -> CallToolResult {
			text_result(Value::Object(args).to_string())
		}
	}

	#[test]
	fn handshake_and_tool_call() {
		let input = concat!(
			r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#,
			"\n",
			r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
			"\n",
			r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
			"\n",
			r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"echo","arguments":{"a":1}}}"#,
			"\n",
		);
		let output = Arc::new(Mutex::new(Vec::<u8>::new()));
		struct SharedWriter(Arc<Mutex<Vec<u8>>>);
		impl Write for SharedWriter {
			fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
				self.0.lock().unwrap().extend_from_slice(buf);
				Ok(buf.len())
			}
			fn flush(&mut self) -> std::io::Result<()> {
				Ok(())
			}
		}

		run_session(
			Cursor::new(input.as_bytes()),
			SharedWriter(output.clone()),
			ServerInfo {
				name: "acorn".into(),
				version: "0.1.0".into(),
				title: Some("acorn".into()),
			},
			Arc::new(DummyHost),
			|_| {},
		);

		let text = String::from_utf8(output.lock().unwrap().clone()).unwrap();
		let replies: Vec<Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
		assert_eq!(replies.len(), 3);
		let init = replies.iter().find(|r| r["id"] == 1).unwrap();
		assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
		assert!(init["result"].get("instructions").is_none());
		let call = replies.iter().find(|r| r["id"] == 3).unwrap();
		assert_eq!(call["result"]["content"][0]["text"], r#"{"a":1}"#);
	}

	#[test]
	fn rejects_non_object_arguments_and_handles_cancel() {
		struct SlowHost;
		impl ToolHost for SlowHost {
			fn instructions(&self) -> Option<String> {
				None
			}
			fn list_tools(&self) -> Vec<ToolInfo> {
				vec![]
			}
			fn has_tool(&self, name: &str) -> bool {
				name == "wait"
			}
			fn call_tool(&self, _name: &str, _args: Map<String, Value>, cancel: &CancelToken) -> CallToolResult {
				match cancel.sleep(Duration::from_secs(5)) {
					Ok(()) => text_result("done"),
					Err(err) => error_result(format!("{err:#}")),
				}
			}
		}

		struct SharedWriter(Arc<Mutex<Vec<u8>>>);
		impl Write for SharedWriter {
			fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
				self.0.lock().unwrap().extend_from_slice(buf);
				Ok(buf.len())
			}
			fn flush(&mut self) -> std::io::Result<()> {
				Ok(())
			}
		}

		// feed lines lazily over a pipe so cancel arrives while `wait` is in flight
		let (pipe_r, mut pipe_w) = std::io::pipe().unwrap();
		let output = Arc::new(Mutex::new(Vec::<u8>::new()));
		let writer = SharedWriter(output.clone());

		let server = thread::spawn(move || {
			run_session(
				std::io::BufReader::new(pipe_r),
				writer,
				ServerInfo {
					name: "acorn".into(),
					version: "0.1.0".into(),
					title: None,
				},
				Arc::new(SlowHost),
				|_| {},
			);
		});

		writeln!(
			pipe_w,
			r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"wait","arguments":"bad"}}}}"#
		)
		.unwrap();
		writeln!(
			pipe_w,
			r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"wait"}}}}"#
		)
		.unwrap();
		pipe_w.flush().unwrap();
		thread::sleep(Duration::from_millis(50));
		writeln!(
			pipe_w,
			r#"{{"jsonrpc":"2.0","method":"notifications/cancelled","params":{{"requestId":2,"reason":"stop"}}}}"#
		)
		.unwrap();
		drop(pipe_w);
		server.join().unwrap();

		let text = String::from_utf8(output.lock().unwrap().clone()).unwrap();
		let replies: Vec<Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
		let bad = replies.iter().find(|r| r["id"] == 1).unwrap();
		assert_eq!(bad["result"]["isError"], true);
		let cancelled = replies.iter().find(|r| r["id"] == 2).unwrap();
		assert_eq!(cancelled["result"]["isError"], true);
		assert_eq!(cancelled["result"]["content"][0]["text"], "stop");
	}
}
