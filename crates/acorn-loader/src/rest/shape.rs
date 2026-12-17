//! infers the compiler-chosen field layout of Phoenix's `Request` struct from its first observed requests.

use std::collections::HashMap;
use std::ops::Range;

use super::headers::{self, Header, List};
use super::types::{self, STRING_WORDS};
use crate::{accounts, memory};
use anyhow::{Result, bail};

/// words read from each `Request` (observed ~45 words; trailing words are ignored).
pub const WORDS: usize = 64;

/// `http::Method` low-byte discriminants (GET first, then POST).
pub const METHODS: [(&str, u8); 5] = [("GET", 1), ("POST", 2), ("PUT", 3), ("DELETE", 4), ("PATCH", 8)];

// `http::Method` size in words (remaining words only used for custom methods)
const METHOD_WORDS: usize = 3;
// minimum samples required before inferring field offsets
const ENOUGH: usize = 8;

/// inferred word offsets of fields in Phoenix's `Request` struct.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shape {
	/// `http::HeaderMap` entries `Vec`
	pub headers: usize,
	/// Robin Hood index table `(ptr, size)`
	pub table: usize,
	/// `table_size - 1` mask stored by some `http` crate versions
	pub mask: Option<usize>,
	pub url: usize,
	/// a bitwise copy of the URL `String` that some builds leave beside the request; it owns nothing, and acorn
	/// writes its own URL there too so the copy never points at a freed buffer
	pub url_copy: Option<usize>,
	pub method: usize,
	/// body enum discriminant word (immediately preceding the payload)
	pub body: usize,
	pub no_body: usize,
	pub bytes_body: usize,
	/// `Arc<str>` route template, e.g. `/channels/:id/messages`
	pub route: usize,
	/// stateless redirect policy `Arc<dyn Fn>`
	pub policy: usize,
	/// monotonic per-request sequence number
	pub sequence: Option<usize>,
	/// word offsets constant within each account and potentially distinct across accounts
	pub account: Vec<usize>,
}

/// classification of a candidate field starting at a word offset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
	Headers,
	HeaderTable,
	Url,
	/// `Bytes` holding JSON
	Json,
	Route,
	Policy,
	/// any other heap pointer
	Pointer,
	Other,
}

/// snapshot of one Phoenix API request captured at `send`.
pub struct Sample {
	pub words: Vec<usize>,
	kinds: Vec<Kind>,
	/// path below the API base, without query string
	path: String,
	/// `(account_id, headers, api_base)` if authenticated
	pub sender: Option<(u64, Vec<Header>, String)>,
}

/// reads a Rust `String` from `[cap, ptr, len]`.
pub fn read_string(words: &[usize]) -> Option<String> {
	let &[capacity, addr, len] = words.get(..STRING_WORDS)?.as_array()?;
	if len == 0 || len > capacity || capacity > 1 << 16 {
		return None;
	}
	String::from_utf8(memory::read(addr, len)?).ok()
}

/// splits a Discord API URL into `(base, path)`, e.g. `("https://discord.com/api/v9", "/users/@me")`.
pub fn split_url(url: &str) -> Option<(&str, &str)> {
	let after_host = [
		"https://discord.com/api/v",
		"https://canary.discord.com/api/v",
		"https://ptb.discord.com/api/v",
	]
	.iter()
	.find_map(|base| url.strip_prefix(base))?;
	let version = after_host.find('/')?;
	let digits = &after_host[..version];
	if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
		return None;
	}
	Some(url.split_at(url.len() - after_host.len() + version))
}

/// returns the signed-in account ID from the request's authorization header, if any.
pub fn account_of(headers: &[Header]) -> Option<u64> {
	headers.iter().find_map(|header| account_of_token(header.value()))
}

/// parses the signed-in account ID from a Discord token (whose first `.`-delimited segment is Base64 user ID).
pub fn account_of_token(token: &[u8]) -> Option<u64> {
	let (id, _) = std::str::from_utf8(token).ok()?.split_once('.')?;
	let id = std::str::from_utf8(&decode_base64(id)?).ok()?.parse().ok()?;
	accounts::is_signed_in(id).then_some(id)
}

