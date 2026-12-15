//! tool registry and argument validation helpers.

use std::collections::HashMap;

use anyhow::{Result, bail};
use jiff::{Timestamp, civil, tz::Offset};
use serde_json::{Map, Value};

use crate::mcp::{CallToolResult, CancelToken, ToolAnnotations, ToolInfo, error_result, text_result};

/// what a tool handler returns; strings become a single text block.
pub enum ToolOutput {
	Text(String),
	Result(CallToolResult),
}

impl From<String> for ToolOutput {
	fn from(text: String) -> Self {
		Self::Text(text)
	}
}

impl From<CallToolResult> for ToolOutput {
	fn from(result: CallToolResult) -> Self {
		Self::Result(result)
	}
}

type Handler<C> = Box<dyn Fn(Args<'_>, &C, &CancelToken) -> Result<ToolOutput> + Send + Sync>;

struct Entry<C> {
	info: ToolInfo,
	handler: Handler<C>,
}

/// holds tools and dispatches calls to them with a context of type `C`.
pub struct ToolRegistry<C = ()> {
	order: Vec<String>,
	tools: HashMap<String, Entry<C>>,
}

impl<C> Default for ToolRegistry<C> {
	fn default() -> Self {
		Self::new()
	}
}

impl<C> ToolRegistry<C> {
	pub fn new() -> Self {
		Self {
			order: Vec::new(),
			tools: HashMap::new(),
		}
	}

	/// registers a tool. panics if a tool with the same name was already registered.
	pub fn define<O, F>(
		&mut self,
		name: impl Into<String>,
		description: impl Into<String>,
		annotations: Option<ToolAnnotations>,
		input_schema: Value,
		handler: F,
	) where
		O: Into<ToolOutput>,
		F: Fn(Args<'_>, &C, &CancelToken) -> Result<O> + Send + Sync + 'static,
	{
		let name = name.into();
		assert!(!self.tools.contains_key(&name), "Duplicate tool {name}");
		self.order.push(name.clone());
		self.tools.insert(
			name.clone(),
			Entry {
				info: ToolInfo {
					name,
					description: description.into(),
					input_schema,
					annotations,
				},
				handler: Box::new(move |args, ctx, cancel| handler(args, ctx, cancel).map(Into::into)),
			},
		);
	}

	pub fn has(&self, name: &str) -> bool {
		self.tools.contains_key(name)
	}

	pub fn list(&self) -> Vec<ToolInfo> {
		self.order
			.iter()
			.filter_map(|name| self.tools.get(name).map(|entry| entry.info.clone()))
			.collect()
	}

	pub fn call(&self, name: &str, args: &Map<String, Value>, context: &C, cancel: &CancelToken) -> CallToolResult {
		let Some(entry) = self.tools.get(name) else {
			return error_result(format!("Unknown tool: {name}"));
		};
		match (entry.handler)(Args(args), context, cancel) {
			Ok(ToolOutput::Text(text)) => text_result(text),
			Ok(ToolOutput::Result(result)) => result,
			Err(err) => error_result(format!("{err:#}")),
		}
	}
}

/// validates raw JSON object arguments passed to a tool.
#[derive(Clone, Copy)]
pub struct Args<'a>(&'a Map<String, Value>);

impl<'a> Args<'a> {
	pub fn opt_str(&self, key: &str) -> Result<Option<&'a str>> {
		match self.0.get(key) {
			None | Some(Value::Null) => Ok(None),
			Some(Value::String(s)) => Ok(Some(s.as_str())),
			Some(_) => bail!("Invalid arguments: {key} must be a string"),
		}
	}

	pub fn req_snowflake(&self, key: &str) -> Result<&'a str> {
		let Some(s) = self.opt_str(key)? else {
			bail!("Invalid arguments: missing {key}");
		};
		validate_snowflake(key, s)?;
		Ok(s)
	}

	pub fn opt_snowflake(&self, key: &str) -> Result<Option<&'a str>> {
		let Some(s) = self.opt_str(key)? else {
			return Ok(None);
		};
		validate_snowflake(key, s)?;
		Ok(Some(s))
	}

	pub fn opt_bool(&self, key: &str) -> Result<Option<bool>> {
		match self.0.get(key) {
			None | Some(Value::Null) => Ok(None),
			Some(Value::Bool(b)) => Ok(Some(*b)),
			Some(_) => bail!("Invalid arguments: {key} must be a boolean"),
		}
	}

	pub fn opt_int(&self, key: &str, min: i64, max: i64) -> Result<Option<i64>> {
		let value = match self.0.get(key) {
			None | Some(Value::Null) => return Ok(None),
			Some(Value::Number(n)) => {
				if let Some(i) = n.as_i64() {
					i
				} else if let Some(f) = n.as_f64()
					&& f.fract() == 0.0
					&& f >= i64::MIN as f64
					&& f <= i64::MAX as f64
				{
					f as i64
				} else {
					bail!("Invalid arguments: {key} must be an integer");
				}
			}
			Some(_) => bail!("Invalid arguments: {key} must be an integer"),
		};
		if value < min || value > max {
			bail!("Invalid arguments: {key} must be between {min} and {max}");
		}
		Ok(Some(value))
	}

	pub fn opt_picklist(&self, key: &str, allowed: &[&'static str]) -> Result<Option<&'static str>> {
		let Some(s) = self.opt_str(key)? else {
			return Ok(None);
		};
		for &choice in allowed {
			if s == choice {
				return Ok(Some(choice));
			}
		}
		bail!("Invalid arguments: {key} must be one of {}", allowed.join(", "));
	}

	pub fn opt_snowflake_array(&self, key: &str) -> Result<Option<Vec<&'a str>>> {
		let Some(items) = self.opt_array(key)? else {
			return Ok(None);
		};
		let mut out = Vec::with_capacity(items.len());
		for item in items {
			let Some(s) = item.as_str() else {
				bail!("Invalid arguments: {key} entries must be strings");
			};
			validate_snowflake(key, s)?;
			out.push(s);
		}
		Ok(Some(out))
	}

	pub fn opt_picklist_array(&self, key: &str, allowed: &[&'static str]) -> Result<Option<Vec<&'static str>>> {
		let Some(items) = self.opt_array(key)? else {
			return Ok(None);
		};
		let mut out = Vec::with_capacity(items.len());
		for item in items {
			let Some(s) = item.as_str() else {
				bail!("Invalid arguments: {key} entries must be strings");
			};
			let Some(&choice) = allowed.iter().find(|&&c| c == s) else {
				bail!("Invalid arguments: {key} entries must be one of {}", allowed.join(", "));
			};
			out.push(choice);
		}
		Ok(Some(out))
	}

	pub fn opt_date(&self, key: &str) -> Result<Option<Timestamp>> {
		let Some(s) = self.opt_str(key)? else {
			return Ok(None);
		};
		parse_date(s).map(Some).ok_or_else(|| {
			anyhow::anyhow!("Invalid arguments: {key}: Expected a date, e.g. 2026-01-31 or 2026-01-31T12:00:00Z")
		})
	}

	fn opt_array(&self, key: &str) -> Result<Option<&'a [Value]>> {
		match self.0.get(key) {
			None | Some(Value::Null) => Ok(None),
			Some(Value::Array(items)) => Ok(Some(items.as_slice())),
			Some(_) => bail!("Invalid arguments: {key} must be an array"),
		}
	}
}

fn validate_snowflake(key: &str, value: &str) -> Result<()> {
	if value.is_empty() || value.len() > 20 || !value.bytes().all(|b| b.is_ascii_digit()) {
		bail!("Invalid arguments: {key}: Expected a numeric Discord ID");
	}
	Ok(())
}

/// parses an ISO-8601 timestamp or calendar date (as UTC midnight) into a `Timestamp`.
pub fn parse_date(s: &str) -> Option<Timestamp> {
	let s = s.trim();
	if let Ok(ts) = s.parse::<Timestamp>() {
		return Some(ts);
	}
	if let Ok(dt) = s.parse::<civil::DateTime>() {
		return Offset::UTC.to_timestamp(dt).ok();
	}
	if let Ok(date) = s.parse::<civil::Date>() {
		return Offset::UTC.to_timestamp(date.at(0, 0, 0, 0)).ok();
	}
	None
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn parses_dates_and_timestamps() {
		assert_eq!(parse_date("2026-01-31").unwrap().as_second(), 1769817600);
		assert_eq!(parse_date("2026-01-31T12:00:00Z").unwrap().as_second(), 1769860800);
		assert_eq!(parse_date("2026-01-31T12:00:00+02:00").unwrap().as_second(), 1769853600);
		assert!(parse_date("not-a-date").is_none());
	}

	#[test]
	fn validates_snowflakes() {
		assert!(validate_snowflake("id", "123456789012345678").is_ok());
		assert!(validate_snowflake("id", "").is_err());
		assert!(validate_snowflake("id", "abc").is_err());
		assert!(validate_snowflake("id", "123456789012345678901").is_err());
	}
}
