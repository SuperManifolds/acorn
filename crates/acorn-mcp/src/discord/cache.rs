//! reads Phoenix's `cache.sqlite` (tables of `(k, v)` with 20-digit zero-padded snowflake keys and JSON values).

use std::collections::{HashMap, HashSet};

use anyhow::{Result, bail};
use jiff::Timestamp;
use serde::Deserialize;
use serde_json::Value;

use crate::discord::channel_types::DM;
use crate::discord::client::Client;
use crate::discord::format::{Channel, Names, User, is_thread};
use crate::discord::snowflake::compare_snowflakes;

const NO_GUILD: &str = "00000000000000000000";
const BLOCKED: u64 = 2;

const ADMINISTRATOR: u128 = 1 << 3;
const VIEW_CHANNEL: u128 = 1 << 10;
/// the permission to read a channel's earlier messages.
pub const READ_MESSAGE_HISTORY: u128 = 1 << 16;

// SQLite's default caps parameters well above this
const BATCH: usize = 500;
// prefix range for `<key>:` (';' is ':' + 1 in ASCII); avoids LIKE which can't use the primary key
const UNDER: &str = "k >= ? AND k < ?";

fn pad(id: &str) -> String {
	format!("{id:0>20}")
}

fn unpad(key: &str) -> String {
	let trimmed = key.trim_start_matches('0');
	if trimmed.is_empty() { "0".into() } else { trimmed.into() }
}

fn under(key: &str) -> [String; 2] {
	[format!("{key}:"), format!("{key};")]
}

fn select(client: &Client, table: &str, where_clause: &str, args: &[String]) -> Result<Vec<(String, Value)>> {
	let query = format!("SELECT k, CAST(v AS TEXT) AS v FROM {table} WHERE {where_clause}");
	let rows = client.sql_kv(&query, args)?;
	let mut out = Vec::with_capacity(rows.len());
	for (k, v) in rows {
		out.push((k, serde_json::from_str(&v)?));
	}
	Ok(out)
}

fn select_in(
	client: &Client,
	table: &str,
	column: &str,
	keys: impl IntoIterator<Item = String>,
) -> Result<Vec<(String, Value)>> {
	let mut seen = HashSet::new();
	let unique: Vec<String> = keys.into_iter().filter(|k| seen.insert(k.clone())).collect();
	let mut found = Vec::new();
	for batch in unique.chunks(BATCH) {
		let placeholders = vec!["?"; batch.len()].join(",");
		let clause = format!("{column} IN ({placeholders})");
		found.extend(select(client, table, &clause, batch)?);
	}
	Ok(found)
}

fn to_channel(key: &str, value: Value) -> Result<Channel> {
	let mut channel: Channel = serde_json::from_value(value)?;
	let guild_key = key.get(..20).unwrap_or(NO_GUILD);
	channel.guild_id = if guild_key == NO_GUILD {
		None
	} else {
		Some(unpad(guild_key))
	};
	Ok(channel)
}

/// the signed-in user, as the cache has it.
#[derive(Clone, Debug, Deserialize)]
pub struct CurrentUser {
	pub id: String,
	#[serde(default)]
	pub nsfw_allowed: Option<bool>,
}

/// a server, as the cache has it.
#[derive(Clone, Debug)]
pub struct Guild {
	pub id: String,
	pub name: String,
	pub owner_id: String,
	pub member_count: Option<u64>,
	pub joined_at: Option<Timestamp>,
	pub roles: Vec<Role>,
	/// the server object as the API spells it
	pub properties: Value,
}

/// a server's role.
#[derive(Clone, Debug, Deserialize)]
pub struct Role {
	pub id: String,
	pub name: String,
	pub permissions: String,
	#[serde(default)]
	pub position: i64,
	#[serde(default)]
	pub hoist: bool,
	#[serde(default)]
	pub managed: bool,
}

/// a server member, as the cache has it.
#[derive(Clone, Debug, Deserialize)]
pub struct Member {
	#[serde(default)]
	pub user_id: String,
	pub nick: Option<String>,
	#[serde(default)]
	pub roles: Vec<String>,
	pub joined_at: String,
	pub communication_disabled_until: Option<String>,
}

