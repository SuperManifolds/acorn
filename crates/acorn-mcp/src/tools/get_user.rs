use std::collections::HashMap;

use jiff::Timestamp;
use serde_json::{Value, json};

use crate::discord::api::discord_get;
use crate::discord::cache::{Member, get_guilds, get_me, get_member, get_relationships, load_names};
use crate::discord::client::Client;
use crate::discord::format::{NameContext, User, format_date, format_timestamp_str, format_user};
use crate::discord::snowflake::snowflake_to_timestamp;
use crate::mcp::ToolAnnotations;
use crate::text::indent;
use crate::tool::{ToolRegistry, parse_date};
use crate::tools::snowflake_schema;

// omit non-visible relationship types: none, implicit and suggestion
fn relationship_label(kind: u64) -> Option<&'static str> {
	match kind {
		1 => Some("friend"),
		2 => Some("blocked"),
		3 => Some("incoming friend request"),
		4 => Some("outgoing friend request"),
		_ => None,
	}
}

fn premium_tier(kind: u64) -> &'static str {
	match kind {
		1 => "nitro classic",
		2 => "nitro",
		3 => "nitro basic",
		_ => "nitro",
	}
}

fn is_redundant_badge(id: &str) -> bool {
	id == "account_age" || id == "premium" || id.starts_with("premium_tenure_")
}

fn non_empty_str<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
	value.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
}

