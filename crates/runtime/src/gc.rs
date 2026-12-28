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

#[cfg(not(test))]
use std::ffi::c_uint;
use std::ffi::{c_int, c_void};
#[cfg(not(test))]
use std::sync::OnceLock;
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
    // The custom-kind entry points behind [`alloc_fixed`] (DESIGN §5.2): a
    // scanned and an atomic kind, each with its own free list, so that a
    // fixed-size struct or heap union variant block fits its request exactly
    // (no `GC_all_interior_pointers` padding byte) and the common sizes can
    // be served from a per-size free list without going back into
    // `GC_malloc_kind` on every call.
    #[cfg(not(test))]
    fn GC_new_kind(
        free_list: *mut *mut c_void,
        mark_descr: usize,
        add_size_to_descr: c_int,
        clear_new_objects: c_int,
    ) -> c_uint;
    #[cfg(not(test))]
    fn GC_new_free_list() -> *mut *mut c_void;
    #[cfg(not(test))]
    fn GC_generic_malloc_many(lb: usize, kind: c_int, result: *mut *mut c_void);
    #[cfg(not(test))]
    fn GC_malloc_kind(lb: usize, kind: c_int) -> *mut c_void;
    #[cfg(not(test))]
    fn GC_set_start_callback(cb: Option<unsafe extern "C" fn()>);
    // Guards against incremental mode and against a start callback another
    // library has already installed. The fast path uses
    // `GC_set_start_callback(drain_fixed_heads)` to tell the collector to drop
    // every bucket chain before each mark; it must not displace a callback a
    // third party registered first, and must not run under incremental GC
    // (where a collection could happen between the fast-path pop and the
    // user's first write, letting the collector see a block that is already
    // off the free list but not yet fully initialised).
    #[cfg(not(test))]
    fn GC_is_incremental_mode() -> c_int;
    #[cfg(not(test))]
    fn GC_get_start_callback() -> Option<unsafe extern "C" fn()>;
}

/// The default `GC_free_space_divisor` for programs that have not set
/// `GC_FREE_SPACE_DIVISOR`.
///
/// The divisor sets how often Boehm runs a full collection relative to the
/// live heap: Boehm's own default is 3, lowering it to 1 reduces how often
/// full collections run on a large heap (DESIGN §5.2). Peak RSS rises in
/// exchange. Measured on x86_64 Linux:
/// * the self-hosted compiler's own `emit-ir compiler/main.ty` run goes
///   from 252 MB to 280 MB (+11.1 %);
/// * `bench/binary_trees` goes from 67 MB to 118 MB (+76.1 %);
/// * the long-lived web server at `site/server.ty` settles at 6.6 MB
///   instead of 5.0 MB after 20 000 serial `/healthz` requests.
///
/// `GC_FREE_SPACE_DIVISOR` overrides this default on any valid positive value.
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
/// divisor is left alone and whatever value that code chose stays.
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
    // SAFETY: `GC_init` has run.
    #[cfg(not(test))]
    unsafe {
        init_fixed();
    }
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

// ---------------------------------------------------------------------------
// Fixed-size fast path (DESIGN §5.2)
// ---------------------------------------------------------------------------
//
// Two custom Boehm kinds — one scanned, one atomic — paired with a per-size
// free list for each of the eight 16-byte-aligned bucket sizes. A `struct S(…)` or a heap
// union variant goes through `ty_alloc_fixed[_atomic](size)` which, outside of
// the pressure mode, pops a block from the matching bucket (and refills it
// with `GC_generic_malloc_many` when empty). The custom kinds skip the one
// trailing byte Boehm appends under `GC_all_interior_pointers = 1` for the
// default kinds, so a 16-byte struct occupies 16 and not 32 bytes (DESIGN
// §5.2 and the M5 evaluation at `bench/binary_trees` go from ~2.4 s / 65 MB
// to ~1.0 s / 31 MB this way); the scanned kind covers the whole block to
// the final byte, so a pointer stored in the tail word is not lost.
//
// The bucket set [16, 32, 48, 64, 80, 96, 112, 128] is the one Boehm would
// round a request to in any case: on x86_64 and aarch64
// `GC_GRANULE_BYTES = 16`, and every object request takes up a whole number
// of granules in the heap. A request outside that range still goes through
// the custom kinds (no padding over what alignment forces anyway), but
// through `GC_malloc_kind` rather than a bucket. The index of a request's
// bucket is a single shift (`(size - 1) >> 4`), which lets LLVM lower the
// fast path into a bounds check and a load — no cascade of compares.