/// the user's relationship with another, as the cache has it.
#[derive(Clone, Debug, Deserialize)]
pub struct Relationship {
	#[serde(rename = "type")]
	pub kind: u64,
	pub nickname: Option<String>,
	/// independent of `kind`, so a friend can be ignored
	#[serde(default)]
	pub user_ignored: bool,
}

/// author relationship flag shown on messages.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AuthorFlag {
	Blocked,
	Ignored,
}

impl AuthorFlag {
	pub fn as_str(self) -> &'static str {
		match self {
			Self::Blocked => "blocked",
			Self::Ignored => "ignored",
		}
	}
}

fn to_guild(key: &str, value: Value) -> Result<Guild> {
	let properties = value.get("properties").cloned().unwrap_or(Value::Null);
	let name = properties
		.get("name")
		.and_then(Value::as_str)
		.unwrap_or_default()
		.to_owned();
	let owner_id = properties
		.get("owner_id")
		.and_then(Value::as_str)
		.unwrap_or_default()
		.to_owned();
	let member_count = value.get("member_count").and_then(Value::as_u64);
	let joined_at = value
		.get("joined_at_ms")
		.and_then(Value::as_i64)
		.filter(|&ms| ms != 0)
		.and_then(|ms| Timestamp::from_millisecond(ms).ok());
	let roles: Vec<Role> = value
		.get("roles")
		.cloned()
		.map(serde_json::from_value)
		.transpose()?
		.unwrap_or_default();
	Ok(Guild {
		id: unpad(key),
		name,
		owner_id,
		member_count,
		joined_at,
		roles,
		properties,
	})
}

/// lists the servers the user is in.
pub fn get_guilds(client: &Client) -> Result<Vec<Guild>> {
	select(client, "guilds", "1", &[])?
		.into_iter()
		.map(|(k, v)| to_guild(&k, v))
		.collect()
}

/// finds a server the user is in, or errors if absent.
pub fn require_guild(client: &Client, id: &str) -> Result<Guild> {
	let mut rows = select(client, "guilds", "k = ?", &[pad(id)])?;
	let Some((k, v)) = rows.pop() else {
		bail!("Unknown server {id}; use list_guilds");
	};
	to_guild(&k, v)
}

/// finds channels by ID.
pub fn get_channels<'a>(client: &Client, ids: impl IntoIterator<Item = &'a str>) -> Result<HashMap<String, Channel>> {
	let mut channels = HashMap::new();
	// channel keys are `<guild_id>:<channel_id>`, so match by the channel ID suffix
	for (k, v) in select_in(client, "channels", "substr(k, 22)", ids.into_iter().map(pad))? {
		let channel = to_channel(&k, v)?;
		channels.insert(channel.id.clone(), channel);
	}
	Ok(channels)
}

/// finds a channel by ID.
pub fn get_channel(client: &Client, id: &str) -> Result<Option<Channel>> {
	Ok(get_channels(client, [id])?.remove(id))
}

fn private_rows(client: &Client) -> Result<Vec<(String, Value)>> {
	select(client, "channels", UNDER, &under(NO_GUILD))
}

/// lists the user's DMs and group DMs, most recently active first.
pub fn get_private_channels(client: &Client) -> Result<Vec<Channel>> {
	let mut channels: Vec<Channel> = private_rows(client)?
		.into_iter()
		.map(|(k, v)| to_channel(&k, v))
		.collect::<Result<_>>()?;
	channels.sort_by(|a, b| {
		let ka = a.last_message_id.as_deref().unwrap_or(&a.id);
		let kb = b.last_message_id.as_deref().unwrap_or(&b.id);
		compare_snowflakes(kb, ka)
	});
	Ok(channels)
}

