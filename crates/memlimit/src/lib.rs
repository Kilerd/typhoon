//! `typhoon-memlimit` — the memory limit of a compilation (DESIGN §6.4).
//!
//! The compiler is not linear in every input: twenty generic functions that
//! each pass on a tuple of two copies of their argument fit in a kilobyte of
//! source, yet type-check into gigabytes. Rather than prove every phase
//! linear, the two programs that compile whatever they are handed — the
//! `typhoon` command, on Unix, and the playground — put one limit on the heap
//! of the compilation, and give up cleanly when it would be crossed.
//!
//! [`Capped`] is the global allocator they install. It forwards to the system
//! allocator, keeps a count of the bytes that are live, and refuses an
//! allocation that would take that count past the limit set with
//! [`set_limit`]: it calls the hook it was built with, then returns null. The
//! hook decides what giving up means — the CLI prints [`Message`] and exits,
//! the playground records the limit and lets the allocation fail.
//!
//! The limit grows with the program: [`Budget::limit_for`] is a base plus a
//! multiple of the bytes of source, up to a cap, measured on every program in
//! the repository with a wide margin (DESIGN §6.4).
//!
//! The limit is for the compiler's own work. The programs it compiles never
//! allocate through [`Capped`]: native executables use Boehm GC, and wasm
//! builds the allocator of their own runtime module. Libraries never install
//! it either, so the driver, its tests and any other caller of the compiler
//! crates run without a limit.

#![warn(missing_docs)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::fmt;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// One mebibyte, the unit limits are set and reported in.
pub const MIB: usize = 1 << 20;

/// The limit of the `typhoon` command, against the bytes of the entry file
/// and every module it imports (DESIGN §6.4).
///
/// Measured on x86_64 Linux: no program in the repository peaks above 4 MiB
/// while it is loaded, checked and turned into IR or wasm, except the three
/// `tests/fail/match_too_complex*.ty`, which run `match` checking into its
/// step limit and peak at 25 MiB; generated programs of 0.4–8.7 MB peak at
/// 86–169 bytes per byte of source.
///
/// It has no cap of its own: `TYPHOON_MEMORY_LIMIT` sets a fixed limit where
/// memory is short. `isize::MAX` bytes, the most one allocation may ask for,
/// only keeps the sum from saturating into "no limit" on a 32-bit host.
pub const CLI_BUDGET: Budget = Budget {
    base: 256 * MIB,
    per_source_byte: 1024,
    cap: isize::MAX.unsigned_abs(),
};

/// The limit of one playground compilation, against the bytes of the
/// program in the editor (DESIGN §6.4).
///
/// Measured on wasm32: no program in the repository peaks above 2.1 MiB,
/// except the same three `match_too_complex` tests, at 13 MiB; generated
/// programs of 0.4–8.7 MB peak at 59–196 bytes per byte of source, so from
/// about 5 MB an ordinary program may reach the cap.
///
/// The cap, 1 GiB, is reached at 960 KiB of source. It is a quarter of the
/// 4 GiB a wasm32 memory can address, which leaves room for what the count
/// does not see — the allocator's own overhead, the stack, the copies the page
/// makes of the source and the result — and it stops the sum short of
/// `usize::MAX`, which on wasm32 it would reach at 4032 KiB of source and
/// which means no limit at all.
pub const PLAYGROUND_BUDGET: Budget = Budget {
    base: 64 * MIB,
    per_source_byte: 1024,
    cap: 1024 * MIB,
};

/// Bytes counted as live: allocated through [`Capped`] and not yet freed,
/// plus the credit of the thread that keeps one (see [`Local`]).
static LIVE: AtomicUsize = AtomicUsize::new(0);

/// The most [`LIVE`] may reach; `usize::MAX` while no limit is set.
static LIMIT: AtomicUsize = AtomicUsize::new(usize::MAX);

