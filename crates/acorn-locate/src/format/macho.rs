use std::ops::Range;

use anyhow::{Context, Result, bail, ensure};

use super::{Parsed, u16_le, u32_le, u64_le};
use crate::arch::Arch;
use crate::binary::Segment;

const MH_MAGIC_64: u32 = 0xfeed_facf;
const FAT_MAGIC: u32 = 0xcafe_babe;
const FAT_CIGAM: u32 = 0xbeba_feca;
const FAT_MAGIC_64: u32 = 0xcafe_babf;
const FAT_CIGAM_64: u32 = 0xbfba_feca;

const CPU_TYPE_X86_64: u32 = 0x0100_0007;
const CPU_TYPE_ARM64: u32 = 0x0100_000c;

const LC_SEGMENT_64: u32 = 0x19;
const LC_FUNCTION_STARTS: u32 = 0x26;
const LC_DYLD_CHAINED_FIXUPS: u32 = 0x8000_0034;

const VM_PROT_READ: u32 = 1;
const VM_PROT_EXECUTE: u32 = 4;
const S_ATTR_PURE_INSTRUCTIONS: u32 = 0x8000_0000;
const S_ATTR_SOME_INSTRUCTIONS: u32 = 0x0000_0400;
const S_ZEROFILL: u32 = 0x1;

const DYLD_CHAINED_PTR_START_NONE: u16 = 0xffff;
const DYLD_CHAINED_PTR_START_MULTI: u16 = 0x8000;

const DYLD_CHAINED_PTR_ARM64E: u16 = 1;
const DYLD_CHAINED_PTR_64: u16 = 2;
const DYLD_CHAINED_PTR_64_OFFSET: u16 = 6;
const DYLD_CHAINED_PTR_ARM64E_USERLAND: u16 = 9;
const DYLD_CHAINED_PTR_ARM64E_USERLAND24: u16 = 12;

struct RawSegment {
	name: [u8; 16],
	vmaddr: u64,
	fileoff: u64,
	filesize: u64,
	initprot: u32,
	sections: Vec<RawSection>,
}

struct RawSection {
	addr: u64,
	size: u64,
	offset: u32,
	flags: u32,
}

/// parses a 64-bit thin or universal (fat) Mach-O executable.
pub(crate) fn parse(data: &[u8]) -> Result<Parsed> {
	let slice = select_slice(data)?;
	let image = data.get(slice.clone()).context("fat Mach-O slice out of bounds")?;
	let parsed = parse_thin(image)?;
	Ok(Parsed { slice, ..parsed })
}

/// selects the 64-bit image slice from a thin or universal Mach-O file.
fn select_slice(data: &[u8]) -> Result<Range<usize>> {
	let magic = u32_le(data, 0).context("truncated Mach-O header")?;
	if magic == MH_MAGIC_64 {
		return Ok(0..data.len());
	}
	let magic_be = u32_be(data, 0).context("truncated Mach-O header")?;
	let (is_64, big_endian) = match magic_be {
		FAT_MAGIC => (false, true),
		FAT_CIGAM => (false, false),
		FAT_MAGIC_64 => (true, true),
		FAT_CIGAM_64 => (true, false),
		_ => bail!("unsupported Mach-O magic {magic:#x}"),
	};
	let read_u32 = |at: usize| if big_endian { u32_be(data, at) } else { u32_le(data, at) };
	let read_u64 = |at: usize| if big_endian { u64_be(data, at) } else { u64_le(data, at) };

	let count = read_u32(4).context("truncated fat header")? as usize;
	let stride = if is_64 { 32 } else { 20 };
	let mut slices = Vec::new();
	for index in 0..count {
		let at = 8 + index * stride;
		let cputype = read_u32(at).context("truncated fat arch")?;
		let (offset, size) = if is_64 {
			(
				usize::try_from(read_u64(at + 8).context("truncated fat arch")?).context("fat offset overflow")?,
				usize::try_from(read_u64(at + 16).context("truncated fat arch")?).context("fat size overflow")?,
			)
		} else {
			(
				read_u32(at + 8).context("truncated fat arch")? as usize,
				read_u32(at + 12).context("truncated fat arch")? as usize,
			)
		};
		if matches!(cputype, CPU_TYPE_ARM64 | CPU_TYPE_X86_64) {
			let end = offset.checked_add(size).context("fat slice overflow")?;
			ensure!(end <= data.len(), "fat Mach-O slice out of bounds");
			slices.push((cputype, offset..end));
		}
	}

	let preferred = if cfg!(target_arch = "aarch64") {
		CPU_TYPE_ARM64
	} else {
		CPU_TYPE_X86_64
	};
	slices
		.iter()
		.find(|(cpu, _)| *cpu == preferred)
		.or_else(|| slices.first())
		.map(|(_, range)| range.clone())
		.context("no supported 64-bit architecture in universal Mach-O")
}

