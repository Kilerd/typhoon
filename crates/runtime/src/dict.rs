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
//!   until the next rebuild, which compacts the array.
//! * `{ K key, V value }` is laid out exactly like `tuple<K, V>`, so `items()`
//!   copies one block per entry, and `keys()` / `values()` one field.
//!
//! # Keys
//!
//! The key type is described by a **descriptor** (see [`KeyShape`]): a `u64`
//! holding one 4-bit field kind per tuple member, first member in the lowest
//! nibble. The runtime derives every offset from it with the same C layout
//! rules both code generators use, so it agrees with them on every target
//! without being told a single offset.
//!
//! A key crosses the C ABI as one 64-bit **key word**: an `int` is itself, a
//! `bool` is 0 / 1, a `str` is its address, and a tuple is the address of a
//! buffer holding it laid out as a tuple (an `alloca` natively, the static
//! [`ty_key_buf`] on wasm).
//!
//! # Class keys
//!
//! A user class is a key through its `__hash__` and `__eq__` (DESIGN §3.11),
//! and the runtime cannot call user code — on wasm it is a separate module
//! (DESIGN §6.2.1). So a [`KEY_CLASS`] table turns the lookup inside out: the
//! generated code calls `__hash__`, then walks the candidates the runtime
//! hands out and confirms each with `__eq__`:
//!
//! ```text
//! h   = key.__hash__()
//! pos = ty_dict_probe(d, h, -1)              # first entry whose hash is h, or -1
//! while pos >= 0 and not ty_dict_probe_key(d, pos).__eq__(key):
//!     pos = ty_dict_probe(d, h, pos)         # the next one
//! slot = ty_dict_probe_slot(d, h, pos)       # or _insert / _remove; null on a miss
//! ```
//!
//! The loop is an ordinary function the checker writes (one per key class),
//! so `__eq__` is a direct, inlinable call and nothing crosses a function
//! pointer. Its state — `pos` — lives in the caller, not in the table, so a
//! lookup in the same table from inside `__eq__` cannot disturb it. The user
//! hash is mixed like an `int` before it picks a slot, so a `__hash__`
//! returning `self.x` spreads as well as an `int` key does, and only entries
//! with an equal 64-bit hash ever reach `__eq__`.
//!
//! An `__eq__` that mutates the table it is being looked up in gets no
//! guarantee beyond memory safety: every `pos` handed back is re-validated
//! (it must still reference a live entry with the key's hash), and an
//! insertion re-finds its empty slot.
//!
//! # The lookup cache
//!
//! `counts[k] = counts.get(k, 0) + 1` and `if k in d: d[k] = d[k] + 1` look the
//! same key up two or three times in a row. The table remembers its last
//! probe — key word, hash, slot, entry or miss — and a lookup of the same key
//! word answers from it. It is only used for `int`, `bool` and `str` keys,
//! whose key word identifies the key (a `str` is immutable, so the same
//! address is the same string), and every mutation refreshes or clears it, so
//! a cached miss still names the empty slot an insertion goes to.
//!
//! # wasm
//!
//! The table is identical on wasm32, where a pointer is four bytes: only the
//! offsets of pointer-shaped key members move, and those come from the same
//! descriptor. With no collector there (DESIGN §6.2.1), the old arrays a
//! rebuild leaves behind are simply never reused.

use std::io::Write;

use crate::{TyList, str_bytes, ty_alloc, ty_alloc_atomic, ty_list_new, ty_panic};

// ---------------------------------------------------------------------------
// Key descriptors
// ---------------------------------------------------------------------------

/// Descriptor kind of an `int` member: 8 bytes, 8-aligned.
pub const KEY_INT: u64 = 1;
/// Descriptor kind of a `float` member (sorting only; a `float` is not a
/// valid dict key): 8 bytes, 8-aligned.
pub const KEY_FLOAT: u64 = 2;
/// Descriptor kind of a `bool` member: one byte.
pub const KEY_BOOL: u64 = 3;
/// Descriptor kind of a `str` member: one pointer.
pub const KEY_STR: u64 = 4;
/// Descriptor kind of a class key: one pointer to an instance whose
/// `__hash__` and `__eq__` only the generated code can call (DESIGN §3.11).
/// The runtime never hashes or compares such a key itself; see
/// [class keys](self#class-keys).
pub const KEY_CLASS: u64 = 5;

/// The most members a descriptor can describe: 16 nibbles in a `u64`.
pub const MAX_KEY_FIELDS: usize = 16;

/// Size of a pointer on the target the runtime is compiled for.
const PTR_SIZE: usize = size_of::<*const u8>();

/// The memory layout a key descriptor stands for: the kind and offset of
/// every member, and the size and alignment of the whole.
///
/// ```
/// # use typhoon_runtime::dict::{KeyShape, KEY_BOOL, KEY_INT, KEY_STR};
/// // tuple<bool, int, str>: bool at 0, int at 8, the pointer at 16.
/// let shape = KeyShape::of(KEY_BOOL | KEY_INT << 4 | KEY_STR << 8);
/// assert_eq!(shape.offsets(), &[0, 8, 16][..shape.len()]);
/// assert!(shape.has_pointers);
/// ```
#[derive(Debug, Clone, Copy)]
pub struct KeyShape {
    kinds: [u8; MAX_KEY_FIELDS],
    offsets: [u8; MAX_KEY_FIELDS],
    count: usize,
    /// Size in bytes, rounded up to `align`: the size of one list element.
    pub size: usize,
    /// Alignment of the widest member.
    pub align: usize,
    /// Whether any member is a pointer the collector must trace.
    pub has_pointers: bool,
}

