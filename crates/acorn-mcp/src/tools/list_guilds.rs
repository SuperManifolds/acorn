use serde_json::json;

use crate::discord::cache::get_guilds;
use crate::discord::client::Client;
use crate::mcp::ToolAnnotations;
use crate::text::pluralize;
use crate::tool::ToolRegistry;

pub fn register(registry: &mut ToolRegistry<Client>) {
	registry.define(
		"list_guilds",
		"List the servers the user is in.",
		Some(ToolAnnotations {
			read_only_hint: Some(true),
			..Default::default()
		}),
		json!({
			"type": "object",
			"properties": {
				"filter": {
					"type": "string",
					"description": "Case-insensitive substring filter on the name",
				},
			},
		}),
		|args, client, _| {
			let needle = args.opt_str("filter")?.map(str::to_lowercase);
			let mut guilds = get_guilds(client)?;
			if let Some(needle) = needle.as_deref()
				&& !needle.is_empty()
			{
				guilds.retain(|g| g.name.to_lowercase().contains(needle));
			}
			guilds.sort_by(|a, b| {
				a.name
					.to_lowercase()
					.cmp(&b.name.to_lowercase())
					.then_with(|| a.name.cmp(&b.name))
			});

			let lines: Vec<String> = guilds
				.iter()
				.map(|g| match g.member_count {
					Some(count) if count > 0 => format!("{} ({}), {}", g.name, g.id, pluralize(count, "member")),
					_ => format!("{} ({})", g.name, g.id),
				})
				.collect();
			Ok(format!("{}:\n{}", pluralize(lines.len(), "server"), lines.join("\n")))
		},
	);
}
