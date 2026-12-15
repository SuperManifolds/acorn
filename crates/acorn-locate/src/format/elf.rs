use std::ops::Range;

use anyhow::{Context, Result, bail, ensure};

use super::Parsed;
use crate::arch::Arch;
use crate::binary::{Segment, segment_bytes};

const PT_LOAD: u32 = 1;
const PT_DYNAMIC: u32 = 2;
const PT_GNU_EH_FRAME: u32 = 0x6474_e550;
const PF_X: u32 = 1;
const DT_RELA: u64 = 7;
const DT_RELASZ: u64 = 8;
const R_X86_64_RELATIVE: u64 = 8;
const EM_X86_64: u16 = 62;

struct ElfView<'a> {
	data: &'a [u8],
	segments: Vec<Segment>,
}

/// parses a 64-bit little-endian x86-64 PIE ELF executable.
pub(crate) fn parse(data: &[u8]) -> Result<Parsed> {
	ensure!(
		data.starts_with(b"\x7fELF\x02\x01"),
		"not a 64-bit little-endian ELF file"
	);
	ensure!(u16_at(data, 18) == Some(EM_X86_64), "not an x86-64 executable");

	let mut elf = ElfView {
		data,
		segments: Vec::new(),
	};
	let (dynamic, unwind) = elf.read_segments().context("bad program headers")?;
	let pointers = elf.read_pointers(dynamic).context("bad relocations")?;
	let functions = elf.read_functions(unwind).context("bad unwind table")?;
	Ok(Parsed {
		slice: 0..data.len(),
		arch: Arch::X86_64,
		segments: elf.segments,
		pointers,
		functions,
	})
}

impl<'a> ElfView<'a> {
	/// parses program headers and returns the `PT_DYNAMIC` range and `PT_GNU_EH_FRAME` address.
	fn read_segments(&mut self) -> Result<(Range<usize>, usize)> {
		// ELF64 header: e_phoff at 32, e_phnum at 56; each Elf64_Phdr is 56 bytes
		let table = self.file_word(32).context("truncated")?;
		let count = u16_at(self.data, 56).context("truncated")?;
		let (mut dynamic, mut unwind) = (None, None);
		for index in 0..usize::from(count) {
			let at = table + index * 56;
			let kind = u32_at(self.data, at).context("truncated")?;
			let flags = u32_at(self.data, at + 4).context("truncated")?;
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
		word(self.data, at).map(|word| word as usize)
	}

	fn bytes(&self, addr: usize, len: usize) -> Option<&'a [u8]> {
		segment_bytes(&self.segments, self.data, addr, len)
	}

	fn word(&self, addr: usize) -> Option<u64> {
		word(self.bytes(addr, 8)?, 0)
	}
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