/// Size (and alignment) of one descriptor kind.
fn kind_size(kind: u8) -> usize {
    match u64::from(kind) {
        KEY_INT | KEY_FLOAT => 8,
        KEY_BOOL => 1,
        _ => PTR_SIZE,
    }
}

impl KeyShape {
    /// Decodes a descriptor.
    pub fn of(desc: u64) -> KeyShape {
        let mut shape = KeyShape {
            kinds: [0; MAX_KEY_FIELDS],
            offsets: [0; MAX_KEY_FIELDS],
            count: 0,
            size: 0,
            align: 1,
            has_pointers: false,
        };
        let mut rest = desc;
        let mut offset = 0usize;
        while rest != 0 && shape.count < MAX_KEY_FIELDS {
            let kind = (rest & 0xF) as u8;
            rest >>= 4;
            // Every kind is aligned to its own size.
            let size = kind_size(kind);
            offset = offset.next_multiple_of(size);
            shape.kinds[shape.count] = kind;
            shape.offsets[shape.count] = offset as u8;
            shape.count += 1;
            offset += size;
            shape.align = shape.align.max(size);
            shape.has_pointers |= matches!(u64::from(kind), KEY_STR | KEY_CLASS);
        }
        shape.size = offset.next_multiple_of(shape.align);
        shape
    }

    /// The number of members.
    pub fn len(&self) -> usize {
        self.count
    }

    /// Whether the descriptor was empty.
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// The byte offset of every member.
    pub fn offsets(&self) -> &[u8] {
        &self.offsets[..self.count]
    }

    /// The kind (`KEY_*`) of member `i`.
    pub fn kind(&self, i: usize) -> u64 {
        u64::from(self.kinds[i])
    }

    /// The members as `(kind, offset)` pairs.
    fn fields(&self) -> impl Iterator<Item = (u64, usize)> + '_ {
        self.kinds[..self.count]
            .iter()
            .zip(&self.offsets[..self.count])
            .map(|(k, o)| (u64::from(*k), usize::from(*o)))
    }
}

// ---------------------------------------------------------------------------
// Raw memory access
// ---------------------------------------------------------------------------

/// # Safety
///
/// `p` must be valid for reading 8 initialised bytes, at any alignment.
unsafe fn read_u64(p: *const u8) -> u64 {
    // SAFETY: guaranteed by the caller; `read_unaligned` needs no alignment.
    unsafe { std::ptr::read_unaligned(p as *const u64) }
}

/// # Safety
///
/// `p` must be valid for writing 8 bytes, at any alignment.
unsafe fn write_u64(p: *mut u8, value: u64) {
    // SAFETY: guaranteed by the caller; `write_unaligned` needs no alignment.
    unsafe { std::ptr::write_unaligned(p as *mut u64, value) }
}

/// # Safety
///
/// `p` must be valid for reading [`PTR_SIZE`] initialised bytes, at any
/// alignment. The pointer read is returned, not followed.
unsafe fn read_ptr(p: *const u8) -> *const u8 {
    // SAFETY: guaranteed by the caller; `read_unaligned` needs no alignment.
    unsafe { std::ptr::read_unaligned(p as *const *const u8) }
}

/// # Safety
///
/// `p` must be valid for writing [`PTR_SIZE`] bytes, at any alignment.
unsafe fn write_ptr(p: *mut u8, value: *const u8) {
    // SAFETY: guaranteed by the caller; `write_unaligned` needs no alignment.
    unsafe { std::ptr::write_unaligned(p as *mut *const u8, value) }
}

/// The address a key word or a `str` key word stands for.
fn word_ptr(word: u64) -> *const u8 {
    word as usize as *const u8
}

// ---------------------------------------------------------------------------
// Hashing
// ---------------------------------------------------------------------------

const P0: u64 = 0xa076_1d64_78bd_642f;
const P1: u64 = 0xe703_7ed1_a0b4_28db;
const P2: u64 = 0x8ebc_6af0_9c88_c6e3;
const P3: u64 = 0x5899_65cc_7537_4cc3;

/// The 128-bit product of `a` and `b`, folded to 64 bits (wyhash's `mum`).
#[inline(always)]
fn mum(a: u64, b: u64) -> u64 {
    let r = u128::from(a).wrapping_mul(u128::from(b));
    (r as u64) ^ ((r >> 64) as u64)
}

#[inline(always)]
fn r8(p: &[u8], at: usize) -> u64 {
    debug_assert!(at + 8 <= p.len());
    // SAFETY: `at + 8 <= p.len()`, so the read stays inside `p`. Only debug
    // builds check it: the one caller, `hash_bytes`, keeps every offset in
    // bounds (see there). `read_unaligned` needs no alignment.
    unsafe { std::ptr::read_unaligned(p.as_ptr().add(at) as *const u64) }.to_le()
}

