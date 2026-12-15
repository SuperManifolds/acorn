//! ISA calling-convention helpers for hooking and calling Phoenix `sret`-returning Rust methods.

use std::task::Context;

/// defines a vtable hook `$name` for an `sret`-returning method `(self, arg, ...)`: passes `arg` to
/// `$helper: extern "C" fn(usize) -> usize` and forwards unchanged to the original target address `$helper` returns.
#[cfg(not(target_arch = "aarch64"))]
macro_rules! sret_hook {
	($name:ident, $helper:path) => {
		unsafe extern "C-unwind" fn $name(
			out: usize,
			receiver: usize,
			arg: usize,
			a: usize,
			b: usize,
			c: usize,
		) -> usize {
			let target = $helper(arg);
			// SAFETY: passes on the caller's arguments to the original function returned by `$helper`
			unsafe {
				std::mem::transmute::<
					usize,
					unsafe extern "C-unwind" fn(usize, usize, usize, usize, usize, usize) -> usize,
				>(target)(out, receiver, arg, a, b, c)
			}
		}
	};
}

/// defines an AArch64 `#[unsafe(naked)]` vtable hook `$name` for an `sret`-returning method (`x8` = `sret`, `x0` =
/// `self`, `x1` = `arg`): passes `x1` to `$helper` and tail-calls the returned target preserving all argument
/// registers and `x8`.
#[cfg(target_arch = "aarch64")]
macro_rules! sret_hook {
	($name:ident, $helper:path) => {
		#[unsafe(naked)]
		unsafe extern "C" fn $name() {
			std::arch::naked_asm!(
				"stp x29, x30, [sp, #-96]!",
				"mov x29, sp",
				"stp x0, x1, [sp, #16]",
				"stp x2, x3, [sp, #32]",
				"stp x4, x5, [sp, #48]",
				"stp x6, x7, [sp, #64]",
				"str x8, [sp, #80]",
				"mov x0, x1",
				"bl {helper}",
				"mov x16, x0",
				"ldp x0, x1, [sp, #16]",
				"ldp x2, x3, [sp, #32]",
				"ldp x4, x5, [sp, #48]",
				"ldp x6, x7, [sp, #64]",
				"ldr x8, [sp, #80]",
				"ldp x29, x30, [sp], #96",
				"br x16",
				helper = sym $helper,
			);
		}
	};
}

pub(crate) use sret_hook;

/// invokes a Phoenix `Future::poll` / `Stream::poll_next` function using the target ISA's `sret` convention.
///
/// # Safety
///
/// `poll` must be a valid `poll`/`poll_next` function for `data`, `result` must point to writable output storage
/// sized for the return type, and `context` must be a valid `std::task::Context` for the call.
#[cfg(not(target_arch = "aarch64"))]
pub unsafe fn call_poll(poll: usize, result: *mut usize, data: usize, context: *mut Context<'_>) {
	type Function = unsafe extern "C-unwind" fn(*mut usize, usize, *mut Context<'_>) -> usize;
	// SAFETY: passed on to the caller
	unsafe { std::mem::transmute::<usize, Function>(poll)(result, data, context) };
}

/// invokes a Phoenix `Future::poll` / `Stream::poll_next` function with `sret` in `x8`, `self` in `x0`, and `cx` in
/// `x1`.
///
/// # Safety
///
/// `poll` must be a valid `poll`/`poll_next` function for `data`, `result` must point to writable output storage
/// sized for the return type, and `context` must be a valid `std::task::Context` for the call.
#[cfg(target_arch = "aarch64")]
pub unsafe fn call_poll(poll: usize, result: *mut usize, data: usize, context: *mut Context<'_>) {
	// SAFETY: passed on to the caller
	unsafe {
		std::arch::asm!(
			"blr {poll}",
			poll = in(reg) poll,
			in("x8") result,
			in("x0") data,
			in("x1") context,
			clobber_abi("C"),
		);
	}
}
