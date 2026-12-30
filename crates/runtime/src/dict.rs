//! `dict<K, V>` and `set<T>`: one insertion-ordered hash table (DESIGN §4.1).
//!
//! # Layout
//!
//! A dict value is a pointer to a [`TyDict`] header. Its first field is the
//! number of live entries, so `len(d)` is one inline load exactly like a
//! list's; everything else is private to this module, and the compiler only
//! ever reaches it through the `ty_dict_*` entry points.
//!
//! The table is CPython's "compact dict": a dense **entry array** in insertion
//! order, plus an open-addressing **index** that maps a hash to an entry.
//!
//! ```text
//! entries -> [ { u64 hash, K key, V value } ... ]   append-only, `used` long
//! index   -> [ u64 slot ... ]                       power of two, linear probing
//!            slot = (high 32 bits of the hash) << 32 | (entry index + 1)
//!            0 = empty, low half u32::MAX = deleted (a tombstone)
//! ```
//!
//! * Iteration walks the entry array, so it is insertion order on every
//!   target (the order the language promises, DESIGN §4.1), and deleting a key
//!   then re-inserting it moves it to the end, as in Python.
//! * The index slot carries 32 bits of the hash, so a probe rejects almost
//!   every non-matching slot without touching the entry, and the entry keeps
//!   the full hash, so growing the table never re-hashes a key (re-hashing a
//!   string key would touch its bytes, a cache miss per key).
//! * A deleted entry gets hash 0 (a live hash is never 0) and stays in place
//!   until the next rebuild, which compacts the array. Its key is zeroed at
//!   once, its value by the caller of the removal, which has to read it first
//!   (see [`ty_dict_remove`]): the collector scans the whole array, and there
//!   may never be another rebuild.
//! * `{ K key, V value }` is laid out exactly like `tuple<K, V>`, so `items()`
//!   copies one block per entry, and `keys()` / `values()` one field.
//!
//! # Keys
//!
//! The key type is described by a **descriptor** (see [`KeyShape`]): a `u64`
//! holding either one 4-bit field kind per member (`KEY_INT`, `KEY_BOOL`,
//! `KEY_STR`, `KEY_CLASS`, `KEY_I32`, or a flat tuple of scalars), or a packed
//! [`KEY_VALUE`] descriptor carrying `(size, align, has_pointers)` for inline
//! `union` and hand-written unit `union` keys (RFC-0008 §4.6 #3).
//!
//! A key crosses the C ABI as one 64-bit **key word**: an `int` is itself, a
//! `bool` is 0 / 1, a `str` or [`KEY_CLASS`] instance is its address, and a
//! tuple, [`KEY_I32`], or [`KEY_VALUE`] key is the address of a buffer holding
//! `key_size` initialised bytes laid out as `desc` describes (an `alloca`
//! natively, the static [`ty_key_buf`] on wasm).
//!
//! # Class and value keys
//!
//! A `struct` or `union` key with custom hashing/equality (DESIGN §3.11,
//! RFC-0008 §4.6 #3) uses `__hash__` and `__eq__`, and the runtime cannot call
//! user code — on wasm it is a separate module (DESIGN §6.2.1). So [`KEY_CLASS`]
//! and [`KEY_VALUE`] tables turn the lookup inside out: the generated code
//! calls `__hash__`, then walks the candidates the runtime hands out and
//! confirms each with `__eq__`:
//!
//! ```text
//! h   = key.__hash__()
//! pos = ty_dict_probe(d, h, -1)              # first entry whose hash is h, or -1
//! while pos >= 0 and not key_at(d, pos).__eq__(key):
//!     pos = ty_dict_probe(d, h, pos)         # the next one
//! slot = ty_dict_probe_slot(d, h, pos)       # or _insert / _remove; null on a miss
//! ```
//!
//! `key_at` is [`ty_dict_probe_key`] for [`KEY_CLASS`] (returning the stored
//! pointer) and [`ty_dict_probe_key_ptr`] + inline load for [`KEY_VALUE`].
//! The loop is an ordinary function the checker writes (one per probed key
//! type), so `__eq__` is a direct, inlinable call and nothing crosses a
//! function pointer. Its state — `pos` — lives in the caller, not in the
//! table, so a lookup in the same table from inside `__eq__` cannot disturb
//! it. The user hash is mixed like an `int` before it picks a slot, so a
//! `__hash__` returning `self.x` spreads as well as an `int` key does, and
//! only entries with an equal 64-bit hash ever reach `__eq__`.
//!
//! An `__eq__` that mutates the table it is being looked up in gets no
//! guarantee beyond memory safety: every `pos` handed back is re-validated
//! (it must still reference a live entry with the key's hash), and an
//! insertion re-finds its empty slot.
//!
//! # The lookup cache
//!
//! `counts[k] = counts.get(k, 0) + 1` looks the same key up twice in a row.
//! The embedded `LookupCache` (the `cache` module) records the last probe —
//! its key, hash, slot, and entry or `-1` (miss) — and every mutation
//! refreshes or clears it, so a cached miss still names the insertion's empty
//! slot.
//!
//! # wasm
//!
//! The table is identical on wasm32, where a pointer is four bytes: only the
//! offsets of pointer-shaped key members move, and those come from the same
//! descriptor. With no collector there (DESIGN §6.2.1), the old arrays a
//! rebuild leaves behind are simply never reused.

