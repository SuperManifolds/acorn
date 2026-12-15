//! text formatting helpers.

use std::fmt::Display;

/// shortens a string to at most `max` Unicode scalar values, noting how many were cut.
pub fn truncate(s: &str, max: usize) -> String {
	let count = s.chars().count();
	if count <= max {
		return s.to_owned();
	}
	let prefix: String = s.chars().take(max).collect();
	format!("{prefix}… ({} more chars)", count - max)
}

/// collapses whitespace runs (including line breaks) into single spaces and truncates to `max` chars.
pub fn one_line(s: &str, max: usize) -> String {
	let mut flat = String::with_capacity(s.len());
	let mut in_space = false;
	for ch in s.chars() {
		if ch.is_whitespace() {
			if !in_space {
				flat.push(' ');
				in_space = true;
			}
		} else {
			flat.push(ch);
			in_space = false;
		}
	}
	truncate(&flat, max)
}

/// prefixes every line of `s` with `prefix`.
pub fn indent(s: &str, prefix: &str) -> String {
	let mut out = String::with_capacity(s.len() + prefix.len());
	for (i, line) in s.split('\n').enumerate() {
		if i > 0 {
			out.push('\n');
		}
		out.push_str(prefix);
		out.push_str(line);
	}
	out
}

/// formats `count` with `singular`, appending `s` for any count other than 1.
pub fn pluralize<N: Display + TryInto<u64> + Copy>(count: N, singular: &str) -> String {
	pluralize_as(count, singular, &format!("{singular}s"))
}

/// formats `count` with `singular`, or with `plural` for any count other than 1.
pub fn pluralize_as<N: Display + TryInto<u64> + Copy>(count: N, singular: &str, plural: &str) -> String {
	if count.try_into().ok() == Some(1) {
		format!("1 {singular}")
	} else {
		format!("{count} {plural}")
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn truncate_keeps_short_and_cuts_long() {
		assert_eq!(truncate("hello", 5), "hello");
		assert_eq!(truncate("hello world", 5), "hello… (6 more chars)");
		assert_eq!(truncate("a🌰b", 2), "a🌰… (1 more chars)");
	}

	#[test]
	fn one_line_collapses_whitespace() {
		assert_eq!(one_line("a\n\t  b\r\nc", 50), "a b c");
		assert_eq!(one_line("  a  b  ", 50), " a b ");
	}

	#[test]
	fn indent_prefixes_each_line() {
		assert_eq!(indent("one\ntwo", "  "), "  one\n  two");
		assert_eq!(indent("", "  "), "  ");
	}

	#[test]
	fn pluralize_counts() {
		assert_eq!(pluralize(0usize, "server"), "0 servers");
		assert_eq!(pluralize(1usize, "server"), "1 server");
		assert_eq!(pluralize(3usize, "server"), "3 servers");
		assert_eq!(pluralize_as(1usize, "reply", "replies"), "1 reply");
		assert_eq!(pluralize_as(2usize, "reply", "replies"), "2 replies");
	}
}