/// decodes standard or URL-safe Base64 (with or without padding).
pub fn decode_base64(text: &str) -> Option<Vec<u8>> {
	let mut bits = 0u32;
	let mut count = 0;
	let mut decoded = Vec::new();
	for byte in text.trim_end_matches('=').bytes() {
		let value = match byte {
			b'A'..=b'Z' => byte - b'A',
			b'a'..=b'z' => byte - b'a' + 26,
			b'0'..=b'9' => byte - b'0' + 52,
			b'+' | b'-' => 62,
			b'/' | b'_' => 63,
			_ => return None,
		};
		bits = bits << 6 | u32::from(value);
		count += 6;
		if count >= 8 {
			count -= 8;
			decoded.push((bits >> count) as u8);
		}
	}
	Some(decoded)
}

/// returns whether `addr` holds plausible `(strong, weak)` counts for an `ArcInner`.
pub fn is_arc(addr: usize) -> bool {
	addr.is_multiple_of(8)
		&& memory::read_words(addr, 2).is_some_and(|counts| counts.iter().all(|count| (1..1 << 20).contains(count)))
}

impl Kind {
	fn at(words: &[usize]) -> Self {
		let word = words[0];
		let next = words.get(1).copied().unwrap_or_default();
		if List(words).read().is_some() {
			return Self::Headers;
		}
		if headers::read_table(words).is_some() {
			return Self::HeaderTable;
		}
		if read_string(words).is_some_and(|text| text.starts_with("https://")) {
			return Self::Url;
		}
		if word < 1 << 16 {
			return Self::Other;
		}
		if is_json(words) {
			return Self::Json;
		}
		if memory::is_image(word) {
			return Self::Other;
		}
		if (1..512).contains(&next)
			&& is_arc(word)
			&& memory::read(word + 16, next)
				.is_some_and(|text| text[0] == b'/' && text.iter().all(u8::is_ascii_graphic))
		{
			return Self::Route;
		}
		// stateless closure vtable: [drop=0, size=0, align=1, call_fn]
		if memory::is_image(next)
			&& is_arc(word)
			&& memory::read_words(next, 4).is_some_and(|vtable| vtable[..3] == [0, 0, 1] && memory::is_code(vtable[3]))
		{
			return Self::Policy;
		}
		if word.is_multiple_of(8) && !memory::is_own_stack(word) && memory::read(word, 8).is_some() {
			return Self::Pointer;
		}
		Self::Other
	}
}

fn is_json(words: &[usize]) -> bool {
	types::is_bytes(words)
		&& words[2] >= 2
		&& memory::read(words[1], 1).as_deref() == Some(b"{")
		&& memory::read(words[1] + words[2] - 1, 1).as_deref() == Some(b"}")
}

impl Sample {
	/// snapshots a `Request` at `request`, returning `None` if it isn't targeting Discord's API.
	pub fn read(request: usize) -> Option<Self> {
		let words = memory::read_words(request, WORDS)?;
		let kinds: Vec<_> = (0..WORDS).map(|at| Kind::at(&words[at..])).collect();
		let url = read_string(&words[kinds.iter().position(|kind| *kind == Kind::Url)?..])?;
		let (base, path) = split_url(&url)?;
		let sender = kinds
			.iter()
			.position(|kind| *kind == Kind::Headers)
			.and_then(|at| List(&words[at..]).read())
			.and_then(|headers| Some((account_of(&headers)?, headers, base.to_owned())));
		Some(Self {
			sender,
			path: path.split('?').next().unwrap_or_default().to_owned(),
			words,
			kinds,
		})
	}

	fn method(&self, at: usize) -> u8 {
		self.words[at] as u8
	}
}

