//! observes outgoing gateway `IDENTIFY` frames by replacing `SocketSink::start_send` in its vtable.
//!
//! every signed-in account (including silent background accounts) sends `OP 2 IDENTIFY` with its token and super
//! properties on connect, so acorn learns active accounts and their credentials without scanning stores or heap
//! allocations. tokens stay inside `rest/`.

use std::panic;
use std::sync::atomic::{AtomicUsize, Ordering};

use acorn_locate::Gateway;
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Map, Value};

use super::shape;
use super::types::STRING_WORDS;
use crate::memory::{self, Swap};

/// credentials captured from an account's outgoing gateway `OP 2 IDENTIFY` frame.
pub struct Identified {
	pub token: Vec<u8>,
	pub properties: Map<String, Value>,
}

type StartSend = unsafe extern "C-unwind" fn(usize, usize, usize, usize, usize, usize) -> usize;

static START_SEND: AtomicUsize = AtomicUsize::new(0);

// words read from `WsMessage` (observed 4 words: tag + `String`)
const ITEM_WORDS: usize = 8;
const MAX_FRAME_LEN: usize = 1 << 20;
const OP_IDENTIFY: u8 = 2;

/// replaces `SocketSink::start_send` in its vtable, chaining onto any mod already in the slot.
///
/// # Errors
///
/// returns an error if the vtable slots disagree or can't be swapped.
pub fn install(gateway: &Gateway, base: usize) -> Result<()> {
	let mut swaps: Vec<_> = gateway
		.slots
		.iter()
		.map(|slot| Swap {
			addr: base + slot,
			from: base + gateway.start_send,
			to: start_send as *const () as usize,
		})
		.collect();
	memory::follow_others(&mut swaps);
	let original = swaps.first().context("no vtable has `start_send`")?.from;
	ensure!(
		swaps.iter().all(|swap| swap.from == original),
		"another mod replaced `start_send` in some vtables only"
	);
	START_SEND.store(original, Ordering::Release);
	// SAFETY: they're this executable's, and `start_send` forwards unchanged to what it replaces
	unsafe { memory::swap_pointers(&swaps) }
}

unsafe extern "C-unwind" fn start_send(out: usize, sink: usize, item: usize, a: usize, b: usize, c: usize) -> usize {
	let _ = panic::catch_unwind(|| observe(item));
	// SAFETY: passes on the caller's arguments
	unsafe { original_start_send()(out, sink, item, a, b, c) }
}

fn original_start_send() -> StartSend {
	let start_send = START_SEND.load(Ordering::Acquire);
	assert!(start_send != 0);
	// SAFETY: set before any pointer is replaced
	unsafe { std::mem::transmute::<usize, StartSend>(start_send) }
}

fn observe(item: usize) {
	let Some(words) = memory::read_words(item, ITEM_WORDS) else {
		return;
	};
	let Some(text) = (0..=ITEM_WORDS - STRING_WORDS).find_map(|at| read_json_object(&words[at..])) else {
		return;
	};
	let Some((token, properties)) = parse_identify(&text) else {
		return;
	};
	if let Some(account) = shape::account_of_token(token.as_bytes()) {
		super::identified(
			account,
			Identified {
				token: token.into_bytes(),
				properties,
			},
		);
	}
}

/// reads a Rust `String` (`[cap, ptr, len]`) holding a JSON object.
fn read_json_object(words: &[usize]) -> Option<String> {
	let &[capacity, addr, len] = words.get(..STRING_WORDS)?.as_array()?;
	if !(2..=MAX_FRAME_LEN).contains(&len) || len > capacity || capacity > MAX_FRAME_LEN || addr < 1 << 16 {
		return None;
	}
	if memory::read(addr, 1).as_deref() != Some(b"{") {
		return None;
	}
	String::from_utf8(memory::read(addr, len)?).ok()
}

#[derive(Deserialize)]
struct Frame {
	op: u8,
	d: Option<Identify>,
}

#[derive(Deserialize)]
struct Identify {
	token: String,
	properties: Map<String, Value>,
}