#[inline(always)]
fn r4(p: &[u8], at: usize) -> u64 {
    debug_assert!(at + 4 <= p.len());
    // SAFETY: as in `r8`, with `at + 4 <= p.len()` for a 4-byte read.
    u64::from(unsafe { std::ptr::read_unaligned(p.as_ptr().add(at) as *const u32) }.to_le())
}

/// Hashes a byte string, wyhash-style: two multiplies for anything up to 16
/// bytes, one more per further 16 bytes.
///
/// ```
/// # use typhoon_runtime::dict::hash_bytes;
/// assert_eq!(hash_bytes(b"GGTATT"), hash_bytes(b"GGTATT"));
/// assert_ne!(hash_bytes(b"GGTATT"), hash_bytes(b"GGTATA"));
/// ```
pub fn hash_bytes(p: &[u8]) -> u64 {
    let len = p.len();
    let mut seed = P0;
    // Every `r4` / `r8` read below stays inside `p`, as their unchecked reads
    // need. With 4 to 16 bytes, `quarter` is 0, 4 or 8 (for 4..=7, 8..=15 and
    // 16 bytes), never more than `len - 4`, so `quarter + 4 <= len` and
    // `len - 4 - quarter` does not underflow. Past 16, the loop reads
    // `at..at + 16` only while more than 16 bytes remain; the tail, the last 16.
    let (a, b) = if len <= 16 {
        if len >= 4 {
            let quarter = (len >> 3) << 2;
            (
                (r4(p, 0) << 32) | r4(p, quarter),
                (r4(p, len - 4) << 32) | r4(p, len - 4 - quarter),
            )
        } else if len > 0 {
            (
                (u64::from(p[0]) << 16) | (u64::from(p[len >> 1]) << 8) | u64::from(p[len - 1]),
                0,
            )
        } else {
            (0, 0)
        }
    } else {
        let mut at = 0;
        while len - at > 16 {
            seed = mum(r8(p, at) ^ P1, r8(p, at + 8) ^ seed);
            at += 16;
        }
        (r8(p, len - 16), r8(p, len - 8))
    };
    mum(P1 ^ len as u64, mum(a ^ P1, b ^ seed))
}

/// Hashes an `int` (or a `bool` widened to one).
pub fn hash_int(value: u64) -> u64 {
    mum(value ^ P0, P1)
}

/// Hashes a tuple key laid out at `p`, member by member.
///
/// # Safety
///
/// `p` must be valid for reading the `shape.size` bytes of a value laid out
/// as `shape` describes, members initialised and `str` members well-formed.
/// `shape` must use `KEY_*` kinds only: any other is laid out as a pointer
/// but read as 8 bytes, past the member on a 32-bit target.
unsafe fn hash_fields(shape: &KeyShape, p: *const u8) -> u64 {
    let mut h = P2;
    for (kind, offset) in shape.fields() {
        // SAFETY: `offset < shape.size`, so `field` stays inside the value.
        let field = unsafe { p.add(offset) };
        let fh = match kind {
            // SAFETY: a `bool` member is one byte, read as a `u8` (any value).
            KEY_BOOL => hash_int(u64::from(unsafe { *field })),
            // SAFETY: a `str` member is one pointer to a well-formed string.
            KEY_STR => hash_bytes(unsafe { str_bytes(read_ptr(field)) }),
            // Never reached through a table (the generated code hashes class
            // keys), but identity keeps it well defined.
            // SAFETY: a class member is one pointer, read but not followed.
            KEY_CLASS => hash_int(unsafe { read_ptr(field) } as usize as u64),
            // SAFETY: the kinds left are `KEY_INT` and `KEY_FLOAT`, 8 bytes.
            _ => hash_int(unsafe { read_u64(field) }),
        };
        h = mum(h ^ fh, P3);
    }
    h
}

/// Member-wise equality of two values laid out as `shape` describes.
///
/// # Safety
///
/// As for [`hash_fields`], for both values.
unsafe fn fields_equal(shape: &KeyShape, a: *const u8, b: *const u8) -> bool {
    // SAFETY: as in `hash_fields`, for the same member of both values; class
    // members are compared as addresses, never followed.
    shape.fields().all(|(kind, offset)| unsafe {
        let (x, y) = (a.add(offset), b.add(offset));
        match kind {
            KEY_BOOL => *x == *y,
            KEY_STR => str_bytes(read_ptr(x)) == str_bytes(read_ptr(y)),
            KEY_CLASS => read_ptr(x) == read_ptr(y),
            _ => read_u64(x) == read_u64(y),
        }
    })
}