impl Shape {
	/// infers `Shape` from `samples`, returning `Ok(None)` until enough varied requests have been seen.
	///
	/// # Errors
	///
	/// returns an error if required fields vary across samples or an unrecognized owning field is present.
	pub fn learn(samples: &[Sample]) -> Result<Option<Self>> {
		if samples.len() < ENOUGH {
			return Ok(None);
		}
		let everywhere = |kind: Kind| (0..WORDS).find(|&at| samples.iter().all(|sample| sample.kinds[at] == kind));
		let (Some(headers), Some(url)) = (everywhere(Kind::Headers), everywhere(Kind::Url)) else {
			bail!("their headers or URL move around");
		};
		let url_copy = copy_of(samples.iter().map(|sample| sample.words.as_slice()), url, STRING_WORDS);
		let Some(table) = everywhere(Kind::HeaderTable) else {
			bail!("their headers have no table");
		};
		let mask = (0..WORDS).find(|&at| {
			at.abs_diff(table) < 12
				&& samples
					.iter()
					.all(|sample| usize::from(sample.words[at] as u16) == sample.words[table + 1] - 1)
		});
		let (Some(route), Some(policy)) = (everywhere(Kind::Route), everywhere(Kind::Policy)) else {
			bail!("they have no route or redirect policy");
		};

		let Some(content) = (1..WORDS).find(|&at| samples.iter().any(|sample| sample.kinds[at] == Kind::Json)) else {
			// wait for a POST with a JSON body (e.g. `/science` shortly after startup)
			return Ok(None);
		};
		let body = content - 1;
		let (with, without): (Vec<_>, Vec<_>) = samples.iter().partition(|sample| sample.kinds[content] == Kind::Json);
		let (Some(first_with), Some(first_without)) = (with.first(), without.first()) else {
			return Ok(None);
		};
		let (bytes_body, no_body) = (first_with.words[body], first_without.words[body]);
		if bytes_body == no_body
			|| with.iter().any(|sample| sample.words[body] != bytes_body)
			|| without.iter().any(|sample| sample.words[body] != no_body)
		{
			bail!("it's unclear which of them have a body");
		}

		let [get, changes @ ..] = METHODS.map(|(_, number)| number);
		let post = changes[0];
		let methods: Vec<_> = (0..WORDS)
			.filter(|&at| {
				with.iter().all(|sample| changes.contains(&sample.method(at)))
					&& with
						.iter()
						.all(|sample| sample.path != "/science" || sample.method(at) == post)
					&& without
						.iter()
						.all(|sample| sample.method(at) == get || changes.contains(&sample.method(at)))
					&& without.iter().filter(|sample| sample.method(at) == get).count() * 2 > without.len()
			})
			.collect();
		let &[method] = methods.as_slice() else {
			// more requests will rule the wrong ones out
			return Ok(None);
		};

		let mut shape = Self {
			headers,
			table,
			mask,
			url,
			url_copy,
			method,
			body,
			no_body,
			bytes_body,
			route,
			policy,
			sequence: None,
			account: Vec::new(),
		};
		let known = shape.fields();
		shape.sequence = (0..WORDS).find(|&at| {
			let values: Vec<_> = samples.iter().map(|sample| sample.words[at]).collect();
			let rises = values.windows(2).filter(|pair| pair[0] < pair[1]).count();
			let mut sorted = values.clone();
			sorted.sort_unstable();
			// concurrent threads can submit requests slightly out of sequence order
			!known.iter().any(|field| field.contains(&at))
				&& rises * 4 >= (values.len() - 1) * 3
				&& sorted[0] < 1 << 32
				&& sorted
					.windows(2)
					.all(|pair| pair[0] < pair[1] && pair[1] - pair[0] < 1 << 10)
		});
		shape.account = (0..WORDS)
			.filter(|&at| {
				let mut values = HashMap::new();
				!known.iter().any(|field| field.contains(&at))
					&& shape.sequence != Some(at)
					&& !shape.is_header_map_word(at)
					&& Some(at) != shape.policy.checked_sub(1)
					&& samples.iter().all(|sample| {
						// skip unauthenticated requests
						let Some((id, ..)) = &sample.sender else { return true };
						let word = sample.words[at];
						(1..1 << 32).contains(&word) && *values.entry(*id).or_insert(word) == word
					})
					&& values.len() >= 2
					&& values.values().any(|&word| word != *values.values().next().unwrap())
			})
			.collect();
		let unknown = (0..WORDS).find(|at| {
			!known.iter().any(|field| field.contains(at))
				&& !shape.is_header_map_word(*at)
				&& samples.iter().all(|sample| !matches!(sample.kinds[*at], Kind::Other))
		});
		if let Some(at) = unknown {
			bail!("they have something unknown at word {at}");
		}
		Ok(Some(shape))
	}

