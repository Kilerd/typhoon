//! The limit arithmetic, the message, and the allocator's bookkeeping.
//!
//! The expected numbers are written out rather than computed from the
//! constants under test.

use std::ptr::NonNull;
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

/// The hook of the allocator under test: it records the refusal and
/// returns, so the allocation fails with null and the test goes on.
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

/// Allocates `size` bytes through `alloc`, and checks that it served them.
fn take(alloc: &Capped, size: usize) -> NonNull<u8> {
    assert_ne!(size, 0, "an allocator is never asked for zero bytes");
    // SAFETY: the layout is not zero-sized.
    let block = unsafe { alloc.alloc(layout(size)) };
    NonNull::new(block).expect("the allocation is served")
}

/// Whether `alloc` refuses `size` bytes. A block it serves instead is
/// leaked: the test fails on it anyway.
fn refuses(alloc: &Capped, size: usize) -> bool {
    assert_ne!(size, 0, "an allocator is never asked for zero bytes");
    // SAFETY: the layout is not zero-sized.
    unsafe { alloc.alloc(layout(size)) }.is_null()
}

/// Frees `block`.
///
/// # Safety
///
/// `block` was allocated through `alloc` for `size` bytes (by [`take`], or
/// last resized to `size` by [`resize`]), is not freed yet, and is not used
/// again.
unsafe fn give(alloc: &Capped, block: NonNull<u8>, size: usize) {
    // SAFETY: the caller's: `block` is a live allocation of `alloc` with
    // `layout(size)`, freed this once.
    unsafe { alloc.dealloc(block.as_ptr(), layout(size)) }
}

