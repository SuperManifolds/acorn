// 4-byte displacement windows require 3 trailing bytes of overlap so boundary windows are visited once
pub(crate) const OVERLAP: usize = 3;

/// scans `code` (mapped at `start`) for 32-bit RIP-relative displacements resolving to any address in `targets`.
///
/// tries every 4-byte window without decoding instructions; false positives are filtered out by vtable matching.
pub(crate) fn references_in(code: &[u8], start: usize, targets: &[usize]) -> Vec<(usize, usize)> {
	code.windows(4)
		.enumerate()
		.filter_map(|(at, distance)| {
			let distance = i32::from_le_bytes(distance.try_into().ok()?);
			let target = (start + at + 4).wrapping_add_signed(distance as isize);
			targets.contains(&target).then_some((start + at, target))
		})
		.collect()
}
