use std::collections::HashMap;

use anyhow::{Result, bail};
use serde_json::{Value, json};

use crate::discord::api::discord_get;
use crate::discord::cache::{READ_MESSAGE_HISTORY, get_channel, load_names, load_permissions, require_guild};
use crate::discord::channel_types::{ANNOUNCEMENT, FORUM, MEDIA, PRIVATE_THREAD, TEXT, is_forum_type};
use crate::discord::client::Client;
use crate::discord::format::{Channel, NameContext, Names, User, channel_name, format_date, format_user};
use crate::discord::snowflake::snowflake_to_timestamp;
use crate::mcp::ToolAnnotations;
use crate::text::{pluralize, pluralize_as};
use crate::tool::ToolRegistry;
use crate::tools::snowflake_schema;

// the thread browser's page size
const PAGE_SIZE: i64 = 25;

fn is_thread_parent_type(kind: u64) -> bool {
	matches!(kind, TEXT | ANNOUNCEMENT | FORUM | MEDIA)
}

pub fn register(registry: &mut ToolRegistry<Client>) {
	registry.define(
		"list_threads",
		"List channel threads or forum and media posts.",
		Some(ToolAnnotations {
			read_only_hint: Some(true),
			open_world_hint: Some(true),
			..Default::default()
		}),
		json!({
			"type": "object",
			"properties": {
				"channelId": snowflake_schema("Text, announcement, forum or media channel ID"),
				"archived": {
					"type": "boolean",
					"default": false,
					"description": "List archived threads instead of active ones",
				},
				"page": {
					"type": "integer",
					"minimum": 1,
					"maximum": 400,
					"default": 1,
				},
			},
			"required": ["channelId"],
		}),
		|args, client, _| {
			let channel_id = args.req_snowflake("channelId")?;
			let archived = args.opt_bool("archived")?.unwrap_or(false);
			let page = args.opt_int("page", 1, 400)?.unwrap_or(1);

			let channel = get_channel(client, channel_id)?;
			let Some(channel) = channel.filter(|c| c.guild_id.is_some() && is_thread_parent_type(c.kind)) else {
				bail!("{channel_id} isn't a server channel that can have threads; use list_channels");
			};
			let guild_id = channel.guild_id.as_deref().unwrap();

			let perms = load_permissions(client, &require_guild(client, guild_id)?)?;
			if !perms.can(&channel, READ_MESSAGE_HISTORY) {
				bail!(
					"Missing the read message history permission in #{}",
					channel.name.as_deref().unwrap_or_default()
				);
			}

			let body: Value = discord_get(
				client,
				&format!("/channels/{channel_id}/threads/search"),
				&[
					("archived", archived.to_string()),
					("sort_by", "last_message_time".into()),
					("sort_order", "desc".into()),
					("limit", PAGE_SIZE.to_string()),
					("tag_setting", "match_some".into()),
					("offset", ((page - 1) * PAGE_SIZE).to_string()),
				],
			)?;
			let threads = body
				.get("threads")
				.and_then(Value::as_array)
				.map(Vec::as_slice)
				.unwrap_or(&[]);

			let owner_ids: Vec<&str> = threads
				.iter()
				.filter_map(|t| t.get("owner_id").and_then(Value::as_str))
				.collect();
			let names = load_names(client, Some(guild_id), &[], [&channel], owner_ids)?;
			let tag_names: HashMap<&str, &str> = channel
				.available_tags
				.iter()
				.map(|t| (t.id.as_str(), t.name.as_str()))
				.collect();

			let kind_label = if archived { "archived" } else { "active" };
			let mut lines = vec![format!(
				"{}, {kind_label} threads, page {page}:",
				channel_name(&channel, &names)
			)];
			for thread in threads {
				lines.push(thread_line(thread, &channel, &names, &tag_names)?);
			}
			if threads.is_empty() {
				lines.push("none".into());
			}
			if body.get("has_more").and_then(Value::as_bool) == Some(true) {
				lines.push(String::new());
				lines.push(format!("next page: page={}", page + 1));
			}
			Ok(lines.join("\n"))
		},
	);
}

fn thread_line(thread: &Value, parent: &Channel, names: &Names, tag_names: &HashMap<&str, &str>) -> Result<String> {
	let id = thread.get("id").and_then(Value::as_str).unwrap_or_default();
	let name = thread.get("name").and_then(Value::as_str).unwrap_or_default();
	let guild_id = parent.guild_id.as_deref().unwrap_or_default();

	let mut details = Vec::new();
	if let Some(count) = thread.get("message_count").and_then(Value::as_u64) {
		// the count leaves out a post's opening message
		details.push(if is_forum_type(parent.kind) {
			pluralize_as(count, "reply", "replies")
		} else {
			pluralize(count, "message")
		});
	}
	let last_id = thread.get("last_message_id").and_then(Value::as_str).unwrap_or(id);
	details.push(format!(
		"last activity {}",
		format_date(snowflake_to_timestamp(last_id)?)
	));

	{
		let owner_id = thread.get("owner_id").and_then(Value::as_str).unwrap_or_default();
		let embedded_owner: Option<User> = thread
			.get("owner")
			.and_then(|o| o.get("user"))
			.and_then(|u| serde_json::from_value(u.clone()).ok());
		let owner = names.user(owner_id).or(embedded_owner.as_ref());
		let started = match owner {
			Some(user) => format_user(
				user,
				&NameContext {
					guild_id: Some(guild_id),
					names,
				},
			),
			None => owner_id.to_owned(),
		};
		details.push(format!("started by {started}"));
	}

	let mut flags = Vec::new();
	if thread
		.get("thread_metadata")
		.and_then(|m| m.get("locked"))
		.and_then(Value::as_bool)
		== Some(true)
	{
		flags.push("locked".to_owned());
	}
	if thread.get("type").and_then(Value::as_u64) == Some(PRIVATE_THREAD) {
		flags.push("private".to_owned());
	}
	if let Some(applied) = thread.get("applied_tags").and_then(Value::as_array) {
		for tag_id in applied.iter().filter_map(Value::as_str) {
			let label = tag_names.get(tag_id).copied().unwrap_or(tag_id);
			flags.push(format!("tag: {label}"));
		}
	}

	let mut line = format!("#{name} ({id}), {}", details.join(", "));
	if !flags.is_empty() {
		line.push_str(&format!(" [{}]", flags.join(", ")));
	}
	Ok(line)
}
