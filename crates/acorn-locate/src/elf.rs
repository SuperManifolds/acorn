use std::fs::File;
use std::ops::Range;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use anyhow::{Context, Result, bail, ensure};
use memmap2::Mmap;

const PT_LOAD: u32 = 1;
const PT_DYNAMIC: u32 = 2;
const PT_GNU_EH_FRAME: u32 = 0x6474_e550;
const PF_X: u32 = 1;
const DT_RELA: u64 = 7;
const DT_RELASZ: u64 = 8;
const R_X86_64_RELATIVE: u64 = 8;
const EM_X86_64: u16 = 62;

struct Segment {
	addr: usize,
	file: Range<usize>,
	executable: bool,
}

/// an x86-64 PIE ELF executable with virtual addresses relative to its load base.
pub struct Elf {
	data: Mmap,
	segments: Vec<Segment>,
	/// sorted `(slot_addr, target_addr)` pairs from `R_X86_64_RELATIVE` relocations
	pointers: Vec<(usize, usize)>,
	functions: Vec<usize>,
}

impl Elf {
	/// maps an x86-64 PIE executable and parses its segments, relocations, and unwind table.
	///
	/// # Errors
	///
	/// returns an error if the file can't be read or isn't an x86-64 ELF with relocations and an unwind table.
	pub fn open(path: &Path) -> Result<Self> {
		let file = File::open(path).with_context(|| format!("can't open {}", path.display()))?;
		// SAFETY: updates install a build beside the old one instead of writing over it
		let data = unsafe { Mmap::map(&file) }?;
		ensure!(
			data.starts_with(b"\x7fELF\x02\x01"),
			"not a 64-bit little-endian ELF file"
		);
		ensure!(u16_at(&data, 18) == Some(EM_X86_64), "not an x86-64 executable");

		let mut elf = Self {
			data,
			segments: Vec::new(),
			pointers: Vec::new(),
			functions: Vec::new(),
		};
		let (dynamic, unwind) = elf.read_segments().context("bad program headers")?;
		elf.pointers = elf.read_pointers(dynamic).context("bad relocations")?;
		elf.functions = elf.read_functions(unwind).context("bad unwind table")?;
		Ok(elf)
	}

	/// parses program headers and returns the `PT_DYNAMIC` range and `PT_GNU_EH_FRAME` address.
	fn read_segments(&mut self) -> Result<(Range<usize>, usize)> {
		// ELF64 header: e_phoff at 32, e_phnum at 56; each Elf64_Phdr is 56 bytes
		let table = self.file_word(32).context("truncated")?;
		let count = u16_at(&self.data, 56).context("truncated")?;
		let (mut dynamic, mut unwind) = (None, None);
		for index in 0..usize::from(count) {
			let at = table + index * 56;
			let kind = u32_at(&self.data, at).context("truncated")?;
			let flags = u32_at(&self.data, at + 4).context("truncated")?;
			let [offset, addr, _, file_size] =
				[8, 16, 24, 32].map(|field| self.file_word(at + field).unwrap_or_default());
			match kind {
				PT_LOAD => self.segments.push(Segment {
					addr,
					file: offset..offset + file_size,
					executable: flags & PF_X != 0,
				}),
				PT_DYNAMIC => dynamic = Some(addr..addr + file_size),
				PT_GNU_EH_FRAME => unwind = Some(addr),
				_ => {}
			}
		}
		Ok((
			dynamic.context("no dynamic section")?,
			unwind.context("no unwind table")?,
		))
	}

	/// parses `R_X86_64_RELATIVE` entries from `DT_RELA`, sorted by slot address.
	fn read_pointers(&self, dynamic: Range<usize>) -> Result<Vec<(usize, usize)>> {
		let tag = |wanted: u64| {
			dynamic
				.clone()
				.step_by(16)
				.find(|&at| self.word(at) == Some(wanted))
				.and_then(|at| self.word(at + 8))
		};
		let (Some(table), Some(size)) = (tag(DT_RELA), tag(DT_RELASZ)) else {
			bail!("no relocation table");
		};
		let table = self
			.bytes(table as usize, size as usize)
			.context("table out of bounds")?;
		// Elf64_Rela: r_offset (0), r_info (8), r_addend (16)
		let mut pointers: Vec<_> = table
			.as_chunks::<24>()
			.0
			.iter()
			.filter(|entry| word(*entry, 8) == Some(R_X86_64_RELATIVE))
			.filter_map(|entry| Some((word(entry, 0)? as usize, word(entry, 16)? as usize)))
			.collect();
		pointers.sort_unstable();
		ensure!(!pointers.is_empty(), "no pointers in the relocation table");
		Ok(pointers)
	}