/// Fixed-size bucket sizes in bytes. Each bucket has its own free list for
/// each kind. The index of a request `size > 0` is `(size - 1) >> 4`, the
/// request's granule-count minus one; the table above matches that
/// mapping.
#[cfg(not(test))]
const BUCKET_SIZES: [usize; 8] = [16, 32, 48, 64, 80, 96, 112, 128];

/// How many bucket sizes [`BUCKET_SIZES`] has. Equal to
/// `BUCKET_SIZES.len()` but spelled out so it can be used in array types.
#[cfg(not(test))]
const BUCKET_COUNT: usize = 8;

/// Boehm's `GC_DS_LENGTH` tag: the descriptor is a byte length. With
/// `add_size_to_descr = 1` in `GC_new_kind`, the block's own size becomes the
/// descriptor, so the full block is scanned (the tail-word pointer survives).
#[cfg(not(test))]
const GC_DS_LENGTH: usize = 0;

/// The kinds and free-list heads [`init_fixed`] creates after `GC_init`. The
/// head pointers are Boehm-owned and never move, so they can be read
/// without synchronisation from the single program thread. `batch_enabled`
/// is cleared when any of the init-time or run-time guards against the
/// per-size free list fails; a `false` reading routes every allocation
/// through the single-block `GC_malloc_kind` slow path.
#[cfg(not(test))]
struct FixedState {
    kind_scan: c_int,
    kind_atom: c_int,
    heads_scan: [*mut *mut c_void; BUCKET_COUNT],
    heads_atom: [*mut *mut c_void; BUCKET_COUNT],
    batch_enabled: AtomicBool,
}

// SAFETY: A Typhoon program is single-threaded (see `raw_alloc` in `lib.rs`),
// and the head pointers are allocated inside Boehm's own static storage and
// never reassigned after `init_fixed`; the `OnceLock` only publishes a value
// that is safe to read after [`init_fixed`] has returned. `Send` holds for
// the same reason — the values are not thread-owned to begin with.
#[cfg(not(test))]
unsafe impl Sync for FixedState {}
#[cfg(not(test))]
unsafe impl Send for FixedState {}

#[cfg(not(test))]
static FIXED: OnceLock<FixedState> = OnceLock::new();