use crate::{TyList, str_bytes, ty_alloc, ty_alloc_atomic, ty_list_new, ty_panic};
use cache::LookupCache;
use key_shape::{
    fields_equal, hash_fields, read_ptr, read_u64, word_ptr, write_field, write_ptr, write_u64,
};

mod cache;
mod ffi;
mod key_shape;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod slice_keys;

pub use ffi::{
    ty_dict_find, ty_dict_get, ty_dict_insert, ty_dict_items, ty_dict_key_missing, ty_dict_keys,
    ty_dict_new, ty_dict_pop, ty_dict_probe, ty_dict_probe_insert, ty_dict_probe_key,
    ty_dict_probe_key_ptr, ty_dict_probe_remove, ty_dict_probe_slot, ty_dict_remove,
    ty_dict_values, ty_key_buf,
};
pub use key_shape::{
    KEY_BOOL, KEY_CLASS, KEY_FLOAT, KEY_I32, KEY_INT, KEY_STR, KEY_VALUE, KeyShape, MAX_KEY_FIELDS,
    hash_bytes, hash_int,
};

// ---------------------------------------------------------------------------
// The table
// ---------------------------------------------------------------------------

/// How a table compares and hashes its keys.
const FAST_GENERIC: u32 = 0;
const FAST_INT: u32 = 1;
const FAST_BOOL: u32 = 2;
const FAST_STR: u32 = 3;
/// A class key, hashed and compared by the generated code through the
/// `ty_dict_probe*` entry points (see [class keys](self#class-keys)).
const FAST_EXTERN: u32 = 4;

/// The low half of a deleted index slot.
const TOMBSTONE: u32 = u32::MAX;

/// Size of the hash at the start of every entry.
const ENTRY_HASH: usize = 8;

/// The header of a `dict<K, V>` or `set<T>` value; see the module docs.
///
/// # Invariants
///
/// The `unsafe` methods below and the `ty_dict_*` entry points rely on these
/// between calls, and every mutation restores them before it returns.
///
/// * **Allocation.** The header is a [`ty_alloc`] block, so the collector,
///   which never moves a block, scans it and sees `entries`, `index`, and
///   `cache.word`. `entries` and `index` are null until the first insertion
///   and never null again. Then `entries` holds `entry_cap * entry_size`
///   bytes, in an atomic block only when neither keys nor values hold a
///   pointer (`FLAG_ENTRIES_ATOMIC`), and `index` holds `mask + 1` (a power
///   of two, at least 8) 8-aligned `u64` slots in an atomic block.
/// * **Counts.** `0 <= len <= used <= entry_cap`; `entry_cap` is 0 while the
///   index is null and `capacity_for(mask + 1)` once it is allocated.
///   Entries `0..used` have an initialised hash and key; exactly `len` of
///   them are live (hash != 0), and a deleted one has hash 0 and a zeroed
///   key. A live entry's value is initialised once the caller of the
///   insertion that created it has stored it.
/// * **Index.** Once allocated, a slot is 0 (empty), `TOMBSTONE`, or
///   `(hash & 0xFFFF_FFFF_0000_0000) | (i + 1)` for a live entry `i < used`
///   with that hash, and every live entry has exactly one such slot. Exactly
///   `used` slots are non-empty, so at least `mask + 1 - entry_cap` of them
///   are empty and every linear probe reaches one and stops.
/// * **Keys.** A live entry's key is a value of the key type: its `str`
///   members point at well-formed strings, and a class key is an instance's
///   address. The entry array is scanned whenever a key holds a pointer, so
///   the table keeps those objects alive.
/// * **Cache.** `cache` describes the current table as the `cache` module
///   documents: every insertion overwrites it, and `delete_at` / `rebuild`
///   clear it.
#[repr(C)]
pub struct TyDict {
    /// The number of live entries: `len(d)`. The compiler reads it inline.
    pub len: i64,
    /// Entries written to `entries`, live or deleted.
    used: i64,
    /// How many entries `entries` has room for.
    entry_cap: i64,
    /// Index slots minus one; the slot count is a power of two.
    mask: u64,
    /// The entry array, null until the first insertion.
    entries: *mut u8,
    /// The index, null until the first insertion.
    index: *mut u64,
    /// The key descriptor.
    desc: u64,
    /// One of the `FAST_*` key classes.
    fast: u32,
    /// Offset of the value inside an entry.
    val_off: u32,
    /// Size of a value; 0 for a set.
    val_size: u32,
    /// Size of `{ key, value }`, i.e. of `tuple<K, V>`.
    pair_size: u32,
    /// Size of a whole entry, hash included, a multiple of 8.
    entry_size: u32,
    /// Size of a key, padded like a list element: at most 128 bytes.
    key_size: u8,
    /// Bit 0: the entry array holds no pointers. Bit 1: values hold none.
    flags: u8,
    /// Last-probe lookup cache (key word or borrowed `str` slice).
    cache: LookupCache,
}

