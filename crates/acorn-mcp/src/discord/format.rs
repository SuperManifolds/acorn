//! formats Discord users, channels, attachments, and messages for tool output.

use std::collections::HashMap;

use jiff::Timestamp;
use serde::Deserialize;
use serde_json::Value;

use crate::discord::cache::{AuthorFlag, Role};
use crate::discord::channel_types::{DM, GROUP_DM, is_thread_type};
use crate::text::{indent, one_line};
use crate::tool::parse_date;

const MAX_EMBED_TEXT: usize = 300;

const MESSAGE_DEFAULT: u64 = 0;
const MESSAGE_THREAD_CREATED: u64 = 18;
const MESSAGE_REPLY: u64 = 19;
const MESSAGE_CHAT_INPUT_COMMAND: u64 = 20;
const MESSAGE_CONTEXT_MENU_COMMAND: u64 = 23;

const INTERACTION_APPLICATION_COMMAND: u64 = 2;
const INTERACTION_MESSAGE_COMPONENT: u64 = 3;
const INTERACTION_MODAL_SUBMIT: u64 = 5;

const COMMAND_CHAT_INPUT: u64 = 1;
const COMMAND_USER: u64 = 2;
const COMMAND_MESSAGE: u64 = 3;

fn message_type_name(kind: u64) -> Option<&'static str> {
	match kind {
		1 => Some("recipient added"),
		2 => Some("recipient removed"),
		3 => Some("call"),
		4 => Some("channel name changed"),
		5 => Some("channel icon changed"),
		6 => Some("message pinned"),
		7 => Some("member joined"),
		8..=11 => Some("server boosted"),
		12 => Some("channel followed"),
		18 => Some("thread created"),
		20 => Some("slash command"),
		21 => Some("thread starter"),
		23 => Some("context menu command"),
		24 => Some("automod action"),
		46 => Some("poll result"),
		_ => None,
	}
}

/// a user as the API or cache returns it.
#[derive(Clone, Debug, Deserialize)]
pub struct User {
	pub id: String,
	#[serde(default)]
	pub username: String,
	pub global_name: Option<String>,
	#[serde(default)]
	pub bot: bool,
	#[serde(default)]
	pub system: bool,
}

/// a channel permission overwrite.
#[derive(Clone, Debug, Deserialize)]
pub struct PermissionOverwrite {
	pub id: String,
	#[serde(rename = "type")]
	pub kind: u64,
	pub allow: String,
	pub deny: String,
}

/// a forum/media channel tag.
#[derive(Clone, Debug, Deserialize)]
pub struct ChannelTag {
	pub id: String,
	pub name: String,
}

/// a channel as the cache has it.
#[derive(Clone, Debug, Deserialize)]
pub struct Channel {
	pub id: String,
	#[serde(rename = "type")]
	pub kind: u64,
	pub name: Option<String>,
	#[serde(skip)]
	pub guild_id: Option<String>,
	pub parent_id: Option<String>,
	pub position: Option<i64>,
	#[serde(skip)]
	pub topic: Option<String>,
	#[serde(default)]
	pub nsfw: bool,
	pub last_message_id: Option<String>,
	#[serde(default)]
	pub available_tags: Vec<ChannelTag>,
	#[serde(default)]
	pub permission_overwrites: Vec<PermissionOverwrite>,
	#[serde(default)]
	pub recipient_ids: Vec<String>,
}

fn is_private(channel: &Channel) -> bool {
	channel.kind == DM || channel.kind == GROUP_DM
}

/// tells threads apart from channels.
pub fn is_thread(channel: &Channel) -> bool {
	is_thread_type(channel.kind)
}

/// preloaded name lookups by ID.
pub struct Names {
	pub users: HashMap<String, User>,
	pub nicks: HashMap<String, String>,
	pub roles: HashMap<String, Role>,
	pub channels: HashMap<String, Channel>,
	/// names of servers other than the one being read
	pub guilds: HashMap<String, String>,
}