pub fn register(registry: &mut ToolRegistry<Client>) {
	registry.define(
		"get_user",
		"Look up a user's profile, relationship and mutual servers.",
		Some(ToolAnnotations {
			read_only_hint: Some(true),
			open_world_hint: Some(true),
			..Default::default()
		}),
		json!({
			"type": "object",
			"properties": {
				"userId": snowflake_schema("User ID; omit for the logged-in user"),
				"guildId": snowflake_schema("Guild ID for guild-specific profile information"),
			},
		}),
		|args, client, _| {
			let me = get_me(client)?;
			let requested_id = args.opt_snowflake("userId")?;
			let guild_id = args.opt_snowflake("guildId")?;
			let user_id = requested_id.unwrap_or(&me.id);

			let mut profile_params = vec![
				("type", "modal".into()),
				("with_mutual_guilds", "true".into()),
				("with_mutual_friends", "false".into()),
				("with_mutual_friends_count", "true".into()),
			];
			if let Some(gid) = guild_id {
				profile_params.push(("guild_id", gid.to_owned()));
			}
			let profile_res: anyhow::Result<Value> =
				discord_get(client, &format!("/users/{user_id}/profile"), &profile_params);

			let names = load_names(client, guild_id, &[], [], [user_id])?;
			// a basic user lookup can succeed even when the profile is unavailable
			let user: User = match &profile_res {
				Ok(p) if p.get("user").is_some_and(Value::is_object) => serde_json::from_value(p["user"].clone())?,
				_ => match names.user(user_id) {
					Some(u) => u.clone(),
					None => discord_get(client, &format!("/users/{user_id}"), &[])?,
				},
			};

			let mut lines = vec![format_user(
				&user,
				&NameContext {
					guild_id,
					names: &names,
				},
			)];
			let kind = if user.system {
				"system"
			} else if user.bot {
				"bot"
			} else {
				"user"
			};
			lines.push(format!(
				"{kind}, created {}",
				format_date(snowflake_to_timestamp(&user.id)?)
			));

			match &profile_res {
				Ok(profile) => {
					let pronouns = profile
						.get("guild_member_profile")
						.and_then(|p| non_empty_str(p, "pronouns"))
						.or_else(|| profile.get("user_profile").and_then(|p| non_empty_str(p, "pronouns")));
					let bio = profile
						.get("guild_member_profile")
						.and_then(|p| non_empty_str(p, "bio"))
						.or_else(|| profile.get("user_profile").and_then(|p| non_empty_str(p, "bio")));
					if let Some(pronouns) = pronouns {
						lines.push(format!("pronouns: {pronouns}"));
					}
					if let Some(bio) = bio {
						lines.push(format!("bio:\n{}", indent(bio, "  ")));
					}
					if let Some(since) = non_empty_str(profile, "premium_since") {
						let tier = profile
							.get("premium_type")
							.and_then(Value::as_u64)
							.map(premium_tier)
							.unwrap_or("nitro");
						lines.push(format!("premium: {tier}, since {}", format_timestamp_str(since)));
					}
					let badges: Vec<&str> = profile
						.get("badges")
						.and_then(Value::as_array)
						.into_iter()
						.flatten()
						.filter(|b| !b.get("id").and_then(Value::as_str).is_some_and(is_redundant_badge))
						.filter_map(|b| b.get("description").and_then(Value::as_str))
						.collect();
					if !badges.is_empty() {
						lines.push(format!("badges: {}", badges.join(", ")));
					}
					if let Some(accounts) = profile.get("connected_accounts").and_then(Value::as_array)
						&& !accounts.is_empty()
					{
						lines.push("connections:".into());
						for acc in accounts {
							let acc_type = acc.get("type").and_then(Value::as_str).unwrap_or_default();
							let acc_name = acc.get("name").and_then(Value::as_str).unwrap_or_default();
							let verified = if acc.get("verified").and_then(Value::as_bool) == Some(true) {
								" ✓"
							} else {
								""
							};
							lines.push(format!("  {acc_type}: {acc_name}{verified}"));
						}
					}
				}
				Err(err) => {
					lines.push(format!("profile unavailable ({err:#})"));
				}
			}

			if let Some(rel) = get_relationships(client, [user_id])?.get(user_id) {
				if let Some(label) = relationship_label(rel.kind) {
					let nick = rel
						.nickname
						.as_deref()
						.filter(|s| !s.is_empty())
						.map(|n| format!(", nicknamed {n}"))
						.unwrap_or_default();
					lines.push(format!("relationship: {label}{nick}"));
				}
				if rel.user_ignored {
					lines.push("ignored".into());
				}
			}

			let guilds: HashMap<String, _> = get_guilds(client)?.into_iter().map(|g| (g.id.clone(), g)).collect();
			if let Some(gid) = guild_id {
				let guild = guilds.get(gid);
				let guild_name = guild.map(|g| g.name.as_str()).unwrap_or(gid);
				let profile_member: Option<Member> = profile_res
					.as_ref()
					.ok()
					.and_then(|p| p.get("guild_member"))
					.filter(|v| v.is_object())
					.and_then(|v| serde_json::from_value(v.clone()).ok());
				let member = match profile_member {
					Some(m) => Some(m),
					None => get_member(client, gid, user_id)?,
				};

				if let Some(member) = member {
					let mut roles: Vec<_> = guild
						.map(|g| g.roles.as_slice())
						.unwrap_or(&[])
						.iter()
						.filter(|r| member.roles.iter().any(|id| id == &r.id))
						.collect();
					roles.sort_by_key(|r| std::cmp::Reverse(r.position));
					let role_names: Vec<&str> = roles.into_iter().map(|r| r.name.as_str()).collect();

					lines.push(format!("in {guild_name}:"));
					if let Some(nick) = member.nick.as_deref().filter(|s| !s.is_empty()) {
						lines.push(format!("  nickname: {nick}"));
					}
					lines.push(format!("  joined: {}", format_timestamp_str(&member.joined_at)));
					lines.push(format!(
						"  roles: {}",
						if role_names.is_empty() {
							"none".into()
						} else {
							role_names.join(", ")
						}
					));
					if let Some(timeout) = member.communication_disabled_until.as_deref()
						&& let Some(ts) = parse_date(timeout)
						&& ts > Timestamp::now()
					{
						lines.push(format!("  timed out until {}", format_date(ts)));
					}
				} else {
					lines.push(format!("not a member of {guild_name}, or not loaded"));
				}
			}

			if user_id != me.id
				&& let Ok(profile) = &profile_res
			{
				if let Some(mutual) = profile.get("mutual_guilds").and_then(Value::as_array)
					&& !mutual.is_empty()
				{
					let formatted: Vec<String> = mutual
						.iter()
						.map(|entry| {
							let id = entry.get("id").and_then(Value::as_str).unwrap_or_default();
							let name = guilds.get(id).map(|g| g.name.as_str()).unwrap_or(id);
							match non_empty_str(entry, "nick") {
								Some(nick) => format!("{name} (as {nick})"),
								None => name.to_owned(),
							}
						})
						.collect();
					lines.push(format!(
						"mutual servers ({}): {}",
						formatted.len(),
						formatted.join(", ")
					));
				}
				if let Some(count) = profile
					.get("mutual_friends_count")
					.and_then(Value::as_u64)
					.filter(|&c| c > 0)
				{
					lines.push(format!("mutual friends: {count}"));
				}
			}

			Ok(lines.join("\n"))
		},
	);
}
