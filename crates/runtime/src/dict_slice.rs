//! Allocation-free `str`-slice key probing and lookup cache for [`TyDict`].
//!
//! When a `dict<str, V>` or `set<str>` is probed with a substring `s[a:b]`,
//! these entry points resolve `(a, b)` into a borrowed byte slice, hash and
//! compare it directly against stored keys, and materialize a `str` key only
//! when inserting a previously absent key.
//!
//! [`LookupCache`] serves both regular key-word lookups (`CACHE_WORD`) and
//! slice lookups (`CACHE_SLICE`) so `counts[key] = counts.get(key, 0) + 1`
//! probes and hashes once without allocating on hits.

use crate::dict::FAST_GENERIC;
#[cfg(not(target_arch = "wasm32"))]
use crate::dict::{ENTRY_HASH, FAST_STR, Probe, TOMBSTONE, TyDict, hash_bytes, read_ptr, read_u64};
#[cfg(not(target_arch = "wasm32"))]
use crate::slice::{
    ResolvedSlice, materialize_str_slice, resolve_str_slice, resolve_str_slice_from,
};
#[cfg(not(target_arch = "wasm32"))]
use crate::{str_bytes, ty_panic, write_str_repr};

const CACHE_NONE: u32 = 0;
const CACHE_WORD: u32 = 1;
#[cfg(not(target_arch = "wasm32"))]
const CACHE_SLICE_ASCII: u32 = 2;
#[cfg(not(target_arch = "wasm32"))]
const CACHE_SLICE_UTF8: u32 = 3;

/// A resolved `str`-slice key probe ready to be stored in [`LookupCache`].
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy)]
struct SliceProbe {
    base_word: u64,
    start: i64,
    stop: i64,
    resolved: ResolvedSlice,
}