impl Names {
	pub fn user(&self, id: &str) -> Option<&User> {
		self.users.get(id)
	}

	pub fn nick(&self, user_id: &str) -> Option<&str> {
		self.nicks.get(user_id).map(String::as_str)
	}

	pub fn role(&self, role_id: &str) -> Option<&Role> {
		self.roles.get(role_id)
	}

	pub fn channel(&self, id: &str) -> Option<&Channel> {
		self.channels.get(id)
	}

	pub fn guild(&self, id: &str) -> Option<&str> {
		self.guilds.get(id).map(String::as_str)
	}
}

/// name lookups and server context for formatting.
pub struct NameContext<'a> {
	pub guild_id: Option<&'a str>,
	pub names: &'a Names,
}

/// formats a UTC timestamp without milliseconds, e.g. `2026-09-21T11:41:22Z`.
pub fn format_date(ts: Timestamp) -> String {
	ts.strftime("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// formats a timestamp string from the API as a UTC timestamp without milliseconds.
pub fn format_timestamp_str(raw: &str) -> String {
	parse_date(raw).map(format_date).unwrap_or_else(|| raw.to_owned())
}

/// formats a user's display name, username, and ID, e.g. `Nick (@username, 1234)`.
pub fn format_user(user: &User, ctx: &NameContext<'_>) -> String {
	let nick = ctx.guild_id.and_then(|_| ctx.names.nick(&user.id));
	let name = nick.or(user.global_name.as_deref());
	match name {
		Some(name) if name != user.username => format!("{name} (@{}, {})", user.username, user.id),
		_ => format!("{} ({})", user.username, user.id),
	}
}

/// formats a channel's display name: `#name` for server channels, `@name` for DMs, name or member list for group DMs.
pub fn channel_name(channel: &Channel, names: &Names) -> String {
	if !is_private(channel) {
		return format!("#{}", channel.name.as_deref().unwrap_or_default());
	}

	let recipients: Vec<&str> = channel
		.recipient_ids
		.iter()
		.map(|id| match names.user(id) {
			Some(user) => user.global_name.as_deref().unwrap_or(&user.username),
			None => id.as_str(),
		})
		.collect();

	if channel.kind == DM {
		let first = recipients.first().copied().unwrap_or("unknown");
		return format!("@{first}");
	}
	match channel.name.as_deref() {
		Some(name) if !name.is_empty() => name.to_owned(),
		_ => recipients.join(", "),
	}
}

/// names a channel a message refers to, e.g. `#name (id) in Server`; the server is named only when it's another one.
fn channel_ref(id: &str, guild_hint: Option<&str>, ctx: &NameContext<'_>) -> String {
	let channel = ctx.names.channel(id);
	let mut out = match channel {
		Some(ch) => format!("{} ({id})", channel_name(ch, ctx.names)),
		None => format!("channel {id}"),
	};
	let guild_id = channel.and_then(|ch| ch.guild_id.as_deref()).or(guild_hint);
	if let Some(gid) = guild_id
		&& Some(gid) != ctx.guild_id
	{
		match ctx.names.guild(gid) {
			Some(name) => out.push_str(&format!(" in {name}")),
			None => out.push_str(&format!(" in server {gid}")),
		}
	}
	out
}

fn format_size(bytes: u64) -> String {
	if bytes < 1024 {
		format!("{bytes} B")
	} else if bytes < 1024 * 1024 {
		format!("{:.1} KB", bytes as f64 / 1024.0)
	} else {
		format!("{:.1} MB", bytes as f64 / 1024.0 / 1024.0)
	}
}

/// identifies image attachments (an `image/` MIME type with a nonzero width).
pub fn is_image_attachment(attachment: &Value) -> bool {
	let has_width = attachment.get("width").and_then(Value::as_u64).is_some_and(|w| w > 0);
	let is_image = attachment
		.get("content_type")
		.and_then(Value::as_str)
		.is_some_and(|t| t.starts_with("image/"));
	has_width && is_image
}

/// identifies video attachments (a `video/` MIME type).
pub fn is_video_attachment(attachment: &Value) -> bool {
	attachment
		.get("content_type")
		.and_then(Value::as_str)
		.is_some_and(|t| t.starts_with("video/"))
}

/// formats an attachment's name, type, dimensions, and size.
pub fn format_attachment(attachment: &Value) -> String {
	let filename = attachment.get("filename").and_then(Value::as_str).unwrap_or_default();
	let content_type = attachment
		.get("content_type")
		.and_then(Value::as_str)
		.filter(|s| !s.is_empty())
		.map(|s| format!(" {s}"))
		.unwrap_or_default();
	let dimensions = match (
		attachment.get("width").and_then(Value::as_u64).filter(|&w| w > 0),
		attachment.get("height").and_then(Value::as_u64),
	) {
		(Some(w), Some(h)) => format!(", {w}×{h}"),
		_ => String::new(),
	};
	let size = attachment.get("size").and_then(Value::as_u64).unwrap_or(0);
	format!("{filename}{content_type}{dimensions}, {}", format_size(size))
}

/// resolves custom emojis (`<a?:name:id>` -> `:name:`) and user/role/channel mentions.
fn resolve_markup(content: &str, ctx: &NameContext<'_>) -> String {
	let bytes = content.as_bytes();
	let mut out = String::with_capacity(content.len());
	let mut i = 0;

	while i < bytes.len() {
		if bytes[i] != b'<' {
			let ch = content[i..].chars().next().unwrap();
			out.push(ch);
			i += ch.len_utf8();
			continue;
		}

		if let Some((replacement, end)) = try_parse_markup(content, i, ctx) {
			out.push_str(&replacement);
			i = end;
		} else {
			out.push('<');
			i += 1;
		}
	}
	out
}

fn try_parse_markup(content: &str, start: usize, ctx: &NameContext<'_>) -> Option<(String, usize)> {
	let bytes = content.as_bytes();
	let rest = &bytes[start + 1..];

	// custom emoji: `<a?:(\w+):(\d+)>`
	let emoji_colon = if rest.starts_with(b":") {
		Some(start + 1)
	} else if rest.starts_with(b"a:") {
		Some(start + 2)
	} else {
		None
	};
	if let Some(colon1) = emoji_colon {
		let name_start = colon1 + 1;
		let mut j = name_start;
		while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
			j += 1;
		}
		if j > name_start && bytes.get(j) == Some(&b':') {
			let colon2 = j;
			let id_start = colon2 + 1;
			let mut k = id_start;
			while k < bytes.len() && bytes[k].is_ascii_digit() {
				k += 1;
			}
			if k > id_start && bytes.get(k) == Some(&b'>') {
				return Some((content[colon1..=colon2].to_owned(), k + 1));
			}
		}
	}

	// mentions: `<(@!?|@&|#)(\d+)>`
	enum Kind {
		User,
		Role,
		Channel,
	}
	let (kind, id_start) = if rest.starts_with(b"@!") {
		(Kind::User, start + 3)
	} else if rest.starts_with(b"@&") {
		(Kind::Role, start + 3)
	} else if rest.starts_with(b"@") {
		(Kind::User, start + 2)
	} else if rest.starts_with(b"#") {
		(Kind::Channel, start + 2)
	} else {
		return None;
	};

	let mut k = id_start;
	while k < bytes.len() && bytes[k].is_ascii_digit() {
		k += 1;
	}
	if k == id_start || bytes.get(k) != Some(&b'>') {
		return None;
	}
	let id = &content[id_start..k];
	let end = k + 1;
	let replacement = match kind {
		Kind::User => ctx
			.names
			.user(id)
			.map(|u| format!("@{}", u.username))
			.unwrap_or_else(|| content[start..end].to_owned()),
		Kind::Role => ctx
			.guild_id
			.and_then(|_| ctx.names.role(id))
			.map(|r| format!("@{}", r.name))
			.unwrap_or_else(|| content[start..end].to_owned()),
		Kind::Channel => ctx
			.names
			.channel(id)
			.map(|c| channel_name(c, ctx.names))
			.unwrap_or_else(|| content[start..end].to_owned()),
	};
	Some((replacement, end))
}

fn non_empty_str<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
	value.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
}