fn parse_thin(data: &[u8]) -> Result<Parsed> {
	ensure!(
		u32_le(data, 0) == Some(MH_MAGIC_64),
		"not a 64-bit little-endian Mach-O file"
	);
	let arch = match u32_le(data, 4).context("truncated Mach-O header")? {
		CPU_TYPE_ARM64 => Arch::Aarch64,
		CPU_TYPE_X86_64 => Arch::X86_64,
		other => bail!("unsupported Mach-O architecture {other:#x}"),
	};
	let ncmds = u32_le(data, 16).context("truncated Mach-O header")? as usize;
	let sizeofcmds = u32_le(data, 20).context("truncated Mach-O header")? as usize;
	let commands_end = 32usize
		.checked_add(sizeofcmds)
		.filter(|&end| end <= data.len())
		.context("Mach-O load commands out of bounds")?;

	let mut raw_segments = Vec::new();
	let mut fixups: Option<Range<usize>> = None;
	let mut function_starts: Option<Range<usize>> = None;

	let mut at = 32usize;
	for _ in 0..ncmds {
		let cmd = u32_le(data, at).context("truncated load command")?;
		let cmdsize = u32_le(data, at + 4).context("truncated load command")? as usize;
		let next = at
			.checked_add(cmdsize)
			.filter(|&next| cmdsize >= 8 && next <= commands_end)
			.context("bad Mach-O load command size")?;
		match cmd {
			LC_SEGMENT_64 => {
				ensure!(cmdsize >= 72, "truncated LC_SEGMENT_64");
				let mut name = [0u8; 16];
				name.copy_from_slice(&data[at + 8..at + 24]);
				let vmaddr = u64_le(data, at + 24).context("truncated LC_SEGMENT_64")?;
				let fileoff = u64_le(data, at + 40).context("truncated LC_SEGMENT_64")?;
				let filesize = u64_le(data, at + 48).context("truncated LC_SEGMENT_64")?;
				let initprot = u32_le(data, at + 60).context("truncated LC_SEGMENT_64")?;
				let nsects = u32_le(data, at + 64).context("truncated LC_SEGMENT_64")? as usize;
				let mut sections = Vec::with_capacity(nsects);
				for sect_idx in 0..nsects {
					let sect = at + 72 + sect_idx * 80;
					ensure!(sect + 80 <= next, "truncated section_64");
					sections.push(RawSection {
						addr: u64_le(data, sect + 32).context("truncated section_64")?,
						size: u64_le(data, sect + 40).context("truncated section_64")?,
						offset: u32_le(data, sect + 48).context("truncated section_64")?,
						flags: u32_le(data, sect + 64).context("truncated section_64")?,
					});
				}
				raw_segments.push(RawSegment {
					name,
					vmaddr,
					fileoff,
					filesize,
					initprot,
					sections,
				});
			}
			LC_DYLD_CHAINED_FIXUPS => {
				fixups = Some(linkedit_range(data, at)?);
			}
			LC_FUNCTION_STARTS => {
				function_starts = Some(linkedit_range(data, at)?);
			}
			_ => {}
		}
		at = next;
	}

	let text_vmaddr = raw_segments
		.iter()
		.find(|segment| seg_name(&segment.name) == b"__TEXT")
		.context("no __TEXT segment")?
		.vmaddr;

	let segments = build_segments(data.len(), text_vmaddr, &raw_segments)?;
	let fixups_range = fixups.context("no LC_DYLD_CHAINED_FIXUPS")?;
	let pointers = read_chained_fixups(data, fixups_range, text_vmaddr, &raw_segments).context("bad chained fixups")?;
	let starts_range = function_starts.context("no LC_FUNCTION_STARTS")?;
	let functions = read_function_starts(data, starts_range).context("bad function starts")?;

	Ok(Parsed {
		slice: 0..data.len(),
		arch,
		segments,
		pointers,
		functions,
	})
}

