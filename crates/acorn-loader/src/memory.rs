//! safe memory reads and atomic pointer swaps in Phoenix's address space.

use std::cell::OnceCell;
use std::ffi::{c_int, c_void};
use std::io;
use std::mem::MaybeUninit;
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};

/// copies `len` bytes from `addr` via `process_vm_readv`, returning `None` if unreadable.
pub fn read(addr: usize, len: usize) -> Option<Vec<u8>> {
	let mut buffer = vec![0u8; len];
	let local = libc::iovec {
		iov_base: buffer.as_mut_ptr().cast(),
		iov_len: len,
	};
	let remote = libc::iovec {
		iov_base: addr as *mut _,
		iov_len: len,
	};
	// SAFETY: `local` describes `buffer`, and the kernel checks `remote`
	let copied = unsafe { libc::process_vm_readv(libc::getpid(), &raw const local, 1, &raw const remote, 1, 0) };
	(usize::try_from(copied) == Ok(len)).then_some(buffer)
}

/// reads `count` little-endian `usize` words from `addr`, returning `None` if unreadable.
pub fn read_words(addr: usize, count: usize) -> Option<Vec<usize>> {
	let bytes = read(addr, count * 8)?;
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

struct Mapping {
	range: Range<usize>,
	is_executable: bool,
}

// cached `/proc/self/maps` snapshot with its read timestamp
static MAPPINGS: Mutex<(Option<Instant>, Vec<Mapping>)> = Mutex::new((None, Vec::new()));

fn mapping_is(addr: usize, fits: impl Fn(&Mapping) -> bool) -> bool {
	// refresh periodically so libraries loaded after startup are seen
	const STALE: Duration = Duration::from_secs(1);

	let Ok(mut mappings) = MAPPINGS.lock() else {
		return false;
	};
	if mappings.0.is_none_or(|read| read.elapsed() > STALE) {
		*mappings = (Some(Instant::now()), read_mappings());
	}
	mappings
		.1
		.iter()
		.any(|mapping| mapping.range.contains(&addr) && fits(mapping))
}

fn read_mappings() -> Vec<Mapping> {
	let Ok(maps) = std::fs::read_to_string("/proc/self/maps") else {
		return Vec::new();
	};
	maps.lines()
		.filter_map(|line| {
			let mut fields = line.split_ascii_whitespace();
			let (start, end) = fields.next()?.split_once('-')?;
			let permissions = fields.next()?.as_bytes();
			Some(Mapping {
				range: usize::from_str_radix(start, 16).ok()?..usize::from_str_radix(end, 16).ok()?,
				is_executable: permissions.get(2) == Some(&b'x'),
			})
		})
		.collect()
}

/// returns whether `addr` falls in an executable mapping of any loaded object.
pub fn is_executable(addr: usize) -> bool {
	mapping_is(addr, |mapping| mapping.is_executable)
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
	// serialize `mprotect(RW) -> store -> mprotect(R)` so concurrent swaps on the same page can't re-protect mid-write
	static LOCK: Mutex<()> = Mutex::new(());
	let _guard = LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);

	for swap in swaps {
		let found = read_words(swap.addr, 1).context("a table isn't where it should be")?[0];
		ensure!(
			found == swap.from,
			"a table entry holds {found:#x} instead of {:#x}",
			swap.from
		);
	}
	// SAFETY: sysconf only reads
	let page = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) })?;
	let (first, last) = (
		swaps.iter().map(|swap| swap.addr).min().context("nothing to change")?,
		swaps
			.iter()
			.map(|swap| swap.addr + 8)
			.max()
			.context("nothing to change")?,
	);
	let start = first / page * page;
	let protect = |protection| {
		// SAFETY: the range was just read, and the caller vouches for what it is
		let status = unsafe { libc::mprotect(start as *mut _, last - start, protection) };
		ensure!(
			status == 0,
			"can't change memory protection: {}",
			io::Error::last_os_error()
		);
		Ok(())
	};
	protect(libc::PROT_READ | libc::PROT_WRITE)?;
	for swap in swaps {
		// SAFETY: it's aligned, writable, and checked above
		unsafe { AtomicUsize::from_ptr(swap.addr as *mut usize) }.store(swap.to, Ordering::Release);
	}
	protect(libc::PROT_READ)
}

// virtual address ranges of Phoenix's main executable
struct Image {
	all: Range<usize>,
	code: Vec<Range<usize>>,
}

static IMAGE: OnceLock<Image> = OnceLock::new();

fn image() -> &'static Image {
	unsafe extern "C" fn first(info: *mut libc::dl_phdr_info, _: usize, image: *mut c_void) -> c_int {
		// SAFETY: `info` is valid, and `image` is the pointer given below
		let (info, image) = unsafe { (&*info, &mut *image.cast::<Image>()) };
		// SAFETY: the headers are as long as `info` says
		let headers = unsafe { std::slice::from_raw_parts(info.dlpi_phdr, usize::from(info.dlpi_phnum)) };
		for header in headers.iter().filter(|header| header.p_type == libc::PT_LOAD) {
			let start = (info.dlpi_addr + header.p_vaddr) as usize;
			let end = start + header.p_memsz as usize;
			image.all = if image.all.is_empty() {
				start..end
			} else {
				image.all.start.min(start)..image.all.end.max(end)
			};
			if header.p_flags & libc::PF_X != 0 {
				image.code.push(start..end);
			}
		}
		1
	}

	IMAGE.get_or_init(|| {
		let mut image = Image {
			all: 0..0,
			code: Vec::new(),
		};
		// SAFETY: `first` writes to `image` and stops at the first object, which is always the executable
		unsafe { libc::dl_iterate_phdr(Some(first), (&raw mut image).cast()) };
		image
	})
}

/// returns whether `addr` lies within Phoenix's executable image.
pub fn is_image(addr: usize) -> bool {
	image().all.contains(&addr)
}

/// returns whether `addr` lies within an executable segment of Phoenix.
pub fn is_code(addr: usize) -> bool {
	image().code.iter().any(|code| code.contains(&addr))
}

/// returns whether `addr` lies on the calling thread's stack.
pub fn is_own_stack(addr: usize) -> bool {
	// upper bound on any Phoenix thread's stack size
	const MOST: usize = 8 << 20;

	thread_local!(static STACK: OnceCell<Range<usize>> = const { OnceCell::new() });

	STACK.with(|stack| {
		stack
			.get_or_init(|| {
				let mut attributes = MaybeUninit::uninit();
				let (mut start, mut size) = (std::ptr::null_mut(), 0);
				// SAFETY: `pthread_getattr_np` fills `attributes` in for the other two
				unsafe {
					if libc::pthread_getattr_np(libc::pthread_self(), attributes.as_mut_ptr()) == 0 {
						libc::pthread_attr_getstack(attributes.as_ptr(), &raw mut start, &raw mut size);
						libc::pthread_attr_destroy(attributes.as_mut_ptr());
					}
				}
				let end = start as usize + size;
				end.saturating_sub(size.min(MOST))..end
			})
			.contains(&addr)
	})
}

/// reads the usable allocation size from glibc's `malloc` chunk header at `addr - 8`, or `None` if invalid.
pub fn malloc_size(addr: usize) -> Option<usize> {
	const FLAGS: usize = 7;
	const LARGEST: usize = 1 << 26;

	let size = read_words(addr.checked_sub(8)?, 1)?[0] & !FLAGS;
	(size.is_multiple_of(16) && (32..LARGEST).contains(&size)).then(|| size - 8)
}