/// finds a channel by ID, or the DM with a user by their ID; errors for a user with no DM.
pub fn get_channel_or_dm(client: &Client, id: &str) -> Result<Option<Channel>> {
	if let Some(channel) = get_channel(client, id)? {
		return Ok(Some(channel));
	}
	let is_dm_with = |v: &Value| {
		v.get("type").and_then(Value::as_u64) == Some(DM)
			&& v.get("recipient_ids")
				.and_then(Value::as_array)
				.is_some_and(|ids| ids == &[id])
	};
	if let Some((k, v)) = private_rows(client)?.into_iter().find(|(_, v)| is_dm_with(v)) {
		return to_channel(&k, v).map(Some);
	}
	if let Some((_, v)) = select(client, "users", "k = ?", &[pad(id)])?.pop() {
		let user: User = serde_json::from_value(v)?;
		bail!(
			"{id} is the user @{}, who you have no DM with; list_channels lists your DMs",
			user.username
		);
	}
	Ok(None)
}

/// reads who the user is.
pub fn get_me(client: &Client) -> Result<CurrentUser> {
	let mut rows = select(client, "meta", "k = ?", &["me".to_owned()])?;
	let Some((_, v)) = rows.pop() else {
		bail!("Discord isn't logged in");
	};
	Ok(serde_json::from_value(v)?)
}

/// finds a member in the cache.
pub fn get_member(client: &Client, guild_id: &str, user_id: &str) -> Result<Option<Member>> {
	let key = format!("{}:{}", pad(guild_id), pad(user_id));
	let mut rows = select(client, "members", "k = ?", &[key])?;
	rows.pop().map(|(_, v)| Ok(serde_json::from_value(v)?)).transpose()
}

/// permission checker for the signed-in user in one server.
pub struct Permissions {
	guild_id: String,
	me_id: String,
	role_ids: HashSet<String>,
	base: u128,
	has_all: bool,
}

impl Permissions {
	/// returns whether the user has `permission` in `channel` (pass a thread's parent instead of the thread).
	pub fn can(&self, channel: &Channel, permission: u128) -> bool {
		if self.has_all {
			return true;
		}
		let mut perms = self.base;
		let apply = |perms: &mut u128, iter: &mut dyn Iterator<Item = (&str, &str)>| {
			let mut allow = 0u128;
			let mut deny = 0u128;
			for (a, d) in iter {
				allow |= a.parse::<u128>().unwrap_or(0);
				deny |= d.parse::<u128>().unwrap_or(0);
			}
			*perms = (*perms & !deny) | allow;
		};
		let overwrites = &channel.permission_overwrites;
		apply(
			&mut perms,
			&mut overwrites
				.iter()
				.filter(|o| o.id == self.guild_id)
				.map(|o| (o.allow.as_str(), o.deny.as_str())),
		);
		apply(
			&mut perms,
			&mut overwrites
				.iter()
				.filter(|o| o.kind == 0 && o.id != self.guild_id && self.role_ids.contains(&o.id))
				.map(|o| (o.allow.as_str(), o.deny.as_str())),
		);
		apply(
			&mut perms,
			&mut overwrites
				.iter()
				.filter(|o| o.kind == 1 && o.id == self.me_id)
				.map(|o| (o.allow.as_str(), o.deny.as_str())),
		);
		// without VIEW_CHANNEL all other channel permissions are revoked
		(perms & VIEW_CHANNEL) != 0 && (perms & permission) != 0
	}
}

/// prepares permission checks for the signed-in user in `guild`.
pub fn load_permissions(client: &Client, guild: &Guild) -> Result<Permissions> {
	let me = get_me(client)?;
	let member = get_member(client, &guild.id, &me.id)?;
	let mut role_ids = HashSet::new();
	role_ids.insert(guild.id.clone());
	if let Some(member) = member {
		role_ids.extend(member.roles);
	}

	let mut base = 0u128;
	for role in &guild.roles {
		if role_ids.contains(&role.id) {
			base |= role.permissions.parse::<u128>().unwrap_or(0);
		}
	}
	let has_all = guild.owner_id == me.id || (base & ADMINISTRATOR) != 0;
	Ok(Permissions {
		guild_id: guild.id.clone(),
		me_id: me.id,
		role_ids,
		base,
		has_all,
	})
}

