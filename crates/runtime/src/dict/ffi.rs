//! The C ABI: the `ty_dict_*` entry points the generated code calls, the
//! probes behind [class keys](super#class-keys), and the wasm key buffer.

use super::cache::LookupCache;
use super::{
    ENTRY_HASH, FAST_BOOL, FAST_EXTERN, FAST_GENERIC, FAST_INT, FAST_STR, FLAG_ENTRIES_ATOMIC,
    FLAG_VALUES_ATOMIC, KEY_BOOL, KEY_CLASS, KEY_INT, KEY_STR, KeyShape, MAX_KEY_FIELDS, TOMBSTONE,
    TyDict, hash_int, read_ptr, read_u64,
};
use crate::{TyList, str_bytes, ty_alloc, ty_panic};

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
                cache: LookupCache::empty(),
                fast,
                key_size: shape.size as u8,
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
///   values), and must not be a [`KEY_CLASS`] or [`KEY_VALUE`](super::KEY_VALUE)
///   table, whose keys go through [`ty_dict_probe`] and the other
///   `ty_dict_probe_*` calls.
/// * `key` must be a key word of that key type (module docs): an `int`, a
///   `bool` as 0 or 1, a well-formed `str`'s address, or — for a tuple or
///   [`KEY_I32`](super::KEY_I32) key — the address of `key_size` initialised
///   bytes laid out as `desc` describes (a stack slot natively, [`ty_key_buf`]
///   on wasm), unchanged meanwhile.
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
/// The entry stays in the scanned array until the next rebuild, so the
/// generated code zeroes the slot of a `dict` once it has read the value: what
/// the value points at would stay alive otherwise. This function cannot do it,
/// since the slot is read after it returns.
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

/// Deletes `key` and returns its value slot like [`ty_dict_remove`], to be
/// read and zeroed by the caller, but panics with `key not found: <key>` when
/// it is absent: `d.pop(k)` and `s.remove(x)`.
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

/// One step of a class-key lookup (see [class keys](super#class-keys)): the
/// index position of the next entry whose hash is the key's `__hash__` `h`,
/// or -1 when an empty slot ends the probe sequence first.
///
/// `after` is -1 to start the sequence, or a position this function returned
/// to continue past it. Every position it returns references a live entry.
///
/// # Safety
///
/// `d` must come from [`ty_dict_new`] with a [`KEY_CLASS`] or
/// [`KEY_VALUE`](super::KEY_VALUE) descriptor, and nothing else may use it
/// during the call, as for [`ty_dict_find`]. `h` and `after` may be anything:
/// a position is masked before it is read.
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

/// The address of the key slot of the entry at `pos`, a position
/// [`ty_dict_probe`] just returned, for [`KEY_VALUE`](super::KEY_VALUE) tables
/// whose keys are stored inline inside each entry without dereferencing a
/// pointer (RFC-0008 §4.6 #3).
///
/// # Safety
///
/// As for [`ty_dict_probe`]. `pos` may be any value: one that does not
/// reference a live entry panics instead of returning an invalid address.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_dict_probe_key_ptr(d: *const TyDict, pos: i64) -> *const u8 {
    // SAFETY: `d` is a live header, only read; the index is read only at a
    // checked `pos`. A slot past the panic check holds `i + 1` for a live
    // entry `i < used` (index invariant), whose `key_size`-byte key begins at
    // `ENTRY_HASH`; `ty_panic` gets a static message and never returns.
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
        d.entry(idx as usize - 1).add(ENTRY_HASH)
    }
}

/// The key of the entry at `pos`, a position [`ty_dict_probe`] just returned:
/// the instance the generated code hands to `__eq__` (for [`KEY_CLASS`] tables
/// only; [`KEY_VALUE`](super::KEY_VALUE) tables use [`ty_dict_probe_key_ptr`]).
///
/// # Safety
///
/// `d` must come from [`ty_dict_new`] with the [`KEY_CLASS`] descriptor, as
/// for [`ty_dict_probe`]. `pos` may be any value: one that does not reference
/// a live entry panics instead of being read.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_dict_probe_key(d: *const TyDict, pos: i64) -> *const u8 {
    // SAFETY: `ty_dict_probe_key_ptr` validates `pos` and returns the key
    // slot of a live entry, holding the instance address `store_key` wrote for
    // a `KEY_CLASS` table.
    unsafe { read_ptr(ty_dict_probe_key_ptr(d, pos)) }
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

/// The value slot of the probed key `key`: the entry at `pos` when the lookup
/// found it, otherwise a new entry for `key` whose value slot is
/// uninitialised, as for [`ty_dict_insert`]: `d[k] = v` and `s.add(x)`.
///
/// # Safety
///
/// As for [`ty_dict_probe_slot`]; for [`KEY_CLASS`], `key` is the looked-up
/// instance's address stored directly as the new key; for
/// [`KEY_VALUE`](super::KEY_VALUE), `key` must be the address of `key_size`
/// initialised, readable bytes laid out as `desc` describes (a stack slot
/// natively or [`ty_key_buf`] on wasm, non-overlapping with `d`'s entries),
/// which a miss dereferences and copies into the new entry. As for
/// [`ty_dict_insert`], the caller must store the value before `d` is used
/// again.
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

/// Deletes the entry at `pos` and returns its value slot, to be read and zeroed
/// by the caller as for [`ty_dict_remove`], or null on a miss: `d.pop(k)`,
/// `s.remove(x)` and `s.discard(x)` on a class key.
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

/// The buffer the wasm backend lays a tuple, [`KEY_I32`](super::KEY_I32), or
/// [`KEY_VALUE`](super::KEY_VALUE) key out in before passing its address as
/// the key word.
///
/// The native backend uses a stack slot instead; wasm has no addressable
/// stack, and a heap block per lookup would never be freed there (DESIGN
/// §6.2.1). A Typhoon program is single-threaded and the buffer is filled
/// immediately before the single non-reentrant runtime call that reads it
/// (for `KEY_VALUE`, only on an insertion miss after `__hash__` and all
/// `__eq__` probes have finished), so one static buffer is enough. It holds
/// the largest key a descriptor can describe (128 bytes).
#[unsafe(no_mangle)]
pub extern "C" fn ty_key_buf() -> *mut u8 {
    // `&raw mut` takes the address without creating a reference, so no
    // `&KeyBuf` or `&mut KeyBuf` ever exists; see `KEY_BUF`.
    (&raw mut KEY_BUF) as *mut u8
}

/// Storage behind [`ty_key_buf`]: 16 members of at most 8 bytes each (128 B).
#[repr(C, align(8))]
struct KeyBuf([u8; MAX_KEY_FIELDS * 8]);

// Only generated wasm code writes this buffer, and only the `ty_dict_*` call
// it makes next reads it, through the key word; Rust code only takes its
// address. One static buffer is sound because a Typhoon program is
// single-threaded and the use is not reentrant: for tuple and `KEY_I32` keys,
// the value is evaluated into locals before it is stored; for `KEY_VALUE`
// keys, `__hash__` and the entire probe loop finish in locals before the
// insert-miss branch writes here immediately ahead of `ty_dict_probe_insert`.
// Nothing runs between the stores and the runtime call, and that call runs no
// user code and keeps no pointer into the buffer (an insertion copies the
// key). Because every by-address key word on wasm is this one address, the
// lookup cache never serves a `FAST_GENERIC` table.
static mut KEY_BUF: KeyBuf = KeyBuf([0; MAX_KEY_FIELDS * 8]);
