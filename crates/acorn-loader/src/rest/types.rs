//! layout verification and raw value transfers for `std` and `bytes::Bytes` values crossing between Phoenix and
//! `libacorn.so`.
//!
//! Rust doesn't guarantee layout stability across compilations, so [`check`] and [`check_context`] verify matching
//! layouts and shared glibc `malloc` before values are moved across the boundary.

use std::mem::{ManuallyDrop, MaybeUninit, size_of};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Waker};

use anyhow::{Context as _, Result, ensure};
use bytes::Bytes;

use crate::memory;

pub const BYTES_WORDS: usize = 4;
pub const STRING_WORDS: usize = 3;

/// moves `value`'s raw words into `words` without running its destructor.
pub fn put<T, const N: usize>(words: &mut [usize], value: T) {
	let value = ManuallyDrop::new(value);
	words[..N].copy_from_slice(&look::<T, N>(&value));
}

/// moves a `T` out of `words`.
///
/// # Safety
///
/// `words` must hold an exclusively owned `T` whose layout matches this crate's.
pub unsafe fn take<T>(words: &[usize]) -> T {
	assert!(words.len() * 8 >= size_of::<T>());
	// SAFETY: passed on to the caller
	unsafe { words.as_ptr().cast::<T>().read_unaligned() }
}

/// reads the raw word representation of `value`.
fn look<T, const N: usize>(value: &T) -> [usize; N] {
	const { assert!(size_of::<T>() == N * 8) };
	let words = std::ptr::from_ref(value).cast::<MaybeUninit<usize>>();
	std::array::from_fn(|index| {
		// SAFETY: in bounds of `value`; volatile read avoids UB on uninitialized padding words
		unsafe { words.add(index).cast::<usize>().read_volatile() }
	})
}

// set once a `Bytes` vtable is seen with a non-code word right after `FUNCTIONS`, confirming the vtable isn't larger
static HAS_ALL_FUNCTIONS: AtomicBool = AtomicBool::new(false);
// `bytes::Bytes` vtable has 5 methods: clone, to_vec, to_mut, is_unique, drop
const FUNCTIONS: usize = 5;

/// returns whether `words` matches a Phoenix `bytes::Bytes` (`[vtable, ptr, len, data]`).
pub fn is_bytes(words: &[usize]) -> bool {
	let Some(&[vtable, addr, len, _]) = words.get(..BYTES_WORDS).and_then(<[usize]>::as_array) else {
		return false;
	};
	if !memory::is_image(vtable) || len >= 1 << 30 {
		return false;
	}
	let Some(functions) = memory::read_words(vtable, FUNCTIONS + 1) else {
		return false;
	};
	let found = functions[..FUNCTIONS].iter().all(|at| memory::is_code(*at))
		&& (len == 0 || memory::read(addr, 1).is_some() && memory::read(addr + len - 1, 1).is_some());
	if found && !memory::is_code(functions[FUNCTIONS]) {
		HAS_ALL_FUNCTIONS.store(true, Ordering::Relaxed);
	}
	found
}

fn is_malloced(addr: usize, size: usize) -> bool {
	memory::malloc_size(addr).is_some_and(|usable| (size..size + 64).contains(&usable))
}

/// verifies `Bytes` and `String` layouts and confirms Phoenix's `allocations` (`(ptr, size)`) come from glibc `malloc`.
pub fn check(allocations: &[(usize, usize)]) -> Result<()> {
	let text: &'static [u8] = b"bytes";
	let own = look::<_, BYTES_WORDS>(&Bytes::from_static(text));
	ensure!(
		own[1..3] == [text.as_ptr() as usize, text.len()],
		"`Bytes` is laid out differently"
	);

	ensure!(
		HAS_ALL_FUNCTIONS.load(Ordering::Relaxed),
		"`Bytes` may have more functions"
	);

	let string = String::from("string");
	let own = look::<_, STRING_WORDS>(&string);
	ensure!(
		own == [string.capacity(), string.as_ptr() as usize, string.len()],
		"`String` is laid out differently"
	);

	// both sides free each other's heap allocations
	ensure!(
		is_malloced(own[1], own[0]) && allocations.iter().all(|&(addr, size)| is_malloced(addr, size)),
		"Phoenix has an allocator of its own"
	);
	Ok(())
}

/// verifies `Context` and `Waker` layouts match Phoenix's live `context` pointer.
pub fn check_context(context: usize) -> Result<()> {
	let waker = Waker::noop();
	ensure!(
		look::<_, 4>(&Context::from_waker(waker))[0] == std::ptr::from_ref(waker) as usize,
		"`Context` is laid out differently"
	);
	ensure!(
		look::<_, 2>(waker)[0] == std::ptr::from_ref(waker.vtable()) as usize,
		"`Waker` is laid out differently"
	);
	let waker = memory::read_words(context, 1).context("no context")?[0];
	let vtable = memory::read_words(waker, 1).context("no waker")?[0];
	let functions = memory::read_words(vtable, 4).context("no functions to wake with")?;
	ensure!(
		functions.iter().all(|function| memory::is_code(*function)),
		"Phoenix's wakers are laid out differently"
	);
	Ok(())
}

/// returns raw `[arc_inner_ptr, len]` for a newly allocated `Arc<str>`, transferring ownership.
pub fn raw_arc_str(text: &str) -> [usize; 2] {
	[raw_arc(Arc::<str>::from(text)), text.len()]
}

/// returns the `ArcInner` pointer of `arc`, transferring ownership.
pub fn raw_arc<T: ?Sized>(arc: Arc<T>) -> usize {
	// `ArcInner` prefixes the value with strong + weak atomic counts (16 bytes)
	const COUNTS: usize = 16;

	assert!(align_of_val(&*arc) <= COUNTS);
	Arc::into_raw(arc).cast::<u8>() as usize - COUNTS
}
