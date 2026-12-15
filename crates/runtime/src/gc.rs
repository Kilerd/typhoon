//! Boehm-Demers-Weiser GC declarations and initialization (native only, DESIGN §5.1).
//!
//! Symbols are declared here and linked by the final `clang` invocation (`-lgc`).
//! The wasm build has no GC (DESIGN §6.2.1) and does not compile this module.
//!
//! The GC pressure mode of DESIGN §5.1.1 lives here too: with
//! `TYPHOON_GC_STRESS=<N>` every `N`th allocation runs a full collection first,
//! and with `<N>,poison` every block is filled with [`POISON_BYTE`] once the
//! collector finds it unreachable, so a read through a pointer the collector
//! could not see returns garbage at once instead of stale data. The mode is
//! off by default, when allocation pays one load and one branch for it.

use std::ffi::{c_int, c_void};
#[cfg(not(test))]
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// A Boehm finalizer: the unreachable block, then the client data.
#[cfg(not(test))]
type Finalizer = unsafe extern "C" fn(*mut c_void, *mut c_void);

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
    #[cfg(not(test))]
    fn GC_gcollect();
    #[cfg(not(test))]
    fn GC_size(obj: *const c_void) -> usize;
    #[cfg(not(test))]
    fn GC_register_finalizer_no_order(
        obj: *mut c_void,
        finalizer: Option<Finalizer>,
        client_data: *mut c_void,
        old_finalizer: *mut Option<Finalizer>,
        old_client_data: *mut *mut c_void,
    );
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

/// Enables Boehm interior-pointer recognition, runs `GC_init`, reads
/// `TYPHOON_GC_STRESS`, and returns whether interior pointers remained enabled.
///
/// # Safety
///
/// Must be called at most once before any GC allocation (guaranteed by the
/// `Once` in [`crate::ty_rt_init`]).
pub(crate) unsafe fn init() -> bool {
    // SAFETY: Caller guarantees this runs once via `Once` before any GC allocation.
    let interior = unsafe {
        init_gc_with(
            |enable| GC_set_all_interior_pointers(enable),
            || GC_init(),
            || GC_get_all_interior_pointers(),
        )
    };
    #[cfg(not(test))]
    configure_stress();
    interior
}

/// The byte a poisoned block is filled with: as a length it is negative, and
/// as a pointer it is far outside any heap.
#[cfg(not(test))]
const POISON_BYTE: u8 = 0xDB;

/// The GC pressure mode `TYPHOON_GC_STRESS` selects (DESIGN §5.1.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Stress {
    /// A full collection runs before every `every`th allocation.
    pub(crate) every: usize,
    /// Every block is filled with [`POISON_BYTE`] once it is unreachable.
    pub(crate) poison: bool,
}

impl Stress {
    /// Parses `<N>` or `<N>,poison` with `N` at least 1; `None` otherwise.
    pub(crate) fn parse(value: &str) -> Option<Self> {
        let (every, poison) = match value.split_once(',') {
            None => (value, false),
            Some((every, "poison")) => (every, true),
            Some(_) => return None,
        };
        let every = every.parse::<usize>().ok().filter(|&n| n > 0)?;
        Some(Self { every, poison })
    }
}

/// [`Stress::every`] of the active pressure mode, 0 while it is off.
#[cfg(not(test))]
static STRESS_EVERY: AtomicUsize = AtomicUsize::new(0);
/// [`Stress::poison`] of the active pressure mode.
#[cfg(not(test))]
static STRESS_POISON: AtomicBool = AtomicBool::new(false);
/// Allocations since the last forced collection.
#[cfg(not(test))]
static STRESS_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Turns the pressure mode on when `TYPHOON_GC_STRESS` asks for it. Unset or
/// empty leaves it off; a value [`Stress::parse`] rejects is a panic rather
/// than a run that silently goes unstressed.
#[cfg(not(test))]
fn configure_stress() {
    let Some(value) = std::env::var_os("TYPHOON_GC_STRESS").filter(|v| !v.is_empty()) else {
        return;
    };
    let Some(stress) = value.to_str().and_then(Stress::parse) else {
        let msg = b"TYPHOON_GC_STRESS must be <N> or <N>,poison with N at least 1";
        // SAFETY: `msg` is a static literal of `msg.len()` readable bytes.
        unsafe { crate::ty_panic(msg.as_ptr(), msg.len()) }
    };
    STRESS_POISON.store(stress.poison, Ordering::Relaxed);
    STRESS_EVERY.store(stress.every, Ordering::Relaxed);
}