/// Creates the two custom kinds and one free list per bucket per kind. Must
/// run after `GC_init` and before any call to [`alloc_fixed`]: [`init`]
/// does both.
///
/// # Safety
///
/// `GC_init` has run.
#[cfg(not(test))]
unsafe fn init_fixed() {
    // SAFETY: `GC_init` has run (caller); the free lists stay alive for the
    // whole process, and `GC_new_kind(fl, GC_DS_LENGTH, 1, 1)` asks Boehm to
    // scan the full block (full-length descriptor) and to pre-clear blocks
    // before handing them out (so the `alloc,zeroed` contract on the scanned
    // entry point holds). The atomic kind uses a zero descriptor (no
    // pointers) and `clear = 0`, which matches `alloc,uninitialized`.
    let fl_scan_shared = unsafe { GC_new_free_list() };
    let fl_atom_shared = unsafe { GC_new_free_list() };
    let kind_scan = unsafe { GC_new_kind(fl_scan_shared, GC_DS_LENGTH, 1, 1) } as c_int;
    let kind_atom = unsafe { GC_new_kind(fl_atom_shared, 0, 0, 0) } as c_int;
    let mut heads_scan = [std::ptr::null_mut(); BUCKET_COUNT];
    let mut heads_atom = [std::ptr::null_mut(); BUCKET_COUNT];
    let mut all_free_lists_ok = !fl_scan_shared.is_null() && !fl_atom_shared.is_null();
    for i in 0..BUCKET_COUNT {
        // SAFETY: `GC_init` has run (caller).
        heads_scan[i] = unsafe { GC_new_free_list() };
        heads_atom[i] = unsafe { GC_new_free_list() };
        all_free_lists_ok &= !heads_scan[i].is_null() && !heads_atom[i].is_null();
    }
    // Decide whether the per-size batch cache is safe to enable. It is
    // disabled when either guard fails:
    // * any `GC_new_free_list` returned null (out of Boehm memory at init);
    // * Boehm is in incremental mode — a collection could then happen
    //   between the fast-path pop and the user's first write, letting the
    //   collector see a block that is already off the free list but not
    //   yet fully initialised;
    // * another library (via a C constructor) has already installed a
    //   start callback — displacing it would break that library.
    // SAFETY: both reads are plain Boehm getters on the collector's
    // single-thread state (`GC_init` has run; caller).
    let incremental = unsafe { GC_is_incremental_mode() } != 0;
    let preinstalled = unsafe { GC_get_start_callback() }.is_some();
    let batch_enabled = all_free_lists_ok && !incremental && !preinstalled;
    let _ = FIXED.set(FixedState {
        kind_scan,
        kind_atom,
        heads_scan,
        heads_atom,
        batch_enabled: AtomicBool::new(batch_enabled),
    });
    if batch_enabled {
        // Register a pre-collection callback that drops every bucket chain.
        // Boehm's mark pass would otherwise keep only the head of each
        // chain alive (through the uncollectable free-list slot the root
        // scan reaches), plus whatever a scanned-kind head reaches through
        // its own contents. For the atomic kind the collector does not
        // follow the next-pointer in a block, so every link past the head
        // would be reclaimed, and a later pop would hand out a dangling
        // pointer. By clearing each head before mark, the chain is
        // relinquished to the collector and the next allocation refills
        // through `GC_generic_malloc_many` on a fresh page.
        // SAFETY: `drain_fixed_heads` is `extern "C"` and does not allocate
        // or call back into Boehm.
        unsafe { GC_set_start_callback(Some(drain_fixed_heads)) };
    }
}

/// Re-checks the init-time batch guards from the slow path. If something
/// has turned incremental mode on mid-run, or another library has
/// displaced our start callback, every bucket chain is dropped and the
/// per-size cache goes dark for the rest of the process; subsequent
/// allocations go through single-block `GC_malloc_kind` on the custom
/// kinds (still no padding, no per-size cache). Safe to call from the slow
/// path only — the fast path reads `batch_enabled` once per allocation.
///
/// # Safety
///
/// [`init_fixed`] has run on the program's thread.
#[cfg(not(test))]
#[inline(never)]
unsafe fn verify_batch_guards(state: &FixedState) {
    if !state.batch_enabled.load(Ordering::Relaxed) {
        return;
    }
    // SAFETY: both reads are plain Boehm getters on the collector's
    // single-thread state.
    let safe = unsafe { GC_is_incremental_mode() } == 0 && {
        // Function addresses are not guaranteed to be unique across
        // codegen units, so use the dedicated comparison helper.
        let current = unsafe { GC_get_start_callback() };
        current.is_some_and(|cb| std::ptr::fn_addr_eq(cb, drain_fixed_heads as unsafe extern "C" fn()))
    };
    if safe {
        return;
    }
    state.batch_enabled.store(false, Ordering::Relaxed);
    // SAFETY: as in `drain_fixed_heads`: the heads point into Boehm-owned
    // free-list storage, and writing null returns the chain's blocks to
    // the collector.
    unsafe { drain_fixed_heads() };
}

/// Pre-collection callback: zeroes every bucket free-list head so Boehm
/// does not have to keep stale chain links alive across the mark pass.
///
/// # Safety
///
/// Only Boehm calls it, with the collector lock held and no allocation on
/// this thread, so the head writes race with nothing.
#[cfg(not(test))]
unsafe extern "C" fn drain_fixed_heads() {
    let Some(state) = FIXED.get() else { return };
    for i in 0..BUCKET_COUNT {
        // SAFETY: `heads_scan[i]` and `heads_atom[i]` point into Boehm-owned
        // free-list storage; a 0-write to `*head` returns the chain's blocks
        // to the collector.
        unsafe {
            *state.heads_scan[i] = std::ptr::null_mut();
            *state.heads_atom[i] = std::ptr::null_mut();
        }
    }
}