fn format_body(message: &Value, ctx: &NameContext<'_>) -> Vec<String> {
	let mut lines = Vec::new();
	if let Some(content) = non_empty_str(message, "content") {
		lines.push(indent(&resolve_markup(content, ctx), "  "));
	}

	let embed_text = |text: &str| one_line(&resolve_markup(text, ctx), MAX_EMBED_TEXT);

	if let Some(attachments) = message.get("attachments").and_then(Value::as_array) {
		for a in attachments {
			// signed media URLs belong in get_media
			let url = if is_image_attachment(a) || is_video_attachment(a) {
				String::new()
			} else {
				format!(": {}", a.get("url").and_then(Value::as_str).unwrap_or_default())
			};
			lines.push(format!("  [attachment] {}{url}", format_attachment(a)));
		}
	}

	if let Some(embeds) = message.get("embeds").and_then(Value::as_array) {
		for e in embeds {
			let mut parts = Vec::new();
			if let Some(author_name) = e.get("author").and_then(|a| non_empty_str(a, "name")) {
				parts.push(author_name.to_owned());
			}
			if let Some(title) = non_empty_str(e, "title") {
				parts.push(title.to_owned());
			}
			if let Some(description) = non_empty_str(e, "description") {
				parts.push(embed_text(description));
			}
			if let Some(fields) = e.get("fields").and_then(Value::as_array) {
				for f in fields {
					let name = f.get("name").and_then(Value::as_str).unwrap_or_default();
					let value = f.get("value").and_then(Value::as_str).unwrap_or_default();
					parts.push(format!("{name}: {}", embed_text(value)));
				}
			}
			if let Some(url) = non_empty_str(e, "url") {
				parts.push(url.to_owned());
			}

			let media = if e.get("video").is_some_and(|v| !v.is_null()) {
				Some("video")
			} else if e.get("image").is_some_and(|v| !v.is_null()) || e.get("thumbnail").is_some_and(|v| !v.is_null()) {
				Some("image")
			} else {
				None
			};

			// include textless embeds so callers can discover media for get_media
			if let Some(media) = media {
				if parts.is_empty() {
					lines.push(format!("  [embed with {media}]"));
				} else {
					lines.push(format!("  [embed with {media}] {}", parts.join(" | ")));
				}
			} else if !parts.is_empty() {
				lines.push(format!("  [embed] {}", parts.join(" | ")));
			}
		}
	}

	if let Some(stickers) = message.get("sticker_items").and_then(Value::as_array) {
		for s in stickers {
			let name = s.get("name").and_then(Value::as_str).unwrap_or_default();
			lines.push(format!("  [sticker] {name}"));
		}
	}

	if let Some(poll) = message.get("poll").filter(|v| v.is_object()) {
		let question = poll
			.get("question")
			.and_then(|q| q.get("text"))
			.and_then(Value::as_str)
			.unwrap_or_default();
		let answers: Vec<&str> = poll
			.get("answers")
			.and_then(Value::as_array)
			.into_iter()
			.flatten()
			.filter_map(|a| a.get("poll_media").and_then(|m| m.get("text")).and_then(Value::as_str))
			.collect();
		lines.push(format!("  [poll] {question}: {}", answers.join(" / ")));
	}

	lines
}