/// Allocates `size` bytes from Boehm GC (`GC_malloc_atomic` when `atomic`).
///
/// # Safety
///
/// [`init`] must have run first on the program's thread.
#[cfg(not(test))]
pub(crate) unsafe fn malloc(size: usize, atomic: bool) -> *mut u8 {
    if STRESS_EVERY.load(Ordering::Relaxed) != 0 {
        // SAFETY: forwarded from this function's own contract (caller).
        return unsafe { stressed_malloc(size, atomic) };
    }
    // SAFETY: forwarded from this function's own contract (caller).
    unsafe { gc_malloc(size, atomic) }
}

/// The plain Boehm allocation behind [`malloc`].
///
/// # Safety
///
/// [`init`] must have run first on the program's thread.
#[cfg(not(test))]
unsafe fn gc_malloc(size: usize, atomic: bool) -> *mut u8 {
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

/// [`malloc`] under the pressure mode: a full collection first on every
/// `every`th call, then the block, poisoned once unreachable when asked.
///
/// # Safety
///
/// [`init`] must have run first on the program's thread.
#[cfg(not(test))]
#[cold]
#[inline(never)]
unsafe fn stressed_malloc(size: usize, atomic: bool) -> *mut u8 {
    let count = STRESS_COUNT.load(Ordering::Relaxed) + 1;
    if count >= STRESS_EVERY.load(Ordering::Relaxed) {
        STRESS_COUNT.store(0, Ordering::Relaxed);
        // SAFETY: `init` ran on this, the program's only thread (caller), and
        // any allocation may already collect at this point; forcing it frees
        // nothing an ordinary collection here would keep.
        unsafe { GC_gcollect() };
    } else {
        STRESS_COUNT.store(count, Ordering::Relaxed);
    }
    // SAFETY: forwarded from this function's own contract (caller).
    let block = unsafe { gc_malloc(size, atomic) };
    if !block.is_null() && STRESS_POISON.load(Ordering::Relaxed) {
        // SAFETY: `block` is the base of a block Boehm just returned, and
        // `gc.h` allows null for the old finalizer and client data outputs.
        unsafe {
            GC_register_finalizer_no_order(
                block.cast(),
                Some(poison_block),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
    }
    block
}

/// The pressure mode's finalizer: fills a block the collector found
/// unreachable with [`POISON_BYTE`].
///
/// # Safety
///
/// Only Boehm calls it, with the base of a block it is about to reclaim.
#[cfg(not(test))]
unsafe extern "C" fn poison_block(obj: *mut c_void, _client_data: *mut c_void) {
    // SAFETY: `obj` is the base of a GC block (Boehm's finalizer contract,
    // caller) that spans `GC_size(obj)` bytes and that nothing reachable
    // points into any more, so overwriting it breaks no live value.
    unsafe { std::ptr::write_bytes(obj.cast::<u8>(), POISON_BYTE, GC_size(obj)) }
}

/// Reads Boehm's current `all_interior_pointers` flag (for unit tests).
#[cfg(test)]
pub(crate) fn all_interior_pointers() -> c_int {
    // SAFETY: `GC_get_all_interior_pointers` reads a Boehm GC global flag.
    unsafe { GC_get_all_interior_pointers() }
}

#[cfg(test)]
#[path = "gc_tests.rs"]
mod tests;