/// The bucket index of `size`, or `None` if `size` is above the top bucket.
/// A request of `size <= 0` would ask for no bytes; `size.max(1) - 1` makes
/// the result `0` for it, which is the same as `size = 1`. `size = 0`
/// requests are codegen-side rejected at the `struct_new` call site, but the
/// `.max(1)` keeps the shift defined.
#[cfg(not(test))]
#[inline]
fn bucket_index(size: usize) -> Option<usize> {
    let i = (size.max(1) - 1) >> 4;
    if i < BUCKET_COUNT { Some(i) } else { None }
}

/// Pops a block from the free list `head`; on an empty list, refills from
/// Boehm (`GC_generic_malloc_many(lb, kind, head)`, where `lb` must be a
/// multiple of `GC_GRANULE_BYTES = 16`, which every [`BUCKET_SIZES`] entry
/// is) and then pops. Under the pressure mode (`PRESSURE.every > 0`), the
/// refill route goes through [`Pressure::alloc`] with [`BOEHM_FIXED`]
/// instead: it returns a single block and does not touch the free list,
/// so the head stays empty and every subsequent allocation takes this slow
/// path too, applying the forced collection and the poison finalizer on
/// every one (DESIGN §5.1.1). Returns null when Boehm cannot satisfy the
/// request.
///
/// The slow path also re-checks the init-time guards: if incremental mode
/// has been turned on or someone has displaced the start callback since
/// [`init_fixed`] published a safe state, the per-size cache is shut off
/// for the rest of the process and this allocation falls through to
/// [`single_from_many`] so a bucket-sized block still has no padding.
///
/// The free list stores the next pointer in the first word of each block;
/// after popping, that word is cleared so the scanned kind does not see a
/// stale next pointer as a root.
///
/// # Safety
///
/// `state` has been published by [`init_fixed`], `head` is one of its free-
/// list slots, `lb` is a multiple of 16 and the block size `kind` is used
/// for, and the caller is the single program thread.
#[cfg(not(test))]
#[inline]
unsafe fn pop_or_refill(
    state: &FixedState,
    head: *mut *mut c_void,
    lb: usize,
    kind: c_int,
    atomic: bool,
) -> *mut c_void {
    debug_assert_eq!(lb & 0xf, 0, "lb must be a GC_GRANULE_BYTES=16 multiple");
    // SAFETY: `head` is a Boehm-owned free-list slot (caller); on the single
    // program thread the read of `*head` cannot race.
    let p = unsafe { *head };
    if !p.is_null() {
        // Fast path: pop. The first word is the free-list link Boehm wrote
        // in; clear it after reading so the scanned kind does not see it
        // as a root, and so the `allockind("alloc,zeroed")` contract on
        // the scanned entry point holds (`clear = 1` on the kind leaves
        // the rest of the block zero already).
        //
        // SAFETY: `p` is a fresh block Boehm gave back for this kind.
        unsafe {
            let next = *(p as *mut *mut c_void);
            *head = next;
            *(p as *mut *mut c_void) = std::ptr::null_mut();
        }
        return p;
    }
    // Slow path. Under pressure mode, this returns a single block through
    // `Pressure::alloc` and leaves the head empty, so every allocation
    // keeps taking this path. Otherwise re-check the batch guards and
    // either refill the bucket or, if a guard has gone, go through
    // `GC_malloc_kind` alone.
    if PRESSURE.every.load(Ordering::Relaxed) > 0 {
        // SAFETY: `init` has run (caller), `BOEHM_FIXED` routes allocations
        // through the custom kinds, and the adapter is `#[inline(never)]`.
        return unsafe { fixed_stressed(lb, atomic) };
    }
    // SAFETY: `state` is the one `init_fixed` published (caller).
    unsafe { verify_batch_guards(state) };
    if !state.batch_enabled.load(Ordering::Relaxed) {
        // Per-size cache is off: allocate one bucket-sized block through
        // `GC_generic_malloc_many` with a local free-list head, so the
        // block is still exactly `lb` bytes (no interior-pointer padding).
        // SAFETY: `init_fixed` has run; `lb` and `kind` are valid for the
        // custom kind.
        return unsafe { single_from_many(lb, kind) };
    }
    // SAFETY: `GC_generic_malloc_many` writes a chain of fresh blocks of
    // size `lb` into `*head` (or leaves it null on failure); `lb` is
    // 16-byte aligned (asserted above).
    unsafe { GC_generic_malloc_many(lb, kind, head) };
    // SAFETY: as above.
    let p = unsafe { *head };
    if p.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: as in the fast-path arm above.
    unsafe {
        let next = *(p as *mut *mut c_void);
        *head = next;
        *(p as *mut *mut c_void) = std::ptr::null_mut();
    }
    p
}