/// Byte offset of a table's `len` field, which the compiler reads inline.
pub const DICT_LEN_OFFSET: usize = std::mem::offset_of!(TyDict, len);

const _: () = assert!(DICT_LEN_OFFSET == 0);

const FLAG_ENTRIES_ATOMIC: u8 = 1;
const FLAG_VALUES_ATOMIC: u8 = 2;

/// The outcome of one probe sequence.
enum Probe {
    /// The key is in entry `entry`, referenced from index slot `pos`.
    Hit { pos: usize, entry: usize },
    /// The key is absent; `pos` is the empty slot that ended the search.
    Miss { pos: usize },
}

/// Entries a table with `slots` index slots may hold: a load factor of 5/8,
/// where linear probing still averages about four slots per miss.
fn capacity_for(slots: usize) -> usize {
    slots - slots / 4 - slots / 8
}

impl TyDict {
    /// The address of entry `idx`.
    ///
    /// # Safety
    ///
    /// `entries` must be non-null and `idx <= entry_cap`.
    #[inline(always)]
    unsafe fn entry(&self, idx: usize) -> *mut u8 {
        // SAFETY: `entries` holds `entry_cap * entry_size` bytes (allocation
        // invariant), so the offset stays within it or one past its end.
        unsafe { self.entries.add(idx * self.entry_size as usize) }
    }

    /// The address of entry `idx`'s value slot.
    ///
    /// # Safety
    ///
    /// `entries` must be non-null and `idx < entry_cap`.
    #[inline(always)]
    unsafe fn value_of(&self, idx: usize) -> *mut u8 {
        // SAFETY: entry `idx` is in the array, and `ty_dict_new` makes
        // `val_off + val_size <= entry_size`, so the slot is inside it.
        unsafe { self.entry(idx).add(self.val_off as usize) }
    }

    /// The hash of the key `word` stands for; never 0, which marks a deleted
    /// entry.
    ///
    /// # Safety
    ///
    /// `word` must be a key word of this table's key type (module docs): a
    /// `str` key's is a well-formed string's address; a tuple or [`KEY_I32`]
    /// key's is the address of `key_size` initialised bytes laid out as `desc`
    /// describes. Never called for [`KEY_CLASS`] or [`KEY_VALUE`] tables:
    /// generated code hashes those.
    #[inline(always)]
    unsafe fn hash_word(&self, word: u64) -> u64 {
        let h = match self.fast {
            FAST_INT | FAST_BOOL => hash_int(word),
            // SAFETY: a `str` key word is the address of a well-formed string.
            FAST_STR => hash_bytes(unsafe { str_bytes(word_ptr(word)) }),
            // SAFETY: a tuple key word addresses the key laid out as `desc`
            // describes, which is what `hash_fields` reads.
            _ => unsafe { hash_fields(&KeyShape::of(self.desc), word_ptr(word)) },
        };
        h.max(1)
    }