/// Counts the times the limit was lowered. A thread's credit from before is
/// given back to [`LIVE`] at its next allocation, and it spends none again
/// until an allocation has been counted within the new limit.
static EPOCH: AtomicUsize = AtomicUsize::new(0);

/// Whether a thread keeps credit already: only the first one to allocate
/// does.
static CLAIMED: AtomicBool = AtomicBool::new(false);

/// How much the thread that keeps credit counts ahead when its credit runs
/// out, and keeps of what it frees: it holds at most two of these, so
/// [`LIVE`] runs at most 128 KiB ahead of the bytes that are really live.
const CHUNK: usize = 64 * 1024;

/// What one thread knows about the count.
///
/// The first thread to allocate — in the CLI and the playground, the main
/// thread, which allocates before it starts any other — keeps credit: bytes
/// counted in [`LIVE`] ahead of its allocations, or kept from what it freed.
/// Most of its frees then touch nothing shared, and most of its allocations
/// only load [`EPOCH`], with no read-modify-write of [`LIVE`]. Every other
/// thread counts each allocation and free in [`LIVE`] at once, so a thread
/// that ends leaves nothing counted behind.
struct Local {
    /// Whether this thread keeps credit; [`Role::Unknown`] until it first
    /// allocates.
    role: Cell<Role>,
    /// Bytes counted in [`LIVE`] that no block of this thread's uses yet.
    credit: Cell<usize>,
    /// The [`EPOCH`] in which this thread last counted an allocation within
    /// the limit. While it is still the epoch, [`LIVE`] is within the limit,
    /// so the credit, which [`LIVE`] includes, may be spent without a check —
    /// provided no other thread was allocating when the limit changed: one
    /// that had already read the old limit may still count against it. The
    /// CLI and the playground set their limits while only the main thread
    /// allocates. Epoch 0 has no limit, so a thread that has counted nothing
    /// yet starts in it.
    epoch: Cell<usize>,
}

/// Whether a thread keeps credit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    /// It has not allocated yet.
    Unknown,
    /// It is the one thread that keeps credit.
    Keeper,
    /// Another thread got there first.
    Other,
}

// Const-initialised and without a destructor, so on the targets the compiler
// ships for, which have native thread-locals (or, on wasm32 without threads,
// a plain static), reaching it never allocates and never fails, inside the
// allocator included.
thread_local! {
    static LOCAL: Local = const {
        Local {
            role: Cell::new(Role::Unknown),
            credit: Cell::new(0),
            epoch: Cell::new(0),
        }
    };
}

impl Local {
    /// This thread's role, claiming the credit for it if no thread has yet.
    fn role(&self) -> Role {
        if self.role.get() == Role::Unknown {
            let claimed = CLAIMED
                .compare_exchange(false, true, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok();
            let role = if claimed { Role::Keeper } else { Role::Other };
            self.role.set(role);
        }
        self.role.get()
    }

    /// The credit this thread may spend without looking further: none
    /// unless it keeps credit, and none once the limit has been lowered,
    /// until an allocation is counted within the new one.
    #[inline]
    fn spendable(&self) -> usize {
        // Relaxed is enough: a thread that sees the new epoch only goes on
        // to `reserve_slow`, which loads it again before it reads the limit.
        if self.role.get() == Role::Keeper && self.epoch.get() == EPOCH.load(Ordering::Relaxed) {
            self.credit.get()
        } else {
            0
        }
    }
}

/// How much memory compiling a program may take: `base` bytes, plus
/// `per_source_byte` bytes for every byte of its source, up to `cap`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    /// Bytes allowed whatever the size of the program: the compiler itself,
    /// and the embedded `std` modules a program may import.
    pub base: usize,
    /// Bytes allowed for every byte of the program's own source.
    pub per_source_byte: usize,
    /// The most the limit grows to, however large the program.
    pub cap: usize,
}