/// lists the channels of a server the user can view (unordered).
pub fn get_visible_channels(client: &Client, guild: &Guild) -> Result<Vec<Channel>> {
	let perms = load_permissions(client, guild)?;
	let bounds = under(&pad(&guild.id));
	let channels: Vec<Channel> = select(client, "channels", UNDER, &bounds)?
		.into_iter()
		.map(|(k, v)| to_channel(&k, v))
		.collect::<Result<_>>()?;
	let mut topic_by_id = HashMap::new();
	for (k, v) in select(client, "channel_topics", UNDER, &bounds)? {
		if let Some(id_part) = k.get(21..)
			&& let Some(topic) = v.as_str()
		{
			topic_by_id.insert(unpad(id_part), topic.to_owned());
		}
	}

	let by_id: HashMap<&str, &Channel> = channels.iter().map(|c| (c.id.as_str(), c)).collect();
	let mut visible = Vec::new();
	for channel in &channels {
		let source = if is_thread(channel) {
			channel.parent_id.as_deref().and_then(|pid| by_id.get(pid).copied())
		} else {
			Some(channel)
		};
		if let Some(source) = source
			&& perms.can(source, VIEW_CHANNEL)
		{
			let mut cloned = channel.clone();
			cloned.topic = topic_by_id.get(&channel.id).cloned();
			visible.push(cloned);
		}
	}
	Ok(visible)
}

/// scans serialized message JSON for `<@123>`, `<@!123>`, and `<#123>` references.
fn scan_mentions(json: &str, user_ids: &mut HashSet<String>, channel_ids: &mut HashSet<String>) {
	let bytes = json.as_bytes();
	let mut i = 0;
	while i < bytes.len() {
		if bytes[i] != b'<' {
			i += 1;
			continue;
		}
		let (is_channel, mut j) = if bytes.get(i + 1) == Some(&b'#') {
			(true, i + 2)
		} else if bytes.get(i + 1) == Some(&b'@') {
			if bytes.get(i + 2) == Some(&b'!') {
				(false, i + 3)
			} else {
				(false, i + 2)
			}
		} else {
			i += 1;
			continue;
		};
		let start = j;
		while j < bytes.len() && bytes[j].is_ascii_digit() {
			j += 1;
		}
		if j > start && bytes.get(j) == Some(&b'>') {
			let id = json[start..j].to_owned();
			if is_channel {
				channel_ids.insert(id);
			} else {
				user_ids.insert(id);
			}
			i = j + 1;
		} else {
			i += 1;
		}
	}
}