	/// returns whether `at` lies within the 12-word `http::HeaderMap` containing `headers` and `table`.
	fn is_header_map_word(&self, at: usize) -> bool {
		// `http::HeaderMap` is 96 bytes (12 words), holding `extra_values`, `entries`, `danger`, `indices`, and `mask`
		const HEADER_MAP_WORDS: usize = 12;

		let end = (self.headers + List::WORDS)
			.max(self.table + 2)
			.max(self.mask.map_or(0, |mask| mask + 1));
		let start = end.saturating_sub(HEADER_MAP_WORDS).min(self.headers).min(self.table);
		(start..end).contains(&at)
	}

	/// returns word ranges overwritten by acorn or unused in a bodyless GET.
	fn fields(&self) -> [Range<usize>; 8] {
		// largest body enum variant including its discriminant
		const BODY_WORDS: usize = 7;

		[
			self.url_copy.map_or(0..0, |at| at..at + STRING_WORDS),
			self.headers..self.headers + List::WORDS,
			self.table..self.table + 2,
			self.url..self.url + STRING_WORDS,
			self.method..self.method + METHOD_WORDS,
			self.body..self.body + BODY_WORDS,
			self.route..self.route + 2,
			self.policy..self.policy + 2,
		]
	}

	/// returns whether `words` is a bodyless GET with no unusual non-zero optional fields, safe to use as a template.
	pub fn is_plain_get(&self, words: &[usize], usual: &[bool]) -> bool {
		let known = self.fields();
		words[self.body] == self.no_body
			&& words[self.method] as u8 == METHODS[0].1
			&& (0..WORDS).all(|at| !usual[at] || words[at] == 0 || known.iter().any(|field| field.contains(&at)))
	}
}

/// returns the first offset outside `field` whose `len` words equal `field`'s in every sample.
fn copy_of<'a>(samples: impl Iterator<Item = &'a [usize]> + Clone, field: usize, len: usize) -> Option<usize> {
	(0..=WORDS - len).find(|&at| {
		at.abs_diff(field) >= len
			&& samples.clone().all(|words| {
				words[at..at + len] == words[field..field + len]
					&& words[field..field + len].iter().any(|&word| word != 0)
			})
	})
}

/// returns a per-word mask of offsets that are zero in >90% of `samples`.
pub fn usually_empty(samples: &[Sample]) -> Vec<bool> {
	(0..WORDS)
		.map(|at| samples.iter().filter(|sample| sample.words[at] == 0).count() * 10 > samples.len() * 9)
		.collect()
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn reads_ids_from_tokens() {
		let id = decode_base64("MTQwMDAwMDAwMDAwMDAwMDAwMQ");
		assert_eq!(id.as_deref(), Some(&b"1400000000000000001"[..]));
		assert_eq!(decode_base64("mfa!"), None);
	}

	#[test]
	fn finds_a_bitwise_copy_of_a_field() {
		let sample = |url: [usize; 3]| {
			let mut words = vec![0; WORDS];
			words[22..25].copy_from_slice(&url);
			words[56..59].copy_from_slice(&url);
			words[40] = url[1];
			words
		};
		let samples = [sample([0x3d, 0x7000, 0x3d]), sample([0x22, 0x8000, 0x22])];
		assert_eq!(copy_of(samples.iter().map(Vec::as_slice), 22, 3), Some(56));

		let mut moved = samples.clone();
		moved[1][56] = 0;
		assert_eq!(copy_of(moved.iter().map(Vec::as_slice), 22, 3), None);
	}

	#[test]
	fn splits_only_api_urls() {
		assert_eq!(
			split_url("https://discord.com/api/v9/users/@me?a=b"),
			Some(("https://discord.com/api/v9", "/users/@me?a=b"))
		);
		assert_eq!(split_url("https://cdn.discordapp.com/api/v9/a"), None);
		assert_eq!(split_url("https://discord.com/api/vx/a"), None);
		assert_eq!(split_url("https://discord.com/api/v9"), None);
	}
}
