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
    /// `GC_invoke_finalizers`.
    Finalize,
    /// `GC_malloc` (`atomic` false) or `GC_malloc_atomic`.
    Alloc { atomic: bool },
    /// A finalizer registered on a block of that kind.
    Register { atomic: bool },
}

use Event::{Alloc, Collect, Finalize, Register};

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
struct Registration {
    block: *mut c_void,
    finalizer: Option<Finalizer>,
    data: *mut c_void,
}

thread_local! {
    static EVENTS: RefCell<Vec<Event>> = const { RefCell::new(Vec::new()) };
    static BLOCKS: RefCell<Vec<Block>> = const { RefCell::new(Vec::new()) };
    static REGISTRATIONS: RefCell<Vec<Registration>> = const { RefCell::new(Vec::new()) };
    /// What `GC_should_invoke_finalizers` answers.
    static PENDING: Cell<bool> = const { Cell::new(false) };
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

fn record(event: Event) {
    EVENTS.with_borrow_mut(|events| events.push(event));
}

/// A new block of `size` bytes, all [`FILL`], followed by [`GUARD`] more.
fn new_block(size: usize, atomic: bool) -> *mut c_void {
    record(Alloc { atomic });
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
    c_int::from(PENDING.get())
}

extern "C" fn rec_invoke_finalizers() -> c_int {
    record(Finalize);
    PENDING.set(false);
    0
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
    PENDING.set(false);
    REGISTER_FAILS.set(false);
    let pressure = Pressure::new();
    pressure.configure(stress);
    pressure
}

/// `pressure.alloc` on the recorder.
fn alloc(pressure: &Pressure, size: usize, atomic: bool) -> Result<*mut c_void, Unregistered> {
    // SAFETY: the recorder keeps Boehm's contracts: its allocators return new
    // buffers of at least `size` bytes, and it accepts every registration.
    unsafe { pressure.alloc(&RECORDER, size, atomic) }
}

fn events() -> Vec<Event> {
    EVENTS.with_borrow(Clone::clone)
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
fn a_period_of_two_collects_before_every_second_and_poison_registers_both_kinds() {
    let pressure = pressure(Stress {
        every: 2,
        poison: true,
    });
    for atomic in [false, true, false, true] {
        alloc(&pressure, 16, atomic).unwrap();
    }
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
    let recorder = std::ptr::from_ref(&RECORDER).cast_mut().cast::<c_void>();
    REGISTRATIONS.with_borrow(|registrations| {
        for registration in registrations {
            let finalizer = registration.finalizer.expect("a finalizer");
            assert!(std::ptr::fn_addr_eq(finalizer, poison_block as Finalizer));
            assert_eq!(registration.data, recorder);
        }
    });
}

#[test]
fn pending_finalizers_run_before_the_allocation_only_when_poisoning() {
    let poisoning = pressure(Stress {
        every: 4,
        poison: true,
    });
    PENDING.set(true);
    alloc(&poisoning, 16, false).unwrap();
    let expected = [
        Finalize,
        Alloc { atomic: false },
        Register { atomic: false },
    ];
    assert_eq!(events(), expected);

    let plain = pressure(Stress {
        every: 4,
        poison: false,
    });
    PENDING.set(true);
    alloc(&plain, 16, false).unwrap();
    assert_eq!(events(), [Alloc { atomic: false }]);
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

#[test]
fn the_finalizer_fills_the_whole_block_and_nothing_past_it() {
    let pressure = pressure(Stress {
        every: 1,
        poison: true,
    });
    let block = alloc(&pressure, 24, false).unwrap();
    let (registered, finalizer, data) = REGISTRATIONS.with_borrow(|registrations| {
        let registration = &registrations[0];
        (
            registration.block,
            registration.finalizer,
            registration.data,
        )
    });
    assert_eq!(registered, block);
    let finalizer = finalizer.expect("a finalizer");
    // SAFETY: `block` is a recorder block registered with `data`, the
    // recorder, and nothing else uses it, as Boehm would guarantee.
    unsafe { finalizer(block, data) };
    // SAFETY: the recorder made `block` 24 + `GUARD` readable bytes.
    let bytes = unsafe { std::slice::from_raw_parts(block.cast::<u8>(), 24 + GUARD) };
    assert!(bytes[..24].iter().all(|&byte| byte == POISON_BYTE));
    assert!(bytes[24..].iter().all(|&byte| byte == FILL));
}
