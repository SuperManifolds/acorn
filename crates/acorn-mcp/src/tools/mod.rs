mod get_guild;
mod get_media;
mod get_messages;
mod get_user;
mod list_channels;
mod list_guilds;
mod list_threads;
mod search_messages;

use serde_json::{Value, json};

use crate::discord::client::Client;
use crate::tool::ToolRegistry;

pub(crate) fn snowflake_schema(description: &str) -> Value {
	json!({
		"type": "string",
		"pattern": "^\\d{1,20}$",
		"description": description,
	})
}

/// creates the registry of all tools that read Discord as a connected account.
pub fn create_discord_tools() -> ToolRegistry<Client> {
	let mut registry = ToolRegistry::new();
	list_guilds::register(&mut registry);
	get_guild::register(&mut registry);
	list_channels::register(&mut registry);
	list_threads::register(&mut registry);
	get_messages::register(&mut registry);
	get_media::register(&mut registry);
	search_messages::register(&mut registry);
	get_user::register(&mut registry);
	registry
}