fn build_segments(file_len: usize, text_vmaddr: u64, raw_segments: &[RawSegment]) -> Result<Vec<Segment>> {
	let mut segments = Vec::new();
	for raw in raw_segments {
		if raw.filesize == 0 || raw.initprot & VM_PROT_READ == 0 || seg_name(&raw.name) == b"__LINKEDIT" {
			continue;
		}
		// `__TEXT` maps strings and constants beside code, so split executable segments by section
		if raw.initprot & VM_PROT_EXECUTE != 0 {
			for section in &raw.sections {
				if section.size == 0 || (section.flags & 0xff) == S_ZEROFILL {
					continue;
				}
				let addr = usize::try_from(section.addr.checked_sub(text_vmaddr).context("section below __TEXT")?)?;
				let start = section.offset as usize;
				let size = usize::try_from(section.size)?;
				let end = start.checked_add(size).context("section file range overflow")?;
				ensure!(end <= file_len, "section outside Mach-O file");
				let executable = section.flags & (S_ATTR_PURE_INSTRUCTIONS | S_ATTR_SOME_INSTRUCTIONS) != 0;
				segments.push(Segment {
					addr,
					file: start..end,
					executable,
				});
			}
			continue;
		}
		let addr = usize::try_from(raw.vmaddr.checked_sub(text_vmaddr).context("segment below __TEXT")?)?;
		let start = usize::try_from(raw.fileoff)?;
		let size = usize::try_from(raw.filesize)?;
		let end = start.checked_add(size).context("segment file range overflow")?;
		ensure!(end <= file_len, "segment outside Mach-O file");
		segments.push(Segment {
			addr,
			file: start..end,
			executable: false,
		});
	}
	Ok(segments)
}

fn read_chained_fixups(
	data: &[u8],
	range: Range<usize>,
	text_vmaddr: u64,
	raw_segments: &[RawSegment],
) -> Result<Vec<(usize, usize)>> {
	let blob = data.get(range).context("chained fixups out of bounds")?;
	let starts_offset = u32_le(blob, 4).context("truncated chained fixups header")? as usize;
	let starts = blob.get(starts_offset..).context("starts_offset out of bounds")?;
	let seg_count = u32_le(starts, 0).context("truncated starts_in_image")? as usize;

	let mut pointers = Vec::new();
	for seg_idx in 0..seg_count {
		let info_offset = u32_le(starts, 4 + seg_idx * 4).context("truncated seg_info_offset")? as usize;
		if info_offset == 0 {
			continue;
		}
		let raw_seg = raw_segments.get(seg_idx).context("fixup segment index out of range")?;
		let seg_fileoff = usize::try_from(raw_seg.fileoff)?;
		let seg_filesize = usize::try_from(raw_seg.filesize)?;

		let info = starts.get(info_offset..).context("seg_info_offset out of bounds")?;
		let page_size = usize::from(u16_le(info, 4).context("truncated starts_in_segment")?);
		let pointer_format = u16_le(info, 6).context("truncated starts_in_segment")?;
		let segment_offset = usize::try_from(u64_le(info, 8).context("truncated starts_in_segment")?)?;
		let page_count = usize::from(u16_le(info, 20).context("truncated starts_in_segment")?);
		ensure!(page_size > 0, "zero chained fixup page size");

		for page in 0..page_count {
			let page_start = u16_le(info, 22 + page * 2).context("truncated page_start")?;
			if page_start == DYLD_CHAINED_PTR_START_NONE {
				continue;
			}
			ensure!(
				page_start & DYLD_CHAINED_PTR_START_MULTI == 0,
				"unsupported multi-start chained fixup page"
			);
			let mut in_seg = page * page_size + usize::from(page_start);
			loop {
				ensure!(in_seg + 8 <= seg_filesize, "chained fixup outside segment");
				let raw = u64_le(data, seg_fileoff + in_seg).context("chained fixup outside file")?;
				let (target, next) = decode_fixup(pointer_format, raw, text_vmaddr)?;
				if let Some(target) = target {
					pointers.push((segment_offset + in_seg, target));
				}
				if next == 0 {
					break;
				}
				in_seg = in_seg.checked_add(next).context("chained fixup next overflow")?;
			}
		}
	}

	pointers.sort_unstable();
	ensure!(!pointers.is_empty(), "no rebase pointers in chained fixups");
	Ok(pointers)
}

