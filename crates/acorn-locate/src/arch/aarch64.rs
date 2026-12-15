//! AArch64 `adrp`+`add`/`ldr` and `adr` reference scanner.

/// maximum instruction distance between an `adrp` and its paired `add`/`ldr`.
const PAIR_REACH: usize = 12;

/// extra trailing bytes included per chunk so an `adrp` near a chunk boundary still sees its paired `add`/`ldr`.
pub(crate) const OVERLAP: usize = PAIR_REACH * 4;

/// scans `code` (mapped at `start`) for AArch64 `adrp`+`add`/`ldr` pairs and `adr` instructions resolving to `targets`.
pub(crate) fn references_in(code: &[u8], start: usize, targets: &[usize]) -> Vec<(usize, usize)> {
	if targets.is_empty() {
		return Vec::new();
	}

	let mut pages: Vec<usize> = targets.iter().map(|target| target & !0xfff).collect();
	pages.sort_unstable();
	pages.dedup();

	// last `(insn_index, page)` from a matching `adrp` per register (`0..31`)
	let mut regs = [(usize::MAX, 0usize); 31];
	let mut last_hot = usize::MAX;
	let mut found = Vec::new();

	for (index, raw) in code.as_chunks::<4>().0.iter().enumerate() {
		let word = u32::from_le_bytes(*raw);
		let pc = start + index * 4;

		// `adrp rd, page` (op=1, bits 28..24 = 10000)
		if word & 0x9f00_0000 == 0x9000_0000 {
			let rd = (word & 0x1f) as usize;
			if rd < 31 {
				let page = (pc & !0xfff).wrapping_add_signed(sign_extend_21(word) << 12);
				if pages.contains(&page) {
					regs[rd] = (index, page);
					last_hot = index;
				} else if regs[rd].0 != usize::MAX {
					regs[rd].0 = usize::MAX;
				}
			}
			continue;
		}

		// `adr rd, target` (op=0, bits 28..24 = 10000)
		if word & 0x9f00_0000 == 0x1000_0000 {
			let target = pc.wrapping_add_signed(sign_extend_21(word));
			if targets.contains(&target) {
				found.push((pc, target));
			}
			continue;
		}

		if last_hot == usize::MAX || index - last_hot > PAIR_REACH {
			continue;
		}

		// `add rd, rn, #imm` (64-bit, flags not set)
		if word & 0xff80_0000 == 0x9100_0000 {
			let rd = (word & 0x1f) as usize;
			let rn = ((word >> 5) & 0x1f) as usize;
			if let Some(page) = tracked_page(&regs, rn, index) {
				let shift = (word >> 22) & 1;
				let imm = (((word >> 10) & 0xfff) as usize) << (12 * shift);
				let target = page.wrapping_add(imm);
				if targets.contains(&target) {
					found.push((pc, target));
				}
			}
			// writing `rd` overwrites any tracked `adrp` page in `rd`
			if rd < 31 {
				regs[rd].0 = usize::MAX;
			}
			continue;
		}

		// `ldr`/`str` (unsigned immediate, integer registers)
		if word & 0x3b00_0000 == 0x3900_0000 && (word >> 26) & 1 == 0 {
			let rn = ((word >> 5) & 0x1f) as usize;
			if let Some(page) = tracked_page(&regs, rn, index) {
				let scale = word >> 30;
				let offset = (((word >> 10) & 0xfff) as usize) << scale;
				let target = page.wrapping_add(offset);
				if targets.contains(&target) {
					found.push((pc, target));
				}
			}
			// a load into `rt` overwrites any tracked page in `rt`
			if (word >> 22) & 3 == 1 {
				let rt = (word & 0x1f) as usize;
				if rt < 31 {
					regs[rt].0 = usize::MAX;
				}
			}
		}
	}
	found
}

const fn tracked_page(regs: &[(usize, usize); 31], reg: usize, index: usize) -> Option<usize> {
	if reg >= 31 {
		return None;
	}
	let (at, page) = regs[reg];
	if at != usize::MAX && index - at <= PAIR_REACH {
		Some(page)
	} else {
		None
	}
}

const fn sign_extend_21(word: u32) -> isize {
	let immlo = (word >> 29) & 3;
	let immhi = (word >> 5) & 0x7_ffff;
	let imm21 = (immhi << 2) | immlo;
	((imm21 << 11).cast_signed() >> 11) as isize
}

#[cfg(test)]
mod tests {
	use super::*;

	fn encode_adrp(rd: u32, pc: usize, target_page: usize) -> u32 {
		let delta = (target_page.wrapping_sub(pc & !0xfff) as isize) >> 12;
		let imm21 = (delta as u32) & 0x1f_ffff;
		0x9000_0000 | ((imm21 & 3) << 29) | (((imm21 >> 2) & 0x7_ffff) << 5) | rd
	}

	fn encode_adr(rd: u32, pc: usize, target: usize) -> u32 {
		let delta = target.wrapping_sub(pc) as isize;
		let imm21 = (delta as u32) & 0x1f_ffff;
		0x1000_0000 | ((imm21 & 3) << 29) | (((imm21 >> 2) & 0x7_ffff) << 5) | rd
	}

	fn encode_add_imm(rd: u32, rn: u32, imm12: u32) -> u32 {
		0x9100_0000 | ((imm12 & 0xfff) << 10) | (rn << 5) | rd
	}

	fn encode_ldr_x(rt: u32, rn: u32, offset: u32) -> u32 {
		0xf940_0000 | (((offset / 8) & 0xfff) << 10) | (rn << 5) | rt
	}

	#[test]
	fn finds_adrp_add_ldr_and_adr_references() {
		let base = 0x1_0000usize;
		let str_target = 0x2_3456usize;
		let ptr_target = 0x3_0120usize;
		let near_target = 0x1_0400usize;
		let nop = 0xd503_201fu32;

		let insns = [
			encode_adrp(8, base, str_target & !0xfff),
			nop,
			encode_add_imm(8, 8, (str_target & 0xfff) as u32),
			encode_adrp(9, base + 12, ptr_target & !0xfff),
			encode_ldr_x(0, 9, (ptr_target & 0xfff) as u32),
			encode_adr(1, base + 20, near_target),
		];
		let code: Vec<u8> = insns.into_iter().flat_map(u32::to_le_bytes).collect();

		let refs = references_in(&code, base, &[str_target, ptr_target, near_target]);
		assert_eq!(
			refs,
			vec![
				(base + 8, str_target),
				(base + 16, ptr_target),
				(base + 20, near_target),
			]
		);
	}
}
