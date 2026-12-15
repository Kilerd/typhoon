//! Unit tests for the GC pressure mode (DESIGN §5.1.1): the `TYPHOON_GC_STRESS`
//! syntax, and [`Pressure::alloc`] and [`poison_block`] against a recorder that
//! stands in for Boehm.

use std::cell::{Cell, RefCell};
use std::ffi::{c_int, c_void};

use super::{Collector, Finalizer, POISON_BYTE, Pressure, Stress, Unregistered, poison_block};

#[test]
fn stress_takes_a_period() {
    let stress = Stress::parse("16").expect("a period");
    assert_eq!(stress.every, 16);
    assert!(!stress.poison);
}

#[test]
fn stress_takes_a_period_and_poison() {
    let stress = Stress::parse("1,poison").expect("a period and poison");
    assert_eq!(stress.every, 1);
    assert!(stress.poison);
}

#[test]
fn stress_rejects_everything_else() {
    for bad in [
        "",
        "0",
        "0,poison",
        "-1",
        " 16",
        "16 ",
        "16,",
        "16,Poison",
        "16,poison,poison",
        "poison",
        "x",
    ] {
        assert_eq!(Stress::parse(bad), None, "{bad:?}");
    }
}

/// What the recorder was asked to do, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Event {
    /// `GC_gcollect`.
    Collect,
    /// A collection inside an allocation or a registration queued an
    /// earlier block for finalization.
    Queue,
    /// `GC_invoke_finalizers`.
    Finalize,
    /// `GC_malloc` (`atomic` false) or `GC_malloc_atomic`.
    Alloc { atomic: bool },
    /// A finalizer registered on a block of that kind.
    Register { atomic: bool },
}

use Event::{Alloc, Collect, Finalize, Queue, Register};

/// Where the recorder simulates a collection of its own, as Boehm may run
/// one inside a large allocation or while growing its finalizer table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Inside {
    Malloc,
    Register,
}

/// Bytes after every recorder block that the finalizer must leave alone.
const GUARD: usize = 8;
/// What a recorder block holds until it is poisoned.
const FILL: u8 = 0x11;

/// A block the recorder handed out.
struct Block {
    base: *mut c_void,
    size: usize,
    atomic: bool,
}

/// A finalizer registration the recorder took.
#[derive(Clone, Copy)]
struct Registration {
    block: *mut c_void,
    finalizer: Option<Finalizer>,
    data: *mut c_void,
}

thread_local! {
    static EVENTS: RefCell<Vec<Event>> = const { RefCell::new(Vec::new()) };
    static BLOCKS: RefCell<Vec<Block>> = const { RefCell::new(Vec::new()) };
    static REGISTRATIONS: RefCell<Vec<Registration>> = const { RefCell::new(Vec::new()) };
    /// Registrations a collection has queued, for `GC_invoke_finalizers`.
    static QUEUED: RefCell<Vec<Registration>> = const { RefCell::new(Vec::new()) };
    /// Where the next simulated collection happens, if one is due.
    static COLLECT_INSIDE: Cell<Option<Inside>> = const { Cell::new(None) };
    /// Whether registration fails as Boehm's does without memory for it.
    static REGISTER_FAILS: Cell<bool> = const { Cell::new(false) };
}

/// The recorder, in place of Boehm's functions.
static RECORDER: Collector = Collector {
    malloc: rec_malloc,
    malloc_atomic: rec_malloc_atomic,
    gcollect: rec_gcollect,
    should_invoke_finalizers: rec_should_invoke_finalizers,
    invoke_finalizers: rec_invoke_finalizers,
    register_finalizer: rec_register_finalizer,
    size: rec_size,
};

/// The client data every registration must carry: the recorder itself.
fn recorder_data() -> *mut c_void {
    std::ptr::from_ref(&RECORDER).cast_mut().cast()
}

fn record(event: Event) {
    EVENTS.with_borrow_mut(|events| events.push(event));
}

/// Queues the first registered block if a simulated collection is due
/// `inside` this call, as a collection there that finds it unreachable would.
fn collect_inside(inside: Inside) {
    if COLLECT_INSIDE.get() != Some(inside) {
        return;
    }
    COLLECT_INSIDE.set(None);
    if let Some(first) = REGISTRATIONS.with_borrow(|registrations| registrations.first().copied()) {
        record(Queue);
        QUEUED.with_borrow_mut(|queued| queued.push(first));
    }
}