/// decodes one 64-bit chained fixup entry, returning `(Some(target_offset), next_byte_delta)` for rebases.
fn decode_fixup(format: u16, raw: u64, text_vmaddr: u64) -> Result<(Option<usize>, usize)> {
	match format {
		DYLD_CHAINED_PTR_64 | DYLD_CHAINED_PTR_64_OFFSET => {
			let bind = (raw >> 63) != 0;
			let next = (((raw >> 51) & 0xfff) as usize) * 4;
			let target = if bind {
				None
			} else {
				let value = (raw & 0xf_ffff_ffff) | (((raw >> 36) & 0xff) << 56);
				if format == DYLD_CHAINED_PTR_64 {
					value.checked_sub(text_vmaddr).and_then(|off| usize::try_from(off).ok())
				} else {
					usize::try_from(value).ok()
				}
			};
			Ok((target, next))
		}
		DYLD_CHAINED_PTR_ARM64E | DYLD_CHAINED_PTR_ARM64E_USERLAND | DYLD_CHAINED_PTR_ARM64E_USERLAND24 => {
			let auth = (raw >> 63) != 0;
			let bind = ((raw >> 62) & 1) != 0;
			let next = (((raw >> 51) & 0x7ff) as usize) * 8;
			let target = if bind {
				None
			} else if auth {
				Some((raw & 0xffff_ffff) as usize)
			} else {
				let value = raw & 0x7ff_ffff_ffff;
				if format == DYLD_CHAINED_PTR_ARM64E {
					value.checked_sub(text_vmaddr).and_then(|off| usize::try_from(off).ok())
				} else {
					usize::try_from(value).ok()
				}
			};
			Ok((target, next))
		}
		other => bail!("unsupported chained fixup pointer format {other}"),
	}
}

/// decodes ULEB128 function-start deltas from `LC_FUNCTION_STARTS` relative to `__TEXT`.
fn read_function_starts(data: &[u8], range: Range<usize>) -> Result<Vec<usize>> {
	let bytes = data.get(range).context("LC_FUNCTION_STARTS out of bounds")?;
	let mut functions = Vec::new();
	let (mut current, mut delta, mut shift) = (0usize, 0usize, 0u32);
	for &byte in bytes {
		delta |= usize::from(byte & 0x7f)
			.checked_shl(shift)
			.context("ULEB128 overflow")?;
		shift += 7;
		if byte & 0x80 != 0 {
			continue;
		}
		if delta == 0 {
			break;
		}
		current = current.checked_add(delta).context("function start overflow")?;
		functions.push(current);
		(delta, shift) = (0, 0);
	}
	ensure!(!functions.is_empty(), "no functions in LC_FUNCTION_STARTS");
	Ok(functions)
}

fn linkedit_range(data: &[u8], at: usize) -> Result<Range<usize>> {
	let offset = u32_le(data, at + 8).context("truncated linkedit_data_command")? as usize;
	let size = u32_le(data, at + 12).context("truncated linkedit_data_command")? as usize;
	let end = offset.checked_add(size).context("linkedit range overflow")?;
	ensure!(end <= data.len(), "linkedit data outside Mach-O file");
	Ok(offset..end)
}

fn seg_name(raw: &[u8; 16]) -> &[u8] {
	let len = raw.iter().position(|&byte| byte == 0).unwrap_or(raw.len());
	&raw[..len]
}

fn u32_be(data: &[u8], at: usize) -> Option<u32> {
	Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

fn u64_be(data: &[u8], at: usize) -> Option<u64> {
	Some(u64::from_be_bytes(data.get(at..at + 8)?.try_into().ok()?))
}
