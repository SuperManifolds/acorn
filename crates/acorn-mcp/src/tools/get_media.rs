use anyhow::bail;
use serde_json::{Value, json};

use crate::discord::api::discord_get;
use crate::discord::cache::{get_channel_or_dm, load_names};
use crate::discord::client::Client;
use crate::discord::format::{channel_name, format_attachment, is_image_attachment, is_video_attachment};
use crate::discord::media::{MediaContent, MediaKind, PendingBlock, resolve_media};
use crate::mcp::{ContentBlock, ToolAnnotations};
use crate::text::pluralize;
use crate::tool::ToolRegistry;
use crate::tools::snowflake_schema;

const MAX_EDGE: f64 = 1568.0;
const STICKER_SIZE: u64 = 320;
const STICKER_LOTTIE: u64 = 3;

enum MediaItem {
	Download(MediaContent),
	Note(String),
}

pub fn register(registry: &mut ToolRegistry<Client>) {
	registry.define(
		"get_media",
		"View message attachments, embed previews and stickers.",
		Some(ToolAnnotations {
			read_only_hint: Some(true),
			open_world_hint: Some(true),
			..Default::default()
		}),
		json!({
			"type": "object",
			"properties": {
				"channelId": snowflake_schema("Channel, thread or DM channel ID, or a user ID for the DM with them"),
				"messageId": snowflake_schema("Message ID"),
			},
			"required": ["channelId", "messageId"],
		}),
		|args, client, _| {
			let requested_id = args.req_snowflake("channelId")?;
			let message_id = args.req_snowflake("messageId")?;
			let channel = get_channel_or_dm(client, requested_id)?;
			let channel_id = channel.as_ref().map_or(requested_id, |c| c.id.as_str());

			// the API signs attachment URLs anew on every read, so they don't need refreshing
			let body: Vec<Value> = discord_get(
				client,
				&format!("/channels/{channel_id}/messages"),
				&[("around", message_id.to_owned()), ("limit", "1".into())],
			)?;
			let Some(message) = body
				.iter()
				.find(|m| m.get("id").and_then(Value::as_str) == Some(message_id))
			else {
				bail!("Message {message_id} not found in channel {channel_id}");
			};

			let mut items = Vec::new();
			collect_media(message, "", &mut items);
			if items.is_empty() {
				bail!("Message {message_id} has no media");
			}

			let where_str = match &channel {
				Some(ch) => {
					let names = load_names(client, None, &[], [ch], [])?;
					channel_name(ch, &names)
				}
				None => format!("channel {channel_id}"),
			};

			let mut blocks = Vec::with_capacity(items.len() + 1);
			blocks.push(PendingBlock::Ready(ContentBlock::Text {
				text: format!(
					"message {message_id} in {where_str}: {}",
					pluralize(items.len(), "media item")
				),
			}));
			for (i, item) in items.into_iter().enumerate() {
				let n = i + 1;
				match item {
					MediaItem::Download(mut media) => {
						media.label = format!("[{n}] {}", media.label);
						blocks.push(PendingBlock::Media(media));
					}
					MediaItem::Note(label) => {
						blocks.push(PendingBlock::Ready(ContentBlock::Text {
							text: format!("[{n}] {label}"),
						}));
					}
				}
			}

			Ok(resolve_media(blocks, None))
		},
	);
}

fn image_params(width: Option<u64>, height: Option<u64>) -> Vec<(&'static str, String)> {
	let (Some(w), Some(h)) = (width.filter(|&v| v > 0), height.filter(|&v| v > 0)) else {
		return vec![("format", "webp".into())];
	};
	let scale = (MAX_EDGE / (w.max(h) as f64)).min(1.0);
	vec![
		("format", "webp".into()),
		("width", ((w as f64 * scale).round() as u64).to_string()),
		("height", ((h as f64 * scale).round() as u64).to_string()),
	]
}

fn collect_media(message: &Value, prefix: &str, items: &mut Vec<MediaItem>) {
	if let Some(attachments) = message.get("attachments").and_then(Value::as_array) {
		for a in attachments {
			let label = format!("{prefix}attachment {}", format_attachment(a));
			if is_video_attachment(a) {
				let id = a.get("id").and_then(Value::as_str).unwrap_or_default();
				let filename = a.get("filename").and_then(Value::as_str).unwrap_or("media");
				let url = a.get("url").and_then(Value::as_str).unwrap_or_default().to_owned();
				items.push(MediaItem::Download(MediaContent {
					label,
					url,
					kind: MediaKind::File {
						name: format!("{id}-{filename}"),
					},
				}));
			} else if is_image_attachment(a) {
				let url = a
					.get("proxy_url")
					.and_then(Value::as_str)
					.unwrap_or_default()
					.to_owned();
				let width = a.get("width").and_then(Value::as_u64);
				let height = a.get("height").and_then(Value::as_u64);
				items.push(MediaItem::Download(MediaContent {
					label,
					url,
					kind: MediaKind::Image {
						params: image_params(width, height),
					},
				}));
			} else {
				items.push(MediaItem::Note(format!("{label} (preview unavailable)")));
			}
		}
	}

	if let Some(embeds) = message.get("embeds").and_then(Value::as_array) {
		for e in embeds {
			// video embeds carry their preview frame as the thumbnail
			let image = e
				.get("image")
				.filter(|v| v.is_object())
				.or_else(|| e.get("thumbnail").filter(|v| v.is_object()));
			if let Some(image) = image
				&& let Some(proxy_url) = image.get("proxy_url").and_then(Value::as_str).filter(|s| !s.is_empty())
			{
				let title = e
					.get("title")
					.and_then(Value::as_str)
					.filter(|s| !s.is_empty())
					.map(|t| format!(" {t}"))
					.unwrap_or_default();
				let width = image.get("width").and_then(Value::as_u64);
				let height = image.get("height").and_then(Value::as_u64);
				let dimensions = match (width.filter(|&w| w > 0), height) {
					(Some(w), Some(h)) => format!(", {w}×{h}"),
					_ => String::new(),
				};
				let display_url = e
					.get("url")
					.and_then(Value::as_str)
					.or_else(|| image.get("url").and_then(Value::as_str))
					.unwrap_or_default();
				items.push(MediaItem::Download(MediaContent {
					label: format!("{prefix}embed{title}{dimensions}: {display_url}"),
					url: proxy_url.to_owned(),
					kind: MediaKind::Image {
						params: image_params(width, height),
					},
				}));
			}
		}
	}

	if let Some(stickers) = message.get("sticker_items").and_then(Value::as_array) {
		for s in stickers {
			let name = s.get("name").and_then(Value::as_str).unwrap_or_default();
			if s.get("format_type").and_then(Value::as_u64) == Some(STICKER_LOTTIE) {
				items.push(MediaItem::Note(format!(
					"{prefix}sticker {name} (Lottie; preview unavailable)"
				)));
			} else {
				let id = s.get("id").and_then(Value::as_str).unwrap_or_default();
				items.push(MediaItem::Download(MediaContent {
					label: format!("{prefix}sticker {name}"),
					url: format!("https://media.discordapp.net/stickers/{id}.webp"),
					kind: MediaKind::Image {
						params: vec![("format", "webp".into()), ("size", STICKER_SIZE.to_string())],
					},
				}));
			}
		}
	}

	if let Some(snapshots) = message.get("message_snapshots").and_then(Value::as_array) {
		for entry in snapshots {
			if let Some(snapshot) = entry.get("message") {
				collect_media(snapshot, "forwarded ", items);
			}
		}
	}
}
