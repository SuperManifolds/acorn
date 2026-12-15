//! Discord REST API helpers over Phoenix's transport.

use std::time::{Duration, Instant};

use anyhow::{Error, Result, anyhow, bail};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::discord::client::{Client, Response};
use crate::text::truncate;

const MAX_ERROR: usize = 300;
const SEARCH_TIMEOUT: Duration = Duration::from_secs(60);

/// encodes query parameters matching JavaScript's `encodeURIComponent`.
fn encode_uri_component(input: &str) -> String {
	const HEX: &[u8; 16] = b"0123456789ABCDEF";
	let mut out = String::with_capacity(input.len());
	for &b in input.as_bytes() {
		let unreserved =
			b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')');
		if unreserved {
			out.push(b as char);
		} else {
			out.push('%');
			out.push(HEX[(b >> 4) as usize] as char);
			out.push(HEX[(b & 0x0f) as usize] as char);
		}
	}
	out
}

fn to_query(params: &[(&str, String)]) -> String {
	if params.is_empty() {
		return String::new();
	}
	let mut out = String::from("?");
	for (i, (name, value)) in params.iter().enumerate() {
		if i > 0 {
			out.push('&');
		}
		out.push_str(name);
		out.push('=');
		out.push_str(&encode_uri_component(value));
	}
	out
}

#[derive(Deserialize)]
struct ApiErrorBody {
	message: Option<String>,
	retry_after: Option<Value>,
}

fn to_error(path: &str, res: &Response) -> Error {
	let mut message = truncate(res.text(), MAX_ERROR);
	if let Ok(body) = res.json::<ApiErrorBody>()
		&& let Some(msg) = body.message
		&& !msg.is_empty()
	{
		message = msg;
		if let Some(retry) = body.retry_after
			&& !retry.is_null()
		{
			message.push_str(&format!(" (retry after {retry}s)"));
		}
	}
	anyhow!("GET {path} failed with HTTP {}: {message}", res.status)
}

/// reads from Discord's API with the account's own session.
pub fn discord_get<T: DeserializeOwned>(client: &Client, path: &str, params: &[(&str, String)]) -> Result<T> {
	let full = format!("{path}{}", to_query(params));
	let res = client.get(&full)?;
	if !res.ok() {
		return Err(to_error(path, &res));
	}
	res.json()
}

/// runs a message search, waiting while Discord builds the index (HTTP 202).
pub fn discord_search(client: &Client, path: &str, params: &[(&str, String)]) -> Result<Value> {
	let full = format!("{path}{}", to_query(params));
	let deadline = Instant::now() + SEARCH_TIMEOUT;
	loop {
		let res = client.get(&full)?;
		if res.status != 202 {
			if !res.ok() {
				return Err(to_error(path, &res));
			}
			return res.json();
		}

		let retry = res
			.json::<Value>()
			.ok()
			.and_then(|v| v.get("retry_after").and_then(Value::as_f64))
			.unwrap_or(0.0)
			.max(1.0);
		let wait = Duration::from_secs_f64(retry);
		if Instant::now() + wait > deadline {
			bail!("Discord is still indexing these messages; try again later");
		}
		client.cancel.sleep(wait)?;
	}
}
