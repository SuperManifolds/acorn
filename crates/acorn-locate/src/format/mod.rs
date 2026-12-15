//! executable container parsers (ELF today; Mach-O and PE plug in here).

mod elf;

use std::ops::Range;

use anyhow::{Result, bail};

use crate::arch::Arch;
use crate::binary::Segment;

/// parsed layout of an executable image extracted from a container format.
pub(crate) struct Parsed {
	/// byte range of the selected image slice inside the mapped file (full file for thin binaries)
	pub slice: Range<usize>,
	pub arch: Arch,
	pub segments: Vec<Segment>,
	/// sorted `(slot_addr, target_addr)` pairs from relative relocations / fixups
	pub pointers: Vec<(usize, usize)>,
	/// sorted function start addresses from unwind or function-starts metadata
	pub functions: Vec<usize>,
}

/// detects the executable format from `data`'s magic bytes and parses its segments, relocations, and function table.
pub(crate) fn parse(data: &[u8]) -> Result<Parsed> {
	if data.starts_with(b"\x7fELF") {
		return elf::parse(data);
	}
	if is_macho(data) {
		bail!("Mach-O executables aren't supported yet");
	}
	if data.starts_with(b"MZ") {
		bail!("PE executables aren't supported yet");
	}
	bail!("unsupported executable format")
}

fn is_macho(data: &[u8]) -> bool {
	let Some(magic) = data.get(..4).and_then(|bytes| <[u8; 4]>::try_from(bytes).ok()) else {
		return false;
	};
	matches!(
		magic,
		// MH_MAGIC_64 / MH_CIGAM_64
		[0xcf, 0xfa, 0xed, 0xfe]
			| [0xfe, 0xed, 0xfa, 0xcf]
			// FAT_MAGIC / FAT_CIGAM / FAT_MAGIC_64 / FAT_CIGAM_64
			| [0xca, 0xfe, 0xba, 0xbe]
			| [0xbe, 0xba, 0xfe, 0xca]
			| [0xca, 0xfe, 0xba, 0xbf]
			| [0xbf, 0xba, 0xfe, 0xca]
	)
}