fn parse_identify(text: &str) -> Option<(String, Map<String, Value>)> {
	let frame: Frame = serde_json::from_str(text).ok()?;
	if frame.op != OP_IDENTIFY {
		return None;
	}
	let identify = frame.d?;
	Some((identify.token, identify.properties))
}

/// builds an HTTP `x-super-properties` header value from an account's `IDENTIFY` properties by keeping only the keys
/// Phoenix sends in HTTP `x-super-properties` (filtering out gateway-only fields like `is_fast_connect`).
pub fn build_properties(identified: &Map<String, Value>, known_http: &[u8]) -> Option<Vec<u8>> {
	let known = read_properties(known_http)?;
	let mut filtered = identified.clone();
	filtered.retain(|key, _| known.contains_key(key));
	if filtered.is_empty() || filtered.len() * 2 < known.len() {
		return None;
	}
	Some(encode_base64(&serde_json::to_vec(&filtered).ok()?).into_bytes())
}

/// decodes `x-super-properties` JSON, returning `None` if re-encoding wouldn't match byte-for-byte.
fn read_properties(text: &[u8]) -> Option<Map<String, Value>> {
	let json = shape::decode_base64(std::str::from_utf8(text).ok()?)?;
	let properties: Map<String, Value> = serde_json::from_slice(&json).ok()?;
	(encode_base64(&serde_json::to_vec(&properties).ok()?).as_bytes() == text).then_some(properties)
}

/// encodes `data` as standard Base64 with `=` padding.
fn encode_base64(data: &[u8]) -> String {
	const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

	let mut text = String::with_capacity(data.len().div_ceil(3) * 4);
	for chunk in data.chunks(3) {
		let bits = chunk
			.iter()
			.enumerate()
			.fold(0, |bits, (at, byte)| bits | u32::from(*byte) << (16 - at * 8));
		for at in 0..4 {
			text.push(if at <= chunk.len() {
				char::from(DIGITS[(bits >> (18 - at * 6)) as usize & 63])
			} else {
				'='
			});
		}
	}
	text
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn parses_only_identify_frames() {
		let heartbeat = r#"{"op":1,"d":42}"#;
		assert!(parse_identify(heartbeat).is_none());

		let identify = r#"{"op":2,"d":{"token":"tok.en","properties":{"os":"Linux","launch_signature":"sig-b","client_app_state":"unfocused","is_fast_connect":false}}}"#;
		let (token, props) = parse_identify(identify).unwrap();
		assert_eq!(token, "tok.en");
		assert_eq!(props["launch_signature"], "sig-b");
	}

	#[test]
	fn filters_gateway_only_keys_preserving_order() {
		let known_json = r#"{"os":"Linux","launch_signature":"sig-a","client_heartbeat_session_id":"hb-1","client_app_state":"focused"}"#;
		let known_b64 = encode_base64(known_json.as_bytes());
		let identified: Map<String, Value> = serde_json::from_str(
			r#"{"os":"Linux","launch_signature":"sig-b","client_app_state":"unfocused","is_fast_connect":false,"gateway_connect_reasons":"AppSkeleton"}"#,
		)
		.unwrap();

		let built = build_properties(&identified, known_b64.as_bytes()).unwrap();
		let decoded = String::from_utf8(shape::decode_base64(std::str::from_utf8(&built).unwrap()).unwrap()).unwrap();
		assert_eq!(
			decoded,
			r#"{"os":"Linux","launch_signature":"sig-b","client_app_state":"unfocused"}"#
		);
	}

	#[test]
	fn writes_base64() {
		for (data, text) in [
			("", ""),
			("a", "YQ=="),
			("ab", "YWI="),
			("abc", "YWJj"),
			("{\"b\":1,\"a\":null}", "eyJiIjoxLCJhIjpudWxsfQ=="),
		] {
			assert_eq!(encode_base64(data.as_bytes()), text);
		}
		assert!(read_properties(b"eyJiIjoxLCJhIjpudWxsfQ==").is_some());
		assert!(
			read_properties(b"eyJiIjogMX0=").is_none(),
			"it has a space that acorn wouldn't write"
		);
	}
}
