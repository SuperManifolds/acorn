//! downloads Discord CDN media for `get_media`: images become inline base64 blocks and other files save to disk.

use std::fs::{self, DirBuilder, File};
use std::io::{self, Read};
#[cfg(unix)]
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Result, bail};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use ureq::Agent;
use ureq::tls::{RootCerts, TlsConfig};
use url::Url;

use crate::mcp::{CallToolResult, ContentBlock};

const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_IMAGE: usize = 16 * 1024 * 1024;

static PART_COUNTER: AtomicU64 = AtomicU64::new(1);
static MEDIA_DIR: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();
static AGENT: OnceLock<Agent> = OnceLock::new();

/// a file to download: becomes an image block, or text with the path it was saved at.
pub struct MediaContent {
	pub label: String,
	pub url: String,
	pub kind: MediaKind,
}

pub enum MediaKind {
	File { name: String },
	Image { params: Vec<(&'static str, String)> },
}

/// a block in a tool result before media downloads are resolved.
pub enum PendingBlock {
	Ready(ContentBlock),
	Media(MediaContent),
}

/// removes the temporary media folder created during the session, if any.
pub fn cleanup_media_dir() {
	if let Some(lock) = MEDIA_DIR.get()
		&& let Ok(mut guard) = lock.lock()
		&& let Some(dir) = guard.take()
	{
		let _ = fs::remove_dir_all(dir);
	}
}

fn agent() -> &'static Agent {
	AGENT.get_or_init(|| {
		Agent::config_builder()
			.tls_config(TlsConfig::builder().root_certs(RootCerts::PlatformVerifier).build())
			.max_redirects(0)
			.http_status_as_error(false)
			.timeout_global(Some(DOWNLOAD_TIMEOUT))
			.build()
			.into()
	})
}

fn is_cdn_host(host: &str) -> bool {
	if host == "cdn.discordapp.com" || host == "media.discordapp.net" {
		return true;
	}
	if let Some(rest) = host.strip_prefix("images-ext-")
		&& let Some(digits) = rest.strip_suffix(".discordapp.net")
	{
		return !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit());
	}
	false
}

fn sanitize_file_name(name: &str) -> String {
	let mut clean: String = name
		.chars()
		.map(|ch| {
			if matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || (ch as u32) < 0x20 {
				'_'
			} else {
				ch
			}
		})
		.collect();
	let trimmed = clean.trim_start_matches('.').trim();
	clean = trimmed.chars().take(200).collect();
	if clean.is_empty() { "media".into() } else { clean }
}

fn ensure_media_dir() -> Result<PathBuf> {
	let lock = MEDIA_DIR.get_or_init(|| Mutex::new(None));
	let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
	if let Some(dir) = guard.as_ref()
		&& dir.exists()
	{
		return Ok(dir.clone());
	}
	let pid = std::process::id();
	let base = std::env::temp_dir();
	for attempt in 0..100u64 {
		let nanos = SystemTime::now()
			.duration_since(UNIX_EPOCH)
			.map(|d| d.as_nanos())
			.unwrap_or(0);
		let candidate = base.join(format!("acorn-mcp-{pid}-{nanos:x}-{attempt}"));
		let mut builder = DirBuilder::new();
		#[cfg(unix)]
		builder.mode(0o700);
		match builder.create(&candidate) {
			Ok(()) => {
				*guard = Some(candidate.clone());
				return Ok(candidate);
			}
			Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
			Err(err) => return Err(err.into()),
		}
	}
	bail!("failed to create temporary media folder");
}

struct Download {
	content_type: Option<String>,
	body: ureq::Body,
}

fn download(url: &Url) -> Result<Download> {
	// URLs come from message content, so restrict to HTTPS Discord CDN hosts with no redirects
	if url.scheme() != "https" || url.port().is_some() || !url.host_str().is_some_and(is_cdn_host) {
		bail!("expected a Discord CDN URL");
	}
	let response = agent().get(url.as_str()).call()?;
	let status = response.status();
	if status.is_redirection() {
		bail!("redirects are not allowed");
	}
	if !status.is_success() {
		bail!("download failed with HTTP {}", status.as_u16());
	}
	let content_type = response
		.headers()
		.get("content-type")
		.and_then(|v| v.to_str().ok())
		.map(str::to_owned);
	Ok(Download {
		content_type,
		body: response.into_body(),
	})
}

