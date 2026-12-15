use serde_json::{Value, json};

use crate::discord::cache::{get_channels, load_names, require_guild};
use crate::discord::client::Client;
use crate::discord::format::{NameContext, channel_name, format_date, format_user};
use crate::discord::snowflake::snowflake_to_timestamp;
use crate::mcp::ToolAnnotations;
use crate::text::pluralize;
use crate::tool::ToolRegistry;
use crate::tools::snowflake_schema;

pub fn register(registry: &mut ToolRegistry<Client>) {
	registry.define(
		"get_guild",
		"Show a server's details and roles.",
		Some(ToolAnnotations {
			read_only_hint: Some(true),
			..Default::default()
		}),
		json!({
			"type": "object",
			"properties": {
				"guildId": snowflake_schema("Server ID"),
			},
			"required": ["guildId"],
		}),
		|args, client, _| {
			let guild_id = args.req_snowflake("guildId")?;
			let guild = require_guild(client, guild_id)?;
			let props = &guild.properties;

			let landmarks: [(&str, Option<&str>); 2] = [
				("rules channel", props.get("rules_channel_id").and_then(Value::as_str)),
				("system channel", props.get("system_channel_id").and_then(Value::as_str)),
			];
			let landmark_ids: Vec<&str> = landmarks.iter().filter_map(|(_, id)| *id).collect();
			let channels = get_channels(client, landmark_ids)?;
			let names = load_names(
				client,
				Some(guild_id),
				&[],
				channels.values(),
				[guild.owner_id.as_str()],
			)?;

			let mut lines = vec![format!("{} ({})", guild.name, guild.id)];
			if let Some(desc) = props
				.get("description")
				.and_then(Value::as_str)
				.filter(|s| !s.is_empty())
			{
				lines.push(desc.to_owned());
			}

			lines.push(format!("created: {}", format_date(snowflake_to_timestamp(&guild.id)?)));
			{
				let owner = names
					.user(&guild.owner_id)
					.map(|u| {
						format_user(
							u,
							&NameContext {
								guild_id: Some(guild_id),
								names: &names,
							},
						)
					})
					.unwrap_or_else(|| guild.owner_id.clone());
				lines.push(format!("owner: {owner}"));
			}
			if let Some(count) = guild.member_count.filter(|&c| c > 0) {
				lines.push(format!("members: {count}"));
			}
			if let Some(tier) = props.get("premium_tier").and_then(Value::as_u64).filter(|&t| t > 0) {
				let subs = props
					.get("premium_subscription_count")
					.and_then(Value::as_u64)
					.unwrap_or(0);
				lines.push(format!("boost level {tier}, {}", pluralize(subs, "boost")));
			}
			if let Some(vanity) = props
				.get("vanity_url_code")
				.and_then(Value::as_str)
				.filter(|s| !s.is_empty())
			{
				lines.push(format!("invite: discord.gg/{vanity}"));
			}
			if let Some(joined) = guild.joined_at {
				lines.push(format!("joined at: {}", format_date(joined)));
			}

			for (label, id) in landmarks {
				if let Some(id) = id
					&& let Some(channel) = channels.get(id)
				{
					lines.push(format!("{label}: {} ({})", channel_name(channel, &names), channel.id));
				}
			}

			let mut roles = guild.roles;
			roles.sort_by_key(|r| std::cmp::Reverse(r.position));
			lines.push(String::new());
			lines.push(format!("{}, highest first:", pluralize(roles.len(), "role")));
			for role in roles {
				let mut flags = Vec::new();
				if role.hoist {
					flags.push("shown separately");
				}
				if role.managed {
					flags.push("managed");
				}
				let suffix = if flags.is_empty() {
					String::new()
				} else {
					format!(" [{}]", flags.join(", "))
				};
				lines.push(format!("{} ({}){suffix}", role.name, role.id));
			}
			Ok(lines.join("\n"))
		},
	);
}