fn format_interaction(metadata: &Value, ctx: &NameContext<'_>) -> Option<String> {
	let by = metadata
		.get("user")
		.and_then(|u| serde_json::from_value::<User>(u.clone()).ok())
		.map(|user| format!(" by {}", format_user(&user, ctx)))
		.unwrap_or_default();

	match metadata.get("type").and_then(Value::as_u64)? {
		INTERACTION_APPLICATION_COMMAND => {
			let name = non_empty_str(metadata, "name")?;
			match metadata.get("command_type").and_then(Value::as_u64) {
				Some(COMMAND_CHAT_INPUT) => Some(format!("[/{name} used{by}]")),
				Some(COMMAND_USER) => {
					let target = metadata
						.get("target_user")
						.and_then(|u| serde_json::from_value::<User>(u.clone()).ok())
						.map(|user| format!(" on {}", format_user(&user, ctx)))
						.unwrap_or_default();
					Some(format!("[user command \"{name}\" used{by}{target}]"))
				}
				Some(COMMAND_MESSAGE) => {
					let target = non_empty_str(metadata, "target_message_id")
						.map(|id| format!(" on message {id}"))
						.unwrap_or_default();
					Some(format!("[message command \"{name}\" used{by}{target}]"))
				}
				_ => Some(format!("[command \"{name}\" used{by}]")),
			}
		}
		INTERACTION_MESSAGE_COMPONENT => {
			let target = non_empty_str(metadata, "interacted_message_id")
				.map(|id| format!(" on message {id}"))
				.unwrap_or_default();
			Some(format!("[component interaction{by}{target}]"))
		}
		INTERACTION_MODAL_SUBMIT => Some(format!("[modal submitted{by}]")),
		_ => None,
	}
}