/// Resizes `block` from `size` to `new_size` bytes: the moved block, or
/// `None` if `alloc` refused, in which case `block` is left as it was.
///
/// # Safety
///
/// `block` is a live allocation of `alloc` for `size` bytes. If this returns
/// a block, `block` is not used again.
unsafe fn resize(
    alloc: &Capped,
    block: NonNull<u8>,
    size: usize,
    new_size: usize,
) -> Option<NonNull<u8>> {
    // Checks that `new_size`, rounded up to the alignment, fits in an `isize`.
    let new_layout = layout(new_size);
    assert_ne!(
        new_layout.size(),
        0,
        "an allocator is never asked for zero bytes"
    );
    // SAFETY: the caller's for `block` and `layout(size)`; `new_layout` shows
    // that `new_size` is not zero and fits in an `isize` once rounded up.
    NonNull::new(unsafe { alloc.realloc(block.as_ptr(), layout(size), new_layout.size()) })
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
struct Block(NonNull<u8>);

// SAFETY: a block is memory from the system allocator, which may free it on
// any thread, and only the one thread that holds the `Block` uses it.
unsafe impl Send for Block {}

impl Block {
    /// The block. Taking `self` makes a closure that calls it capture the
    /// whole `Block`, which is `Send`, not the bare pointer.
    fn into_inner(self) -> NonNull<u8> {
        self.0
    }
}

#[test]
fn capped_counts_live_bytes_and_refuses_past_the_limit() {
    let _serial = fresh();
    let alloc = &capped();
    assert_eq!(live(), 0);
    set_limit(1000);

    let a = take(alloc, 600);
    assert_eq!(live(), 600);
    assert_eq!(take_reported(), None);

    // 600 + 600 > 1000: refused, reported, not counted.
    assert!(refuses(alloc, 600));
    assert_eq!(take_reported(), Some(1000));
    assert_eq!(live(), 600);
    // SAFETY: the layout is not zero-sized. Were the block served, the
    // assertion would fail, leaking it.
    assert!(unsafe { alloc.alloc_zeroed(layout(401)) }.is_null());
    assert_eq!(take_reported(), Some(1000));

    // Exactly at the limit is allowed.
    // SAFETY: the layout is not zero-sized.
    let b = NonNull::new(unsafe { alloc.alloc_zeroed(layout(400)) }).expect("served");
    assert_eq!(live(), 1000);
    // SAFETY: `b` was allocated just above for 400 bytes, and is not used
    // again.
    unsafe { give(alloc, b, 400) };
    assert_eq!(live(), 600);

    // Growing needs room for the old and the new block at once, since it
    // may move; afterwards only the new size is live.
    // SAFETY: `a` was taken for 600 bytes, and is still live.
    assert_eq!(unsafe { resize(alloc, a, 600, 700) }, None);
    assert_eq!(take_reported(), Some(1000));
    assert_eq!(live(), 600);
    // SAFETY: the refused resize left `a` live at 600 bytes; it is not used
    // again.
    unsafe { give(alloc, a, 600) };
    let a = take(alloc, 300);
    // SAFETY: `a` was taken for 300 bytes just above; once moved, it is not
    // used again.
    let a = unsafe { resize(alloc, a, 300, 600) }.expect("grown");
    assert_eq!(live(), 600);

    // Shrinking gives the difference back.
    // SAFETY: `a` is the 600-byte block grown just above; as before.
    let a = unsafe { resize(alloc, a, 600, 100) }.expect("shrunk");
    assert_eq!(live(), 100);

    // Without a limit nothing is refused.
    clear_limit();
    let c = take(alloc, 1 << 20);
    assert_eq!(live(), 100 + (1 << 20));
    // SAFETY: `c` was taken for 1 MiB, and `a` shrunk to 100 bytes, above;
    // neither is used again.
    unsafe {
        give(alloc, c, 1 << 20);
        give(alloc, a, 100);
    }
    assert_eq!(live(), 0);
    assert_eq!(take_reported(), None);
}

#[test]
fn lowering_the_limit_voids_the_bytes_counted_ahead() {
    let _serial = fresh();
    let alloc = &capped();
    // Without a limit, one byte counts a chunk ahead, and freeing it keeps
    // that byte as well.
    let one = take(alloc, 1);
    // SAFETY: `one` was taken for 1 byte just above, and is not used again.
    unsafe { give(alloc, one, 1) };
    assert_eq!(LIVE.load(Ordering::Relaxed), 65_537);
    assert_eq!(live(), 0);

    // Those 65,537 bytes were counted under no limit: under a limit of one
    // byte, two are refused, and the old count is given back.
    set_limit(1);
    assert!(refuses(alloc, 2));
    assert_eq!(take_reported(), Some(1));
    assert_eq!(LIVE.load(Ordering::Relaxed), 0);
    let one = take(alloc, 1);
    assert_eq!(live(), 1);
    assert!(refuses(alloc, 1));
    assert_eq!(take_reported(), Some(1));

    // Raising it allows more again.
    set_limit(10);
    let nine = take(alloc, 9);
    assert_eq!(live(), 10);
    clear_limit();
    let more = take(alloc, 100);
    // SAFETY: `more`, `nine` and `one` were taken above for 100, 9 and 1
    // bytes; none is used again.
    unsafe {
        give(alloc, more, 100);
        give(alloc, nine, 9);
        give(alloc, one, 1);
    }
    assert_eq!(live(), 0);
    assert_eq!(take_reported(), None);
}

#[test]
fn what_is_freed_after_a_refusal_is_checked_against_the_lowered_limit() {
    let _serial = fresh();
    let alloc = &capped();
    // Ten bytes live, counted with a chunk ahead under no limit.
    let ten = take(alloc, 10);

    // A limit below what is live: the next allocation gives the chunk back,
    // and is refused, since ten bytes are still live.
    set_limit(1);
    assert!(refuses(alloc, 1));
    assert_eq!(take_reported(), Some(1));
    assert_eq!(LIVE.load(Ordering::Relaxed), 10);

    // Freeing them leaves nothing live. This thread keeps the ten bytes as
    // credit, but nothing has been counted within the new limit since it
    // was set, so it may not spend them: they are given back, and two bytes
    // are still over the limit, one is not.
    // SAFETY: `ten` was taken for 10 bytes above, and is not used again.
    unsafe { give(alloc, ten, 10) };
    assert_eq!(live(), 0);
    assert!(refuses(alloc, 2));
    assert_eq!(take_reported(), Some(1));
    assert_eq!(LIVE.load(Ordering::Relaxed), 0);
    let one = take(alloc, 1);
    assert_eq!(live(), 1);
    assert!(refuses(alloc, 1));
    assert_eq!(take_reported(), Some(1));

    // SAFETY: `one` was taken for 1 byte above, and is not used again.
    unsafe { give(alloc, one, 1) };
    clear_limit();
    assert_eq!(live(), 0);
    assert_eq!(take_reported(), None);
}

#[test]
fn threads_that_end_leave_nothing_counted() {
    let _serial = fresh();
    let alloc = &capped();
    // This thread allocates first, so it is the one that keeps credit.
    let first = take(alloc, 8);
    // SAFETY: `first` was taken for 8 bytes just above, and is not used
    // again.
    unsafe { give(alloc, first, 8) };
    assert_eq!(live(), 0);

    for _ in 0..8 {
        let mine = Block(take(alloc, 100));
        let theirs = std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    let own = take(alloc, 1);
                    // SAFETY: `own` was taken for 1 byte just above, and
                    // `mine` for 100 bytes on the other thread, which handed
                    // it over and no longer uses it; neither is used again.
                    unsafe {
                        give(alloc, own, 1);
                        give(alloc, mine.into_inner(), 100);
                    }
                    Block(take(alloc, 300))
                })
                .join()
                .expect("the thread allocates and frees")
        });
        // SAFETY: `theirs` was taken for 300 bytes on the thread that has
        // just ended, and is not used again.
        unsafe { give(alloc, theirs.into_inner(), 300) };
        assert_eq!(live(), 0);
    }
}