impl Budget {
    /// The limit for a program of `source_bytes` bytes: the base plus its
    /// share, or the cap if that is lower. A sum too large for a `usize`
    /// saturates, and so comes to the cap as well.
    pub const fn limit_for(self, source_bytes: usize) -> usize {
        let grown = self
            .base
            .saturating_add(self.per_source_byte.saturating_mul(source_bytes));
        if grown < self.cap { grown } else { self.cap }
    }
}

/// Limits the bytes that may be live at once to `bytes`: from now on, an
/// allocation that would take [`live`] past it is refused; `usize::MAX`
/// refuses none.
///
/// What is already live stays live, so a limit below [`live`] only refuses
/// the next allocation. Lowering the limit also voids the bytes counted ahead
/// under the old one. An allocation on another thread while the limit
/// changes may be counted against either.
pub fn set_limit(bytes: usize) {
    let before = LIMIT.swap(bytes, Ordering::Relaxed);
    if bytes < before {
        // Release: a thread that loads the new epoch with Acquire sees the
        // new limit too.
        EPOCH.fetch_add(1, Ordering::Release);
    }
}

/// Removes the limit.
pub fn clear_limit() {
    set_limit(usize::MAX);
}

/// Bytes allocated through [`Capped`] and not yet freed. On the thread that
/// keeps the count ahead (the first to allocate), while no other thread
/// allocates, it is exact; on any other thread it may include up to 128 KiB
/// that thread counted ahead.
pub fn live() -> usize {
    let credit = LOCAL.with(|local| {
        if local.role.get() == Role::Keeper {
            local.credit.get()
        } else {
            0
        }
    });
    LIVE.load(Ordering::Relaxed).saturating_sub(credit)
}

/// The global allocator that enforces the limit: the system allocator, plus
/// a count of the bytes that are live.
///
/// The count is of the sizes asked for, so it is the same on every platform
/// and does not include what the system allocator adds around each block.
/// The first thread to allocate keeps it up to 128 KiB ahead, so that most of
/// its allocations cost a thread-local add and a relaxed atomic load rather
/// than an atomic add; the limit applies to the shared count, those bytes
/// included.
#[derive(Debug)]
pub struct Capped {
    on_exceed: fn(limit: usize),
}

impl Capped {
    /// An allocator that calls `on_exceed` with the limit before it refuses
    /// an allocation that would cross it. If `on_exceed` returns, the
    /// allocation fails with a null pointer, which `std` turns into
    /// `handle_alloc_error`.
    ///
    /// # Safety
    ///
    /// `on_exceed` runs inside the global allocator, so neither it nor
    /// anything it calls may unwind, allocate, free, or otherwise re-enter
    /// the allocator: formatting into a `String` allocates, and so may the
    /// handles of `std::io`. It may end the process.
    pub const unsafe fn new(on_exceed: fn(limit: usize)) -> Self {
        Self { on_exceed }
    }

    /// Counts `bytes` more as live, or, when that would cross the limit,
    /// calls the hook and returns `false` with the count unchanged.
    #[inline]
    fn reserve(&self, bytes: usize) -> bool {
        LOCAL.with(|local| {
            if let Some(left) = local.spendable().checked_sub(bytes) {
                local.credit.set(left);
                return true;
            }
            match reserve_slow(local, bytes) {
                Ok(()) => true,
                Err(Refused::Limit(limit)) => {
                    (self.on_exceed)(limit);
                    false
                }
                Err(Refused::Unrepresentable) => false,
            }
        })
    }
}

/// Why [`commit`] counted nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refused {
    /// The count would cross this limit.
    Limit(usize),
    /// No limit is set, and the count would not fit in a `usize`: no system
    /// allocator could serve the allocation either.
    Unrepresentable,
}

