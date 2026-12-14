//! Boehm-Demers-Weiser GC declarations and initialization (native only, DESIGN §5.1).
//!
//! Symbols are declared here and linked by the final `clang` invocation (`-lgc`).
//! The wasm build has no GC (DESIGN §6.2.1) and does not compile this module.

use std::ffi::{c_int, c_void};

unsafe extern "C" {
    fn GC_init();
    fn GC_set_all_interior_pointers(enable: c_int);
    fn GC_get_all_interior_pointers() -> c_int;
    // Unused in `cfg(test)`, where allocation goes through Rust's allocator;
    // see `crate::raw_alloc`.
    #[cfg_attr(test, allow(dead_code))]
    fn GC_malloc(n: usize) -> *mut c_void;
    #[cfg_attr(test, allow(dead_code))]
    fn GC_malloc_atomic(n: usize) -> *mut c_void;
}

/// Enables Boehm interior-pointer recognition before `GC_init` and verifies
/// that it remained active after initialization (required by string/bytes
/// slice and FFI helpers that keep payload pointers live across allocations).
pub(crate) fn init_gc_with(
    set_interior: impl FnOnce(c_int),
    init: impl FnOnce(),
    get_interior: impl FnOnce() -> c_int,
) -> bool {
    set_interior(1);
    init();
    get_interior() != 0
}

/// Enables Boehm interior-pointer recognition, runs `GC_init`, and returns
/// whether interior pointers remained enabled.
///
/// # Safety
///
/// Must be called at most once before any GC allocation (guaranteed by the
/// `Once` in [`crate::ty_rt_init`]).
pub(crate) unsafe fn init() -> bool {
    // SAFETY: Caller guarantees this runs once via `Once` before any GC allocation.
    unsafe {
        init_gc_with(
            |enable| GC_set_all_interior_pointers(enable),
            || GC_init(),
            || GC_get_all_interior_pointers(),
        )
    }
}

/// Allocates `size` bytes from Boehm GC (`GC_malloc_atomic` when `atomic`).
///
/// # Safety
///
/// [`init`] must have run first on the program's thread.
#[cfg(not(test))]
pub(crate) unsafe fn malloc(size: usize, atomic: bool) -> *mut u8 {
    // SAFETY: Caller guarantees `init` ran first on this thread; both GC
    // allocators accept any `size` and return null on failure.
    unsafe {
        if atomic {
            GC_malloc_atomic(size) as *mut u8
        } else {
            GC_malloc(size) as *mut u8
        }
    }
}

/// Reads Boehm's current `all_interior_pointers` flag (for unit tests).
#[cfg(test)]
pub(crate) fn all_interior_pointers() -> c_int {
    // SAFETY: `GC_get_all_interior_pointers` reads a Boehm GC global flag.
    unsafe { GC_get_all_interior_pointers() }
}
