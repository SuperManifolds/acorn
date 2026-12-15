use std::cell::OnceCell;
use std::ffi::{c_int, c_void};
use std::ops::Range;
use std::sync::OnceLock;

/// maximum upward rounding between a requested allocation size and libmalloc's usable zone size (up to a 16 KiB page).
pub const MALLOC_SLACK: usize = 16384;

const MH_MAGIC_64: u32 = 0xfeed_facf;
const MH_EXECUTE: u32 = 2;
const LC_SEGMENT_64: u32 = 0x19;
const S_ATTR_PURE_INSTRUCTIONS: u32 = 0x8000_0000;
const S_ATTR_SOME_INSTRUCTIONS: u32 = 0x0000_0400;

const VM_PROT_EXECUTE: c_int = 4;
const VM_REGION_BASIC_INFO_64: c_int = 9;
const VM_REGION_BASIC_INFO_COUNT_64: u32 = 9;

unsafe extern "C" {
	static mach_task_self_: u32;
	fn _dyld_image_count() -> u32;
	fn _dyld_get_image_header(image_index: u32) -> *const c_void;
	fn _dyld_get_image_vmaddr_slide(image_index: u32) -> isize;
	fn mach_vm_read_overwrite(target_task: u32, address: u64, size: u64, data: u64, outsize: *mut u64) -> c_int;
	fn vm_region_64(
		target_task: u32,
		address: *mut usize,
		size: *mut usize,
		flavor: c_int,
		info: *mut c_int,
		info_count: *mut u32,
		object_name: *mut u32,
	) -> c_int;
	fn pthread_get_stackaddr_np(thread: libc::pthread_t) -> *mut c_void;
	fn pthread_get_stacksize_np(thread: libc::pthread_t) -> usize;
	#[link_name = "malloc_size"]
	fn c_malloc_size(ptr: *const c_void) -> usize;
}

/// copies `len` bytes from `addr` via `mach_vm_read_overwrite`, returning `None` if unreadable.
pub fn read_memory(addr: usize, len: usize) -> Option<Vec<u8>> {
	if len == 0 {
		return Some(Vec::new());
	}
	let mut buffer = vec![0u8; len];
	let mut copied: u64 = 0;
	// SAFETY: `buffer` holds `len` bytes, and the kernel checks `addr` without faulting
	let status = unsafe {
		mach_vm_read_overwrite(
			mach_task_self_,
			addr as u64,
			len as u64,
			buffer.as_mut_ptr() as u64,
			&raw mut copied,
		)
	};
	(status == 0 && usize::try_from(copied) == Ok(len)).then_some(buffer)
}

/// returns whether `addr` falls in an executable mapping of any loaded object.
pub fn is_executable(addr: usize) -> bool {
	let (mut start, mut size, mut object) = (addr, 0usize, 0u32);
	let mut info = [0 as c_int; VM_REGION_BASIC_INFO_COUNT_64 as usize];
	let mut count = VM_REGION_BASIC_INFO_COUNT_64;
	// SAFETY: `info` has space for `VM_REGION_BASIC_INFO_64`; the kernel checks `addr` without faulting
	let status = unsafe {
		vm_region_64(
			mach_task_self_,
			&raw mut start,
			&raw mut size,
			VM_REGION_BASIC_INFO_64,
			info.as_mut_ptr(),
			&raw mut count,
			&raw mut object,
		)
	};
	status == 0 && start <= addr && addr - start < size && info[0] & VM_PROT_EXECUTE != 0
}

// load base (`__TEXT` header address) and virtual address ranges of Phoenix's main executable
struct Image {
	base: usize,
	all: Range<usize>,
	code: Vec<Range<usize>>,
}

static IMAGE: OnceLock<Image> = OnceLock::new();