/// Writes the repr of one member, for a `key not found` panic.
///
/// # Safety
///
/// `p` must point at an initialised member of kind `kind`, as for
/// [`hash_fields`]. A `KEY_CLASS` member is not read.
unsafe fn write_field(w: &mut Vec<u8>, kind: u64, p: *const u8) {
    // SAFETY: each arm reads the member at its kind's width (a `bool` as a
    // `u8`), which the caller guarantees; the class arm does not touch `p`.
    unsafe {
        let _ = match kind {
            KEY_BOOL => w.write_all(if *p != 0 { b"True" } else { b"False" }),
            KEY_STR => crate::write_str_repr(w, str_bytes(read_ptr(p))),
            KEY_FLOAT => crate::write_float(w, f64::from_bits(read_u64(p))),
            KEY_CLASS => w.write_all(b"<object>"),
            _ => crate::write_int(w, read_u64(p) as i64),
        };
    }
}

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
///   which never moves a block, scans it and sees `entries`, `index` and
///   `cache_word`. `entries` and `index` are null until the first insertion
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
/// * **Cache.** `cache_valid != 0` only when `fast != FAST_GENERIC` (a tuple
///   key word is a reused buffer's address, not the key's identity), and
///   then the `cache_*` fields describe the current table: `cache_entry >= 0`
///   is a live entry referenced from slot `cache_pos`, -1 means `cache_pos`
///   is the empty slot ending `cache_hash`'s probe sequence. `insert_at`
///   overwrites the cache and `delete_at` and `rebuild` clear it, so it is
///   never stale; `cache_word` keeps a cached `str` reachable, so the
///   collector cannot hand its address to a different string.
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
    /// The key descriptor.
    desc: u64,
    /// The key word of the last lookup.
    cache_word: u64,
    /// Its hash.
    cache_hash: u64,
    /// The index slot it ended at: its slot on a hit, the first empty slot
    /// of its probe sequence on a miss.
    cache_pos: u64,
    /// Its entry, or -1 for a miss.
    cache_entry: i64,
    /// One of the `FAST_*` key classes.
    fast: u32,
    /// Whether the `cache_*` fields describe the current table.
    cache_valid: u32,
    /// Size of a key, padded like a list element.
    key_size: u32,
    /// Offset of the value inside an entry.
    val_off: u32,
    /// Size of a value; 0 for a set.
    val_size: u32,
    /// Size of `{ key, value }`, i.e. of `tuple<K, V>`.
    pair_size: u32,
    /// Size of a whole entry, hash included, a multiple of 8.
    entry_size: u32,
    /// Bit 0: the entry array holds no pointers. Bit 1: values hold none.
    flags: u32,
    /// The entry array, null until the first insertion.
    entries: *mut u8,
    /// The index, null until the first insertion.
    index: *mut u64,
}

/// Byte offset of a table's `len` field, which the compiler reads inline.
pub const DICT_LEN_OFFSET: usize = std::mem::offset_of!(TyDict, len);

const _: () = assert!(DICT_LEN_OFFSET == 0);