    /// Whether the key stored at `stored` is the one `word` stands for.
    ///
    /// # Safety
    ///
    /// `stored` must point at the key of a live entry, and `word` must be a
    /// key word as for [`TyDict::hash_word`].
    #[inline(always)]
    unsafe fn key_matches(&self, stored: *const u8, word: u64) -> bool {
        // SAFETY: `stored` holds a valid key (keys invariant) and `word` one of
        // the same type (caller); each arm reads both at the key type's width,
        // unaligned, a `bool` as a `u8`.
        unsafe {
            match self.fast {
                FAST_INT => read_u64(stored) == word,
                FAST_BOOL => u64::from(*stored) == word,
                FAST_STR => {
                    let (a, b) = (read_ptr(stored), word_ptr(word));
                    a == b || str_bytes(a) == str_bytes(b)
                }
                _ => fields_equal(&KeyShape::of(self.desc), stored, word_ptr(word)),
            }
        }
    }

    /// Copies the key `word` stands for into an entry.
    ///
    /// # Safety
    ///
    /// `dst` must be valid for writing `key_size` bytes, the key slot of the
    /// entry being appended. `word` is as for [`TyDict::hash_word`], or for
    /// [`KEY_CLASS`] the instance's address stored as is, or for [`KEY_VALUE`]
    /// the address of `key_size` readable bytes (stack slot or [`ty_key_buf`],
    /// non-overlapping with `dst`) copied into `dst`.
    unsafe fn store_key(&self, dst: *mut u8, word: u64) {
        // SAFETY: each arm writes the key type's width into the `key_size`
        // bytes at `dst`, unaligned. A tuple, `KEY_I32`, or `KEY_VALUE` key is
        // copied from a stack slot or `ty_key_buf`, never a GC block, so it
        // cannot overlap `dst`.
        unsafe {
            match self.fast {
                FAST_INT => write_u64(dst, word),
                FAST_BOOL => *dst = word as u8,
                FAST_STR | FAST_EXTERN => write_ptr(dst, word_ptr(word)),
                _ => std::ptr::copy_nonoverlapping(word_ptr(word), dst, self.key_size as usize),
            }
        }
    }

    /// Walks the probe sequence of `h`, asking `matches` about the key (by
    /// address) of every live entry whose full hash is `h`.
    ///
    /// # Safety
    ///
    /// The index must be non-null.
    #[inline(always)]
    unsafe fn probe_with(&self, h: u64, mut matches: impl FnMut(*const u8) -> bool) -> Probe {
        let mask = self.mask as usize;
        let tag = (h >> 32) as u32;
        let mut pos = h as usize & mask;
        loop {
            // SAFETY: the index is non-null with `mask + 1` aligned `u64`
            // slots, `pos` is masked, and an empty slot ends the loop (index
            // invariant).
            let slot = unsafe { *self.index.add(pos) };
            if slot == 0 {
                return Probe::Miss { pos };
            }
            let idx = slot as u32;
            if (slot >> 32) as u32 == tag && idx != TOMBSTONE {
                let entry = idx as usize - 1;
                // SAFETY: this slot names a live entry `entry < used` (index
                // invariant), whose hash and key `matches` may read.
                unsafe {
                    let e = self.entry(entry);
                    if read_u64(e) == h && matches(e.add(ENTRY_HASH)) {
                        return Probe::Hit { pos, entry };
                    }
                }
            }
            pos = (pos + 1) & mask;
        }
    }

    /// Walks the probe sequence of `h` for the key `word` stands for.
    ///
    /// # Safety
    ///
    /// The index must be non-null, and `word` a key word as for
    /// [`TyDict::hash_word`].
    #[inline(always)]
    unsafe fn probe(&self, word: u64, h: u64) -> Probe {
        // SAFETY: as for this function; `key_matches` gets a live entry's key.
        unsafe {
            self.probe_with(
                h,
                #[inline(always)]
                |key| self.key_matches(key, word),
            )
        }
    }

