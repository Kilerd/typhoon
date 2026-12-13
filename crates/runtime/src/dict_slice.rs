//! Allocation-free `str`-slice key probing and lookup cache for [`TyDict`].
//!
//! For pure-ASCII base strings (`byte_len == char_len`), multi-byte slices
//! probe the table using borrowed bytes without allocating a `str`, materializing
//! a key only when inserting an absent key; single-byte ASCII slices reuse the
//! static `ASCII_STRS` pointer so key equality short-circuits on pointer
//! identity. Non-ASCII base strings fall back to [`ty_str_slice`] once and cache
//! the resulting key across a `find`/`get` → `insert` pair.
//!
//! [`LookupCache`] serves both regular key-word lookups (`CACHE_WORD`) and
//! slice lookups (`CACHE_SLICE`) so `counts[key] = counts.get(key, 0) + 1`
//! probes and hashes once without re-slicing.

use crate::dict::FAST_GENERIC;
#[cfg(not(target_arch = "wasm32"))]
use crate::dict::{ENTRY_HASH, FAST_STR, Probe, TOMBSTONE, TyDict, hash_bytes, read_ptr, read_u64};
#[cfg(not(target_arch = "wasm32"))]
use crate::slice::{clamp_bound, ty_str_slice};
#[cfg(not(target_arch = "wasm32"))]
use crate::{
    ascii_str_value, str_bytes, str_char_len, str_new_with_char_len, ty_panic, write_str_repr,
};

const CACHE_NONE: u32 = 0;
const CACHE_WORD: u32 = 1;
#[cfg(not(target_arch = "wasm32"))]
const CACHE_SLICE: u32 = 2;

/// Static empty string header (`{ byte_len: 0, char_len: 0 }`) used when
/// materializing empty ASCII slices without allocating.
#[cfg(not(target_arch = "wasm32"))]
static EMPTY_SLICE_STR: [i64; 2] = [0, 0];

/// Last-probe cache embedded inside [`TyDict`].
///
/// `word` holds either a key word (`CACHE_WORD`) or the base `str` pointer of
/// a slice (`CACHE_SLICE`). Under `CACHE_SLICE`, `slice_key` is either a
/// materialised `str` pointer (for non-ASCII, single-ASCII, empty, or
/// whole-string slices) or `0` (for a borrowed multi-byte ASCII subslice not
/// yet materialised). Because [`TyDict`] is allocated with `ty_alloc` (traced),
/// both `word` and `slice_key` keep cached strings reachable while live and are
/// zeroed on [`LookupCache::clear`].
#[repr(C)]
pub(crate) struct LookupCache {
    pub(crate) word: u64,
    pub(crate) hash: u64,
    pub(crate) pos: u64,
    pub(crate) entry: i64,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) slice_start: i64,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) slice_stop: i64,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) slice_key: u64,
    pub(crate) kind: u32,
}

impl LookupCache {
    pub(crate) const fn empty() -> Self {
        Self {
            word: 0,
            hash: 0,
            pos: 0,
            entry: -1,
            #[cfg(not(target_arch = "wasm32"))]
            slice_start: 0,
            #[cfg(not(target_arch = "wasm32"))]
            slice_stop: 0,
            #[cfg(not(target_arch = "wasm32"))]
            slice_key: 0,
            kind: CACHE_NONE,
        }
    }