const FLAG_ENTRIES_ATOMIC: u32 = 1;
const FLAG_VALUES_ATOMIC: u32 = 2;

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

    /// Whether the lookup cache answers for `word`.
    #[inline(always)]
    fn cached(&self, word: u64) -> bool {
        self.cache_valid != 0 && self.cache_word == word
    }

    /// Records the outcome of a probe for `word`.
    #[inline(always)]
    fn remember(&mut self, word: u64, h: u64, pos: usize, entry: i64) {
        if self.fast != FAST_GENERIC {
            self.cache_valid = 1;
            self.cache_word = word;
            self.cache_hash = h;
            self.cache_pos = pos as u64;
            self.cache_entry = entry;
        }
    }

    /// The hash of the key `word` stands for; never 0, which marks a deleted
    /// entry.
    ///
    /// # Safety
    ///
    /// `word` must be a key word of this table's key type (module docs): a
    /// `str` key's is a well-formed string's address, a tuple key's the
    /// address of `key_size` initialised bytes laid out as `desc` describes.
    /// Never called for `FAST_EXTERN` tables: generated code hashes those.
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
    /// entry being appended. `word` is as for [`TyDict::hash_word`], or for a
    /// class key the instance's address, stored as is.
    unsafe fn store_key(&self, dst: *mut u8, word: u64) {
        // SAFETY: each arm writes the key type's width into the `key_size`
        // bytes at `dst`, unaligned. A tuple key is copied from a stack slot
        // or `ty_key_buf`, never a GC block, so it cannot overlap `dst`.
        unsafe {
            match self.fast {
                FAST_INT => write_u64(dst, word),
                FAST_BOOL => *dst = word as u8,
                FAST_STR | FAST_EXTERN => write_ptr(dst, word_ptr(word)),
                _ => std::ptr::copy_nonoverlapping(word_ptr(word), dst, self.key_size as usize),
            }
        }
    }

    /// Walks the probe sequence of `h`. The index must exist.
    ///
    /// # Safety
    ///
    /// The index must be non-null, and `word` a key word as for
    /// [`TyDict::hash_word`].
    #[inline(always)]
    unsafe fn probe(&self, word: u64, h: u64) -> Probe {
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
                // invariant), whose hash and key `key_matches` may read.
                unsafe {
                    let e = self.entry(entry);
                    if read_u64(e) == h && self.key_matches(e.add(ENTRY_HASH), word) {
                        return Probe::Hit { pos, entry };
                    }
                }
            }
            pos = (pos + 1) & mask;
        }
    }

    /// The entry holding `word`'s key, if any, through the lookup cache.
    ///
    /// # Safety
    ///
    /// `word` must be a key word as for [`TyDict::hash_word`].
    unsafe fn lookup(&mut self, word: u64) -> Option<usize> {
        if self.cached(word) {
            return usize::try_from(self.cache_entry).ok();
        }
        if self.len == 0 {
            return None;
        }
        // SAFETY: `word` is a key word of this table's type (caller).
        let h = unsafe { self.hash_word(word) };
        // SAFETY: `len > 0`, so the index is non-null (allocation invariant).
        match unsafe { self.probe(word, h) } {
            Probe::Hit { pos, entry } => {
                self.remember(word, h, pos, entry as i64);
                Some(entry)
            }
            Probe::Miss { pos } => {
                self.remember(word, h, pos, -1);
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
            if self.cached(word) {
                if self.cache_entry >= 0 {
                    return self.value_of(self.cache_entry as usize);
                }
                return self.insert_at(word, self.cache_hash, self.cache_pos as usize);
            }
            if self.index.is_null() {
                self.rebuild(8);
            }
            let h = self.hash_word(word);
            match self.probe(word, h) {
                Probe::Hit { pos, entry } => {
                    self.remember(word, h, pos, entry as i64);
                    self.value_of(entry)
                }
                Probe::Miss { pos } => self.insert_at(word, h, pos),
            }
        }
    }

    /// Appends a new entry for `word`'s key, whose probe ended at the empty
    /// slot `pos`, and returns its (uninitialised) value slot.
    ///
    /// # Safety
    ///
    /// `word` must be a key word as for [`TyDict::store_key`], `h` its nonzero
    /// table hash, and `pos` the empty slot ending `h`'s probe sequence in the
    /// current index (ignored when the array is full, as growing re-finds it).
    /// The returned slot is uninitialised, as for [`TyDict::insert`].
    unsafe fn insert_at(&mut self, word: u64, h: u64, pos: usize) -> *mut u8 {
        // SAFETY: after the capacity check `used < entry_cap` and the index is
        // non-null (a null one has `entry_cap == 0`, which forces `grow`), so
        // entry `idx` and its `key_size` key slot are in the array. `pos` is
        // an empty slot of the current index, the caller's or re-found after
        // `grow`; filling it gives the new live entry its one slot.
        unsafe {
            let mut pos = pos;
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
            self.remember(word, h, pos, idx as i64);
            self.value_of(idx)
        }
    }

    /// The first empty slot in the probe sequence of `h`.
    ///
    /// # Safety
    ///
    /// The index must be non-null.
    unsafe fn empty_slot(&self, h: u64) -> usize {
        let mask = self.mask as usize;
        let mut pos = h as usize & mask;
        // SAFETY: as in `probe`: a non-null index, a masked `pos`, and an
        // empty slot that ends the loop.
        while unsafe { *self.index.add(pos) } != 0 {
            pos = (pos + 1) & mask;
        }
        pos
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
        self.cache_valid = 0;
    }

    /// Deletes `word`'s key, returning the entry it occupied. The entry's value
    /// stays readable until the next insertion.
    ///
    /// # Safety
    ///
    /// `word` must be a key word as for [`TyDict::hash_word`].
    unsafe fn remove(&mut self, word: u64) -> Option<usize> {
        if self.len == 0 {
            return None;
        }
        let (pos, entry) = if self.cached(word) {
            let entry = usize::try_from(self.cache_entry).ok()?;
            (self.cache_pos as usize, entry)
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
            // Drop the key's references early; the value is still needed by
            // the caller of `pop`.
            std::ptr::write_bytes(e.add(ENTRY_HASH), 0, self.key_size as usize);
        }
        self.len -= 1;
        self.cache_valid = 0;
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

// ---------------------------------------------------------------------------
// The C ABI
// ---------------------------------------------------------------------------

/// A fresh, empty table for keys described by `desc` and values of
/// `val_size` bytes aligned to `val_align` (`val_size == 0` for a set).
///
/// `val_atomic` is 1 when a value holds no pointer, so that a table whose keys
/// and values are both pointer-free keeps its entries in an unscanned block
/// (DESIGN §5.1). Nothing but the header is allocated until the first key
/// goes in.
#[unsafe(no_mangle)]
pub extern "C" fn ty_dict_new(
    desc: i64,
    val_size: i64,
    val_align: i64,
    val_atomic: u8,
) -> *mut TyDict {
    let desc = desc as u64;
    let shape = KeyShape::of(desc);
    let val_size = val_size.max(0) as usize;
    let val_align = (val_align.max(1) as usize).next_power_of_two();
    let val_in_pair = shape.size.next_multiple_of(val_align);
    let pair_size = (val_in_pair + val_size).next_multiple_of(shape.align.max(val_align));
    let entry_size = (ENTRY_HASH + pair_size).next_multiple_of(8);
    let fast = match desc {
        KEY_INT => FAST_INT,
        KEY_BOOL => FAST_BOOL,
        KEY_STR => FAST_STR,
        KEY_CLASS => FAST_EXTERN,
        _ => FAST_GENERIC,
    };
    let values_atomic = val_atomic != 0 || val_size == 0;
    let mut flags = 0;
    if values_atomic {
        flags |= FLAG_VALUES_ATOMIC;
    }
    if values_atomic && !shape.has_pointers {
        flags |= FLAG_ENTRIES_ATOMIC;
    }
    let d = ty_alloc(size_of::<TyDict>()) as *mut TyDict;
    // SAFETY: `ty_alloc` never returns null and its blocks are at least
    // 8-aligned (Boehm's granule, or the 8-aligned test and wasm layout), as
    // `TyDict` needs; `ptr::write` fills every field without reading the
    // uninitialised block, which is scanned (allocation invariant).
    unsafe {
        std::ptr::write(
            d,
            TyDict {
                len: 0,
                used: 0,
                entry_cap: 0,
                mask: 0,
                desc,
                cache_word: 0,
                cache_hash: 0,
                cache_pos: 0,
                cache_entry: -1,
                fast,
                cache_valid: 0,
                key_size: shape.size as u32,
                val_off: (ENTRY_HASH + val_in_pair) as u32,
                val_size: val_size as u32,
                pair_size: pair_size as u32,
                entry_size: entry_size as u32,
                flags,
                entries: std::ptr::null_mut(),
                index: std::ptr::null_mut(),
            },
        );
    }
    d
}

/// The value slot of `key`, or null when the key is absent: `k in d` and
/// `d.get(k, default)`.
///
/// # Safety
///
/// * `d` must come from [`ty_dict_new`], called with the layout of the
///   table's key and value types (`val_atomic` 1 only for pointer-free
///   values), and not be a [`KEY_CLASS`] table, whose keys go through
///   [`ty_dict_probe`] and the other `ty_dict_probe_*` calls.
/// * `key` must be a key word of that key type (module docs): an `int`, a
///   `bool` as 0 or 1, a well-formed `str`'s address, or a tuple key laid out
///   in a stack slot natively, [`ty_key_buf`] on wasm, unchanged meanwhile.
/// * Nothing else may use `d` during the call: Typhoon programs are
///   single-threaded and these entry points never call generated code, so
///   the `&mut TyDict` they create is the header's only reference.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_dict_find(d: *mut TyDict, key: i64) -> *mut u8 {
    // SAFETY: by the contract above `&mut *d` is the header's only reference
    // and `lookup` gets a valid key word; `value_of` gets a live entry.
    unsafe {
        let d = &mut *d;
        match d.lookup(key as u64) {
            Some(entry) => d.value_of(entry),
            None => std::ptr::null_mut(),
        }
    }
}

/// The value slot of `key`: `d[k]`. Panics with `key not found: <key>` when
/// the key is absent (DESIGN §4.3).
///
/// # Safety
///
/// As for [`ty_dict_find`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_dict_get(d: *mut TyDict, key: i64) -> *mut u8 {
    // SAFETY: as in `ty_dict_find`; `missing` reads the same key word.
    unsafe {
        let d = &mut *d;
        match d.lookup(key as u64) {
            Some(entry) => d.value_of(entry),
            None => d.missing(key as u64),
        }
    }
}

