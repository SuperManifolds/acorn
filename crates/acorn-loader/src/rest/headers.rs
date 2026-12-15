//! reads and builds `http::HeaderMap` entry vectors and Robin Hood index tables.
//!
//! `http` 1.5 and 1.6 lay out `HeaderMap` fields differently but share the same entry and table formats, so
//! [`super::shape`] locates the entries `Vec` and index table independently.

use bytes::Bytes;

use super::types::{self, BYTES_WORDS};
use crate::memory;

// `http::HeaderMap` Bucket layout, in words
mod entry {
	pub const WORDS: usize = 13;
	// non-zero low byte marks a multi-valued header (linked to extra values)
	pub const LINKS: usize = 0;
	// `Bytes`
	pub const VALUE: usize = 3;
	// custom `Bytes`, or `0` followed by `http`'s standard-header enum discriminant
	pub const NAME: usize = 8;
	pub const HASH: usize = 12;
}

const MOST: usize = 128;
// empty-slot sentinel in `http`'s Robin Hood index table
const NOTHING: u16 = u16::MAX;

#[derive(Clone)]
pub struct Header {
	/// raw Phoenix bucket words; `name` and `value` are spliced back in by [`Self::to_words`]
	words: [usize; entry::WORDS],
	name: Option<Bytes>,
	value: Bytes,
}

/// index-table slot: `[entry_index, name_hash]`.
type Position = [u16; 2];

/// view over a raw `Vec<Bucket>` triple (`[cap, ptr, len]`) in a request or response.
pub struct List<'a>(pub &'a [usize]);

impl List<'_> {
	const CAPACITY: usize = 0;
	const ADDR: usize = 1;
	const LEN: usize = 2;
	pub const WORDS: usize = 3;

	fn entries(&self) -> Option<Vec<usize>> {
		let words = self.0.get(..Self::WORDS)?;
		let len = words[Self::LEN];
		if !(1..=MOST).contains(&len) || !(len..=MOST * 2).contains(&words[Self::CAPACITY]) {
			return None;
		}
		memory::read_words(words[Self::ADDR], len * entry::WORDS)
	}

	/// copies single-valued headers from a request without trusting the memory layout.
	pub fn read(&self) -> Option<Vec<Header>> {
		self.entries()?
			.as_chunks::<{ entry::WORDS }>()
			.0
			.iter()
			.map(Header::read)
			.collect()
	}

	/// returns `(ptr, allocated_byte_capacity)` of the backing `Vec`.
	pub fn allocation(&self) -> (usize, usize) {
		(self.0[Self::ADDR], self.0[Self::CAPACITY] * entry::WORDS * 8)
	}

	/// validates a response header list (multi-valued headers are allowed).
	pub fn is_valid(&self) -> bool {
		self.entries().is_some_and(|entries| {
			entries.as_chunks::<{ entry::WORDS }>().0.iter().all(|entry| {
				types::is_bytes(&entry[entry::VALUE..])
					&& (entry[entry::NAME] == 0 || types::is_bytes(&entry[entry::NAME..]))
			})
		})
	}

	/// drops all `Bytes` values in the list and frees its backing `Vec` allocation.
	///
	/// # Safety
	///
	/// [`Self::is_valid`] must have returned `true` and the caller must exclusively own the list.
	pub unsafe fn free(&self) {
		for entry in self.entries().unwrap_or_default().as_chunks::<{ entry::WORDS }>().0 {
			// SAFETY: validated as `Bytes` and exclusively owned by caller
			unsafe {
				drop(types::take::<Bytes>(&entry[entry::VALUE..]));
				if entry[entry::NAME] != 0 {
					drop(types::take::<Bytes>(&entry[entry::NAME..]));
				}
			}
		}
		// SAFETY: exclusively owned and `types::check` verified Phoenix uses glibc `malloc`
		unsafe { libc::free(self.0[Self::ADDR] as *mut _) };
	}
}

impl Header {
	fn read(words: &[usize; entry::WORDS]) -> Option<Self> {
		if words[entry::LINKS] as u8 != 0 {
			return None;
		}
		let text = |at: usize| {
			let words = &words[at..];
			if !types::is_bytes(words) {
				return None;
			}
			let text = memory::read(words[1], words[2])?;
			text.iter().all(|byte| *byte >= b' ').then(|| Bytes::from(text))
		};
		Some(Self {
			name: if words[entry::NAME] == 0 {
				None
			} else {
				Some(text(entry::NAME)?)
			},
			value: text(entry::VALUE)?,
			words: *words,
		})
	}

	pub fn value(&self) -> &[u8] {
		&self.value
	}

	/// returns a clone of this header with its value replaced.
	pub fn with_value(&self, value: &[u8]) -> Self {
		Self {
			value: Bytes::copy_from_slice(value),
			..self.clone()
		}
	}

	pub fn is_named(&self, name: &str) -> bool {
		self.name.as_deref() == Some(name.as_bytes())
	}