/// The pressure-mode slow path for [`alloc_fixed`]. Kept out of line so
/// the fast path stays five instructions, and so its frame — and Boehm's
/// below it whenever the forced collection runs — is laid out on the
/// stack [`clear_stack`] has just cleared. Mirrors [`stressed`] /
/// [`stressed_malloc`] but routes through [`BOEHM_FIXED`] so the forced
/// collections and poison finalizers land on blocks of the custom kinds.
///
/// # Safety
///
/// [`init`] has run first on the program's thread.
#[cfg(not(test))]
#[inline(never)]
unsafe fn fixed_stressed(size: usize, atomic: bool) -> *mut c_void {
    clear_stack();
    // SAFETY: `BOEHM_FIXED` keeps Boehm's contracts (its allocators call
    // `GC_malloc_kind` on the custom kinds, which match the default
    // kinds' allocation contract), and `init` has run (caller).
    match unsafe { PRESSURE.alloc(&BOEHM_FIXED, size, atomic) } {
        Ok(block) => block,
        Err(Unregistered) => fail(b"TYPHOON_GC_STRESS could not register a poison finalizer"),
    }
}

/// Allocates a block of `size` bytes through the fixed-size fast path. The
/// block comes from the custom scanned kind when `atomic` is false and the
/// custom atomic kind otherwise. `GC_size(result) == size` for every value
/// in [`BUCKET_SIZES`]; sizes outside the bucket set still come out of the
/// custom kinds (so still no interior-pointer padding) but through
/// `GC_malloc_kind` directly.
///
/// Under the pressure mode (DESIGN §5.1.1) the bucket free list is bypassed
/// — the pressure mode's forced collection and poisoning require every
/// allocation to pass through [`Pressure::alloc`], which calls
/// `GC_malloc_kind` on the custom kind and registers a poison finalizer the
/// same way the default path does (see [`BOEHM_FIXED`]).
///
/// Returns null on OOM, which [`crate::ty_alloc_fixed`] turns into a panic.
///
/// # Safety
///
/// [`init`] (and therefore [`init_fixed`]) has run on the single program
/// thread.
#[cfg(not(test))]
#[inline]
pub(crate) unsafe fn alloc_fixed(size: usize, atomic: bool) -> *mut u8 {
    let state = match FIXED.get() {
        Some(state) => state,
        None => return std::ptr::null_mut(),
    };
    let kind = if atomic {
        state.kind_atom
    } else {
        state.kind_scan
    };
    if let Some(i) = bucket_index(size) {
        let bucket_lb = BUCKET_SIZES[i];
        if state.batch_enabled.load(Ordering::Relaxed) {
            let head = if atomic {
                state.heads_atom[i]
            } else {
                state.heads_scan[i]
            };
            // SAFETY: `head` is a free-list slot `init_fixed` got from
            // Boehm; `bucket_lb` is 16-byte aligned; `init` has run.
            // The pressure mode is routed from inside `pop_or_refill`.
            return unsafe { pop_or_refill(state, head, bucket_lb, kind, atomic) as *mut u8 };
        }
        // Batch cache off (incremental mode or a preinstalled start
        // callback): allocate one block at the bucket size through
        // `GC_generic_malloc_many` with a local head. Still no
        // interior-pointer padding, still the right no-cache slow path.
        if PRESSURE.every.load(Ordering::Relaxed) > 0 {
            // SAFETY: as in the pressure arm below.
            return unsafe { fixed_stressed(bucket_lb, atomic) as *mut u8 };
        }
        // SAFETY: `init_fixed` has run; `kind` is one of its custom kinds;
        // `bucket_lb` is a valid 16-byte-aligned block size.
        return unsafe { single_from_many(bucket_lb, kind) as *mut u8 };
    }
    // Above the top bucket: `GC_malloc_kind` adds Boehm's one trailing
    // interior-pointer byte, acceptable for a rare oversized struct.
    if PRESSURE.every.load(Ordering::Relaxed) > 0 {
        // SAFETY: as in the in-bucket pressure arm.
        return unsafe { fixed_stressed(size, atomic) as *mut u8 };
    }
    // SAFETY: `init` has run (caller).
    unsafe { GC_malloc_kind(size, kind) as *mut u8 }
}