/// The value slot of `key`, inserting the key first when it is absent:
/// `d[k] = v` and `s.add(x)`.
///
/// A new entry's value slot is uninitialised; the caller stores the value
/// before anything else touches the table. An existing key keeps its place in
/// the iteration order, as in Python.
///
/// # Safety
///
/// As for [`ty_dict_find`], and the caller must store the value before `d` is
/// used again: the next insertion may move the entries to a fresh array.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_dict_insert(d: *mut TyDict, key: i64) -> *mut u8 {
    // SAFETY: as in `ty_dict_find`, for `insert`.
    unsafe { (*d).insert(key as u64) }
}

/// Deletes `key`, returning its value slot — still readable until the next
/// insertion — or null when the key was absent: `s.discard(x)` and
/// `d.pop(k, default)`.
///
/// # Safety
///
/// As for [`ty_dict_find`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_dict_remove(d: *mut TyDict, key: i64) -> *mut u8 {
    // SAFETY: as in `ty_dict_find`; the entry `remove` deleted is still below
    // `used`, its value in place (only the hash and key are cleared).
    unsafe {
        let d = &mut *d;
        match d.remove(key as u64) {
            Some(entry) => d.value_of(entry),
            None => std::ptr::null_mut(),
        }
    }
}

/// Deletes `key` and returns its value slot like [`ty_dict_remove`], but
/// panics with `key not found: <key>` when it is absent: `d.pop(k)` and
/// `s.remove(x)`.
///
/// # Safety
///
/// As for [`ty_dict_find`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_dict_pop(d: *mut TyDict, key: i64) -> *mut u8 {
    // SAFETY: as in `ty_dict_remove`; `missing` reads the same key word.
    unsafe {
        let d = &mut *d;
        match d.remove(key as u64) {
            Some(entry) => d.value_of(entry),
            None => d.missing(key as u64),
        }
    }
}

