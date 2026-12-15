//! The limit arithmetic, the message, and the allocator's bookkeeping.

use super::*;

#[test]
fn limit_grows_with_the_source_and_saturates() {
    let budget = Budget {
        base: 10 * MIB,
        per_source_byte: 100,
    };
    assert_eq!(budget.limit_for(0), 10 * MIB);
    assert_eq!(budget.limit_for(1000), 10 * MIB + 100_000);
    assert_eq!(budget.limit_for(usize::MAX), usize::MAX);
    assert_eq!(
        Budget {
            base: usize::MAX,
            per_source_byte: 1
        }
        .limit_for(1),
        usize::MAX
    );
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

/// The limit each refusal reported, in order; `usize::MAX` marks no report.
static REPORTED: AtomicUsize = AtomicUsize::new(usize::MAX);

fn record(limit: usize) {
    REPORTED.store(limit, Ordering::Relaxed);
}

/// The limit reported since the last call, if any.
fn take_reported() -> Option<usize> {
    let limit = REPORTED.swap(usize::MAX, Ordering::Relaxed);
    (limit != usize::MAX).then_some(limit)
}

// The allocator keeps its count in statics, so every step that uses them is
// in this one test rather than in tests that could run at the same time. The
// test harness itself allocates through `System`, never through `Capped`, so
// the count is exactly what this test allocates.
#[test]
fn capped_counts_live_bytes_and_refuses_past_the_limit() {
    let alloc = Capped::new(record);
    let layout = |size| Layout::from_size_align(size, 8).expect("valid layout");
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
