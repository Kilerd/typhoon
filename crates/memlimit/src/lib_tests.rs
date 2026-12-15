//! The limit arithmetic, the message, and the allocator's bookkeeping.
//!
//! The expected numbers are written out rather than computed from the
//! constants under test.

use std::sync::{Mutex, MutexGuard, PoisonError};

use super::*;

#[test]
fn limit_grows_with_the_source_up_to_the_cap() {
    let budget = Budget {
        base: 10 * MIB,
        per_source_byte: 100,
        cap: 20 * MIB,
    };
    assert_eq!(budget.limit_for(0), 10_485_760);
    assert_eq!(budget.limit_for(1000), 10_585_760);
    // 10 MiB more takes 104,857.6 bytes of source.
    assert_eq!(budget.limit_for(104_857), 20_971_460);
    assert_eq!(budget.limit_for(104_858), 20_971_520);
    assert_eq!(budget.limit_for(usize::MAX), 20_971_520);
}

#[test]
fn a_sum_too_large_for_a_usize_comes_to_the_cap() {
    let base_near_the_top = Budget {
        base: usize::MAX - 5,
        per_source_byte: 1,
        cap: 1000,
    };
    assert_eq!(base_near_the_top.limit_for(10), 1000);
    let huge_share = Budget {
        base: 1,
        per_source_byte: usize::MAX,
        cap: 77,
    };
    assert_eq!(huge_share.limit_for(2), 77);
}

#[test]
fn the_playground_limit_stops_at_1_gib() {
    assert_eq!(PLAYGROUND_BUDGET.limit_for(0), 67_108_864);
    assert_eq!(PLAYGROUND_BUDGET.limit_for(1000), 68_132_864);
    // 64 MiB + 1024 × 983,040 bytes is exactly 1 GiB.
    assert_eq!(PLAYGROUND_BUDGET.limit_for(983_039), 1_073_740_800);
    assert_eq!(PLAYGROUND_BUDGET.limit_for(983_040), 1_073_741_824);
    assert_eq!(PLAYGROUND_BUDGET.limit_for(983_041), 1_073_741_824);
    // From 4,128,768 bytes the sum no longer fits in a wasm32 `usize`.
    assert_eq!(PLAYGROUND_BUDGET.limit_for(4_128_767), 1_073_741_824);
    assert_eq!(PLAYGROUND_BUDGET.limit_for(4_128_768), 1_073_741_824);
    assert_eq!(PLAYGROUND_BUDGET.limit_for(usize::MAX), 1_073_741_824);
}

#[test]
fn the_cli_limit_grows_without_reaching_no_limit() {
    assert_eq!(CLI_BUDGET.limit_for(0), 268_435_456);
    assert_eq!(CLI_BUDGET.limit_for(1000), 269_459_456);
    assert_eq!(CLI_BUDGET.limit_for(1 << 20), 1_342_177_280);
    assert_eq!(CLI_BUDGET.limit_for(usize::MAX), usize::MAX / 2);
}

#[test]
fn message_rounds_down_to_whole_mib() {
    assert_eq!(
        Message::new(300 * MIB + MIB / 2).as_str(),
        "error: compiling this program would take more than 300 MiB of memory"
    );
    assert_eq!(
        Message::new(MIB - 1).as_str(),
        "error: compiling this program would take more than 0 MiB of memory"
    );
}

#[test]
fn message_fits_the_largest_limit() {
    let text = format!(
        "error: compiling this program would take more than {} MiB of memory",
        usize::MAX / MIB
    );
    assert_eq!(Message::new(usize::MAX).as_str(), text);
}

/// How many refusals were reported since [`fresh`] or the last
/// [`take_reported`], and the limit the last one reported.
static REPORTS: AtomicUsize = AtomicUsize::new(0);
static REPORTED: AtomicUsize = AtomicUsize::new(0);

fn record(limit: usize) {
    REPORTED.store(limit, Ordering::Relaxed);
    REPORTS.fetch_add(1, Ordering::Relaxed);
}

/// The limit reported since the last call, if any.
fn take_reported() -> Option<usize> {
    (REPORTS.swap(0, Ordering::Relaxed) > 0).then(|| REPORTED.load(Ordering::Relaxed))
}

fn capped() -> Capped {
    // SAFETY: `record` only stores into two atomics: it neither unwinds nor
    // allocates.
    unsafe { Capped::new(record) }
}

fn layout(size: usize) -> Layout {
    Layout::from_size_align(size, 8).expect("valid layout")
}

/// Serialises the tests below: the allocator keeps its count in statics.
static SERIAL: Mutex<()> = Mutex::new(());