/// Allocates exactly one `lb`-byte block of `kind` through
/// `GC_generic_malloc_many` with a local free-list head. The remaining
/// blocks in the returned chain become unreachable immediately and are
/// reclaimed on the next collection; the one block we hand back carries
/// no interior-pointer padding, so a bucket-sized request still occupies
/// exactly its bucket size when the per-size cache is off.
///
/// # Safety
///
/// [`init_fixed`] has run on the program's thread; `lb` is a multiple of
/// 16 (`GC_GRANULE_BYTES`) and the block size `kind` is used for.
#[cfg(not(test))]
#[inline(never)]
unsafe fn single_from_many(lb: usize, kind: c_int) -> *mut c_void {
    let mut head: *mut c_void = std::ptr::null_mut();
    let head_ptr = std::ptr::from_mut(&mut head);
    // SAFETY: `GC_generic_malloc_many` writes a chain of fresh blocks of
    // size `lb` through `*head_ptr`, or leaves it null on failure.
    unsafe { GC_generic_malloc_many(lb, kind, head_ptr) };
    if head.is_null() {
        return std::ptr::null_mut();
    }
    // Clear the next-pointer word so the block reads as all-zero; the
    // rest of the chain is now unreachable and will be reclaimed.
    // SAFETY: `head` is a `lb`-byte block Boehm returned for `kind`.
    unsafe { *(head as *mut *mut c_void) = std::ptr::null_mut() };
    head
}

/// A [`Collector`] that routes allocation through the custom kinds. Used by
/// the pressure mode so that every forced collection and every poison
/// finalizer applies to blocks of the custom kinds.
#[cfg(not(test))]
static BOEHM_FIXED: Collector = Collector {
    malloc: fixed_malloc_scan,
    malloc_atomic: fixed_malloc_atom,
    gcollect: GC_gcollect,
    should_invoke_finalizers: GC_should_invoke_finalizers,
    invoke_finalizers: GC_invoke_finalizers,
    register_finalizer: GC_register_finalizer_no_order,
    size: GC_size,
};

/// `GC_malloc_kind` with the scanned custom kind; the pressure mode's
/// `malloc` for `BOEHM_FIXED`.
///
/// # Safety
///
/// [`init_fixed`] has run on the program's thread.
#[cfg(not(test))]
unsafe extern "C" fn fixed_malloc_scan(size: usize) -> *mut c_void {
    let state = match FIXED.get() {
        Some(state) => state,
        None => return std::ptr::null_mut(),
    };
    // SAFETY: `init_fixed` has published a live kind id (caller).
    unsafe { GC_malloc_kind(size, state.kind_scan) }
}

/// `GC_malloc_kind` with the atomic custom kind; the pressure mode's
/// `malloc_atomic` for `BOEHM_FIXED`.
///
/// # Safety
///
/// [`init_fixed`] has run on the program's thread.
#[cfg(not(test))]
unsafe extern "C" fn fixed_malloc_atom(size: usize) -> *mut c_void {
    let state = match FIXED.get() {
        Some(state) => state,
        None => return std::ptr::null_mut(),
    };
    // SAFETY: as above.
    unsafe { GC_malloc_kind(size, state.kind_atom) }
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