fn image() -> &'static Image {
	IMAGE.get_or_init(|| {
		let mut image = Image {
			base: 0,
			all: 0..0,
			code: Vec::new(),
		};
		// SAFETY: `_dyld_*` queries only read dyld's immutable image table
		let count = unsafe { _dyld_image_count() };
		let Some((header, slide)) = (0..count).find_map(|index| {
			// SAFETY: `index` is within `_dyld_image_count()`
			let header = unsafe { _dyld_get_image_header(index) };
			if header.is_null() {
				return None;
			}
			let base = header as usize;
			// SAFETY: Mach-O header mapped by dyld for the process lifetime
			let magic = unsafe { (base as *const u32).read_unaligned() };
			let filetype = unsafe { ((base + 12) as *const u32).read_unaligned() };
			if magic == MH_MAGIC_64 && filetype == MH_EXECUTE {
				// SAFETY: `index` is within `_dyld_image_count()`
				Some((base, unsafe { _dyld_get_image_vmaddr_slide(index) }))
			} else {
				None
			}
		}) else {
			return image;
		};

		image.base = header;
		// SAFETY: `header` is a valid 64-bit Mach-O header mapped for the process lifetime
		let u32_at = |at: usize| unsafe { (at as *const u32).read_unaligned() };
		let u64_at = |at: usize| unsafe { (at as *const u64).read_unaligned() };
		let ncmds = u32_at(header + 16);
		let mut command = header + 32;
		for _ in 0..ncmds {
			let cmd_at = command;
			let cmd = u32_at(cmd_at);
			command += u32_at(cmd_at + 4) as usize;
			if cmd != LC_SEGMENT_64 {
				continue;
			}
			let vmaddr = u64_at(cmd_at + 24) as usize;
			let vmsize = u64_at(cmd_at + 32) as usize;
			let initprot = u32_at(cmd_at + 60) as c_int;
			let nsects = u32_at(cmd_at + 64) as usize;
			if vmsize == 0 || initprot & libc::PROT_READ == 0 {
				continue;
			}
			let start = vmaddr.wrapping_add_signed(slide);
			let end = start.saturating_add(vmsize);
			image.all = if image.all.is_empty() {
				start..end
			} else {
				image.all.start.min(start)..image.all.end.max(end)
			};
			if initprot & libc::PROT_EXEC == 0 {
				continue;
			}
			for sect in 0..nsects {
				let at = cmd_at + 72 + sect * 80;
				let addr = (u64_at(at + 32) as usize).wrapping_add_signed(slide);
				let size = u64_at(at + 40) as usize;
				let flags = u32_at(at + 64);
				if size != 0 && flags & (S_ATTR_PURE_INSTRUCTIONS | S_ATTR_SOME_INSTRUCTIONS) != 0 {
					image.code.push(addr..addr.saturating_add(size));
				}
			}
		}
		image
	})
}

/// returns the executable's load base address (`__TEXT` header address).
pub fn image_base() -> usize {
	image().base
}

/// returns whether `addr` lies within Phoenix's executable image.
pub fn is_image(addr: usize) -> bool {
	image().all.contains(&addr)
}

/// returns whether `addr` lies within an executable section of Phoenix.
pub fn is_code(addr: usize) -> bool {
	image().code.iter().any(|code| code.contains(&addr))
}

/// returns whether `addr` lies on the calling thread's stack.
pub fn is_own_stack(addr: usize) -> bool {
	const MOST: usize = 8 << 20;

	thread_local!(static STACK: OnceCell<Range<usize>> = const { OnceCell::new() });

	STACK.with(|stack| {
		stack
			.get_or_init(|| {
				// SAFETY: queries the current thread's stack bounds
				let (end, size) = unsafe {
					let thread = libc::pthread_self();
					(
						pthread_get_stackaddr_np(thread) as usize,
						pthread_get_stacksize_np(thread),
					)
				};
				end.saturating_sub(size.min(MOST))..end
			})
			.contains(&addr)
	})
}

/// returns the usable allocation size from macOS's `malloc_size`, or `None` if unrecognized.
pub fn malloc_size(addr: usize) -> Option<usize> {
	if addr == 0 {
		return None;
	}
	// SAFETY: `malloc_size` checks the zone registry and returns 0 for pointers not owned by libmalloc
	let size = unsafe { c_malloc_size(addr as *const c_void) };
	(size > 0).then_some(size)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn inspects_own_process_memory() {
		let value = 0x1122_3344_5566_7788u64;
		let addr = (&raw const value) as usize;
		assert!(is_own_stack(addr));
		assert_eq!(read_memory(addr, 8).as_deref(), Some(&value.to_ne_bytes()[..]));
		assert!(read_memory(0x1000, 8).is_none());

		let boxed = Box::new(42u64);
		let heap = (&raw const *boxed) as usize;
		assert!(!is_own_stack(heap));
		assert!(malloc_size(heap).is_some_and(|size| size >= 8));

		let func = inspects_own_process_memory as *const () as usize;
		assert!(image_base() != 0);
		assert!(is_image(func));
		assert!(is_code(func));
		assert!(is_executable(func));
	}
}