/// [`Capped::reserve`] when the thread's credit cannot pay for `bytes`.
fn reserve_slow(local: &Local, bytes: usize) -> Result<(), Refused> {
    if local.role() != Role::Keeper {
        return commit(bytes, 0).map(drop);
    }
    let epoch = EPOCH.load(Ordering::Acquire);
    if local.epoch.get() != epoch {
        // The limit was lowered, maybe below what is live, so the credit —
        // counted ahead, or kept from frees since — cannot be spent: give it
        // all back, and count this allocation against the limit there is
        // now.
        LIVE.fetch_sub(local.credit.replace(0), Ordering::Relaxed);
    }
    let have = local.credit.get();
    if let Some(left) = have.checked_sub(bytes) {
        local.credit.set(left);
        return Ok(());
    }
    let ahead = commit(bytes - have, CHUNK)?;
    local.credit.set(ahead);
    // Only now is [`LIVE`] known to be within the limit (unless another
    // thread was allocating as it changed; see `Local::epoch`). Had `commit`
    // refused, the epoch would still be the old one, and the next allocation
    // would give back whatever was freed in between and check again.
    local.epoch.set(epoch);
    Ok(())
}

/// Adds `bytes` to [`LIVE`] if that keeps it within the limit, and `ahead`
/// more if that does too; returns how much of `ahead` it added. Checking and
/// adding are one compare-and-swap, so no thread ever sees a sum that is then
/// taken back.
fn commit(bytes: usize, ahead: usize) -> Result<usize, Refused> {
    let limit = LIMIT.load(Ordering::Relaxed);
    let mut live = LIVE.load(Ordering::Relaxed);
    loop {
        let needed = match live.checked_add(bytes) {
            Some(needed) if needed <= limit => needed,
            // Over a limit that is set, even by more than a `usize` holds.
            _ if limit != usize::MAX => return Err(Refused::Limit(limit)),
            _ => return Err(Refused::Unrepresentable),
        };
        let extra = match needed.checked_add(ahead) {
            Some(with) if with <= limit => ahead,
            _ => 0,
        };
        match LIVE.compare_exchange_weak(live, needed + extra, Ordering::Relaxed, Ordering::Relaxed)
        {
            Ok(_) => return Ok(extra),
            Err(now) => live = now,
        }
    }
}

/// Counts `bytes` fewer as live: the thread that keeps credit keeps them,
/// and gives [`LIVE`] back all but a chunk once it holds more than two; any
/// other thread gives them back at once.
#[inline]
fn release(bytes: usize) {
    LOCAL.with(|local| {
        if local.role.get() != Role::Keeper {
            LIVE.fetch_sub(bytes, Ordering::Relaxed);
            return;
        }
        // Cannot overflow: the credit is at most two chunks, and `bytes` the
        // size of a valid layout, at most `isize::MAX`.
        let have = local.credit.get() + bytes;
        if have > 2 * CHUNK {
            LIVE.fetch_sub(have - CHUNK, Ordering::Relaxed);
            local.credit.set(CHUNK);
        } else {
            local.credit.set(have);
        }
    });
}

// SAFETY: every method forwards its arguments unchanged to `System`, which
// upholds the `GlobalAlloc` contract, and refusing an allocation by returning
// null is allowed. The bookkeeping around the calls only touches atomics and
// a const-initialised thread-local without a destructor, and the hook it may
// call neither unwinds nor re-enters the allocator (`Capped::new`'s safety
// contract), so no method unwinds, and none allocates through `Capped` again.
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
        // one back after it. A block that shrinks is counted at its new size
        // once the call returns; should the system allocator move it as well
        // (it may, for a large alignment), the moment both blocks exist goes
        // uncounted, a peak of at most the old block more.
        let growing = new_size > old_size;
        if growing && !self.reserve(new_size) {
            return ptr::null_mut();
        }
        // SAFETY: the caller guarantees `block` came from this allocator
        // with `layout`, every block this allocator hands out is `System`'s,
        // and the caller upholds `realloc`'s contract for `new_size`.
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
