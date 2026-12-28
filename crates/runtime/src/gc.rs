//! Boehm-Demers-Weiser GC declarations and initialization (native only, DESIGN §5.1).
//!
//! Symbols are declared here and linked by the final `clang` invocation (`-lgc`).
//! The wasm build has no GC (DESIGN §6.2.1) and does not compile this module.
//!
//! The GC pressure mode of DESIGN §5.1.1 lives here too: with
//! `TYPHOON_GC_STRESS=<N>` every `N`th allocation runs a full collection first,
//! and with `<N>,poison` every block gets a finalizer that fills it with
//! [`POISON_BYTE`] once a collection has found it unreachable, so a read
//! through a pointer the collector could not see is likely to return garbage
//! rather than stale data. The mode is off by default. Switching it on swaps
//! the allocation entry points rather than setting a flag, so the default path
//! is what it always was: one indirect call into Boehm, with nothing to test
//! first.

use std::ffi::{c_int, c_void};
#[cfg(not(test))]
use std::sync::atomic::AtomicPtr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// A Boehm finalizer (`GC_finalization_proc`): the block, then the client data.
type Finalizer = unsafe extern "C" fn(*mut c_void, *mut c_void);

/// An allocation entry point: `GC_malloc`, `GC_malloc_atomic`, or the
/// pressure mode's wrapper of one of them.
type AllocFn = unsafe extern "C" fn(usize) -> *mut c_void;

/// `GC_register_finalizer_no_order`: the block, its finalizer and client data,
/// then where to store the finalizer and client data it replaces.
type RegisterFn = unsafe extern "C" fn(
    *mut c_void,
    Option<Finalizer>,
    *mut c_void,
    *mut Option<Finalizer>,
    *mut *mut c_void,
);

