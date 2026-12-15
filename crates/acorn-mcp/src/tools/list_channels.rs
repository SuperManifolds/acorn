use std::cmp::Ordering;
use std::collections::HashSet;

use anyhow::Result;
use serde_json::json;

use crate::discord::cache::{get_private_channels, get_visible_channels, load_names, require_guild};
use crate::discord::channel_types::{
	ANNOUNCEMENT, ANNOUNCEMENT_THREAD, APP, CATEGORY, DIRECTORY, DM, FORUM, MEDIA, PRIVATE_THREAD, PUBLIC_THREAD,
	STAGE_VOICE, VOICE,
};
use crate::discord::client::Client;
use crate::discord::format::{Channel, Names, channel_name, format_date};
use crate::discord::snowflake::{compare_snowflakes, snowflake_to_timestamp};
use crate::mcp::ToolAnnotations;
use crate::text::{one_line, pluralize};
use crate::tool::ToolRegistry;
use crate::tools::snowflake_schema;

const MAX_TOPIC: usize = 120;

fn type_name(kind: u64) -> Option<&'static str> {
	match kind {
		VOICE => Some("voice"),
		ANNOUNCEMENT => Some("announcement"),
		ANNOUNCEMENT_THREAD => Some("announcement_thread"),
		PUBLIC_THREAD => Some("public_thread"),
		PRIVATE_THREAD => Some("private_thread"),
		STAGE_VOICE => Some("stage_voice"),
		DIRECTORY => Some("directory"),
		FORUM => Some("forum"),
		MEDIA => Some("media"),
		APP => Some("app"),
		_ => None,
	}
}

// Discord shows these below the text channels of their category
fn is_voice_type(kind: u64) -> bool {
	matches!(kind, VOICE | STAGE_VOICE)
}

pub fn register(registry: &mut ToolRegistry<Client>) {
	registry.define(
		"list_channels",
		"List a server's channels and active joined threads, or the user's direct messages.",
		Some(ToolAnnotations {
			read_only_hint: Some(true),
			..Default::default()
		}),
		json!({
			"type": "object",
			"properties": {
				"guildId": snowflake_schema("Server ID; omit to list DMs"),
				"limit": {
					"type": "integer",
					"minimum": 1,
					"maximum": 500,
					"default": 50,
					"description": "Maximum number of DMs to list",
				},
			},
		}),
		|args, client, _| {
			let guild_id = args.opt_snowflake("guildId")?;
			let limit = args.opt_int("limit", 1, 500)?.unwrap_or(50) as usize;
			match guild_id {
				Some(guild_id) => list_guild_channels(client, guild_id),
				None => list_private_channels(client, limit),
			}
		},
	);
}

fn channel_line(channel: &Channel, names: &Names) -> String {
	let mut line = format!("{} ({})", channel_name(channel, names), channel.id);
	if let Some(kind) = type_name(channel.kind) {
		line.push(' ');
		line.push_str(kind);
	}
	if channel.nsfw {
		line.push_str(" [age-restricted]");
	}
	if let Some(topic) = channel.topic.as_deref().filter(|t| !t.is_empty()) {
		line.push_str(": ");
		line.push_str(&one_line(topic, MAX_TOPIC));
	}
	line
}

fn in_sidebar_order(a: &Channel, b: &Channel) -> Ordering {
	u8::from(is_voice_type(a.kind))
		.cmp(&u8::from(is_voice_type(b.kind)))
		.then_with(|| a.position.unwrap_or(0).cmp(&b.position.unwrap_or(0)))
		.then_with(|| compare_snowflakes(&a.id, &b.id))
}

fn list_guild_channels(client: &Client, guild_id: &str) -> Result<String> {
	let guild = require_guild(client, guild_id)?;
	let mut channels = get_visible_channels(client, &guild)?;
	channels.sort_by(in_sidebar_order);
	let names = load_names(client, None, &[], channels.iter(), [])?;

	let ids: HashSet<&str> = channels.iter().map(|c| c.id.as_str()).collect();
	// a channel whose category is hidden shows as uncategorized
	let children_of = |parent_id: Option<&str>| -> Vec<&Channel> {
		channels
			.iter()
			.filter(|c| {
				if c.kind == CATEGORY {
					return false;
				}
				let effective = c.parent_id.as_deref().filter(|p| ids.contains(p));
				effective == parent_id
			})
			.collect()
	};

	let mut lines = vec![String::new()];
	let mut count = 0usize;
	let add_channels = |lines: &mut Vec<String>, count: &mut usize, children: Vec<&Channel>| {
		for channel in children {
			lines.push(format!("  {}", channel_line(channel, &names)));
			*count += 1;
			for thread in children_of(Some(&channel.id)) {
				lines.push(format!("    {}", channel_line(thread, &names)));
			}
		}
	};

	let uncategorized = children_of(None);
	if !uncategorized.is_empty() {
		lines.push(String::new());
		add_channels(&mut lines, &mut count, uncategorized);
	}
	for category in channels.iter().filter(|c| c.kind == CATEGORY) {
		let children = children_of(Some(&category.id));
		if !children.is_empty() {
			lines.push(String::new());
			lines.push(format!(
				"{} ({}):",
				category.name.as_deref().unwrap_or_default(),
				category.id
			));
			add_channels(&mut lines, &mut count, children);
		}
	}

	lines[0] = format!(
		"{} ({}; includes active joined threads)",
		guild.name,
		pluralize(count, "channel")
	);
	Ok(lines.join("\n"))
}

fn list_private_channels(client: &Client, limit: usize) -> Result<String> {
	let channels = get_private_channels(client)?;
	let shown = &channels[..channels.len().min(limit)];
	let names = load_names(client, None, &[], shown.iter(), [])?;

	let mut lines = vec![format!("{}, most recent first:", pluralize(channels.len(), "DM"))];
	for channel in shown {
		let mut line = format!("{} ({})", channel_name(channel, &names), channel.id);
		if channel.kind == DM {
			let recipient = channel.recipient_ids.first().map(String::as_str).unwrap_or("unknown");
			line.push_str(&format!(", user {recipient}"));
		} else {
			line.push_str(&format!(", group of {}", channel.recipient_ids.len() + 1));
		}
		if let Some(last) = channel.last_message_id.as_deref() {
			line.push_str(&format!(
				", last message {}",
				format_date(snowflake_to_timestamp(last)?)
			));
		}
		lines.push(line);
	}
	if channels.len() > limit {
		lines.push(format!("… {} more", channels.len() - limit));
	}
	Ok(lines.join("\n"))
}