/// A new block of `size` bytes, all [`FILL`], followed by [`GUARD`] more.
fn new_block(size: usize, atomic: bool) -> *mut c_void {
    record(Alloc { atomic });
    collect_inside(Inside::Malloc);
    let base = Box::leak(vec![FILL; size + GUARD].into_boxed_slice())
        .as_mut_ptr()
        .cast::<c_void>();
    BLOCKS.with_borrow_mut(|blocks| blocks.push(Block { base, size, atomic }));
    base
}

/// The size and kind of the recorder block at `base`; `(0, false)` for none.
fn block_at(base: *const c_void) -> (usize, bool) {
    BLOCKS.with_borrow(|blocks| {
        blocks
            .iter()
            .find(|block| block.base.cast_const() == base)
            .map_or((0, false), |block| (block.size, block.atomic))
    })
}

extern "C" fn rec_malloc(size: usize) -> *mut c_void {
    new_block(size, false)
}

extern "C" fn rec_malloc_atomic(size: usize) -> *mut c_void {
    new_block(size, true)
}

extern "C" fn rec_gcollect() {
    record(Collect);
}

extern "C" fn rec_should_invoke_finalizers() -> c_int {
    c_int::from(QUEUED.with_borrow(|queued| !queued.is_empty()))
}

/// Runs the finalizer of every queued registration, as Boehm does.
extern "C" fn rec_invoke_finalizers() -> c_int {
    record(Finalize);
    let queued = QUEUED.take();
    for registration in &queued {
        if let Some(finalizer) = registration.finalizer {
            // SAFETY: the registration is of a recorder block, with the
            // client data it was registered with, and the block is not used
            // by anything else.
            unsafe { finalizer(registration.block, registration.data) };
        }
    }
    c_int::try_from(queued.len()).unwrap_or(c_int::MAX)
}

/// Records the registration and, unless [`REGISTER_FAILS`], reports what
/// Boehm does for a block that had no finalizer: none replaced.
///
/// # Safety
///
/// Each output is null or valid for writes, as `gc.h` requires.
unsafe extern "C" fn rec_register_finalizer(
    block: *mut c_void,
    finalizer: Option<Finalizer>,
    data: *mut c_void,
    old_finalizer: *mut Option<Finalizer>,
    old_data: *mut *mut c_void,
) {
    record(Register {
        atomic: block_at(block).1,
    });
    collect_inside(Inside::Register);
    REGISTRATIONS.with_borrow_mut(|registrations| {
        registrations.push(Registration {
            block,
            finalizer,
            data,
        });
    });
    if REGISTER_FAILS.get() {
        return;
    }
    if !old_finalizer.is_null() {
        // SAFETY: a non-null output is valid for writes (caller).
        unsafe { old_finalizer.write(None) };
    }
    if !old_data.is_null() {
        // SAFETY: as above.
        unsafe { old_data.write(std::ptr::null_mut()) };
    }
}

extern "C" fn rec_size(block: *const c_void) -> usize {
    block_at(block).0
}

/// A pressure mode set to `stress`, with the recorder reset.
fn pressure(stress: Stress) -> Pressure {
    EVENTS.with_borrow_mut(Vec::clear);
    BLOCKS.with_borrow_mut(Vec::clear);
    REGISTRATIONS.with_borrow_mut(Vec::clear);
    QUEUED.with_borrow_mut(Vec::clear);
    COLLECT_INSIDE.set(None);
    REGISTER_FAILS.set(false);
    let pressure = Pressure::new();
    pressure.configure(stress);
    pressure
}

/// `pressure.alloc` on the recorder.
fn alloc(pressure: &Pressure, size: usize, atomic: bool) -> Result<*mut c_void, Unregistered> {
    // SAFETY: the recorder keeps Boehm's contracts: its allocators return new
    // buffers of at least `size` bytes, it accepts every registration, and it
    // runs only the finalizers registered with it.
    unsafe { pressure.alloc(&RECORDER, size, atomic) }
}

fn events() -> Vec<Event> {
    EVENTS.with_borrow(Clone::clone)
}