	pub fn has_same_name(&self, other: &Self) -> bool {
		let number = |header: &Self| header.words[entry::NAME + 1] as u8;
		self.name == other.name && (self.name.is_some() || number(self) == number(other))
	}

	const fn hash(&self) -> u16 {
		self.words[entry::HASH] as u16
	}

	/// materializes raw bucket words owning cloned `Bytes` for Phoenix to take over.
	fn to_words(&self) -> [usize; entry::WORDS] {
		let mut words = self.words;
		types::put::<_, BYTES_WORDS>(&mut words[entry::VALUE..], self.value.clone());
		if let Some(name) = &self.name {
			types::put::<_, BYTES_WORDS>(&mut words[entry::NAME..], name.clone());
		}
		words
	}
}

/// builds a Robin Hood index table for `headers` with at least `size` (power of two) slots, matching `http::HeaderMap`.
pub fn make_table(headers: &[Header], mut size: usize) -> Vec<Position> {
	// keep load factor <= 75%
	while headers.len() > size - size / 4 {
		size *= 2;
	}
	let mask = size - 1;
	let mut table = vec![[NOTHING, 0]; size];
	for (index, header) in headers.iter().enumerate() {
		let mut place = header.hash() as usize & mask;
		let mut distance = 0;
		let mut position = [index as u16, header.hash()];
		// Robin Hood insertion: displace any resident with a shorter probe distance, shifting subsequent slots
		loop {
			let [there, hash] = table[place];
			if there == NOTHING || (place.wrapping_sub(hash as usize & mask) & mask) < distance {
				break;
			}
			place = (place + 1) & mask;
			distance += 1;
		}
		while position[0] != NOTHING {
			std::mem::swap(&mut table[place], &mut position);
			place = (place + 1) & mask;
		}
	}
	table
}

/// reads and validates a Robin Hood index table from `[ptr, size]`.
pub fn read_table(words: &[usize]) -> Option<Vec<Position>> {
	let &[addr, size] = words.get(..2)?.as_array()?;
	if !size.is_power_of_two() || !(4..=MOST * 4).contains(&size) {
		return None;
	}
	let table: Vec<_> = memory::read(addr, size * 4)?
		.as_chunks::<4>()
		.0
		.iter()
		.map(|&[a, b, c, d]| [u16::from_ne_bytes([a, b]), u16::from_ne_bytes([c, d])])
		.collect();
	let used = table.iter().filter(|[index, _]| *index != NOTHING).count();
	let valid = table
		.iter()
		.all(|[index, _]| *index == NOTHING || usize::from(*index) < used);
	(used > 0 && valid).then_some(table)
}

/// returns whether `table` matches the Robin Hood table generated for `headers`.
pub fn fits(table: &[Position], headers: &[Header]) -> bool {
	let expected = make_table(headers, table.len());
	expected.len() == table.len()
		&& expected
			.iter()
			.zip(table)
			.all(|(expected, found)| expected == found || (expected[0] == NOTHING && found[0] == NOTHING))
}

/// leaks owned entry and index-table allocations into `list`, returning `[table_ptr, table_size]`.
pub fn write(headers: &[Header], size: usize, list: &mut [usize]) -> [usize; 2] {
	let mut entries: Vec<[usize; entry::WORDS]> = Vec::with_capacity(headers.len());
	entries.extend(headers.iter().map(Header::to_words));
	list[List::CAPACITY] = entries.capacity();
	list[List::LEN] = entries.len();
	list[List::ADDR] = entries.leak().as_ptr() as usize;

	let table = make_table(headers, size).into_boxed_slice();
	let size = table.len();
	[Box::leak(table).as_ptr() as usize, size]
}

#[cfg(test)]
mod tests {
	use super::*;

	fn header(hash: u16) -> Header {
		let mut words = [0; entry::WORDS];
		words[entry::HASH] = hash.into();
		Header {
			words,
			name: None,
			value: Bytes::new(),
		}
	}

	// captured from a real Phoenix request
	#[test]
	fn makes_the_same_table_as_phoenix() {
		let hashes = [
			0x0675, 0x47e3, 0x1a88, 0x2e86, 0x49d6, 0x0a5f, 0x4a95, 0x6c32, 0x120f, 0x2cd4, 0x2220,
		];
		let headers: Vec<_> = hashes.into_iter().map(header).collect();
		let table = make_table(&headers, 16);
		assert_eq!(table[..4], [[8, 0x120f], [10, 0x2220], [7, 0x6c32], [1, 0x47e3]]);
		assert_eq!(
			table[4..10],
			[
				[9, 0x2cd4],
				[0, 0x0675],
				[6, 0x4a95],
				[3, 0x2e86],
				[4, 0x49d6],
				[2, 0x1a88]
			]
		);
		assert!(table[10..15].iter().all(|[index, _]| *index == NOTHING));
		assert_eq!(table[15], [5, 0x0a5f]);
		assert!(fits(&table, &headers));
	}

	#[test]
	fn makes_room_for_more() {
		let headers: Vec<_> = (0..13).map(header).collect();
		assert_eq!(make_table(&headers, 16).len(), 32);
	}
}