/// Takes [`SERIAL`] and starts the count afresh: nothing live, no limit, and
/// no thread keeping credit, so that the calling thread, the first to
/// allocate, is the one that will. The harness itself allocates through
/// `System`, never through `Capped`, so the count is what the test allocates.
fn fresh() -> MutexGuard<'static, ()> {
    let serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
    LIVE.store(0, Ordering::Relaxed);
    LIMIT.store(usize::MAX, Ordering::Relaxed);
    CLAIMED.store(false, Ordering::Relaxed);
    LOCAL.with(|local| {
        local.role.set(Role::Unknown);
        local.credit.set(0);
    });
    REPORTS.store(0, Ordering::Relaxed);
    serial
}

/// A block allocated on one thread and freed on another.
struct Block(*mut u8);

// SAFETY: the block is only used by one thread at a time, through the
// allocator, which may free it on any thread.
unsafe impl Send for Block {}

impl Block {
    /// The block's address. Taking `self` makes a closure that calls it
    /// capture the whole `Block`, which is `Send`, not the bare pointer.
    fn into_ptr(self) -> *mut u8 {
        self.0
    }
}

#[test]
fn capped_counts_live_bytes_and_refuses_past_the_limit() {
    let _serial = fresh();
    let alloc = capped();
    assert_eq!(live(), 0);
    set_limit(1000);

    // SAFETY: each block is used only with the layout it was allocated with,
    // and freed exactly once.
    unsafe {
        let a = alloc.alloc(layout(600));
        assert!(!a.is_null());
        assert_eq!(live(), 600);
        assert_eq!(take_reported(), None);

        // 600 + 600 > 1000: refused, reported, not counted.
        assert!(alloc.alloc(layout(600)).is_null());
        assert_eq!(take_reported(), Some(1000));
        assert_eq!(live(), 600);
        assert!(alloc.alloc_zeroed(layout(401)).is_null());
        assert_eq!(take_reported(), Some(1000));

        // Exactly at the limit is allowed.
        let b = alloc.alloc_zeroed(layout(400));
        assert!(!b.is_null());
        assert_eq!(live(), 1000);
        alloc.dealloc(b, layout(400));
        assert_eq!(live(), 600);

        // Growing needs room for the old and the new block at once, since it
        // may move; afterwards only the new size is live.
        assert!(alloc.realloc(a, layout(600), 700).is_null());
        assert_eq!(take_reported(), Some(1000));
        assert_eq!(live(), 600);
        alloc.dealloc(a, layout(600));
        let a = alloc.alloc(layout(300));
        assert!(!a.is_null());
        let a = alloc.realloc(a, layout(300), 600);
        assert!(!a.is_null());
        assert_eq!(live(), 600);

        // Shrinking gives the difference back.
        let a = alloc.realloc(a, layout(600), 100);
        assert!(!a.is_null());
        assert_eq!(live(), 100);

        // Without a limit nothing is refused.
        clear_limit();
        let c = alloc.alloc(layout(1 << 20));
        assert!(!c.is_null());
        assert_eq!(live(), 100 + (1 << 20));
        alloc.dealloc(c, layout(1 << 20));
        alloc.dealloc(a, layout(100));
    }
    assert_eq!(live(), 0);
    assert_eq!(take_reported(), None);
}

#[test]
fn lowering_the_limit_voids_the_bytes_counted_ahead() {
    let _serial = fresh();
    let alloc = capped();
    // SAFETY: as in `capped_counts_live_bytes_and_refuses_past_the_limit`.
    unsafe {
        // Without a limit, one byte counts a chunk ahead, and freeing it
        // keeps that byte as well.
        let one = alloc.alloc(layout(1));
        alloc.dealloc(one, layout(1));
        assert_eq!(LIVE.load(Ordering::Relaxed), 65_537);
        assert_eq!(live(), 0);

        // Those 65,537 bytes were counted under no limit: under a limit of
        // one byte, two are refused, and the old count is given back.
        set_limit(1);
        assert!(alloc.alloc(layout(2)).is_null());
        assert_eq!(take_reported(), Some(1));
        assert_eq!(LIVE.load(Ordering::Relaxed), 0);
        let one = alloc.alloc(layout(1));
        assert!(!one.is_null());
        assert_eq!(live(), 1);
        assert!(alloc.alloc(layout(1)).is_null());
        assert_eq!(take_reported(), Some(1));

        // Raising it allows more again.
        set_limit(10);
        let nine = alloc.alloc(layout(9));
        assert!(!nine.is_null());
        assert_eq!(live(), 10);
        clear_limit();
        let more = alloc.alloc(layout(100));
        assert!(!more.is_null());
        alloc.dealloc(more, layout(100));
        alloc.dealloc(nine, layout(9));
        alloc.dealloc(one, layout(1));
    }
    assert_eq!(live(), 0);
    assert_eq!(take_reported(), None);
}

