//! instruction-set specific code scanners.

mod x86_64;

/// CPU architecture of a parsed executable.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Arch {
	X86_64,
	#[expect(dead_code, reason = "arm64 binaries aren't parsed yet")]
	Aarch64,
}

/// extra trailing bytes included per chunk so references spanning a chunk boundary aren't missed.
pub(crate) const fn overlap(arch: Arch) -> usize {
	match arch {
		Arch::X86_64 => x86_64::OVERLAP,
		Arch::Aarch64 => 4,
	}
}

/// scans machine code `code` (mapped at `start`) for references resolving to any address in `targets`.
pub(crate) fn references_in(arch: Arch, code: &[u8], start: usize, targets: &[usize]) -> Vec<(usize, usize)> {
	match arch {
		Arch::X86_64 => x86_64::references_in(code, start, targets),
		Arch::Aarch64 => Vec::new(),
	}
}