/// preloads the names `format` looks up synchronously.
pub fn load_names<'a>(
	client: &Client,
	guild_id: Option<&str>,
	messages: &[Value],
	channels: impl IntoIterator<Item = &'a Channel>,
	extra_user_ids: impl IntoIterator<Item = &'a str>,
) -> Result<Names> {
	let mut user_by_id: HashMap<String, User> = HashMap::new();
	let mut channel_by_id: HashMap<String, Channel> = HashMap::new();
	let mut user_ids: HashSet<String> = extra_user_ids.into_iter().map(str::to_owned).collect();
	let mut channel_ids: HashSet<String> = HashSet::new();
	// what messages point to, whose servers `format` names
	let mut ref_channel_ids: HashSet<String> = HashSet::new();
	let mut guild_ids: HashSet<String> = HashSet::new();

	for channel in channels {
		channel_by_id.insert(channel.id.clone(), channel.clone());
	}
	for message in messages {
		if let Some(author) = message
			.get("author")
			.and_then(|v| serde_json::from_value::<User>(v.clone()).ok())
		{
			user_ids.insert(author.id.clone());
			user_by_id.insert(author.id.clone(), author);
		}
		if let Some(mentions) = message.get("mentions").and_then(Value::as_array) {
			for mention in mentions {
				if let Ok(user) = serde_json::from_value::<User>(mention.clone()) {
					user_ids.insert(user.id.clone());
					user_by_id.insert(user.id.clone(), user);
				}
			}
		}
		// scan serialized JSON to also catch mentions inside embeds and forwarded snapshots
		if let Ok(serialized) = serde_json::to_string(message) {
			scan_mentions(&serialized, &mut user_ids, &mut channel_ids);
		}
		// replies to other channels, forwards, and new threads
		if let Some(reference) = message.get("message_reference") {
			if let Some(id) = reference.get("channel_id").and_then(Value::as_str) {
				channel_ids.insert(id.to_owned());
				ref_channel_ids.insert(id.to_owned());
			}
			if let Some(id) = reference.get("guild_id").and_then(Value::as_str) {
				guild_ids.insert(id.to_owned());
			}
		}
	}

	let missing_channels: Vec<&str> = channel_ids
		.iter()
		.filter(|id| !channel_by_id.contains_key(id.as_str()))
		.map(String::as_str)
		.collect();
	for (id, channel) in get_channels(client, missing_channels)? {
		channel_by_id.insert(id, channel);
	}
	for channel in channel_by_id.values() {
		for id in &channel.recipient_ids {
			user_ids.insert(id.clone());
		}
	}
	guild_ids.extend(
		ref_channel_ids
			.iter()
			.filter_map(|id| channel_by_id.get(id)?.guild_id.clone()),
	);
	// only other servers' names are shown
	if let Some(guild_id) = guild_id {
		guild_ids.remove(guild_id);
	}
	let mut guild_names = HashMap::new();
	for (k, v) in select_in(client, "guilds", "k", guild_ids.iter().map(|id| pad(id)))? {
		if let Some(name) = v.pointer("/properties/name").and_then(Value::as_str) {
			guild_names.insert(unpad(&k), name.to_owned());
		}
	}

	let missing_users: Vec<String> = user_ids
		.iter()
		.filter(|id| !user_by_id.contains_key(id.as_str()))
		.map(|id| pad(id))
		.collect();
	for (_, v) in select_in(client, "users", "k", missing_users)? {
		if let Ok(user) = serde_json::from_value::<User>(v) {
			user_by_id.insert(user.id.clone(), user);
		}
	}

	let mut nick_by_id = HashMap::new();
	let mut role_by_id = HashMap::new();
	if let Some(guild_id) = guild_id {
		let keys: Vec<String> = user_ids
			.iter()
			.map(|id| format!("{}:{}", pad(guild_id), pad(id)))
			.collect();
		for (_, v) in select_in(client, "members", "k", keys)? {
			if let Ok(member) = serde_json::from_value::<Member>(v)
				&& let Some(nick) = member.nick
				&& !nick.is_empty()
			{
				nick_by_id.insert(member.user_id, nick);
			}
		}
		for role in require_guild(client, guild_id)?.roles {
			role_by_id.insert(role.id.clone(), role);
		}
	}

	Ok(Names {
		users: user_by_id,
		nicks: nick_by_id,
		roles: role_by_id,
		channels: channel_by_id,
		guilds: guild_names,
	})
}

/// finds the signed-in user's relationships with others.
pub fn get_relationships<'a>(
	client: &Client,
	ids: impl IntoIterator<Item = &'a str>,
) -> Result<HashMap<String, Relationship>> {
	let mut out = HashMap::new();
	for (key, value) in select_in(client, "relationships", "k", ids.into_iter().map(pad))? {
		if let Ok(rel) = serde_json::from_value::<Relationship>(value) {
			out.insert(unpad(&key), rel);
		}
	}
	Ok(out)
}

/// finds which authors the user blocked or ignored.
pub fn load_author_flags(client: &Client, messages: &[Value]) -> Result<HashMap<String, AuthorFlag>> {
	let ids: Vec<&str> = messages
		.iter()
		.filter_map(|m| m.get("author").and_then(|a| a.get("id")).and_then(Value::as_str))
		.collect();
	let relationships = get_relationships(client, ids)?;
	let mut flags = HashMap::new();
	for (id, rel) in relationships {
		if rel.kind == BLOCKED {
			flags.insert(id, AuthorFlag::Blocked);
		} else if rel.user_ignored {
			flags.insert(id, AuthorFlag::Ignored);
		}
	}
	Ok(flags)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn scans_user_and_channel_mentions() {
		let mut users = HashSet::new();
		let mut channels = HashSet::new();
		scan_mentions(
			r#"hi <@123> and <@!456> in <#789> and <@&999>"#,
			&mut users,
			&mut channels,
		);
		assert!(users.contains("123"));
		assert!(users.contains("456"));
		assert!(!users.contains("999"));
		assert!(channels.contains("789"));
	}
}