#[test]
fn a_refused_allocation_never_shows_in_the_count() {
    let _serial = fresh();
    let alloc = &capped();
    // This thread keeps the credit, so the two below count every allocation
    // in the shared count.
    let first = take(alloc, 8);
    // SAFETY: `first` was taken for 8 bytes just above, and is not used
    // again.
    unsafe { give(alloc, first, 8) };
    set_limit(LIVE.load(Ordering::Relaxed) + 1024);

    // One thread keeps asking for more than is left, the other for a byte at
    // a time, which always fits: had the first counted its request before
    // checking it, the second would at times have found no room.
    let done = AtomicBool::new(false);
    let small_refused = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                // SAFETY: the layout is not zero-sized.
                let big = unsafe { alloc.alloc(layout(CHUNK + 1)) };
                if let Some(big) = NonNull::new(big) {
                    // SAFETY: `big` was just allocated for `CHUNK + 1` bytes,
                    // and is not used again.
                    unsafe { give(alloc, big, CHUNK + 1) };
                }
            }
        });
        scope.spawn(|| {
            for _ in 0..200_000 {
                // SAFETY: the layout is not zero-sized.
                let byte = unsafe { alloc.alloc(layout(1)) };
                match NonNull::new(byte) {
                    // SAFETY: `byte` was just allocated for 1 byte, and is
                    // not used again.
                    Some(byte) => unsafe { give(alloc, byte, 1) },
                    None => {
                        small_refused.fetch_add(1, Ordering::Relaxed);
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
    let alloc = &capped();
    assert!(refuses(alloc, 100));
    assert_eq!(take_reported(), Some(usize::MAX - 1));

    // With no limit set, a count that does not fit is refused unreported:
    // no system allocator could serve it either.
    clear_limit();
    assert_eq!(commit(100, 0), Err(Refused::Unrepresentable));
    assert!(refuses(alloc, 100));
    assert_eq!(take_reported(), None);
    LIVE.store(0, Ordering::Relaxed);
}

// On a 64-bit host no system allocator can serve 8 EiB; on a 32-bit one,
// 2 GiB might be.
#[cfg(target_pointer_width = "64")]
#[test]
fn what_the_system_allocator_refuses_is_not_counted() {
    let _serial = fresh();
    let alloc = &capped();
    // Valid, and more than any system allocator can serve.
    let huge = Layout::from_size_align(isize::MAX.unsigned_abs() - 7, 8).expect("valid layout");
    let small = take(alloc, 64);
    // SAFETY: `huge` is not zero-sized. Were a block served, the assertion
    // would fail, leaking it.
    assert!(unsafe { alloc.alloc(huge) }.is_null());
    // SAFETY: `huge` is not zero-sized. Were a block served, the assertion
    // would fail, leaking it.
    assert!(unsafe { alloc.alloc_zeroed(huge) }.is_null());
    // SAFETY: `small` was taken for 64 bytes just above, and is still live;
    // `huge.size()`, rounded up to the alignment of 8, fits in an `isize`.
    assert_eq!(unsafe { resize(alloc, small, 64, huge.size()) }, None);
    assert_eq!(live(), 64);
    // SAFETY: the refused resize left `small` live at 64 bytes; it is not
    // used again.
    unsafe { give(alloc, small, 64) };
    assert_eq!(live(), 0);
    assert_eq!(take_reported(), None);
}