#[test]
fn threads_that_end_leave_nothing_counted() {
    let _serial = fresh();
    let alloc = &capped();
    // SAFETY (every block below): used only with the layout it was allocated
    // with, and freed exactly once, here or on the other thread.
    unsafe {
        // This thread allocates first, so it is the one that keeps credit.
        let first = alloc.alloc(layout(8));
        alloc.dealloc(first, layout(8));
    }
    assert_eq!(live(), 0);

    for _ in 0..8 {
        // SAFETY: as above.
        let mine = Block(unsafe { alloc.alloc(layout(100)) });
        let theirs = std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    // SAFETY: as above.
                    unsafe {
                        let own = alloc.alloc(layout(1));
                        alloc.dealloc(own, layout(1));
                        alloc.dealloc(mine.into_ptr(), layout(100));
                        Block(alloc.alloc(layout(300)))
                    }
                })
                .join()
                .expect("the thread allocates and frees")
        });
        // SAFETY: as above.
        unsafe { alloc.dealloc(theirs.into_ptr(), layout(300)) };
        assert_eq!(live(), 0);
    }
}

#[test]
fn a_refused_allocation_never_shows_in_the_count() {
    let _serial = fresh();
    let alloc = capped();
    // SAFETY: as in `capped_counts_live_bytes_and_refuses_past_the_limit`.
    unsafe {
        // This thread keeps the credit, so the two below count every
        // allocation in the shared count.
        let first = alloc.alloc(layout(8));
        alloc.dealloc(first, layout(8));
    }
    set_limit(LIVE.load(Ordering::Relaxed) + 1024);

    // One thread keeps asking for more than is left, the other for a byte at
    // a time, which always fits: had the first counted its request before
    // checking it, the second would at times have found no room.
    let done = AtomicBool::new(false);
    let small_refused = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                // SAFETY: a refused allocation returns null; one that is not
                // would be freed with its layout.
                unsafe {
                    let big = alloc.alloc(layout(CHUNK + 1));
                    if !big.is_null() {
                        alloc.dealloc(big, layout(CHUNK + 1));
                    }
                }
            }
        });
        scope.spawn(|| {
            for _ in 0..200_000 {
                // SAFETY: as above.
                unsafe {
                    let byte = alloc.alloc(layout(1));
                    if byte.is_null() {
                        small_refused.fetch_add(1, Ordering::Relaxed);
                    } else {
                        alloc.dealloc(byte, layout(1));
                    }
                }
            }
            done.store(true, Ordering::Relaxed);
        });
    });
    assert_eq!(small_refused.load(Ordering::Relaxed), 0);
    clear_limit();
}

#[test]
fn a_count_past_usize_max_is_over_a_set_limit() {
    let _serial = fresh();
    LIVE.store(usize::MAX - 10, Ordering::Relaxed);
    set_limit(usize::MAX - 1);
    assert_eq!(commit(100, 0), Err(Refused::Limit(usize::MAX - 1)));
    assert_eq!(LIVE.load(Ordering::Relaxed), usize::MAX - 10);
    // The chunk ahead is left out when it does not fit, in the limit or in
    // a `usize`.
    assert_eq!(commit(5, CHUNK), Ok(0));
    assert_eq!(LIVE.load(Ordering::Relaxed), usize::MAX - 5);
    assert_eq!(commit(5, CHUNK), Err(Refused::Limit(usize::MAX - 1)));

    // Through the allocator, the hook hears of it.
    let alloc = capped();
    // SAFETY: the allocation is refused, so there is nothing to free.
    unsafe { assert!(alloc.alloc(layout(100)).is_null()) };
    assert_eq!(take_reported(), Some(usize::MAX - 1));

    // With no limit set, a count that does not fit is refused unreported:
    // no system allocator could serve it either.
    clear_limit();
    assert_eq!(commit(100, 0), Err(Refused::Unrepresentable));
    // SAFETY: as above.
    unsafe { assert!(alloc.alloc(layout(100)).is_null()) };
    assert_eq!(take_reported(), None);
    LIVE.store(0, Ordering::Relaxed);
}

#[test]
fn what_the_system_allocator_refuses_is_not_counted() {
    let _serial = fresh();
    let alloc = capped();
    // Valid, and more than any system allocator can serve.
    let huge = Layout::from_size_align(isize::MAX.unsigned_abs() - 7, 8).expect("valid layout");
    // SAFETY: `small` is used only with its layout and freed once; the
    // refused calls return null and leave it as it was.
    unsafe {
        let small = alloc.alloc(layout(64));
        assert!(!small.is_null());
        assert!(alloc.alloc(huge).is_null());
        assert!(alloc.alloc_zeroed(huge).is_null());
        assert!(alloc.realloc(small, layout(64), huge.size()).is_null());
        assert_eq!(live(), 64);
        alloc.dealloc(small, layout(64));
    }
    assert_eq!(live(), 0);
    assert_eq!(take_reported(), None);
}
