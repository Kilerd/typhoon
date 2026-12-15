//! `typhoon-memlimit` — the memory limit of a compilation (DESIGN §6.4).
//!
//! The compiler is not linear in every input: twenty generic functions that
//! each pass on a tuple of two copies of their argument fit in a kilobyte of
//! source, yet type-check into gigabytes. Rather than prove every phase
//! linear, the two programs that compile whatever they are handed — the
//! `typhoon` command and the playground — put one limit on the heap of the
//! whole compilation, and give up cleanly when it would be crossed.
//!
//! [`Capped`] is the global allocator they install. It forwards to the system
//! allocator, keeps a count of the bytes that are live, and refuses an
//! allocation that would take that count past the limit set with
//! [`set_limit`]: it calls the hook it was built with, then returns null. The
//! hook decides what giving up means — the CLI prints [`Message`] and exits,
//! the playground records the limit and lets the allocation fail.
//!
//! The limit grows with the program: [`Budget::limit_for`] is a base plus a
//! multiple of the bytes of source, both measured on every program in the
//! repository with a wide margin (DESIGN §6.4).
//!
//! Libraries never install the allocator, so the driver, its tests and any
//! other caller of the compiler crates run without a limit.

#![warn(missing_docs)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::fmt;
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};

/// One mebibyte, the unit limits are set and reported in.
pub const MIB: usize = 1 << 20;

/// The limit of the `typhoon` command, against the bytes of the entry file
/// and every module it imports (DESIGN §6.4).
///
/// Measured: no program in the repository peaks above 8.2 MiB, most of it the
/// linked executable that `typhoon build` reads back for its dependency check,
/// and generated programs of 0.4–8.7 MB peak at 50–155 bytes per byte of
/// source. The base leaves room for executables that link large C archives.
pub const CLI_BUDGET: Budget = Budget {
    base: 256 * MIB,
    per_source_byte: 1024,
};

/// The limit of one playground compilation, against the bytes of the
/// program in the editor (DESIGN §6.4).
///
/// Measured: no program in the repository peaks above 2.7 MiB, and generated
/// programs of 0.4–8.7 MB peak at 58–166 bytes per byte of source.
pub const PLAYGROUND_BUDGET: Budget = Budget {
    base: 64 * MIB,
    per_source_byte: 1024,
};

/// Bytes counted as live: allocated through [`Capped`] and not yet freed, plus
/// every thread's [`CREDIT`].
static LIVE: AtomicUsize = AtomicUsize::new(0);

/// The most [`LIVE`] may reach; `usize::MAX` while no limit is set.
static LIMIT: AtomicUsize = AtomicUsize::new(usize::MAX);

// Const-initialised and without a destructor, so on the targets the compiler
// ships for, which have native thread-locals (or, on wasm32 without threads,
// a plain static), reaching it never allocates and never fails, inside the
// allocator included.
thread_local! {
    /// Bytes this thread has counted in [`LIVE`] ahead of its allocations, or
    /// kept from what it freed: most allocations and frees are paid from here
    /// and touch nothing shared.
    static CREDIT: Cell<usize> = const { Cell::new(0) };
}

/// How much a thread counts ahead when its credit runs out, and keeps when
/// it frees; [`LIVE`] runs at most two of these per thread ahead of the bytes
/// that are really live.
const CHUNK: usize = 64 * 1024;

/// How much memory compiling a program may take: `base` bytes, plus
/// `per_source_byte` bytes for every byte of its source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    /// Bytes allowed whatever the size of the program: the compiler itself,
    /// and the embedded `std` modules a program may import.
    pub base: usize,
    /// Bytes allowed for every byte of the program's own source.
    pub per_source_byte: usize,
}

impl Budget {
    /// The limit for a program of `source_bytes` bytes, saturating at
    /// `usize::MAX`.
    pub const fn limit_for(self, source_bytes: usize) -> usize {
        self.base
            .saturating_add(self.per_source_byte.saturating_mul(source_bytes))
    }
}

/// Limits the bytes that may be live at once to `bytes`: from now on, an
/// allocation that would take [`live`] past it is refused.
///
/// What is already live stays live, so a limit below [`live`] only refuses
/// the next allocation.
pub fn set_limit(bytes: usize) {
    LIMIT.store(bytes, Ordering::Relaxed);
}

/// Removes the limit.
pub fn clear_limit() {
    set_limit(usize::MAX);
}

/// Bytes counted as live, less this thread's credit: on a single thread,
/// exactly the bytes allocated through [`Capped`] and not yet freed; with
/// several, up to two [`CHUNK`]s more for every other thread.
pub fn live() -> usize {
    LIVE.load(Ordering::Relaxed)
        .saturating_sub(CREDIT.with(Cell::get))
}

/// The global allocator that enforces the limit: the system allocator, plus
/// a count of the bytes that are live.
///
/// The count is of the sizes asked for, so it is the same on every platform
/// and does not include what the system allocator adds around each block. It
/// is kept per thread and settled with the shared count a [`CHUNK`] at a
/// time, so that an allocation costs a thread-local add rather than an atomic
/// one; the shared count, which the limit applies to, may run up to two
/// chunks per thread ahead.
#[derive(Debug)]
pub struct Capped {
    on_exceed: fn(limit: usize),
}