/// Whether the recorder block at `block` holds `size` poison bytes followed
/// by an untouched [`GUARD`].
fn poisoned(block: *mut c_void, size: usize) -> bool {
    // SAFETY: the recorder made `block` `size` + `GUARD` readable bytes.
    let bytes = unsafe { std::slice::from_raw_parts(block.cast::<u8>(), size + GUARD) };
    bytes[..size].iter().all(|&byte| byte == POISON_BYTE)
        && bytes[size..].iter().all(|&byte| byte == FILL)
}

#[test]
fn a_period_of_one_collects_before_every_allocation() {
    let pressure = pressure(Stress {
        every: 1,
        poison: false,
    });
    for atomic in [false, true, false] {
        assert!(!alloc(&pressure, 16, atomic).unwrap().is_null());
    }
    let expected = [
        Collect,
        Alloc { atomic: false },
        Collect,
        Alloc { atomic: true },
        Collect,
        Alloc { atomic: false },
    ];
    assert_eq!(events(), expected);
}

#[test]
fn a_period_of_two_collects_before_every_second_and_poisons_both_kinds() {
    let pressure = pressure(Stress {
        every: 2,
        poison: true,
    });
    let blocks: Vec<_> = [false, true, false, true]
        .into_iter()
        .map(|atomic| alloc(&pressure, 16, atomic).unwrap())
        .collect();
    let expected = [
        Alloc { atomic: false },
        Register { atomic: false },
        Collect,
        Alloc { atomic: true },
        Register { atomic: true },
        Alloc { atomic: false },
        Register { atomic: false },
        Collect,
        Alloc { atomic: true },
        Register { atomic: true },
    ];
    assert_eq!(events(), expected);
    let registrations = REGISTRATIONS.with_borrow(Clone::clone);
    assert_eq!(registrations.len(), blocks.len());
    for (registration, &block) in registrations.iter().zip(&blocks) {
        assert_eq!(registration.block, block);
        assert_eq!(registration.data, recorder_data());
        assert!(!poisoned(block, 16));
        let finalizer = registration.finalizer.expect("a finalizer");
        // SAFETY: `block` is a recorder block registered with `data`, the
        // recorder, and nothing else uses it, as Boehm would guarantee.
        unsafe { finalizer(block, registration.data) };
        assert!(poisoned(block, 16), "{} of {block:?}", block_at(block).1);
    }
}

#[test]
fn queued_finalizers_run_before_the_allocation_only_when_poisoning() {
    for poison in [true, false] {
        let pressure = pressure(Stress { every: 4, poison });
        let old = new_block(24, false);
        QUEUED.with_borrow_mut(|queued| {
            queued.push(Registration {
                block: old,
                finalizer: Some(poison_block),
                data: recorder_data(),
            });
        });
        alloc(&pressure, 16, false).unwrap();
        let mut expected = vec![Alloc { atomic: false }];
        if poison {
            expected.extend([
                Finalize,
                Alloc { atomic: false },
                Register { atomic: false },
            ]);
        } else {
            expected.push(Alloc { atomic: false });
        }
        assert_eq!(events(), expected, "poison {poison}");
        assert_eq!(poisoned(old, 24), poison, "poison {poison}");
    }
}

#[test]
fn blocks_queued_during_the_allocation_or_registration_are_poisoned_before_it_returns() {
    for inside in [Inside::Malloc, Inside::Register] {
        let pressure = pressure(Stress {
            every: 64,
            poison: true,
        });
        let old = alloc(&pressure, 24, false).unwrap();
        COLLECT_INSIDE.set(Some(inside));
        alloc(&pressure, 8, true).unwrap();
        let tail = match inside {
            Inside::Malloc => [Alloc { atomic: true }, Queue, Register { atomic: true }],
            Inside::Register => [Alloc { atomic: true }, Register { atomic: true }, Queue],
        };
        let mut expected = vec![Alloc { atomic: false }, Register { atomic: false }];
        expected.extend(tail);
        expected.push(Finalize);
        assert_eq!(events(), expected, "{inside:?}");
        assert!(poisoned(old, 24), "{inside:?}");
        assert!(QUEUED.with_borrow(Vec::is_empty), "{inside:?}");
    }
}

#[test]
fn a_registration_boehm_could_not_make_is_reported() {
    let pressure = pressure(Stress {
        every: 4,
        poison: true,
    });
    REGISTER_FAILS.set(true);
    assert_eq!(alloc(&pressure, 16, true), Err(Unregistered));
}