    /// The entry holding `word`'s key, if any, through the lookup cache.
    ///
    /// # Safety
    ///
    /// `word` must be a key word as for [`TyDict::hash_word`].
    unsafe fn lookup(&mut self, word: u64) -> Option<usize> {
        if self.cache.matches_word(word) {
            return usize::try_from(self.cache.entry).ok();
        }
        if self.len == 0 {
            return None;
        }
        // SAFETY: `word` is a key word of this table's type (caller).
        let h = unsafe { self.hash_word(word) };
        // SAFETY: `len > 0`, so the index is non-null (allocation invariant).
        match unsafe { self.probe(word, h) } {
            Probe::Hit { pos, entry } => {
                self.cache.record(self.fast, word, h, pos, entry as i64);
                Some(entry)
            }
            Probe::Miss { pos } => {
                self.cache.record(self.fast, word, h, pos, -1);
                None
            }
        }
    }

    /// The value slot of `word`'s key, inserting the key first if needed.
    ///
    /// # Safety
    ///
    /// `word` must be a key word as for [`TyDict::hash_word`]. A new value
    /// slot is uninitialised and the next insertion may move the entries, so
    /// the caller stores the value before the table is used again.
    unsafe fn insert(&mut self, word: u64) -> *mut u8 {
        // SAFETY: a valid cache describes the current table (cache
        // invariant): a hit is a live entry, a miss carries the key's hash and
        // the empty slot ending its probe, as `insert_at` needs. Otherwise the
        // index exists before `probe` walks it, and a miss hands `insert_at`
        // the empty slot the probe ended at.
        unsafe {
            if self.cache.matches_word(word) {
                if self.cache.entry >= 0 {
                    return self.value_of(self.cache.entry as usize);
                }
                return self.insert_at(word, self.cache.hash, self.cache.pos as usize);
            }
            if self.index.is_null() {
                self.rebuild(8);
            }
            let h = self.hash_word(word);
            match self.probe(word, h) {
                Probe::Hit { pos, entry } => {
                    self.cache.record(self.fast, word, h, pos, entry as i64);
                    self.value_of(entry)
                }
                Probe::Miss { pos } => self.insert_at(word, h, pos),
            }
        }
    }

    /// Appends an entry for `word` without updating `self.cache`.
    ///
    /// # Safety
    ///
    /// `word` matches [`TyDict::store_key`], `h` is its nonzero hash, and `pos`
    /// is its probe's empty slot. Callers must refresh or clear `self.cache`
    /// before any later lookup/insert so a stale miss cannot overwrite a slot.
    #[inline(always)]
    unsafe fn insert_entry(
        &mut self,
        word: u64,
        h: u64,
        mut pos: usize,
    ) -> (*mut u8, usize, usize) {
        // SAFETY: after growth `used < entry_cap` and `index` is non-null; `pos`
        // is an empty slot of the current index.
        unsafe {
            if self.used >= self.entry_cap {
                self.grow();
                pos = self.empty_slot(h);
            }
            let idx = self.used as usize;
            let e = self.entry(idx);
            write_u64(e, h);
            self.store_key(e.add(ENTRY_HASH), word);
            *self.index.add(pos) = (h & 0xFFFF_FFFF_0000_0000) | (idx as u64 + 1);
            self.used += 1;
            self.len += 1;
            (self.value_of(idx), pos, idx)
        }
    }

    /// Appends a new entry for `word` and refreshes the word cache.
    ///
    /// # Safety
    ///
    /// As for [`TyDict::insert_entry`].
    unsafe fn insert_at(&mut self, word: u64, h: u64, pos: usize) -> *mut u8 {
        // SAFETY: caller upholds `insert_entry`'s contract.
        let (slot, final_pos, idx) = unsafe { self.insert_entry(word, h, pos) };
        self.cache.record(self.fast, word, h, final_pos, idx as i64);
        slot
    }

    /// The first empty slot in the probe sequence of `h`.
    ///
    /// # Safety
    ///
    /// The index must be non-null.
    unsafe fn empty_slot(&self, h: u64) -> usize {
        // SAFETY: the index is non-null (caller), and no key is examined.
        match unsafe { self.probe_with(h, |_| false) } {
            Probe::Hit { pos, .. } | Probe::Miss { pos } => pos,
        }
    }