/// Last-probe cache embedded inside [`TyDict`].
///
/// `word` holds either a key word (`CACHE_WORD`) or the base `str` pointer of
/// a slice (`CACHE_SLICE_ASCII` / `CACHE_SLICE_UTF8`). Because [`TyDict`] is
/// allocated with `ty_alloc` (traced), `word` keeps a cached `str` reachable
/// so the GC cannot reuse its address while cached. Hot fields stay packed
/// before `kind`; the four UTF-8 offset fields sit after `kind` and are only
/// read or written for `CACHE_SLICE_UTF8` (non-ASCII base strings) so ASCII
/// slice lookups pay zero extra stores and cache-line traffic.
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
    pub(crate) kind: u32,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) slice_byte_lo: usize,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) slice_byte_hi: usize,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) slice_chars: i64,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) slice_clamped_start: i64,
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
            kind: CACHE_NONE,
            #[cfg(not(target_arch = "wasm32"))]
            slice_byte_lo: 0,
            #[cfg(not(target_arch = "wasm32"))]
            slice_byte_hi: 0,
            #[cfg(not(target_arch = "wasm32"))]
            slice_chars: 0,
            #[cfg(not(target_arch = "wasm32"))]
            slice_clamped_start: 0,
        }
    }

    #[inline(always)]
    pub(crate) fn clear(&mut self) {
        self.kind = CACHE_NONE;
        self.word = 0;
    }

    #[inline(always)]
    pub(crate) fn matches_word(&self, word: u64) -> bool {
        self.kind == CACHE_WORD && self.word == word
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    pub(crate) fn matches_slice(&self, base_word: u64, start: i64, stop: i64) -> bool {
        self.kind >= CACHE_SLICE_ASCII
            && self.word == base_word
            && self.slice_start == start
            && self.slice_stop == stop
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    fn slice_hint(&self, base_word: u64) -> Option<(i64, usize)> {
        if self.kind == CACHE_SLICE_UTF8 && self.word == base_word {
            Some((self.slice_clamped_start, self.slice_byte_lo))
        } else {
            None
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    fn resolved_utf8_slice(&self) -> Option<ResolvedSlice> {
        (self.kind == CACHE_SLICE_UTF8).then_some(ResolvedSlice {
            byte_lo: self.slice_byte_lo,
            byte_hi: self.slice_byte_hi,
            char_len: self.slice_chars,
            clamped_start: self.slice_clamped_start,
            utf8_scan: true,
        })
    }

    #[inline(always)]
    pub(crate) fn remember_word(&mut self, fast: u32, word: u64, h: u64, pos: usize, entry: i64) {
        if fast != FAST_GENERIC {
            self.kind = CACHE_WORD;
            self.word = word;
            self.hash = h;
            self.pos = pos as u64;
            self.entry = entry;
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline(always)]
    fn remember_slice(&mut self, slice: SliceProbe, h: u64, pos: usize, entry: i64) {
        self.word = slice.base_word;
        self.hash = h;
        self.pos = pos as u64;
        self.entry = entry;
        self.slice_start = slice.start;
        self.slice_stop = slice.stop;
        if slice.resolved.utf8_scan {
            self.kind = CACHE_SLICE_UTF8;
            self.slice_byte_lo = slice.resolved.byte_lo;
            self.slice_byte_hi = slice.resolved.byte_hi;
            self.slice_chars = slice.resolved.char_len;
            self.slice_clamped_start = slice.resolved.clamped_start;
        } else {
            self.kind = CACHE_SLICE_ASCII;
        }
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

    /// Finds the entry whose `str` key equals `s[start:stop]`, through the
    /// slice lookup cache, allocating nothing.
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
        // is `FAST_STR`; `len > 0` implies `self.index` is non-null; the lazy
        // hint (when `Some`) came from `resolve_str_slice_from` on this exact
        // immutable `s` (cache invariant).
        let (resolved, h, probe) = unsafe {
            let resolved =
                resolve_str_slice_from(s, start, stop, || self.cache.slice_hint(base_word));
            let bytes = &str_bytes(s)[resolved.byte_lo..resolved.byte_hi];
            let h = hash_bytes(bytes).max(1);
            (resolved, h, self.probe_bytes(bytes, h))
        };
        let slice = SliceProbe {
            base_word,
            start,
            stop,
            resolved,
        };
        match probe {
            Probe::Hit { pos, entry } => {
                self.cache.remember_slice(slice, h, pos, entry as i64);
                Some(entry)
            }
            Probe::Miss { pos } => {
                self.cache.remember_slice(slice, h, pos, -1);
                None
            }
        }
    }

    /// Returns the value slot of `s[start:stop]`, allocating and inserting the
    /// key string only when absent.
    ///
    /// # Safety
    ///
    /// `self.fast` must be `FAST_STR` and `s` must be a well-formed `str`.
    #[inline(always)]
    unsafe fn insert_str_slice(&mut self, s: *const u8, start: i64, stop: i64) -> *mut u8 {
        let base_word = s as usize as u64;
        if self.cache.matches_slice(base_word, start, stop) {
            if self.cache.entry >= 0 {
                // SAFETY: valid slice-cache hit names a live entry.
                return unsafe { self.value_of(self.cache.entry as usize) };
            }
            let h = self.cache.hash;
            let pos = self.cache.pos as usize;
            let cached_utf8 = self.cache.resolved_utf8_slice();
            // SAFETY: `s` is well-formed (caller) and matches `self.cache.word`;
            // for `CACHE_SLICE_UTF8`, `cached_utf8` holds the exact byte range
            // and code point count without re-scanning, while `CACHE_SLICE_ASCII`
            // resolves in O(1) without UTF-8 scanning. `h` and `pos` come from
            // the cached miss (`insert_at` handles growth if full).
            unsafe {
                let resolved =
                    cached_utf8.unwrap_or_else(|| resolve_str_slice_from(s, start, stop, || None));
                let bytes = &str_bytes(s)[resolved.byte_lo..resolved.byte_hi];
                let key_str = materialize_str_slice(s, bytes, resolved.char_len);
                let (val_slot, final_pos, entry) = self.insert_at(key_str as usize as u64, h, pos);
                let slice = SliceProbe {
                    base_word,
                    start,
                    stop,
                    resolved,
                };
                self.cache.remember_slice(slice, h, final_pos, entry as i64);
                return val_slot;
            }
        }
        // SAFETY: `s` is well-formed (caller); `rebuild(8)` guarantees a
        // non-null index before `probe_bytes` and `insert_at`; the lazy hint
        // (when `Some`) is a valid UTF-8 code-point boundary of `s` (cache invariant).
        unsafe {
            if self.index.is_null() {
                self.rebuild(8);
            }
            let resolved =
                resolve_str_slice_from(s, start, stop, || self.cache.slice_hint(base_word));
            let bytes = &str_bytes(s)[resolved.byte_lo..resolved.byte_hi];
            let h = hash_bytes(bytes).max(1);
            let slice = SliceProbe {
                base_word,
                start,
                stop,
                resolved,
            };
            match self.probe_bytes(bytes, h) {
                Probe::Hit { pos, entry } => {
                    self.cache.remember_slice(slice, h, pos, entry as i64);
                    self.value_of(entry)
                }
                Probe::Miss { pos } => {
                    let key_str = materialize_str_slice(s, bytes, resolved.char_len);
                    let (val_slot, final_pos, entry) =
                        self.insert_at(key_str as usize as u64, h, pos);
                    self.cache.remember_slice(slice, h, final_pos, entry as i64);
                    val_slot
                }
            }
        }
    }

    /// Removes the entry whose `str` key equals `s[start:stop]`, returning its
    /// entry index (value still readable until the next insertion) or `None`.
    ///
    /// # Safety
    ///
    /// `self.fast` must be `FAST_STR` and `s` must be a well-formed `str`.
    #[inline(always)]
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
            // non-null; the lazy hint (when `Some`) is a valid UTF-8 boundary of `s`.
            let probe = unsafe {
                let resolved =
                    resolve_str_slice_from(s, start, stop, || self.cache.slice_hint(base_word));
                let bytes = &str_bytes(s)[resolved.byte_lo..resolved.byte_hi];
                let h = hash_bytes(bytes).max(1);
                self.probe_bytes(bytes, h)
            };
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
            let (bytes, _) = resolve_str_slice(s, start, stop);
            let mut msg = b"key not found: ".to_vec();
            let _ = write_str_repr(&mut msg, bytes);
            ty_panic(msg.as_ptr(), msg.len())
        }
    }
}

/// `d.get(s[start:stop], default)` / `s[start:stop] in d`: returns the value
/// slot, or null when absent, without allocating a slice string.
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
/// materializing and inserting the slice string only when absent.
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