impl Capped {
    /// An allocator that calls `on_exceed` with the limit before it refuses an
    /// allocation that would cross it.
    ///
    /// `on_exceed` runs inside the allocator, so it must not allocate. It may
    /// end the process; if it returns, the allocation fails with a null
    /// pointer, which `std` turns into `handle_alloc_error`.
    pub const fn new(on_exceed: fn(limit: usize)) -> Self {
        Self { on_exceed }
    }

    /// Counts `bytes` more as live, or, when that would cross the limit,
    /// calls the hook and returns `false` with the count unchanged.
    #[inline]
    fn reserve(&self, bytes: usize) -> bool {
        CREDIT.with(|credit| {
            let have = credit.get();
            if let Some(left) = have.checked_sub(bytes) {
                credit.set(left);
                return true;
            }
            // Count what is missing and a chunk ahead; near the limit, where
            // the chunk may not fit, count just what is missing.
            let missing = bytes - have;
            if count(missing.saturating_add(CHUNK)).is_ok() {
                credit.set(CHUNK);
                return true;
            }
            match count(missing) {
                Ok(()) => {
                    credit.set(0);
                    true
                }
                Err(Some(limit)) => {
                    (self.on_exceed)(limit);
                    false
                }
                Err(None) => false,
            }
        })
    }
}

/// Adds `bytes` to [`LIVE`], or leaves it unchanged and returns the limit it
/// would have crossed: `None` when the sum would not even fit in a `usize`,
/// which no system allocator could serve, limit or not.
#[inline]
fn count(bytes: usize) -> Result<(), Option<usize>> {
    let before = LIVE.fetch_add(bytes, Ordering::Relaxed);
    let limit = LIMIT.load(Ordering::Relaxed);
    match before.checked_add(bytes) {
        Some(after) if after <= limit => Ok(()),
        over => {
            LIVE.fetch_sub(bytes, Ordering::Relaxed);
            Err(over.map(|_| limit))
        }
    }
}

/// Counts `bytes` fewer as live: keeps them as this thread's credit, and
/// gives [`LIVE`] back all but a chunk once the credit passes two.
#[inline]
fn release(bytes: usize) {
    CREDIT.with(|credit| {
        let have = credit.get() + bytes;
        if have > 2 * CHUNK {
            LIVE.fetch_sub(have - CHUNK, Ordering::Relaxed);
            credit.set(CHUNK);
        } else {
            credit.set(have);
        }
    });
}

// SAFETY: every method forwards its arguments unchanged to `System`, which
// upholds the `GlobalAlloc` contract; the bookkeeping around the calls only
// touches atomics and a thread-local counter, and refusing an allocation by
// returning null is allowed.
unsafe impl GlobalAlloc for Capped {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if !self.reserve(layout.size()) {
            return ptr::null_mut();
        }
        // SAFETY: the caller upholds `alloc`'s contract for `layout`.
        let block = unsafe { System.alloc(layout) };
        if block.is_null() {
            release(layout.size());
        }
        block
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if !self.reserve(layout.size()) {
            return ptr::null_mut();
        }
        // SAFETY: the caller upholds `alloc_zeroed`'s contract for `layout`.
        let block = unsafe { System.alloc_zeroed(layout) };
        if block.is_null() {
            release(layout.size());
        }
        block
    }

    #[inline]
    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        // SAFETY: the caller guarantees `block` came from this allocator with
        // `layout`, and every block this allocator hands out is `System`'s.
        unsafe { System.dealloc(block, layout) };
        release(layout.size());
    }

    #[inline]
    unsafe fn realloc(&self, block: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let old_size = layout.size();
        // A block that grows may move, and while it is copied both blocks
        // exist: count the new one in full before the call, and give the old
        // one back after it.
        let growing = new_size > old_size;
        if growing && !self.reserve(new_size) {
            return ptr::null_mut();
        }
        // SAFETY: as for `dealloc`, and the caller upholds `realloc`'s
        // contract for `new_size`.
        let moved = unsafe { System.realloc(block, layout, new_size) };
        match (growing, moved.is_null()) {
            // Grown: the old size is no longer live.
            (true, false) => release(old_size),
            // Not grown: the old block is still there, at its old size.
            (true, true) => release(new_size),
            (false, false) => release(old_size - new_size),
            (false, true) => {}
        }
        moved
    }
}

/// The error a compilation over the limit ends with,
/// `error: compiling this program would take more than N MiB of memory`,
/// rendered into a fixed buffer so that reporting it allocates nothing.
pub struct Message {
    bytes: [u8; 96],
    len: usize,
}

impl Message {
    /// The message for `limit` bytes, which it rounds down to whole MiB.
    pub fn new(limit: usize) -> Self {
        let mut message = Message {
            bytes: [0; 96],
            len: 0,
        };
        // Cannot fail: even `usize::MAX` leaves the buffer room to spare.
        let _ = fmt::write(
            &mut message,
            format_args!(
                "error: compiling this program would take more than {} MiB of memory",
                limit / MIB
            ),
        );
        message
    }

    /// The text of the message, without a line break.
    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.bytes[..self.len]).unwrap_or_default()
    }
}

impl fmt::Write for Message {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let end = self.len + text.len();
        let slot = self.bytes.get_mut(self.len..end).ok_or(fmt::Error)?;
        slot.copy_from_slice(text.as_bytes());
        self.len = end;
        Ok(())
    }
}

impl fmt::Debug for Message {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

#[cfg(test)]
#[path = "lib_tests.rs"]
mod tests;
