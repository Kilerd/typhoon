//! A heap that counts what each thread takes from it, so that a test can
//! hold what the checks of a `match` allocate against what they paid for.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

/// What one thread took from the heap while a test measured it, in bytes.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Heap {
    /// Every allocation, a reallocation counting its new size.
    pub(super) allocated: usize,
    /// Allocated and not freed: below zero when more was freed than taken.
    live: isize,
    /// The most live at once.
    pub(super) peak: usize,
}

impl Heap {
    fn take(&mut self, bytes: usize) {
        self.allocated = self.allocated.saturating_add(bytes);
        self.live = self.live.saturating_add_unsigned(bytes);
        if let Ok(live) = usize::try_from(self.live) {
            self.peak = self.peak.max(live);
        }
    }

    fn give(&mut self, bytes: usize) {
        self.live = self.live.saturating_sub_unsigned(bytes);
    }
}

thread_local! {
    static COUNTS: Cell<Heap> = const {
        Cell::new(Heap {
            allocated: 0,
            live: 0,
            peak: 0,
        })
    };
}

/// Updates the counts of this thread. A thread being torn down has none
/// left, and is not measured.
fn note(update: impl FnOnce(&mut Heap)) {
    let _ = COUNTS.try_with(|counts| {
        let mut heap = counts.get();
        update(&mut heap);
        counts.set(heap);
    });
}

/// What `run` took from the heap, on this thread.
pub(super) fn measure<T>(run: impl FnOnce() -> T) -> (T, Heap) {
    note(|heap| *heap = Heap::default());
    let out = run();
    let mut taken = Heap::default();
    note(|heap| taken = *heap);
    (out, taken)
}

struct Counting;

#[global_allocator]
static COUNTING: Counting = Counting;

// SAFETY: every call is passed on to `System` as it came, so the contract
// of each method is `System`'s; counting touches no memory it hands out.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note(|heap| heap.take(layout.size()));
        // SAFETY: the caller keeps the contract of `alloc`.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        note(|heap| heap.take(layout.size()));
        // SAFETY: the caller keeps the contract of `alloc_zeroed`.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        note(|heap| heap.give(layout.size()));
        // SAFETY: the caller keeps the contract of `dealloc`: `ptr` came
        // from this allocator, which is `System`, with `layout`.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // Both blocks are live while the old one is copied.
        note(|heap| {
            heap.take(new_size);
            heap.give(layout.size());
        });
        // SAFETY: the caller keeps the contract of `realloc`: `ptr` came
        // from this allocator, which is `System`, with `layout`.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}