/// `d.keys()`, and the snapshot `for k in d` / `for x in s` iterate: a fresh
/// `list<K>` in insertion order.
///
/// # Safety
///
/// `d` must come from [`ty_dict_new`] as for [`ty_dict_find`] (a class-key
/// table is fine), with every value slot an insertion handed out stored to,
/// and nothing may mutate `d` during the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_dict_keys(d: *const TyDict) -> *mut TyList {
    // SAFETY: `d` is a live header, only read. A key is the `key_size` bytes
    // after the hash, and the list is scanned if a key member is a pointer.
    unsafe {
        let d = &*d;
        let atomic = !KeyShape::of(d.desc).has_pointers;
        d.collect(ENTRY_HASH, d.key_size as usize, atomic)
    }
}

/// `d.values()`: a fresh `list<V>` in insertion order.
///
/// # Safety
///
/// As for [`ty_dict_keys`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_dict_values(d: *const TyDict) -> *mut TyList {
    // SAFETY: `d` is a live header, only read. A value is the stored
    // `val_size` bytes at `val_off`, and the list is atomic only when the
    // values hold no pointer (or there are none, for a set).
    unsafe {
        let d = &*d;
        let atomic = d.flags & FLAG_VALUES_ATOMIC != 0;
        d.collect(d.val_off as usize, d.val_size as usize, atomic)
    }
}

/// `d.items()`: a fresh `list<tuple<K, V>>` in insertion order. An entry is
/// laid out as `{ hash, tuple<K, V> }`, so each item is one copy.
///
/// # Safety
///
/// As for [`ty_dict_keys`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_dict_items(d: *const TyDict) -> *mut TyList {
    // SAFETY: `d` is a live header, only read. The `pair_size` bytes after
    // the hash are `{ key, value }`, and the list is atomic only when the
    // entry array is, i.e. neither keys nor values hold a pointer.
    unsafe {
        let d = &*d;
        let atomic = d.flags & FLAG_ENTRIES_ATOMIC != 0;
        d.collect(ENTRY_HASH, d.pair_size as usize, atomic)
    }
}

// ---------------------------------------------------------------------------
// Class keys
// ---------------------------------------------------------------------------

/// Mixes a class key's `__hash__` into a table hash: a user hash is often
/// small or regular (`self.x`, a product of fields), so it is spread like an
/// `int` key before its low bits pick a slot. Never 0, which marks a deleted
/// entry.
#[inline(always)]
fn class_hash(h: i64) -> u64 {
    hash_int(h as u64).max(1)
}

/// One step of a class-key lookup (see [class keys](self#class-keys)): the
/// index position of the next entry whose hash is the key's `__hash__` `h`,
/// or -1 when an empty slot ends the probe sequence first.
///
/// `after` is -1 to start the sequence, or a position this function returned
/// to continue past it. Every position it returns references a live entry.
///
/// # Safety
///
/// `d` must come from [`ty_dict_new`] with the [`KEY_CLASS`] descriptor, and
/// nothing else may use it during the call, as for [`ty_dict_find`]. `h` and
/// `after` may be anything: a position is masked before it is read.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_dict_probe(d: *const TyDict, h: i64, after: i64) -> i64 {
    // SAFETY: `d` is a live header, only read. `len > 0` means the index is
    // non-null (allocation invariant) and every `pos` is masked into it; a
    // non-empty, non-tombstone slot names a live entry below `used`, and an
    // empty slot ends the loop (index invariant).
    unsafe {
        let d = &*d;
        if d.len == 0 {
            return -1;
        }
        let h = class_hash(h);
        let mask = d.mask as usize;
        let tag = (h >> 32) as u32;
        let mut pos = if after < 0 {
            h as usize & mask
        } else {
            (after as usize).wrapping_add(1) & mask
        };
        loop {
            let slot = *d.index.add(pos);
            if slot == 0 {
                return -1;
            }
            let idx = slot as u32;
            if (slot >> 32) as u32 == tag
                && idx != TOMBSTONE
                && read_u64(d.entry(idx as usize - 1)) == h
            {
                return pos as i64;
            }
            pos = (pos + 1) & mask;
        }
    }
}

/// The key of the entry at `pos`, a position [`ty_dict_probe`] just returned:
/// the instance the generated code hands to `__eq__`.
///
/// # Safety
///
/// As for [`ty_dict_probe`]. `pos` may be any value: one that does not
/// reference a live entry panics instead of being read.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_dict_probe_key(d: *const TyDict, pos: i64) -> *const u8 {
    // SAFETY: `d` is a live header, only read; the index is read only at a
    // checked `pos`. A slot past the panic check holds `i + 1` for a live
    // entry `i < used` (index invariant), whose key is the instance address
    // `store_key` wrote; `ty_panic` gets a static message and never returns.
    unsafe {
        let d = &*d;
        let slot = if pos >= 0 && !d.index.is_null() && pos as u64 <= d.mask {
            *d.index.add(pos as usize)
        } else {
            0
        };
        let idx = slot as u32;
        if slot == 0 || idx == TOMBSTONE || i64::from(idx) > d.used {
            // Unreachable from generated code, which asks right after the
            // probe; refuse rather than read a stale entry.
            let msg = b"dict changed during a key lookup";
            ty_panic(msg.as_ptr(), msg.len());
        }
        read_ptr(d.entry(idx as usize - 1).add(ENTRY_HASH))
    }
}