/// formats a message for a tool result: ID, time, and author followed by the indented body and metadata.
pub fn format_message(message: &Value, ctx: &NameContext<'_>, relationship: Option<AuthorFlag>) -> String {
	let id = message.get("id").and_then(Value::as_str).unwrap_or_default();
	let timestamp = message
		.get("timestamp")
		.and_then(Value::as_str)
		.map(format_timestamp_str)
		.unwrap_or_default();
	let author: User = message
		.get("author")
		.and_then(|a| serde_json::from_value(a.clone()).ok())
		.unwrap_or(User {
			id: String::new(),
			username: String::new(),
			global_name: None,
			bot: false,
			system: false,
		});

	let mut header = format!("{id} · {timestamp} · {}", format_user(&author, ctx));
	if author.bot {
		if non_empty_str(message, "webhook_id").is_some() {
			header.push_str(" [webhook]");
		} else {
			header.push_str(" [bot]");
		}
	}
	if non_empty_str(message, "edited_timestamp").is_some() {
		header.push_str(" (edited)");
	}
	if message.get("pinned").and_then(Value::as_bool) == Some(true) {
		header.push_str(" (pinned)");
	}
	if let Some(flag) = relationship {
		header.push_str(&format!(" ({} user)", flag.as_str()));
	}

	let mut lines = vec![header];

	let interaction = message
		.get("interaction_metadata")
		.filter(|v| v.is_object())
		.and_then(|meta| format_interaction(meta, ctx));
	let msg_type = message.get("type").and_then(Value::as_u64).unwrap_or(MESSAGE_DEFAULT);
	let is_command = msg_type == MESSAGE_CHAT_INPUT_COMMAND || msg_type == MESSAGE_CONTEXT_MENU_COMMAND;
	if msg_type != MESSAGE_DEFAULT && msg_type != MESSAGE_REPLY && !(is_command && interaction.is_some()) {
		let label = message_type_name(msg_type)
			.map(str::to_owned)
			.unwrap_or_else(|| format!("type {msg_type}"));
		lines.push(format!("  [{label}]"));
	}
	if let Some(interaction) = interaction {
		lines.push(format!("  {interaction}"));
	}

	let snapshots = message
		.get("message_snapshots")
		.and_then(Value::as_array)
		.map(Vec::as_slice)
		.unwrap_or(&[]);
	let reference = message.get("message_reference").unwrap_or(&Value::Null);
	let ref_chan = non_empty_str(reference, "channel_id");
	let ref_msg = non_empty_str(reference, "message_id");
	let ref_guild = non_empty_str(reference, "guild_id");
	// thread creation notices reference the new thread rather than a message
	if msg_type == MESSAGE_THREAD_CREATED
		&& let Some(chan_id) = ref_chan
	{
		lines.push(format!("  → thread {}", channel_ref(chan_id, ref_guild, ctx)));
	} else if let Some(msg_id) = ref_msg
		&& snapshots.is_empty()
	{
		let cur_chan = non_empty_str(message, "channel_id");
		let where_str = match ref_chan {
			Some(id) if Some(id) != cur_chan => format!(" in {}", channel_ref(id, ref_guild, ctx)),
			_ => String::new(),
		};
		lines.push(format!("  ↳ reply to {msg_id}{where_str}"));
	}

	lines.extend(format_body(message, ctx));

	for entry in snapshots {
		let snapshot = entry.get("message").unwrap_or(&Value::Null);
		let channel = match ref_chan {
			Some(id) => channel_ref(id, ref_guild, ctx),
			None => "an unknown channel".into(),
		};
		let source = match ref_msg {
			Some(msg_id) => format!("message {msg_id} in {channel}"),
			None => channel,
		};
		lines.push(format!("  [forwarded from {source}]"));
		for line in format_body(snapshot, ctx) {
			lines.push(indent(&line, "  "));
		}
	}

	if let Some(reactions) = message.get("reactions").and_then(Value::as_array)
		&& !reactions.is_empty()
	{
		let formatted: Vec<String> = reactions
			.iter()
			.map(|r| {
				let emoji = r.get("emoji").unwrap_or(&Value::Null);
				let name = emoji.get("name").and_then(Value::as_str).unwrap_or_default();
				let count = r.get("count").and_then(Value::as_u64).unwrap_or(0);
				if non_empty_str(emoji, "id").is_some() {
					format!(":{name}: {count}")
				} else {
					format!("{name} {count}")
				}
			})
			.collect();
		lines.push(format!("  [reactions] {}", formatted.join(" · ")));
	}

	lines.join("\n")
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn names_referenced_channels_and_other_servers() {
		let channel = Channel {
			id: "30".into(),
			kind: 0,
			name: Some("square".into()),
			guild_id: Some("2".into()),
			parent_id: None,
			position: None,
			topic: None,
			nsfw: false,
			last_message_id: None,
			available_tags: Vec::new(),
			permission_overwrites: Vec::new(),
			recipient_ids: Vec::new(),
		};
		let names = Names {
			users: HashMap::new(),
			nicks: HashMap::new(),
			roles: HashMap::new(),
			channels: HashMap::from([("30".into(), channel)]),
			guilds: HashMap::from([("2".into(), "Commons".into())]),
		};
		let ctx = NameContext {
			guild_id: Some("1"),
			names: &names,
		};
		assert_eq!(channel_ref("30", None, &ctx), "#square (30) in Commons");
		assert_eq!(channel_ref("42", Some("2"), &ctx), "channel 42 in Commons");
		assert_eq!(channel_ref("42", Some("3"), &ctx), "channel 42 in server 3");
		assert_eq!(channel_ref("42", Some("1"), &ctx), "channel 42");
		assert_eq!(channel_ref("42", None, &ctx), "channel 42");
	}

	#[test]
	fn resolves_emojis_and_mentions() {
		let mut users = HashMap::new();
		users.insert(
			"10".into(),
			User {
				id: "10".into(),
				username: "alice".into(),
				global_name: Some("Alice".into()),
				bot: false,
				system: false,
			},
		);
		let mut roles = HashMap::new();
		roles.insert(
			"20".into(),
			Role {
				id: "20".into(),
				name: "mods".into(),
				permissions: "0".into(),
				position: 1,
				hoist: false,
				managed: false,
			},
		);
		let names = Names {
			users,
			nicks: HashMap::new(),
			roles,
			channels: HashMap::new(),
			guilds: HashMap::new(),
		};
		let ctx = NameContext {
			guild_id: Some("1"),
			names: &names,
		};
		assert_eq!(
			resolve_markup("hi <@10> <@!10> <@&20> <:acorn:123> <a:spin:456> <#99>", &ctx),
			"hi @alice @alice @mods :acorn: :spin: <#99>"
		);
	}
}