    #[inline(always)]
    pub(crate) fn clear(&mut self) {
        self.kind = CACHE_NONE;
        self.word = 0;
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.slice_key = 0;
        }
    }

    #[inline(always)]
    pub(crate) fn matches_word(&self, word: u64) -> bool {
        self.kind == CACHE_WORD && self.word == word
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    pub(crate) fn matches_slice(&self, base_word: u64, start: i64, stop: i64) -> bool {
        self.slice_start == start
            && self.slice_stop == stop
            && self.kind == CACHE_SLICE
            && self.word == base_word
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    fn matches_owned_key(&self, key_word: u64) -> bool {
        (self.kind == CACHE_SLICE && self.slice_key == key_word)
            || (self.kind == CACHE_WORD && self.word == key_word)
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    fn rebind_slice(&mut self, base_word: u64, start: i64, stop: i64, key_word: u64) {
        self.kind = CACHE_SLICE;
        self.word = base_word;
        self.slice_start = start;
        self.slice_stop = stop;
        self.slice_key = key_word;
    }

    #[inline(always)]
    pub(crate) fn remember_word(&mut self, fast: u32, word: u64, h: u64, pos: usize, entry: i64) {
        if fast != FAST_GENERIC {
            self.kind = CACHE_WORD;
            self.word = word;
            self.hash = h;
            self.pos = pos as u64;
            self.entry = entry;
            #[cfg(not(target_arch = "wasm32"))]
            {
                self.slice_key = 0;
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    fn remember_slice(&mut self, slice: SliceCacheEntry) {
        self.kind = CACHE_SLICE;
        self.word = slice.base_word;
        self.hash = slice.hash;
        self.pos = slice.pos as u64;
        self.entry = slice.entry;
        self.slice_start = slice.start;
        self.slice_stop = slice.stop;
        self.slice_key = slice.key_word;
    }
}

/// Fields written to [`LookupCache`] for one `CACHE_SLICE` record.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy)]
struct SliceCacheEntry {
    base_word: u64,
    start: i64,
    stop: i64,
    hash: u64,
    pos: usize,
    entry: i64,
    key_word: u64,
}

/// Classification of `s[start:stop]` for table probing.
#[cfg(not(target_arch = "wasm32"))]
enum SliceKey<'a> {
    /// A proper multi-byte subslice of a pure-ASCII base string (`len > 1`,
    /// not whole string); probes by borrowed bytes and allocates only on insert.
    BorrowedAscii(&'a [u8]),
    /// An already-materialised `str` pointer (non-ASCII slice from
    /// `ty_str_slice`, static single-ASCII entry, static empty string, or `s`
    /// itself); probes with pointer-identity fast path.
    Owned(*const u8),
}

/// Classifies `s[start:stop]`: pure-ASCII multi-byte subslices stay borrowed,
/// single-ASCII / empty / whole-string reuse existing pointers, and non-ASCII
/// strings delegate to `ty_str_slice` (master's exact scan path).
///
/// # Safety
///
/// `s` must point at a well-formed string header valid for `'a`.
#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
unsafe fn classify_slice<'a>(s: *const u8, start: i64, stop: i64) -> SliceKey<'a> {
    // SAFETY: caller guarantees `s` is a well-formed string header valid for `'a`.
    unsafe {
        let n = str_char_len(s);
        let bytes = str_bytes(s);
        if bytes.len() as i64 != n {
            return SliceKey::Owned(ty_str_slice(s, start, stop));
        }
        let a = clamp_bound(start, n);
        let b = clamp_bound(stop, n);
        if a >= b {
            return SliceKey::Owned(EMPTY_SLICE_STR.as_ptr() as *const u8);
        }
        if a == 0 && b == n {
            return SliceKey::Owned(s);
        }
        let slice = &bytes[a as usize..b as usize];
        if slice.len() == 1 {
            return SliceKey::Owned(ascii_str_value(slice[0]));
        }
        SliceKey::BorrowedAscii(slice)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl TyDict {
    /// Walks the probe sequence of `h` comparing stored `str` keys directly
    /// against borrowed `bytes`, without allocating a key string.
    ///
    /// # Safety
    ///
    /// `self.fast` must be `FAST_STR` and `self.index` must be non-null.
    #[inline(always)]
    unsafe fn probe_bytes(&self, bytes: &[u8], h: u64) -> Probe {
        debug_assert_eq!(self.fast, FAST_STR);
        let mask = self.mask as usize;
        let tag = (h >> 32) as u32;
        let mut pos = h as usize & mask;
        loop {
            // SAFETY: `self.index` is non-null with `mask + 1` aligned `u64`
            // slots, `pos` is masked, and an empty slot terminates the loop.
            let slot = unsafe { *self.index.add(pos) };
            if slot == 0 {
                return Probe::Miss { pos };
            }
            let idx = slot as u32;
            if (slot >> 32) as u32 == tag && idx != TOMBSTONE {
                let entry = idx as usize - 1;
                // SAFETY: `idx` names a live entry `entry < used` whose key is
                // a well-formed `str` pointer (`FAST_STR` table invariant).
                unsafe {
                    let e = self.entry(entry);
                    if read_u64(e) == h && str_bytes(read_ptr(e.add(ENTRY_HASH))) == bytes {
                        return Probe::Hit { pos, entry };
                    }
                }
            }
            pos = (pos + 1) & mask;
        }
    }

    /// Walks the probe sequence of `h` for an already-materialised `str` key
    /// `key_ptr`, short-circuiting on pointer equality (`a == b`) before
    /// comparing payload bytes (matching `FAST_STR` `key_matches`).
    ///
    /// # Safety
    ///
    /// `self.fast` must be `FAST_STR`, `self.index` must be non-null, and
    /// `key_ptr` must be a well-formed `str`.
    #[inline(always)]
    unsafe fn probe_str_ptr(&self, key_ptr: *const u8, bytes: &[u8], h: u64) -> Probe {
        debug_assert_eq!(self.fast, FAST_STR);
        let mask = self.mask as usize;
        let tag = (h >> 32) as u32;
        let mut pos = h as usize & mask;
        loop {
            // SAFETY: `self.index` is non-null with `mask + 1` aligned `u64`
            // slots, `pos` is masked, and an empty slot terminates the loop.
            let slot = unsafe { *self.index.add(pos) };
            if slot == 0 {
                return Probe::Miss { pos };
            }
            let idx = slot as u32;
            if (slot >> 32) as u32 == tag && idx != TOMBSTONE {
                let entry = idx as usize - 1;
                // SAFETY: `idx` names a live entry `entry < used` whose key is
                // a well-formed `str` pointer (`FAST_STR` table invariant).
                unsafe {
                    let e = self.entry(entry);
                    if read_u64(e) == h {
                        let stored = read_ptr(e.add(ENTRY_HASH));
                        if stored == key_ptr || str_bytes(stored) == bytes {
                            return Probe::Hit { pos, entry };
                        }
                    }
                }
            }
            pos = (pos + 1) & mask;
        }
    }

    /// Probes a `SliceKey` and returns `(hash, key_word, probe)` (`key_word` is
    /// `0` for `BorrowedAscii` or the owned `str` pointer as `u64`).
    ///
    /// # Safety
    ///
    /// `self.fast` must be `FAST_STR`, `self.index` non-null, and any `Owned`
    /// pointer in `key` must be a well-formed `str`.
    #[inline(always)]
    unsafe fn probe_classified(&self, key: SliceKey<'_>) -> (u64, u64, Probe) {
        // SAFETY: caller guarantees `FAST_STR`, non-null `index`, and valid `str`.
        unsafe {
            match key {
                SliceKey::BorrowedAscii(bytes) => {
                    let h = hash_bytes(bytes).max(1);
                    (h, 0, self.probe_bytes(bytes, h))
                }
                SliceKey::Owned(key_ptr) => {
                    let bytes = str_bytes(key_ptr);
                    let h = hash_bytes(bytes).max(1);
                    (
                        h,
                        key_ptr as usize as u64,
                        self.probe_str_ptr(key_ptr, bytes, h),
                    )
                }
            }
        }
    }

    /// Probes an already-materialised `str` pointer `key_ptr` (with payload
    /// `bytes`), reusing the cache when `key_ptr` matches the cached owned key.
    ///
    /// # Safety
    ///
    /// `self.fast` must be `FAST_STR`, `self.index` non-null, and `key_ptr`
    /// must be a well-formed `str` whose bytes equal `bytes`.
    #[inline(always)]
    unsafe fn lookup_owned_slice(
        &mut self,
        base_word: u64,
        start: i64,
        stop: i64,
        key_ptr: *const u8,
        bytes: &[u8],
    ) -> Option<usize> {
        let key_word = key_ptr as usize as u64;
        if self.cache.matches_owned_key(key_word) {
            self.cache.rebind_slice(base_word, start, stop, key_word);
            return usize::try_from(self.cache.entry).ok();
        }
        let h = hash_bytes(bytes).max(1);
        // SAFETY: caller guarantees `FAST_STR`, non-null `index`, and valid `key_ptr`.
        let (pos, entry, out) = match unsafe { self.probe_str_ptr(key_ptr, bytes, h) } {
            Probe::Hit { pos, entry } => (pos, entry as i64, Some(entry)),
            Probe::Miss { pos } => (pos, -1, None),
        };
        self.cache.remember_slice(SliceCacheEntry {
            base_word,
            start,
            stop,
            hash: h,
            pos,
            entry,
            key_word,
        });
        out
    }

    /// Non-ASCII fallback for `lookup_str_slice`: delegates to `ty_str_slice`
    /// (master's exact scan path) and caches the materialised key pointer.
    /// Kept out-of-line so the pure-ASCII lookup path needs no call frame.
    ///
    /// # Safety
    ///
    /// `self.fast` must be `FAST_STR`, `self.index` non-null, and `s` must be
    /// a well-formed `str`.
    #[inline(never)]
    unsafe fn lookup_str_slice_nonascii(
        &mut self,
        s: *const u8,
        start: i64,
        stop: i64,
    ) -> Option<usize> {
        // SAFETY: caller guarantees `s` is a well-formed `str`, `FAST_STR`, and
        // non-null `self.index`.
        unsafe {
            let key_ptr = ty_str_slice(s, start, stop);
            let bytes = str_bytes(key_ptr);
            self.lookup_owned_slice(s as usize as u64, start, stop, key_ptr, bytes)
        }
    }

    /// Finds the entry whose `str` key equals `s[start:stop]`, through the
    /// slice lookup cache, allocating nothing for pure-ASCII base strings.
    ///
    /// # Safety
    ///
    /// `self.fast` must be `FAST_STR` and `s` must be a well-formed `str`.
    #[inline(always)]
    unsafe fn lookup_str_slice(&mut self, s: *const u8, start: i64, stop: i64) -> Option<usize> {
        let base_word = s as usize as u64;
        if self.cache.matches_slice(base_word, start, stop) {
            return usize::try_from(self.cache.entry).ok();
        }
        if self.len == 0 {
            return None;
        }
        // SAFETY: caller guarantees `s` is a well-formed `str` and `self.fast`
        // is `FAST_STR`; `len > 0` implies `self.index` is non-null.
        unsafe {
            let n = str_char_len(s);
            let bytes = str_bytes(s);
            if bytes.len() as i64 != n {
                return self.lookup_str_slice_nonascii(s, start, stop);
            }
            let a = clamp_bound(start, n);
            let b = clamp_bound(stop, n);
            if a >= b {
                return self.lookup_owned_slice(
                    base_word,
                    start,
                    stop,
                    EMPTY_SLICE_STR.as_ptr() as *const u8,
                    &[],
                );
            }
            if a == 0 && b == n {
                return self.lookup_owned_slice(base_word, start, stop, s, bytes);
            }
            let slice = &bytes[a as usize..b as usize];
            if slice.len() == 1 {
                let key_ptr = ascii_str_value(slice[0]);
                return self.lookup_owned_slice(base_word, start, stop, key_ptr, slice);
            }
            let h = hash_bytes(slice).max(1);
            let (pos, entry, out) = match self.probe_bytes(slice, h) {
                Probe::Hit { pos, entry } => (pos, entry as i64, Some(entry)),
                Probe::Miss { pos } => (pos, -1, None),
            };
            self.cache.remember_slice(SliceCacheEntry {
                base_word,
                start,
                stop,
                hash: h,
                pos,
                entry,
                key_word: 0,
            });
            out
        }
    }

    /// Inserts a missing slice key at `pos` with hash `h` (materializing a
    /// fresh ASCII `str` if `key_word == 0`) and updates the slice cache.
    ///
    /// # Safety
    ///
    /// As for [`TyDict::insert_entry`], plus `s` is a well-formed `str` and
    /// when `key_word == 0`, `s` is pure ASCII with `a < b`.
    #[inline(always)]
    unsafe fn finish_slice_insert(
        &mut self,
        s: *const u8,
        start: i64,
        stop: i64,
        h: u64,
        pos: usize,
        key_word: u64,
    ) -> *mut u8 {
        // SAFETY: caller upholds `s`, `key_word`, `h`, and `pos` invariants.
        unsafe {
            let key_word = if key_word != 0 {
                key_word
            } else {
                let n = str_char_len(s);
                let a = clamp_bound(start, n) as usize;
                let b = clamp_bound(stop, n) as usize;
                let slice = &str_bytes(s)[a..b];
                str_new_with_char_len(slice, (b - a) as i64) as usize as u64
            };
            let (val_slot, final_pos, entry) = self.insert_entry(key_word, h, pos);
            self.cache.remember_slice(SliceCacheEntry {
                base_word: s as usize as u64,
                start,
                stop,
                hash: h,
                pos: final_pos,
                entry: entry as i64,
                key_word,
            });
            val_slot
        }
    }

    /// Slow path of `insert_str_slice`: handles cached misses and uncached
    /// probes out-of-line so cache hits in `ty_dict_insert_str_slice` stay a
    /// leaf function with no stack frame.
    ///
    /// # Safety
    ///
    /// `self.fast` must be `FAST_STR` and `s` must be a well-formed `str`.
    #[inline(never)]
    unsafe fn insert_str_slice_slow(&mut self, s: *const u8, start: i64, stop: i64) -> *mut u8 {
        let base_word = s as usize as u64;
        if self.cache.matches_slice(base_word, start, stop) {
            let (h, pos, key_word) = (
                self.cache.hash,
                self.cache.pos as usize,
                self.cache.slice_key,
            );
            // SAFETY: cached miss holds valid `(h, pos, key_word)` for `s[start:stop]`.
            return unsafe { self.finish_slice_insert(s, start, stop, h, pos, key_word) };
        }
        // SAFETY: `s` is well-formed (caller); `rebuild(8)` guarantees a
        // non-null index before probing and `insert_entry`.
        unsafe {
            if self.index.is_null() {
                self.rebuild(8);
            }
            let (h, key_word, probe) = self.probe_classified(classify_slice(s, start, stop));
            match probe {
                Probe::Hit { pos, entry } => {
                    self.cache.remember_slice(SliceCacheEntry {
                        base_word,
                        start,
                        stop,
                        hash: h,
                        pos,
                        entry: entry as i64,
                        key_word,
                    });
                    self.value_of(entry)
                }
                Probe::Miss { pos } => self.finish_slice_insert(s, start, stop, h, pos, key_word),
            }
        }
    }

    /// Returns the value slot of `s[start:stop]`, allocating a fresh ASCII key
    /// string only when absent.
    ///
    /// # Safety
    ///
    /// `self.fast` must be `FAST_STR` and `s` must be a well-formed `str`.
    #[inline(always)]
    unsafe fn insert_str_slice(&mut self, s: *const u8, start: i64, stop: i64) -> *mut u8 {
        let base_word = s as usize as u64;
        if self.cache.matches_slice(base_word, start, stop) && self.cache.entry >= 0 {
            // SAFETY: valid slice-cache hit names a live entry.
            return unsafe { self.value_of(self.cache.entry as usize) };
        }
        // SAFETY: caller guarantees `FAST_STR` and well-formed `s`.
        unsafe { self.insert_str_slice_slow(s, start, stop) }
    }

    /// Removes the entry whose `str` key equals `s[start:stop]`, returning its
    /// entry index (value still readable until the next insertion) or `None`.
    ///
    /// # Safety
    ///
    /// `self.fast` must be `FAST_STR` and `s` must be a well-formed `str`.
    unsafe fn remove_str_slice(&mut self, s: *const u8, start: i64, stop: i64) -> Option<usize> {
        if self.len == 0 {
            return None;
        }
        let base_word = s as usize as u64;
        let (pos, entry) = if self.cache.matches_slice(base_word, start, stop) {
            let entry = usize::try_from(self.cache.entry).ok()?;
            (self.cache.pos as usize, entry)
        } else {
            // SAFETY: caller guarantees `s` is a well-formed `str` and
            // `self.fast` is `FAST_STR`; `len > 0` implies `self.index` is
            // non-null.
            let (_, _, probe) = unsafe { self.probe_classified(classify_slice(s, start, stop)) };
            match probe {
                Probe::Hit { pos, entry } => (pos, entry),
                Probe::Miss { .. } => return None,
            }
        };
        // SAFETY: `(pos, entry)` is a live entry/slot pair in the current table.
        unsafe { self.delete_at(pos, entry) };
        Some(entry)
    }

    /// Panics with `key not found: <repr of s[start:stop]>`.
    ///
    /// # Safety
    ///
    /// `s` must be a well-formed `str`.
    unsafe fn missing_str_slice(&self, s: *const u8, start: i64, stop: i64) -> ! {
        // SAFETY: caller guarantees `s` is a well-formed `str`; `msg` outlives
        // `ty_panic`, which never returns.
        unsafe {
            let key_ptr = ty_str_slice(s, start, stop);
            let mut msg = b"key not found: ".to_vec();
            let _ = write_str_repr(&mut msg, str_bytes(key_ptr));
            ty_panic(msg.as_ptr(), msg.len())
        }
    }
}

/// `d.get(s[start:stop], default)` / `s[start:stop] in d`: returns the value
/// slot, or null when absent, without allocating for pure-ASCII base strings.
///
/// # Safety
///
/// `d` must be a `str`-keyed [`TyDict`] with exclusive access for this call,
/// and `s` must be a well-formed `str`.
#[cfg(not(target_arch = "wasm32"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_dict_find_str_slice(
    d: *mut TyDict,
    s: *const u8,
    start: i64,
    stop: i64,
) -> *mut u8 {
    // SAFETY: by contract `&mut *d` is the sole reference to a `FAST_STR` table
    // and `s` is a well-formed `str`.
    unsafe {
        let d = &mut *d;
        match d.lookup_str_slice(s, start, stop) {
            Some(entry) => d.value_of(entry),
            None => std::ptr::null_mut(),
        }
    }
}

/// `d[s[start:stop]]`: returns the value slot, or panics with `key not found`.
///
/// # Safety
///
/// As for [`ty_dict_find_str_slice`].
#[cfg(not(target_arch = "wasm32"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_dict_get_str_slice(
    d: *mut TyDict,
    s: *const u8,
    start: i64,
    stop: i64,
) -> *mut u8 {
    // SAFETY: as in `ty_dict_find_str_slice`.
    unsafe {
        let d = &mut *d;
        match d.lookup_str_slice(s, start, stop) {
            Some(entry) => d.value_of(entry),
            None => d.missing_str_slice(s, start, stop),
        }
    }
}

/// `d[s[start:stop]] = v` / `set.add(s[start:stop])`: returns the value slot,
/// materializing an ASCII slice string only when absent.
///
/// # Safety
///
/// As for [`ty_dict_find_str_slice`], and the caller must initialise a newly
/// inserted value slot before any further operation on `d`.
#[cfg(not(target_arch = "wasm32"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_dict_insert_str_slice(
    d: *mut TyDict,
    s: *const u8,
    start: i64,
    stop: i64,
) -> *mut u8 {
    // SAFETY: as in `ty_dict_find_str_slice`.
    unsafe { (*d).insert_str_slice(s, start, stop) }
}

/// `d.pop(s[start:stop], default)` / `set.discard(s[start:stop])`: deletes the
/// entry when present and returns its value slot, or null when absent.
///
/// # Safety
///
/// As for [`ty_dict_find_str_slice`].
#[cfg(not(target_arch = "wasm32"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_dict_remove_str_slice(
    d: *mut TyDict,
    s: *const u8,
    start: i64,
    stop: i64,
) -> *mut u8 {
    // SAFETY: as in `ty_dict_find_str_slice`.
    unsafe {
        let d = &mut *d;
        match d.remove_str_slice(s, start, stop) {
            Some(entry) => d.value_of(entry),
            None => std::ptr::null_mut(),
        }
    }
}

/// `d.pop(s[start:stop])` / `set.remove(s[start:stop])`: deletes the entry and
/// returns its value slot, or panics with `key not found`.
///
/// # Safety
///
/// As for [`ty_dict_find_str_slice`].
#[cfg(not(target_arch = "wasm32"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_dict_pop_str_slice(
    d: *mut TyDict,
    s: *const u8,
    start: i64,
    stop: i64,
) -> *mut u8 {
    // SAFETY: as in `ty_dict_find_str_slice`.
    unsafe {
        let d = &mut *d;
        match d.remove_str_slice(s, start, stop) {
            Some(entry) => d.value_of(entry),
            None => d.missing_str_slice(s, start, stop),
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "dict_slice_tests.rs"]
mod tests;
