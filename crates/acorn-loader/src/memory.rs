//! safe memory reads and atomic pointer swaps in Phoenix's address space.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Context, Result, ensure};

use crate::platform;

/// copies `len` bytes from `addr`, returning `None` if unreadable.
pub fn read(addr: usize, len: usize) -> Option<Vec<u8>> {
	platform::read_memory(addr, len)
}

/// reads `count` little-endian `usize` words from `addr`, returning `None` if unreadable.
pub fn read_words(addr: usize, count: usize) -> Option<Vec<usize>> {
	let bytes = read(addr, count * size_of::<usize>())?;
	Some(
		bytes
			.as_chunks()
			.0
			.iter()
			.map(|word| usize::from_le_bytes(*word))
			.collect(),
	)
}

/// a pointer replacement in Phoenix's read-only data.
pub struct Swap {
	pub addr: usize,
	pub from: usize,
	pub to: usize,
}

/// updates each swap's `from` to chain onto executable code another mod already placed in the slot.
pub fn follow_others(swaps: &mut [Swap]) {
	for swap in swaps {
		if let Some(&[found]) = read_words(swap.addr, 1).as_deref()
			&& found != swap.from
			&& found != swap.to
			&& is_executable(found)
		{
			swap.from = found;
		}
	}
}

/// returns whether `addr` falls in an executable mapping of any loaded object.
pub fn is_executable(addr: usize) -> bool {
	platform::is_executable(addr)
}

/// returns whether `addr` is code in Phoenix or another loaded library (e.g. a mod hook).
pub fn is_any_code(addr: usize) -> bool {
	is_code(addr) || is_executable(addr)
}

/// atomically replaces every pointer in `swaps`, or none if any slot doesn't hold `from`.
///
/// # Safety
///
/// every `addr` must lie in relocated read-only data. Phoenix may be running concurrently as long as both `from` and
/// `to` are valid targets for each slot.
pub unsafe fn swap_pointers(swaps: &[Swap]) -> Result<()> {
	// serialize protect -> store -> restore so concurrent swaps on the same page can't re-protect mid-write
	static LOCK: Mutex<()> = Mutex::new(());
	let _guard = LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);

	ensure!(!swaps.is_empty(), "nothing to change");
	for swap in swaps {
		let found = read_words(swap.addr, 1).context("a table isn't where it should be")?[0];
		ensure!(
			found == swap.from,
			"a table entry holds {found:#x} instead of {:#x}",
			swap.from
		);
	}
	let addrs: Vec<usize> = swaps.iter().map(|swap| swap.addr).collect();
	// SAFETY: callers vouch that `addrs` lie in relocated read-only data, verified readable above
	unsafe {
		platform::with_writable(&addrs, || {
			for swap in swaps {
				// SAFETY: aligned, writable inside `with_writable`, and checked above
				AtomicUsize::from_ptr(swap.addr as *mut usize).store(swap.to, Ordering::Release);
			}
		})
	}
}

/// returns whether `addr` lies within Phoenix's executable image.
pub fn is_image(addr: usize) -> bool {
	platform::is_image(addr)
}

/// returns whether `addr` lies within an executable segment of Phoenix.
pub fn is_code(addr: usize) -> bool {
	platform::is_code(addr)
}

/// returns whether `addr` lies on the calling thread's stack.
pub fn is_own_stack(addr: usize) -> bool {
	platform::is_own_stack(addr)
}

/// returns whether `addr` is an active system `malloc` allocation large enough for `size` (within OS rounding slack).
pub fn is_malloced(addr: usize, size: usize) -> bool {
	platform::malloc_size(addr)
		.is_some_and(|usable| (size..=size.saturating_add(platform::MALLOC_SLACK)).contains(&usable))
}