fn save(url: &Url, name: &str) -> Result<PathBuf> {
	let dl = download(url)?;
	let dir = ensure_media_dir()?;
	let file = dir.join(sanitize_file_name(name));
	let seq = PART_COUNTER.fetch_add(1, Ordering::Relaxed);
	let partial = PathBuf::from(format!("{}.{seq}.part", file.display()));

	let write_res = (|| -> Result<()> {
		let mut out = File::create(&partial)?;
		let mut reader = dl.body.into_reader();
		io::copy(&mut reader, &mut out)?;
		out.sync_all()?;
		fs::rename(&partial, &file)?;
		Ok(())
	})();

	if let Err(err) = write_res {
		let _ = fs::remove_file(&partial);
		return Err(err);
	}
	Ok(file)
}

fn to_blocks(media: MediaContent) -> Vec<ContentBlock> {
	match try_to_blocks(&media) {
		Ok(blocks) => blocks,
		Err(err) => vec![ContentBlock::Text {
			text: format!("{} (failed: {err:#})", media.label),
		}],
	}
}

fn try_to_blocks(media: &MediaContent) -> Result<Vec<ContentBlock>> {
	let mut url = Url::parse(&media.url)?;
	match &media.kind {
		MediaKind::File { name } => {
			let saved = save(&url, name)?;
			Ok(vec![ContentBlock::Text {
				text: format!("{}, saved to {}", media.label, saved.display()),
			}])
		}
		MediaKind::Image { params } => {
			if !params.is_empty() {
				let mut pairs: Vec<(String, String)> = url
					.query_pairs()
					.filter(|(k, _)| !params.iter().any(|(name, _)| *name == k.as_ref()))
					.map(|(k, v)| (k.into_owned(), v.into_owned()))
					.collect();
				for (name, value) in params {
					pairs.push(((*name).to_owned(), value.clone()));
				}
				url.query_pairs_mut().clear().extend_pairs(pairs);
			}

			let dl = download(&url)?;
			let Some(mime_type) = dl.content_type.as_deref().filter(|t| t.starts_with("image/")) else {
				bail!(
					"expected an image, got {}",
					dl.content_type.as_deref().unwrap_or("none")
				);
			};
			let mime_type = mime_type.to_owned();

			let mut data = Vec::new();
			let mut reader = dl.body.into_reader().take((MAX_IMAGE + 1) as u64);
			reader.read_to_end(&mut data)?;
			if data.len() > MAX_IMAGE {
				bail!("image is larger than {MAX_IMAGE} bytes");
			}
			Ok(vec![
				ContentBlock::Text {
					text: media.label.clone(),
				},
				ContentBlock::Image {
					data: BASE64.encode(&data),
					mime_type,
				},
			])
		}
	}
}

/// downloads the media a tool result refers to in parallel; failures become text blocks.
pub fn resolve_media(blocks: Vec<PendingBlock>, is_error: Option<bool>) -> CallToolResult {
	let resolved: Vec<Vec<ContentBlock>> = std::thread::scope(|scope| {
		let handles: Vec<_> = blocks
			.into_iter()
			.map(|block| match block {
				PendingBlock::Ready(ready) => Ok(vec![ready]),
				PendingBlock::Media(media) => Err(scope.spawn(move || to_blocks(media))),
			})
			.collect();
		handles
			.into_iter()
			.map(|item| match item {
				Ok(ready) => ready,
				Err(handle) => handle.join().unwrap_or_default(),
			})
			.collect()
	});

	CallToolResult {
		content: resolved.into_iter().flatten().collect(),
		is_error,
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn validates_cdn_hosts() {
		assert!(is_cdn_host("cdn.discordapp.com"));
		assert!(is_cdn_host("media.discordapp.net"));
		assert!(is_cdn_host("images-ext-1.discordapp.net"));
		assert!(is_cdn_host("images-ext-12.discordapp.net"));
		assert!(!is_cdn_host("images-ext-.discordapp.net"));
		assert!(!is_cdn_host("evil.example.com"));
		assert!(!is_cdn_host("cdn.discordapp.com.evil.com"));
	}

	#[test]
	fn sanitizes_file_names() {
		assert_eq!(sanitize_file_name("../a/b:c.mp4"), "_a_b_c.mp4");
		assert_eq!(sanitize_file_name("..."), "media");
	}
}
