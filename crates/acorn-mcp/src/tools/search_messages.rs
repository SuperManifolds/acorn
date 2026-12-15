use std::collections::HashMap;

use anyhow::{Result, bail};
use serde_json::{Value, json};

use crate::discord::api::discord_search;
use crate::discord::cache::{get_channel_or_dm, get_channels, get_me, load_author_flags, load_names, require_guild};
use crate::discord::client::Client;
use crate::discord::format::{NameContext, channel_name, format_message};
use crate::discord::snowflake::timestamp_to_snowflake;
use crate::mcp::ToolAnnotations;
use crate::text::pluralize;
use crate::tool::ToolRegistry;
use crate::tools::snowflake_schema;

// fixed by the API
const PAGE_SIZE: i64 = 25;
// the API rejects offsets past 9975
const MAX_PAGE: i64 = 400;

const HAS_VALUES: &[&str] = &[
	"link", "embed", "file", "image", "video", "sound", "sticker", "poll", "snapshot",
];
const AUTHOR_TYPES: &[&str] = &["user", "bot", "webhook"];
const SORT_VALUES: &[&str] = &["newest", "oldest", "relevance"];

struct SearchScope {
	path: String,
	guild_id: Option<String>,
	channel_id: Option<String>,
}

pub fn register(registry: &mut ToolRegistry<Client>) {
	registry.define(
		"search_messages",
		"Search messages in a server, channel, thread or DM.",
		Some(ToolAnnotations {
			read_only_hint: Some(true),
			open_world_hint: Some(true),
			..Default::default()
		}),
		json!({
			"type": "object",
			"properties": {
				"guildId": snowflake_schema("Server to search"),
				"channelId": snowflake_schema("Channel, thread or DM to search, or a user ID for the DM with them; narrows a server search"),
				"content": {
					"type": "string",
					"description": "Words to match in the message text",
				},
				"authorIds": {
					"type": "array",
					"items": snowflake_schema("from: user ID"),
				},
				"mentions": {
					"type": "array",
					"items": snowflake_schema("mentions: user ID"),
				},
				"has": {
					"type": "array",
					"items": { "type": "string", "enum": HAS_VALUES },
					"description": "has: kinds of content; snapshot means a forwarded message",
				},
				"authorType": {
					"type": "string",
					"enum": AUTHOR_TYPES,
				},
				"pinned": { "type": "boolean" },
				"before": {
					"type": "string",
					"description": "Only messages sent before this date",
				},
				"after": {
					"type": "string",
					"description": "Only messages sent after this date",
				},
				"sort": {
					"type": "string",
					"enum": SORT_VALUES,
					"default": "newest",
				},
				"page": {
					"type": "integer",
					"minimum": 1,
					"maximum": MAX_PAGE,
					"default": 1,
				},
			},
		}),
		|args, client, _| {
			let guild_id = args.opt_snowflake("guildId")?;
			let channel_id = args.opt_snowflake("channelId")?;
			if guild_id.is_none() && channel_id.is_none() {
				bail!("Invalid arguments: Pass guildId or channelId");
			}

			let content = args.opt_str("content")?;
			let author_ids = args.opt_snowflake_array("authorIds")?;
			let mentions = args.opt_snowflake_array("mentions")?;
			let has = args.opt_picklist_array("has", HAS_VALUES)?;
			let author_type = args.opt_picklist("authorType", AUTHOR_TYPES)?;
			let pinned = args.opt_bool("pinned")?;
			let before = args.opt_date("before")?;
			let after = args.opt_date("after")?;
			let sort = args.opt_picklist("sort", SORT_VALUES)?.unwrap_or("newest");
			let page = args.opt_int("page", 1, MAX_PAGE)?.unwrap_or(1);

			let scope = resolve_scope(client, guild_id, channel_id)?;
			let offset = (page - 1) * PAGE_SIZE;

			let mut params: Vec<(&str, String)> = Vec::new();
			if let Some(ids) = author_ids {
				for id in ids {
					params.push(("author_id", id.to_owned()));
				}
			}
			if let Some(v) = author_type {
				params.push(("author_type", v.to_owned()));
			}
			if let Some(cid) = &scope.channel_id {
				params.push(("channel_id", cid.clone()));
			}
			if let Some(v) = content {
				params.push(("content", v.to_owned()));
			}
			if let Some(items) = has {
				for item in items {
					params.push(("has", item.to_owned()));
				}
			}
			if let Some(ts) = before {
				params.push(("max_id", timestamp_to_snowflake(ts)));
			}
			if let Some(ids) = mentions {
				for id in ids {
					params.push(("mentions", id.to_owned()));
				}
			}
			if let Some(ts) = after {
				params.push(("min_id", timestamp_to_snowflake(ts)));
			}
			if let Some(v) = pinned {
				params.push(("pinned", v.to_string()));
			}
			params.push((
				"sort_by",
				if sort == "relevance" { "relevance" } else { "timestamp" }.into(),
			));
			params.push(("sort_order", if sort == "oldest" { "asc" } else { "desc" }.into()));
			params.push(("offset", offset.to_string()));
			if scope.guild_id.is_some() {
				// the UI sets this after its age gate; the API separately enforces account restrictions
				let include_nsfw = get_me(client)?.nsfw_allowed.unwrap_or(true);
				params.push(("include_nsfw", include_nsfw.to_string()));
			}

			let body = discord_search(client, &scope.path, &params)?;
			let hits: Vec<Value> = body
				.get("messages")
				.and_then(Value::as_array)
				.into_iter()
				.flatten()
				.filter_map(|group| {
					let arr = group.as_array()?;
					arr.iter()
						.find(|m| m.get("hit").and_then(Value::as_bool) == Some(true))
						.or_else(|| arr.first())
						.cloned()
				})
				.collect();

			let total_results = body.get("total_results").and_then(Value::as_u64).unwrap_or(0);
			if hits.is_empty() && total_results > 0 && offset as u64 >= total_results {
				let last_page = total_results.div_ceil(PAGE_SIZE as u64).min(MAX_PAGE as u64);
				bail!(
					"Page {page} is past the last page of {}; the last page is {last_page}",
					pluralize(total_results, "result")
				);
			}

			let flags = load_author_flags(client, &hits)?;
			let hit_channel_ids: Vec<&str> = hits
				.iter()
				.filter_map(|m| m.get("channel_id").and_then(Value::as_str))
				.collect();
			let channels = get_channels(client, hit_channel_ids)?;
			let names = load_names(client, scope.guild_id.as_deref(), &hits, channels.values(), [])?;

			// threads found by search may not be cached
			let mut thread_names: HashMap<&str, &str> = HashMap::new();
			if let Some(threads) = body.get("threads").and_then(Value::as_array) {
				for thread in threads {
					if let (Some(id), Some(name)) = (
						thread.get("id").and_then(Value::as_str),
						thread.get("name").and_then(Value::as_str),
					) {
						thread_names.insert(id, name);
					}
				}
			}

			let shown = if hits.is_empty() {
				String::new()
			} else {
				format!(", showing {}-{}", offset + 1, offset + hits.len() as i64)
			};
			let mut lines = vec![format!("{}{shown}", pluralize(total_results, "result"))];
			if body.get("doing_deep_historical_index").and_then(Value::as_bool) == Some(true) {
				lines.push("Discord is still indexing older messages; results may be incomplete".into());
			}

			let name_ctx = NameContext {
				guild_id: scope.guild_id.as_deref(),
				names: &names,
			};
			let mut last_channel_id: Option<&str> = None;
			for hit in &hits {
				lines.push(String::new());
				let cid = hit.get("channel_id").and_then(Value::as_str).unwrap_or_default();
				if last_channel_id != Some(cid) {
					last_channel_id = Some(cid);
					let name = if let Some(ch) = channels.get(cid) {
						channel_name(ch, &names)
					} else if let Some(tname) = thread_names.get(cid) {
						format!("#{tname}")
					} else {
						"unknown channel".into()
					};
					lines.push(format!("in {name} ({cid}):"));
				}
				let author_id = hit
					.get("author")
					.and_then(|a| a.get("id"))
					.and_then(Value::as_str)
					.unwrap_or_default();
				lines.push(format_message(hit, &name_ctx, flags.get(author_id).copied()));
			}

			if (offset as u64) + (hits.len() as u64) < total_results {
				lines.push(String::new());
				lines.push(if page < MAX_PAGE {
					format!("next page: page={}", page + 1)
				} else {
					"end of pagination".into()
				});
			}
			Ok(lines.join("\n"))
		},
	);
}

fn resolve_scope(client: &Client, guild_id: Option<&str>, channel_id: Option<&str>) -> Result<SearchScope> {
	let Some(channel_id) = channel_id else {
		let guild_id = guild_id.unwrap();
		require_guild(client, guild_id)?;
		return Ok(SearchScope {
			path: format!("/guilds/{guild_id}/messages/search"),
			guild_id: Some(guild_id.to_owned()),
			channel_id: None,
		});
	};

	let Some(channel) = get_channel_or_dm(client, channel_id)? else {
		bail!("Unknown channel {channel_id}; use list_channels");
	};
	if let Some(gid) = guild_id
		&& channel.guild_id.as_deref() != Some(gid)
	{
		bail!("Channel {channel_id} isn't in server {gid}");
	}
	let Some(ch_guild_id) = channel.guild_id else {
		return Ok(SearchScope {
			path: format!("/channels/{}/messages/search", channel.id),
			guild_id: None,
			channel_id: None,
		});
	};
	// Discord searches server channels through the server, as with `in:#channel`
	Ok(SearchScope {
		path: format!("/guilds/{ch_guild_id}/messages/search"),
		guild_id: Some(ch_guild_id),
		channel_id: Some(channel.id),
	})
}
