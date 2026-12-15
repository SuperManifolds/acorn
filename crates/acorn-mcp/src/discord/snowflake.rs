//! Discord snowflake conversions and ordering.

use std::cmp::Ordering;

use anyhow::{Context, Result};
use jiff::Timestamp;

const DISCORD_EPOCH_MS: i128 = 1_420_070_400_000;

/// reads the creation time encoded in a snowflake.
pub fn snowflake_to_timestamp(id: &str) -> Result<Timestamp> {
	let raw: u64 = id.parse().with_context(|| format!("invalid snowflake {id}"))?;
	let ms = ((raw >> 22) as i64) + (DISCORD_EPOCH_MS as i64);
	Timestamp::from_millisecond(ms).with_context(|| format!("snowflake timestamp out of range: {id}"))
}

/// builds the smallest snowflake created at a time, for use as a search bound.
pub fn timestamp_to_snowflake(ts: Timestamp) -> String {
	let ms = i128::from(ts.as_millisecond());
	((ms - DISCORD_EPOCH_MS) << 22).to_string()
}

/// orders two unpadded snowflakes by creation time.
pub fn compare_snowflakes(a: &str, b: &str) -> Ordering {
	a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn roundtrips_snowflake_time() {
		let ts = Timestamp::from_millisecond(1_700_000_000_000).unwrap();
		let id = timestamp_to_snowflake(ts);
		assert_eq!(snowflake_to_timestamp(&id).unwrap(), ts);
	}

	#[test]
	fn compares_snowflakes_numerically() {
		assert_eq!(compare_snowflakes("99", "100"), Ordering::Less);
		assert_eq!(compare_snowflakes("100", "100"), Ordering::Equal);
		assert_eq!(compare_snowflakes("200", "100"), Ordering::Greater);
	}
}
