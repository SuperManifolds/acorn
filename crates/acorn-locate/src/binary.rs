use std::fs::File;
use std::ops::Range;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use anyhow::{Context, Result};
use memmap2::Mmap;

use crate::arch::{self, Arch};
use crate::format;

pub(crate) struct Segment {
	pub addr: usize,
	pub file: Range<usize>,
	pub executable: bool,
}

/// a parsed 64-bit executable on disk with virtual addresses relative to its load base.
pub struct Binary {
	data: Mmap,
	slice: Range<usize>,
	arch: Arch,
	segments: Vec<Segment>,
	/// sorted `(slot_addr, target_addr)` pairs from relative relocations / fixups
	pointers: Vec<(usize, usize)>,
	/// sorted function start addresses from unwind or function-starts tables
	functions: Vec<usize>,
}

impl Binary {
	/// maps an executable and parses its segments, relocations, and function table.
	///
	/// # Errors
	///
	/// returns an error if the file can't be read or isn't a supported executable with relocations and a function
	/// table.
	pub fn open(path: &Path) -> Result<Self> {
		let file = File::open(path).with_context(|| format!("can't open {}", path.display()))?;
		// SAFETY: updates install a build beside the old one instead of writing over it
		let data = unsafe { Mmap::map(&file) }?;
		let parsed = format::parse(&data)?;
		Ok(Self {
			data,
			slice: parsed.slice,
			arch: parsed.arch,
			segments: parsed.segments,
			pointers: parsed.pointers,
			functions: parsed.functions,
		})
	}

	fn image(&self) -> &[u8] {
		&self.data[self.slice.clone()]
	}

	/// returns `len` bytes starting at virtual address `addr`, if wholly inside a loaded segment.
	pub fn bytes(&self, addr: usize, len: usize) -> Option<&[u8]> {
		segment_bytes(&self.segments, self.image(), addr, len)
	}

	/// reads a little-endian `u64` at `addr` (use [`Self::pointer_at`] for relocated pointers).
	pub fn word(&self, addr: usize) -> Option<u64> {
		Some(u64::from_le_bytes(self.bytes(addr, 8)?.try_into().ok()?))
	}

	/// returns relocated `(slot_addr, target_addr)` pairs, sorted by `slot_addr`.
	pub fn pointers(&self) -> &[(usize, usize)] {
		&self.pointers
	}

	/// returns the relocated target address stored at `addr`.
	pub fn pointer_at(&self, addr: usize) -> Option<usize> {
		pointer_at(&self.pointers, addr)
	}

	/// drops the mmap and returns the sorted relocation table from [`Self::pointers`].
	pub fn into_pointers(self) -> Vec<(usize, usize)> {
		self.pointers
	}

	/// iterates over virtual address ranges of executable segments.
	pub fn code(&self) -> impl Iterator<Item = Range<usize>> {
		self.segments
			.iter()
			.filter(|segment| segment.executable)
			.map(|segment| segment.addr..segment.addr + segment.file.len())
	}

	/// returns the virtual addresses of every occurrence of `needle` in non-executable segments.
	pub fn find(&self, needle: &[u8]) -> Vec<usize> {
		let image = self.image();
		self.segments
			.iter()
			.filter(|segment| !segment.executable)
			.flat_map(|segment| {
				let data = image.get(segment.file.clone()).unwrap_or_default();
				memchr::memmem::find_iter(data, needle).map(|at| segment.addr + at)
			})
			.collect()
	}

	/// returns the start address of the function containing `addr`.
	pub fn function_at(&self, addr: usize) -> Option<usize> {
		let next = self.functions.partition_point(|&start| start <= addr);
		self.functions.get(next.checked_sub(1)?).copied()
	}

	/// returns the address range of the function starting at `start`.
	pub fn function_range(&self, start: usize) -> Option<Range<usize>> {
		let index = self.functions.binary_search(&start).ok()?;
		let code_end = self
			.segments
			.iter()
			.find(|segment| segment.executable && (segment.addr..segment.addr + segment.file.len()).contains(&start))
			.map(|segment| segment.addr + segment.file.len())?;
		let end = self.functions.get(index + 1).copied().unwrap_or(code_end).min(code_end);
		Some(start..end)
	}

	/// returns whether `addr` is a recorded function entry point inside an executable segment.
	pub fn is_function(&self, addr: usize) -> bool {
		self.functions.binary_search(&addr).is_ok()
			&& self
				.segments
				.iter()
				.any(|segment| segment.executable && (segment.addr..segment.addr + segment.file.len()).contains(&addr))
	}

	/// returns whether `vtable` opens with a plausible Rust vtable header (`[drop_in_place, size, align]`).
	pub fn is_vtable_header(&self, vtable: usize) -> bool {
		let (Some(destructor), Some(size), Some(align)) =
			(self.pointer_at(vtable), self.word(vtable + 8), self.word(vtable + 16))
		else {
			return false;
		};
		self.is_function(destructor)
			&& self.pointer_at(vtable + 8).is_none()
			&& self.pointer_at(vtable + 16).is_none()
			&& (1..1 << 16).contains(&size)
			&& matches!(align, 1 | 2 | 4 | 8 | 16 | 32 | 64)
	}

	/// scans `range` for code references resolving to any address in `targets`.
	pub fn references_in(&self, range: Range<usize>, targets: &[usize]) -> Vec<(usize, usize)> {
		let Some(code) = self.bytes(range.start, range.len()) else {
			return Vec::new();
		};
		arch::references_in(self.arch, code, range.start, targets)
	}

	/// scans all executable segments in parallel for code references resolving to `targets`.
	pub fn references(&self, targets: &[usize]) -> Vec<(usize, usize)> {
		const CHUNK: usize = 16 << 20;

		if targets.is_empty() {
			return Vec::new();
		}
		let overlap = arch::overlap(self.arch);
		let chunks: Vec<Range<usize>> = self
			.code()
			.flat_map(|code| {
				let end = code.end;
				code.step_by(CHUNK)
					.map(move |start| start..(start + CHUNK + overlap).min(end))
			})
			.collect();
		let next = AtomicUsize::new(0);
		thread::scope(|scope| {
			let workers: Vec<_> = (0..4)
				.map(|_| {
					scope.spawn(|| {
						let mut found = Vec::new();
						while let Some(chunk) = chunks.get(next.fetch_add(1, Ordering::Relaxed)) {
							found.extend(self.references_in(chunk.clone(), targets));
						}
						found
					})
				})
				.collect();
			workers
				.into_iter()
				.flat_map(|worker| worker.join().unwrap_or_default())
				.collect()
		})
	}
}

/// returns `len` bytes at virtual address `addr` from `image` using `segments`.
pub(crate) fn segment_bytes<'a>(segments: &[Segment], image: &'a [u8], addr: usize, len: usize) -> Option<&'a [u8]> {
	segments.iter().find_map(|segment| {
		let start = segment.file.start + addr.checked_sub(segment.addr)?;
		let end = start.checked_add(len)?;
		(end <= segment.file.end).then(|| image.get(start..end))?
	})
}

/// looks up the relocated target address at `addr` in a sorted table from [`Binary::pointers`].
pub fn pointer_at(pointers: &[(usize, usize)], addr: usize) -> Option<usize> {
	let index = pointers.binary_search_by_key(&addr, |(at, _)| *at).ok()?;
	Some(pointers[index].1)
}