// SAFETY: every declaration matches its prototype in Boehm's `gc.h` under the
// C ABI: `size_t` is `usize`, `int` is `c_int`, a `void *` Boehm writes
// through or hands back is `*mut c_void` and one it only reads `*const
// c_void`, a `GC_finalization_proc` is the nullable `Option<Finalizer>`, and
// the two outputs of `GC_register_finalizer_no_order` are pointers Boehm
// writes through only when they are not null.
unsafe extern "C" {
    fn GC_init();
    fn GC_is_init_called() -> c_int;
    fn GC_set_all_interior_pointers(enable: c_int);
    fn GC_get_all_interior_pointers() -> c_int;
    fn GC_set_free_space_divisor(value: usize);
    // Unused in `cfg(test)`, where allocation goes through Rust's allocator;
    // see `crate::raw_alloc`.
    #[cfg_attr(test, allow(dead_code))]
    fn GC_malloc(n: usize) -> *mut c_void;
    #[cfg_attr(test, allow(dead_code))]
    fn GC_malloc_atomic(n: usize) -> *mut c_void;
    #[cfg(not(test))]
    fn GC_is_disabled() -> c_int;
    #[cfg(not(test))]
    fn GC_gcollect();
    #[cfg(not(test))]
    fn GC_should_invoke_finalizers() -> c_int;
    #[cfg(not(test))]
    fn GC_invoke_finalizers() -> c_int;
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

/// The default `GC_free_space_divisor` for programs that have not set
/// `GC_FREE_SPACE_DIVISOR`.
///
/// Boehm's own default is 3: a new collection runs once allocations since
/// the last one reach a third of the live heap. Real workloads spend tens of
/// percent of their time in the mark phase (DESIGN §5.2), so lowering the
/// divisor reduces how often full collections run on a large heap. Peak RSS
/// rises in exchange — on x86_64 Linux the self-hosted compiler's own
/// `emit-ir` run is about 11–14 % higher, `bench/binary_trees` is about
/// 77 % higher, and the long-lived web server at `site/server.ty` settles
/// at 6.6 MB RSS instead of 5.0 MB after 20 000 serial `/healthz` requests.
/// `GC_FREE_SPACE_DIVISOR` overrides this default on any valid positive
/// value.
pub(crate) const DEFAULT_FREE_SPACE_DIVISOR: usize = 1;

/// Sets a low default `GC_free_space_divisor` (unless something has already
/// initialised the collector), enables Boehm interior-pointer recognition,
/// runs the collector's initialisation, and reports whether interior
/// pointers remained active after it (required by string/bytes slice and
/// FFI helpers that keep payload pointers live across allocations).
///
/// The divisor is set *before* `GC_init`: `GC_init` reads
/// `GC_FREE_SPACE_DIVISOR` and overwrites the divisor on a valid positive
/// integer, so a user that sets the environment variable still wins; an
/// unset, empty or non-positive value leaves the low default in place.
/// If a C constructor has already run `GC_INIT` before `ty_rt_init`, the
/// collector is left alone and whatever divisor that code chose stays.
pub(crate) fn init_gc_with(
    is_init_called: impl FnOnce() -> c_int,
    set_divisor: impl FnOnce(usize),
    set_interior: impl FnOnce(c_int),
    init: impl FnOnce(),
    get_interior: impl FnOnce() -> c_int,
) -> bool {
    if is_init_called() == 0 {
        set_divisor(DEFAULT_FREE_SPACE_DIVISOR);
    }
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
            || GC_is_init_called(),
            |value| GC_set_free_space_divisor(value),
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
const POISON_BYTE: u8 = 0xDB;

/// The GC pressure mode `TYPHOON_GC_STRESS` selects (DESIGN §5.1.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stress {
    /// A full collection runs before every `every`th allocation.
    every: usize,
    /// Every block gets [`poison_block`] as its finalizer.
    poison: bool,
}

impl Stress {
    /// Parses `<N>` or `<N>,poison` with `N` at least 1; `None` otherwise.
    fn parse(value: &str) -> Option<Self> {
        let (every, poison) = match value.split_once(',') {
            None => (value, false),
            Some((every, "poison")) => (every, true),
            Some(_) => return None,
        };
        let every = every.parse::<usize>().ok().filter(|&n| n > 0)?;
        Some(Self { every, poison })
    }
}

/// The Boehm functions the pressure mode calls, as pointers so the unit tests
/// can hand it recorders instead ([`BOEHM`] in a real program).
struct Collector {
    /// `GC_malloc`.
    malloc: AllocFn,
    /// `GC_malloc_atomic`.
    malloc_atomic: AllocFn,
    /// `GC_gcollect`.
    gcollect: unsafe extern "C" fn(),
    /// `GC_should_invoke_finalizers`.
    should_invoke_finalizers: unsafe extern "C" fn() -> c_int,
    /// `GC_invoke_finalizers`.
    invoke_finalizers: unsafe extern "C" fn() -> c_int,
    /// `GC_register_finalizer_no_order`.
    register_finalizer: RegisterFn,
    /// `GC_size`.
    size: unsafe extern "C" fn(*const c_void) -> usize,
}

/// The state of the pressure mode: its [`Stress`] and the allocations since
/// the last forced collection.
struct Pressure {
    every: AtomicUsize,
    poison: AtomicBool,
    count: AtomicUsize,
}

/// Boehm could not register the poison finalizer of a block (it ran out of
/// memory for the record), so the block would never be poisoned.
#[derive(Debug, PartialEq, Eq)]
struct Unregistered;

impl Pressure {
    /// A pressure mode that has not been configured.
    const fn new() -> Self {
        Self {
            every: AtomicUsize::new(0),
            poison: AtomicBool::new(false),
            count: AtomicUsize::new(0),
        }
    }

    /// Sets the mode to `stress`, the count to zero.
    fn configure(&self, stress: Stress) {
        self.every.store(stress.every, Ordering::Relaxed);
        self.poison.store(stress.poison, Ordering::Relaxed);
        self.count.store(0, Ordering::Relaxed);
    }

    /// Allocates `size` bytes from `gc` (`malloc_atomic` when `atomic`) under
    /// the pressure mode: a full collection first on every `every`th call.
    /// With poisoning, the new block gets [`poison_block`] as its finalizer,
    /// and the finalizers of blocks found unreachable run both before the
    /// allocation and before it returns, as the allocation and the
    /// registration can collect too; so every block a collection queues is
    /// poisoned before the program runs on, even with a collector that only
    /// queues finalizers (one built to finalize on demand).
    ///
    /// # Safety
    ///
    /// `gc` holds Boehm's functions, or stand-ins that keep their contracts:
    /// the allocators accept any `size` and return null or the base of a new
    /// block of at least `size` bytes that `register_finalizer` accepts, and
    /// the finalizers they run are the ones registered. For Boehm, [`init`]
    /// has run on the program's thread.
    unsafe fn alloc(
        &self,
        gc: &'static Collector,
        size: usize,
        atomic: bool,
    ) -> Result<*mut c_void, Unregistered> {
        let count = self.count.load(Ordering::Relaxed) + 1;
        if count >= self.every.load(Ordering::Relaxed) {
            self.count.store(0, Ordering::Relaxed);
            // SAFETY: `gc` keeps Boehm's contracts (caller); any allocation
            // may collect here anyway, so forcing it frees nothing an
            // ordinary collection here would keep.
            unsafe { (gc.gcollect)() };
        } else {
            self.count.store(count, Ordering::Relaxed);
        }
        let poison = self.poison.load(Ordering::Relaxed);
        if poison {
            // SAFETY: `gc` keeps Boehm's contracts (caller).
            unsafe { run_pending_finalizers(gc) };
        }
        let malloc = if atomic { gc.malloc_atomic } else { gc.malloc };
        // SAFETY: `malloc` accepts any `size` and returns null on failure
        // (caller).
        let block = unsafe { malloc(size) };
        if poison && !block.is_null() {
            // SAFETY: `block` is the base of a new block `gc` accepts (caller).
            unsafe { register_poison(gc, block) }?;
            // SAFETY: as above; `block` itself is still held here, so no
            // collection can have queued it.
            unsafe { run_pending_finalizers(gc) };
        }
        Ok(block)
    }
}

/// Runs the finalizers of the blocks collections have found unreachable, if
/// any are waiting.
///
/// # Safety
///
/// `gc` keeps Boehm's contracts, and every finalizer it can run is
/// [`poison_block`], which only writes into the unreachable block it was
/// registered on.
unsafe fn run_pending_finalizers(gc: &Collector) {
    // SAFETY: `gc` keeps Boehm's contracts (caller); the query only reads.
    if unsafe { (gc.should_invoke_finalizers)() } != 0 {
        // SAFETY: as above; the finalizers run are `poison_block` (caller).
        unsafe { (gc.invoke_finalizers)() };
    }
}

/// Registers [`poison_block`] as the finalizer of `block`, with `gc` as its
/// client data so the finalizer can ask `gc.size` how long the block is.
///
/// Boehm returns nothing. When it cannot allocate the record it leaves both
/// outputs as they were, and on success it sets the replaced finalizer to
/// null, as `block` is new and had none; so that output starts out non-null.
///
/// Never inlined, so that output, a local whose address escapes, lives in
/// this short frame and not in the frame of [`Pressure::alloc`], which is
/// live across the collections before it (see [`clear_stack`]).
///
/// # Safety
///
/// `block` is the base of a new block that `gc.register_finalizer` accepts.
#[inline(never)]
unsafe fn register_poison(gc: &'static Collector, block: *mut c_void) -> Result<(), Unregistered> {
    let mut replaced: Option<Finalizer> = Some(poison_block);
    let data = std::ptr::from_ref(gc).cast_mut().cast::<c_void>();
    // SAFETY: `block` is a block base (caller), `replaced` is a valid output,
    // and the client data output may be null (`gc.h`).
    unsafe {
        (gc.register_finalizer)(
            block,
            Some(poison_block),
            data,
            &mut replaced,
            std::ptr::null_mut(),
        )
    };
    match replaced {
        None => Ok(()),
        Some(_) => Err(Unregistered),
    }
}

/// The pressure mode's finalizer: fills `block` with [`POISON_BYTE`].
///
/// # Safety
///
/// Only Boehm, or a test standing in for it, calls it: `block` is the base of
/// a block [`register_poison`] registered, `data` the [`Collector`] it was
/// registered with, and a collection has found `block` unreachable.
unsafe extern "C" fn poison_block(block: *mut c_void, data: *mut c_void) {
    // SAFETY: `data` is the `&'static Collector` `register_poison` passed.
    let gc = unsafe { &*data.cast::<Collector>() };
    // SAFETY: Boehm keeps a block allocated until its finalizer has returned,
    // so during the call all `gc.size(block)` bytes are still the block's and
    // writable; and nothing the collector can see points into it, so the
    // program reaches it only through a pointer the collector missed, which
    // is what the poison is for.
    unsafe { std::ptr::write_bytes(block.cast::<u8>(), POISON_BYTE, (gc.size)(block)) }
}

/// Boehm's own functions, for the pressure mode.
#[cfg(not(test))]
static BOEHM: Collector = Collector {
    malloc: GC_malloc,
    malloc_atomic: GC_malloc_atomic,
    gcollect: GC_gcollect,
    should_invoke_finalizers: GC_should_invoke_finalizers,
    invoke_finalizers: GC_invoke_finalizers,
    register_finalizer: GC_register_finalizer_no_order,
    size: GC_size,
};

/// The pressure mode of the program, configured by [`configure_stress`].
#[cfg(not(test))]
static PRESSURE: Pressure = Pressure::new();

/// The entry point [`malloc`] calls for scanned blocks: `GC_malloc` until
/// [`configure_stress`] swaps in [`stressed_malloc`]. Only ever holds an
/// [`AllocFn`].
#[cfg(not(test))]
static MALLOC: AtomicPtr<c_void> = AtomicPtr::new(GC_malloc as AllocFn as *mut c_void);
/// [`MALLOC`] for blocks without pointers: `GC_malloc_atomic` or
/// [`stressed_malloc_atomic`].
#[cfg(not(test))]
static MALLOC_ATOMIC: AtomicPtr<c_void> =
    AtomicPtr::new(GC_malloc_atomic as AllocFn as *mut c_void);

/// Turns the pressure mode on when `TYPHOON_GC_STRESS` asks for it. Unset or
/// empty leaves it off. A value [`Stress::parse`] rejects, or a collector
/// that is disabled (`GC_DONT_GC`) so the forced collections would do
/// nothing, is a panic rather than a run that silently goes unstressed.
#[cfg(not(test))]
fn configure_stress() {
    let Some(value) = std::env::var_os("TYPHOON_GC_STRESS").filter(|v| !v.is_empty()) else {
        return;
    };
    let Some(stress) = value.to_str().and_then(Stress::parse) else {
        fail(b"TYPHOON_GC_STRESS must be <N> or <N>,poison with N at least 1");
    };
    // SAFETY: `GC_init` has run (`init`, the only caller).
    if unsafe { GC_is_disabled() } != 0 {
        fail(b"TYPHOON_GC_STRESS needs the collector, which is disabled (GC_DONT_GC)");
    }
    PRESSURE.configure(stress);
    let stressed: AllocFn = stressed_malloc;
    MALLOC.store(stressed as *mut c_void, Ordering::Relaxed);
    let stressed_atomic: AllocFn = stressed_malloc_atomic;
    MALLOC_ATOMIC.store(stressed_atomic as *mut c_void, Ordering::Relaxed);
}

/// Ends the program with `panic: <msg>` and exit status 101.
#[cfg(not(test))]
fn fail(msg: &[u8]) -> ! {
    // SAFETY: `msg` is a slice: `msg.len()` readable bytes at `msg.as_ptr()`.
    unsafe { crate::ty_panic(msg.as_ptr(), msg.len()) }
}

/// Allocates `size` bytes from Boehm GC (`GC_malloc_atomic` when `atomic`),
/// through the pressure mode when it is on.
///
/// # Safety
///
/// [`init`] must have run first on the program's thread.
#[cfg(not(test))]
pub(crate) unsafe fn malloc(size: usize, atomic: bool) -> *mut u8 {
    let entry = if atomic { &MALLOC_ATOMIC } else { &MALLOC };
    let alloc = entry.load(Ordering::Relaxed);
    // SAFETY: `MALLOC` and `MALLOC_ATOMIC` only ever hold an `AllocFn`
    // (their initialisers and `configure_stress`).
    let alloc = unsafe { std::mem::transmute::<*mut c_void, AllocFn>(alloc) };
    // SAFETY: Caller guarantees `init` ran first on this thread; every
    // `AllocFn` accepts any `size` and returns null on failure.
    unsafe { alloc(size) as *mut u8 }
}

/// [`MALLOC`] under the pressure mode: [`clear_stack`], then [`stressed`].
///
/// # Safety
///
/// [`init`] must have run first on the program's thread.
#[cfg(not(test))]
unsafe extern "C" fn stressed_malloc(size: usize) -> *mut c_void {
    clear_stack();
    // SAFETY: forwarded from this function's own contract (caller).
    unsafe { stressed(size, false) }
}

/// [`MALLOC_ATOMIC`] under the pressure mode: [`clear_stack`], then
/// [`stressed`].
///
/// # Safety
///
/// [`init`] must have run first on the program's thread.
#[cfg(not(test))]
unsafe extern "C" fn stressed_malloc_atomic(size: usize) -> *mut c_void {
    clear_stack();
    // SAFETY: forwarded from this function's own contract (caller).
    unsafe { stressed(size, true) }
}

/// Words of the array [`clear_stack`] zeroes. An empirical figure, not a
/// bound: on the toolchains it was checked with, it spans the frame of
/// [`stressed`] and those of Boehm down to where it scans the stack.
#[cfg(not(test))]
const CLEARED_STACK_WORDS: usize = 2048;

/// Zeroes a local array of [`CLEARED_STACK_WORDS`] words, which lies on the
/// stack just below the caller's frame, to cut down false roots there.
///
/// Boehm scans every frame that is live during a collection, including the
/// slots a frame has not written yet. Such a slot still holds whatever an
/// earlier, deeper call left there, which can be a pointer into a block the
/// program has lost the base of, the very bug the pressure mode hunts: the
/// collector then keeps the block, so it is neither poisoned nor reused and
/// the bug goes unseen. Which slots stay unwritten depends on how the
/// compiler lays out each frame, so rather than rely on one layout, the
/// entry points clear most of the stack that [`stressed`] and the
/// collections under it are about to use.
///
/// This narrows the problem; it does not close it. Only the array is
/// zeroed, not the return address and registers this function saves beside
/// it, and within one stressed allocation, an earlier call into Boehm (a
/// collection, the allocation or the registration) writes the area again
/// before a later collection scans it. After a toolchain upgrade, check the
/// assembly of these functions and rerun the pressure mode with the list
/// headers `noalias` again (DESIGN 5.1.1).
#[cfg(not(test))]
#[inline(never)]
fn clear_stack() {
    let mut words = std::mem::MaybeUninit::<[usize; CLEARED_STACK_WORDS]>::uninit();
    let base = words.as_mut_ptr().cast::<usize>();
    for i in 0..CLEARED_STACK_WORDS {
        // SAFETY: `base.add(i)` is inside `words`, which is valid for
        // writes; the write is volatile so it is not dropped as dead.
        unsafe { base.add(i).write_volatile(0) };
    }
}

/// [`Pressure::alloc`] on Boehm; a poison finalizer that could not be
/// registered ends the program rather than leave a block unpoisoned.
///
/// Never inlined, so that its frame, and Boehm's below it whenever it
/// collects, is laid out on the stack [`clear_stack`] has just cleared (see
/// there for what that does not cover).
///
/// # Safety
///
/// [`init`] must have run first on the program's thread.
#[cfg(not(test))]
#[inline(never)]
unsafe fn stressed(size: usize, atomic: bool) -> *mut c_void {
    // SAFETY: `BOEHM` holds Boehm's own functions, and `init` ran (caller).
    match unsafe { PRESSURE.alloc(&BOEHM, size, atomic) } {
        Ok(block) => block,
        Err(Unregistered) => fail(b"TYPHOON_GC_STRESS could not register a poison finalizer"),
    }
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
