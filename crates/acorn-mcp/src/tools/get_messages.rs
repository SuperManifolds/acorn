use anyhow::bail;
use serde_json::{Value, json};

use crate::discord::api::discord_get;
use crate::discord::cache::{get_channel, get_channel_or_dm, load_author_flags, load_names, require_guild};
use crate::discord::channel_types::is_forum_type;
use crate::discord::client::Client;
use crate::discord::format::{NameContext, channel_name, format_message, is_thread};
use crate::mcp::ToolAnnotations;
use crate::text::pluralize;
use crate::tool::ToolRegistry;
use crate::tools::snowflake_schema;

const PAGE_SIZE: usize = 30;

pub fn register(registry: &mut ToolRegistry<Client>) {
	registry.define(
		"get_messages",
		"Read channel, thread or DM messages.",
		Some(ToolAnnotations {
			read_only_hint: Some(true),
			open_world_hint: Some(true),
			..Default::default()
		}),
		json!({
			"type": "object",
			"properties": {
				"channelId": snowflake_schema("Channel, thread or DM channel ID, or a user ID for the DM with them"),
				"before": snowflake_schema("Return messages before this message ID"),
				"after": snowflake_schema("Return messages after this message ID"),
				"around": snowflake_schema("Return messages around this message ID, including it"),
			},
			"required": ["channelId"],
		}),
		|args, client, _| {
			let requested_id = args.req_snowflake("channelId")?;
			let before = args.opt_snowflake("before")?;
			let after = args.opt_snowflake("after")?;
			let mut around = args.opt_snowflake("around")?;

			let cursor_count =
				usize::from(before.is_some()) + usize::from(after.is_some()) + usize::from(around.is_some());
			if cursor_count > 1 {
				bail!("Pass at most one of before, after and around");
			}

			let channel = get_channel_or_dm(client, requested_id)?;
			let channel_id = channel.as_ref().map_or(requested_id, |c| c.id.as_str());
			let parent = match channel.as_ref().and_then(|c| c.parent_id.as_deref()) {
				Some(parent_id) => get_channel(client, parent_id)?,
				None => None,
			};
			let guild_id = channel.as_ref().and_then(|c| c.guild_id.as_deref());
			let is_post = parent.as_ref().is_some_and(|p| is_forum_type(p.kind));

			if let Some(ch) = &channel
				&& is_forum_type(ch.kind)
			{
				bail!(
					"#{} contains posts; use list_threads, then get_messages on a post",
					ch.name.as_deref().unwrap_or_default()
				);
			}
			// forum and media posts open at the starter message, which shares the post's ID
			if is_post && cursor_count == 0 {
				around = Some(channel_id);
			}

			let mut params = vec![("limit", PAGE_SIZE.to_string())];
			if let Some(v) = before {
				params.push(("before", v.to_owned()));
			}
			if let Some(v) = after {
				params.push(("after", v.to_owned()));
			}
			if let Some(v) = around {
				params.push(("around", v.to_owned()));
			}

			let mut messages: Vec<Value> = discord_get(client, &format!("/channels/{channel_id}/messages"), &params)
				.map_err(|err| match &channel {
					// e.g. a user Phoenix hasn't seen, or a typo
					None => err.context(format!(
						"{channel_id} isn't a channel Discord has loaded; use list_channels"
					)),
					Some(_) => err,
				})?;
			messages.reverse();

			let flags = load_author_flags(client, &messages)?;
			let ctx_channels: Vec<_> = channel.iter().chain(parent.iter()).collect();
			let names = load_names(client, guild_id, &messages, ctx_channels, [])?;

			let mut where_str = match &channel {
				// a user's ID led here, so show the DM's own ID
				Some(ch) if ch.id != requested_id => format!("{} ({channel_id})", channel_name(ch, &names)),
				Some(ch) => channel_name(ch, &names),
				None => format!("channel {channel_id}"),
			};
			if let (Some(p), Some(ch)) = (&parent, &channel)
				&& is_thread(ch)
			{
				let label = if is_post { "post" } else { "thread" };
				where_str.push_str(&format!(" ({label} in {})", channel_name(p, &names)));
			}
			if let Some(gid) = guild_id {
				where_str.push_str(&format!(" in {}", require_guild(client, gid)?.name));
			}

			let mut lines = vec![format!("{where_str}: {}", pluralize(messages.len(), "message"))];
			let name_ctx = NameContext {
				guild_id,
				names: &names,
			};
			for message in &messages {
				let author_id = message
					.get("author")
					.and_then(|a| a.get("id"))
					.and_then(Value::as_str)
					.unwrap_or_default();
				lines.push(String::new());
				lines.push(format_message(message, &name_ctx, flags.get(author_id).copied()));
			}
			if !messages.is_empty() {
				let first_id = messages[0].get("id").and_then(Value::as_str).unwrap_or_default();
				let mut pages = vec![format!("older: before={first_id}")];
				// only cursor-based pages can have newer messages
				if before.is_some() || after.is_some() || around.is_some() {
					let last_id = messages
						.last()
						.and_then(|m| m.get("id"))
						.and_then(Value::as_str)
						.unwrap_or_default();
					pages.push(format!("newer: after={last_id}"));
				}
				lines.push(String::new());
				lines.push(pages.join(" · "));
			}
			Ok(lines.join("\n"))
		},
	);
}