/// The value slot of the entry at `pos` — the position whose key `__eq__`
/// confirmed — or null when `pos` is -1 (a miss): `d[k]` and
/// `d.get(k, default)` on a class key.
///
/// # Safety
///
/// As for [`ty_dict_probe`]; `h` is the key's `__hash__`. A `pos` that does
/// not reference a live entry with that hash counts as a miss.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_dict_probe_slot(d: *mut TyDict, h: i64, pos: i64) -> *mut u8 {
    // SAFETY: `d` is a live header, only read; `entry_at` re-validates `pos`,
    // so `value_of` only sees a live entry.
    unsafe {
        let d = &*d;
        match d.entry_at(class_hash(h), pos) {
            Some(entry) => d.value_of(entry),
            None => std::ptr::null_mut(),
        }
    }
}

/// The value slot of the class key `key`: the entry at `pos` when the lookup
/// found it, otherwise a new entry for `key` whose value slot is
/// uninitialised, as for [`ty_dict_insert`]: `d[k] = v` and `s.add(x)`.
///
/// # Safety
///
/// As for [`ty_dict_probe_slot`]; `key` is the looked-up instance's address,
/// which a miss stores as the new key. As for [`ty_dict_insert`], the caller
/// must store the value before `d` is used again.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_dict_probe_insert(
    d: *mut TyDict,
    key: i64,
    h: i64,
    pos: i64,
) -> *mut u8 {
    // SAFETY: `&mut *d` is the header's only reference (contract above). A
    // hit is re-validated by `entry_at`; otherwise the index is created if
    // missing (no entries yet, so 8 slots suit `rebuild`) and `empty_slot`
    // re-finds the empty slot `insert_at` needs, for a nonzero `class_hash`.
    unsafe {
        let d = &mut *d;
        let h = class_hash(h);
        if let Some(entry) = d.entry_at(h, pos) {
            return d.value_of(entry);
        }
        if d.index.is_null() {
            d.rebuild(8);
        }
        // Found again rather than remembered, so that an `__eq__` that
        // mutated the table cannot send the key to a stale slot.
        let empty = d.empty_slot(h);
        d.insert_at(key as u64, h, empty)
    }
}

/// Deletes the entry at `pos` and returns its value slot — readable until the
/// next insertion — or null on a miss: `d.pop(k)`, `s.remove(x)` and
/// `s.discard(x)` on a class key.
///
/// # Safety
///
/// As for [`ty_dict_probe_slot`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_dict_probe_remove(d: *mut TyDict, h: i64, pos: i64) -> *mut u8 {
    // SAFETY: `&mut *d` is the header's only reference (contract above), and
    // `entry_at` checked that slot `pos` names the live `entry`, as
    // `delete_at` requires; its value stays in place for `value_of`.
    unsafe {
        let d = &mut *d;
        match d.entry_at(class_hash(h), pos) {
            Some(entry) => {
                d.delete_at(pos as usize, entry);
                d.value_of(entry)
            }
            None => std::ptr::null_mut(),
        }
    }
}

/// Panics with `key not found: <repr>` for a class key, whose text the
/// generated code rendered: its `__repr__`, or `<Name object>` without one.
///
/// # Safety
///
/// `repr` must point at a well-formed `str`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_dict_key_missing(repr: *const u8) -> ! {
    let mut msg = b"key not found: ".to_vec();
    // SAFETY: `repr` points at a well-formed string (caller).
    msg.extend_from_slice(unsafe { str_bytes(repr) });
    // SAFETY: `msg`'s bytes are initialised and outlive the call.
    unsafe { ty_panic(msg.as_ptr(), msg.len()) }
}

/// The buffer the wasm backend lays a tuple key out in before passing its
/// address as the key word.
///
/// The native backend uses a stack slot instead; wasm has no addressable
/// stack, and a heap block per lookup would never be freed there (DESIGN
/// §6.2.1). A Typhoon program is single-threaded and the buffer is filled
/// immediately before the one call that reads it, so one static buffer is
/// enough. It holds the largest key a descriptor can describe.
#[unsafe(no_mangle)]
pub extern "C" fn ty_key_buf() -> *mut u8 {
    // `&raw mut` takes the address without creating a reference, so no
    // `&KeyBuf` or `&mut KeyBuf` ever exists; see `KEY_BUF`.
    (&raw mut KEY_BUF) as *mut u8
}

/// Storage behind [`ty_key_buf`]: 16 members of at most 8 bytes each.
#[repr(C, align(8))]
struct KeyBuf([u8; MAX_KEY_FIELDS * 8]);

// Only generated wasm code writes this buffer, and only the `ty_dict_*` call
// it makes next reads it, through the key word; Rust code only takes its
// address. One static buffer is sound because a Typhoon program is
// single-threaded and the use is not reentrant: the members are evaluated
// into locals before they are stored, nothing runs between the stores and
// the call, and that call runs no user code and keeps no pointer into the
// buffer (an insertion copies the key). As every tuple key word on wasm is
// this one address, the lookup cache never serves a `FAST_GENERIC` table.
static mut KEY_BUF: KeyBuf = KeyBuf([0; MAX_KEY_FIELDS * 8]);

#[cfg(test)]
#[path = "dict_tests.rs"]
mod tests;