    /// Makes room for one more entry: doubles the index, or — when at least
    /// half of the entries are deleted — compacts at the same size.
    ///
    /// # Safety
    ///
    /// The entry array must be full (`used == entry_cap`), as when `insert_at`
    /// calls this. Value slots handed out before stay in the old array.
    unsafe fn grow(&mut self) {
        let slots = if self.index.is_null() {
            0
        } else {
            self.mask as usize + 1
        };
        let new_slots = if slots == 0 {
            8
        } else if (self.len as usize) * 2 <= self.used as usize {
            slots
        } else {
            slots * 2
        };
        // SAFETY: `new_slots` is 8 (no index yet, so `len == 0`) or the slot
        // count kept or doubled, with capacity above `len`: doubling doubles
        // it past `entry_cap == used >= len`, and compacting needs
        // `len * 2 <= used == entry_cap`.
        unsafe { self.rebuild(new_slots) };
    }

    /// Re-creates the entry array (live entries only, in order) and the index
    /// with `slots` slots.
    ///
    /// # Safety
    ///
    /// `slots` must be a power of two, at least 8, with
    /// `capacity_for(slots) > len`. Value slots handed out before stay in the
    /// old array, no longer the table's.
    unsafe fn rebuild(&mut self, slots: usize) {
        let cap = capacity_for(slots);
        let entry_size = self.entry_size as usize;
        let bytes = cap * entry_size;
        let entries = if self.flags & FLAG_ENTRIES_ATOMIC != 0 {
            ty_alloc_atomic(bytes)
        } else {
            ty_alloc(bytes)
        };
        let mut live = 0usize;
        // SAFETY: the new array has room for `cap > len` entries, so the `len`
        // live ones fit; when `used > 0` the old array is non-null with
        // `0..used` initialised (counts invariant), and the two never overlap.
        // The index is zeroed (an atomic block is not cleared), positions are
        // masked, and `live < slots` leaves an empty slot for each probe. Until
        // it is stored in the header, the new array is held by this frame,
        // which the collector scans conservatively during `ty_alloc_atomic`.
        unsafe {
            if self.used > 0 {
                if self.used == self.len {
                    std::ptr::copy_nonoverlapping(
                        self.entries,
                        entries,
                        self.used as usize * entry_size,
                    );
                    live = self.used as usize;
                } else {
                    for i in 0..self.used as usize {
                        let e = self.entry(i);
                        if read_u64(e) != 0 {
                            std::ptr::copy_nonoverlapping(
                                e,
                                entries.add(live * entry_size),
                                entry_size,
                            );
                            live += 1;
                        }
                    }
                }
            }
            // An atomic block is not guaranteed to be zeroed.
            let index = ty_alloc_atomic(slots * 8) as *mut u64;
            std::ptr::write_bytes(index, 0, slots);
            let mask = slots - 1;
            for i in 0..live {
                let h = read_u64(entries.add(i * entry_size));
                let mut pos = h as usize & mask;
                while *index.add(pos) != 0 {
                    pos = (pos + 1) & mask;
                }
                *index.add(pos) = (h & 0xFFFF_FFFF_0000_0000) | (i as u64 + 1);
            }
            self.entries = entries;
            self.index = index;
        }
        self.mask = (slots - 1) as u64;
        self.entry_cap = cap as i64;
        self.used = live as i64;
        self.cache.clear();
    }

    /// Deletes `word`'s key, returning the entry it occupied. The entry's value
    /// stays readable until the next insertion; the generated code reads and
    /// then zeroes it.
    ///
    /// # Safety
    ///
    /// `word` must be a key word as for [`TyDict::hash_word`].
    unsafe fn remove(&mut self, word: u64) -> Option<usize> {
        if self.len == 0 {
            return None;
        }
        let (pos, entry) = if self.cache.matches_word(word) {
            let entry = usize::try_from(self.cache.entry).ok()?;
            (self.cache.pos as usize, entry)
        } else {
            // SAFETY: `word` is a key word of this table's type (caller).
            let h = unsafe { self.hash_word(word) };
            // SAFETY: `len > 0`, so the index is non-null (allocation invariant).
            match unsafe { self.probe(word, h) } {
                Probe::Hit { pos, entry } => (pos, entry),
                Probe::Miss { .. } => return None,
            }
        };
        // SAFETY: a hit in the current table, from the probe or the cache
        // (cache invariant): the live entry and slot `delete_at` requires.
        unsafe { self.delete_at(pos, entry) };
        Some(entry)
    }