	/// reads sorted function start addresses from `.eh_frame_hdr`, which survives stripping.
	fn read_functions(&self, header: usize) -> Result<Vec<usize>> {
		// version 1, DW_EH_PE_udata4 fde_count (0x03), DW_EH_PE_datarel | sdata4 table entries (0x3b)
		let head = self.bytes(header, 12).context("truncated")?;
		ensure!(head[0] == 1 && head[2..4] == [0x03, 0x3b], "unknown encoding");
		let count = u32_at(head, 8).context("truncated")? as usize;
		let table = self.bytes(header + 12, count * 8).context("truncated")?;
		let mut functions: Vec<_> = table
			.as_chunks::<8>()
			.0
			.iter()
			.filter_map(|entry| header.checked_add_signed(u32_at(entry, 0)?.cast_signed() as isize))
			.collect();
		functions.sort_unstable();
		Ok(functions)
	}

	fn file_word(&self, at: usize) -> Option<usize> {
		word(&self.data, at).map(|word| word as usize)
	}

	/// returns `len` bytes starting at virtual address `addr`, if wholly inside a load segment.
	pub fn bytes(&self, addr: usize, len: usize) -> Option<&[u8]> {
		self.segments.iter().find_map(|segment| {
			let start = segment.file.start + addr.checked_sub(segment.addr)?;
			let end = start.checked_add(len)?;
			(end <= segment.file.end).then(|| self.data.get(start..end))?
		})
	}

	/// reads a little-endian `u64` at `addr` (use [`Self::pointer_at`] for relocated pointers).
	pub fn word(&self, addr: usize) -> Option<u64> {
		word(self.bytes(addr, 8)?, 0)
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
		self.segments
			.iter()
			.filter(|segment| !segment.executable)
			.flat_map(|segment| {
				let data = self.data.get(segment.file.clone()).unwrap_or_default();
				memchr::memmem::find_iter(data, needle).map(|at| segment.addr + at)
			})
			.collect()
	}

	/// returns the start address of the function containing `addr`, using `.eh_frame_hdr`.
	pub fn function_at(&self, addr: usize) -> Option<usize> {
		let next = self.functions.partition_point(|&start| start <= addr);
		self.functions.get(next.checked_sub(1)?).copied()
	}

	/// returns the address range of the function starting at `start`, using `.eh_frame_hdr`.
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

	/// scans `range` for 32-bit RIP-relative displacements resolving to any address in `targets`.
	pub fn references_in(&self, range: Range<usize>, targets: &[usize]) -> Vec<(usize, usize)> {
		let Some(code) = self.bytes(range.start, range.len()) else {
			return Vec::new();
		};
		code.windows(4)
			.enumerate()
			.filter_map(|(at, distance)| {
				let distance = i32::from_le_bytes(distance.try_into().ok()?);
				let target = (range.start + at + 4).wrapping_add_signed(distance as isize);
				targets.contains(&target).then_some((range.start + at, target))
			})
			.collect()
	}

	/// scans all executable segments in parallel for 32-bit RIP-relative displacements resolving to `targets`.
	///
	/// tries every 4-byte window without decoding instructions; false positives are filtered out by vtable matching.
	pub fn references(&self, targets: &[usize]) -> Vec<(usize, usize)> {
		const CHUNK: usize = 16 << 20;

		if targets.is_empty() {
			return Vec::new();
		}
		let chunks: Vec<Range<usize>> = self
			.code()
			.flat_map(|code| {
				let end = code.end;
				code.step_by(CHUNK)
					.map(move |start| start..(start + CHUNK + 3).min(end))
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

/// looks up the relocated target address at `addr` in a sorted table from [`Elf::pointers`].
pub fn pointer_at(pointers: &[(usize, usize)], addr: usize) -> Option<usize> {
	let index = pointers.binary_search_by_key(&addr, |(at, _)| *at).ok()?;
	Some(pointers[index].1)
}

fn word(data: &[u8], at: usize) -> Option<u64> {
	Some(u64::from_le_bytes(data.get(at..at + 8)?.try_into().ok()?))
}

fn u32_at(data: &[u8], at: usize) -> Option<u32> {
	Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

fn u16_at(data: &[u8], at: usize) -> Option<u16> {
	Some(u16::from_le_bytes(data.get(at..at + 2)?.try_into().ok()?))
}