    /// Deletes `entry`, which index slot `pos` references.
    ///
    /// # Safety
    ///
    /// `entry` must be a live entry and `pos` the index slot referencing it.
    #[inline(always)]
    unsafe fn delete_at(&mut self, pos: usize, entry: usize) {
        // SAFETY: slot `pos` and entry `entry < used`, with its `key_size`
        // key after the hash, are in bounds (caller). The tombstone keeps
        // probes walking past the slot; the zero hash marks the entry deleted
        // (counts invariant), and the zeroed key frees what it pointed at.
        unsafe {
            *self.index.add(pos) = u64::from(TOMBSTONE);
            let e = self.entry(entry);
            write_u64(e, 0);
            // Drop the key's references early. The value is not zeroed here:
            // the caller of `pop` reads it only after this, and zeroes it then.
            std::ptr::write_bytes(e.add(ENTRY_HASH), 0, self.key_size as usize);
        }
        self.len -= 1;
        self.cache.clear();
    }

    /// The live entry index slot `pos` references, when it has the (mixed)
    /// hash `h`: how a class-key position from the generated code is
    /// re-validated before it is trusted.
    ///
    /// # Safety
    ///
    /// Only the table invariants: `h` and `pos` may be anything, as `pos` is
    /// bounds-checked and its slot re-validated before use.
    #[inline(always)]
    unsafe fn entry_at(&self, h: u64, pos: i64) -> Option<usize> {
        if pos < 0 || self.index.is_null() || pos as u64 > self.mask {
            return None;
        }
        // SAFETY: the index is non-null and `0 <= pos <= mask`, checked above.
        let slot = unsafe { *self.index.add(pos as usize) };
        let idx = slot as u32;
        if slot == 0 || idx == TOMBSTONE || i64::from(idx) > self.used {
            return None;
        }
        let entry = idx as usize - 1;
        // SAFETY: such a slot holds `i + 1` (index invariant), so `idx >= 1`,
        // and `idx <= used` was checked: `entry < used`.
        (unsafe { read_u64(self.entry(entry)) } == h).then_some(entry)
    }

    /// Copies one field of every live entry into a fresh list.
    ///
    /// # Safety
    ///
    /// The field `offset..offset + size` must lie inside an entry and, padding
    /// aside, be initialised in every live entry. `atomic` may be true only
    /// when the field holds no pointer the collector must see.
    unsafe fn collect(&self, offset: usize, size: usize, atomic: bool) -> *mut TyList {
        let list = ty_list_new(size as i64, u8::from(atomic), self.len);
        // SAFETY: the fresh list has room for `len` elements and exactly `len`
        // entries are live (counts invariant), so `n` stays within it; with
        // `len == 0` the null `data` is never offset. Each field lies inside
        // an entry below `used` (caller), in a block distinct from the list's.
        unsafe {
            let data = (*list).data;
            let mut n = 0usize;
            for i in 0..self.used.max(0) as usize {
                let e = self.entry(i);
                if read_u64(e) != 0 {
                    std::ptr::copy_nonoverlapping(e.add(offset), data.add(n * size), size);
                    n += 1;
                }
            }
            (*list).len = n as i64;
        }
        list
    }

    /// Panics with `key not found: <repr of the key>`.
    ///
    /// # Safety
    ///
    /// `word` must be a key word as for [`TyDict::hash_word`].
    unsafe fn missing(&self, word: u64) -> ! {
        let mut msg = b"key not found: ".to_vec();
        // SAFETY: an `int` or `bool` key is read from a local at its width; a
        // `str` or tuple key word addresses the key as for `hash_word`
        // (caller), so each member `write_field` reads is inside it. `msg`
        // outlives `ty_panic`, which does not return.
        unsafe {
            match self.fast {
                FAST_INT => write_field(&mut msg, KEY_INT, (&raw const word) as *const u8),
                FAST_BOOL => {
                    let byte = word as u8;
                    write_field(&mut msg, KEY_BOOL, &raw const byte);
                }
                FAST_STR => {
                    let _ = crate::write_str_repr(&mut msg, str_bytes(word_ptr(word)));
                }
                _ => {
                    let shape = KeyShape::of(self.desc);
                    msg.push(b'(');
                    for (i, (kind, offset)) in shape.fields().enumerate() {
                        if i > 0 {
                            msg.extend_from_slice(b", ");
                        }
                        write_field(&mut msg, kind, word_ptr(word).add(offset));
                    }
                    if shape.len() == 1 {
                        msg.push(b',');
                    }
                    msg.push(b')');
                }
            }
            ty_panic(msg.as_ptr(), msg.len())
        }
    }
}

#[cfg(test)]
#[path = "dict_tests.rs"]
mod tests;
