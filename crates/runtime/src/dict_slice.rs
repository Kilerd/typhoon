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
    STR_HEADER, ascii_str_value, str_bytes, str_char_len, str_new_with_char_len, ty_panic,
    write_str_repr,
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
    fn rebind_slice(&mut self, slice: SliceRef, key_word: u64) {
        self.kind = CACHE_SLICE;
        self.word = slice.base_word();
        self.slice_start = slice.start;
        self.slice_stop = slice.stop;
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

/// Coordinates of an unevaluated `s[start:stop]` key.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy)]
struct SliceRef {
    base: *const u8,
    start: i64,
    stop: i64,
}

#[cfg(not(target_arch = "wasm32"))]
impl SliceRef {
    #[inline(always)]
    fn new(base: *const u8, start: i64, stop: i64) -> Self {
        Self { base, start, stop }
    }

    #[inline(always)]
    fn base_word(self) -> u64 {
        self.base as usize as u64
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

/// Inline byte-slice equality with no external `bcmp` call, so the slice-find
/// fast path stays a leaf routine without spilling registers around a call.
#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
fn bytes_eq(a: &[u8], b: &[u8]) -> bool {
    let len = a.len();
    if len != b.len() {
        return false;
    }
    // SAFETY: every offset stays inside `0..len` for both slices; `read_u64`
    // uses unaligned loads.
    unsafe {
        let pa = a.as_ptr();
        let pb = b.as_ptr();
        if len >= 8 {
            let mut off = 0usize;
            while off + 8 <= len {
                if read_u64(pa.add(off)) != read_u64(pb.add(off)) {
                    return false;
                }
                off += 8;
            }
            return read_u64(pa.add(len - 8)) == read_u64(pb.add(len - 8));
        }
        for i in 0..len {
            if *pa.add(i) != *pb.add(i) {
                return false;
            }
        }
        true
    }
}

/// Classifies `s[start:stop]`: pure-ASCII multi-byte subslices stay borrowed,
/// single-ASCII / empty / whole-string reuse existing pointers, and non-ASCII
/// strings delegate to `ty_str_slice` (master's exact scan path).
///
/// # Safety
///
/// `slice.base` must point at a well-formed string header valid for `'a`.
#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
unsafe fn classify_slice<'a>(slice: SliceRef) -> SliceKey<'a> {
    // SAFETY: caller guarantees `slice.base` is a well-formed string header valid for `'a`.
    unsafe {
        let n = str_char_len(slice.base);
        let bytes = str_bytes(slice.base);
        if bytes.len() as i64 != n {
            return SliceKey::Owned(ty_str_slice(slice.base, slice.start, slice.stop));
        }
        let a = clamp_bound(slice.start, n);
        let b = clamp_bound(slice.stop, n);
        if a >= b {
            return SliceKey::Owned(EMPTY_SLICE_STR.as_ptr() as *const u8);
        }
        if a == 0 && b == n {
            return SliceKey::Owned(slice.base);
        }
        let sub = &bytes[a as usize..b as usize];
        if sub.len() == 1 {
            return SliceKey::Owned(ascii_str_value(sub[0]));
        }
        SliceKey::BorrowedAscii(sub)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl TyDict {
    /// Walks the probe sequence of `h`, invoking `matches(stored_str_ptr)` only
    /// when a live entry matches the full 64-bit hash `h`.
    ///
    /// # Safety
    ///
    /// `self.fast` must be `FAST_STR` and `self.index` must be non-null.
    #[inline(always)]
    unsafe fn probe_str_with<F>(&self, h: u64, mut matches: F) -> Probe
    where
        F: FnMut(*const u8) -> bool,
    {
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
            if (slot >> 32) as u32 == tag {
                let idx = slot as u32;
                if idx != TOMBSTONE {
                    let entry = idx as usize - 1;
                    // SAFETY: `idx` names a live entry `entry < used` whose key
                    // is a well-formed `str` pointer (`FAST_STR` table invariant).
                    unsafe {
                        let e = self.entry(entry);
                        if read_u64(e) == h && matches(read_ptr(e.add(ENTRY_HASH))) {
                            return Probe::Hit { pos, entry };
                        }
                    }
                }
            }
            pos = (pos + 1) & mask;
        }
    }

    /// Probes `bytes` in a `FAST_STR` table without allocating a key string.
    ///
    /// # Safety
    ///
    /// `self.fast` must be `FAST_STR` and `self.index` must be non-null.
    #[inline(always)]
    unsafe fn probe_bytes(&self, bytes: &[u8], h: u64) -> Probe {
        // SAFETY: caller guarantees `FAST_STR` and non-null `self.index`; every
        // stored key pointer in a `FAST_STR` table is a well-formed `str`.
        unsafe { self.probe_str_with(h, |stored| bytes_eq(str_bytes(stored), bytes)) }
    }

    /// Probes an already-materialised `str` key `key_ptr`, short-circuiting on
    /// pointer equality before comparing payload bytes.
    ///
    /// # Safety
    ///
    /// `self.fast` must be `FAST_STR`, `self.index` must be non-null, and
    /// `key_ptr` must be a well-formed `str` whose payload equals `bytes`.
    #[inline(always)]
    unsafe fn probe_str_ptr(&self, key_ptr: *const u8, bytes: &[u8], h: u64) -> Probe {
        // SAFETY: caller guarantees `FAST_STR`, non-null `self.index`, and valid `str`.
        unsafe {
            self.probe_str_with(h, |stored| {
                stored == key_ptr || bytes_eq(str_bytes(stored), bytes)
            })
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

    /// Records `probe` in `self.cache` and returns the entry's value slot or null.
    ///
    /// # Safety
    ///
    /// `probe` must be the outcome of probing `slice` in the current table, and
    /// `key_word` must be `0` (for a borrowed multi-byte ASCII slice) or a
    /// well-formed `str` equal to `slice`.
    #[inline(always)]
    unsafe fn finish_find_probe(
        &mut self,
        slice: SliceRef,
        h: u64,
        key_word: u64,
        probe: Probe,
    ) -> *mut u8 {
        match probe {
            Probe::Hit { pos, entry } => {
                self.cache.remember_slice(SliceCacheEntry {
                    base_word: slice.base_word(),
                    start: slice.start,
                    stop: slice.stop,
                    hash: h,
                    pos,
                    entry: entry as i64,
                    key_word,
                });
                // SAFETY: `entry` is a live entry in the current table.
                unsafe { self.value_of(entry) }
            }
            Probe::Miss { pos } => {
                self.cache.remember_slice(SliceCacheEntry {
                    base_word: slice.base_word(),
                    start: slice.start,
                    stop: slice.stop,
                    hash: h,
                    pos,
                    entry: -1,
                    key_word,
                });
                std::ptr::null_mut()
            }
        }
    }

    /// Probes an already-materialised `str` pointer `key_ptr` (with payload
    /// `bytes`), reusing the cache when `key_ptr` matches the cached owned key.
    ///
    /// # Safety
    ///
    /// `self.fast` must be `FAST_STR`, `self.index` non-null, `slice.base` a
    /// well-formed `str`, and `key_ptr` a well-formed `str` whose bytes equal
    /// `bytes`.
    #[inline(always)]
    unsafe fn find_owned_slice(
        &mut self,
        slice: SliceRef,
        key_ptr: *const u8,
        bytes: &[u8],
    ) -> *mut u8 {
        let key_word = key_ptr as usize as u64;
        if self.cache.matches_owned_key(key_word) {
            self.cache.rebind_slice(slice, key_word);
            let entry = self.cache.entry;
            return if entry >= 0 {
                // SAFETY: valid owned-key cache hit names a live entry.
                unsafe { self.value_of(entry as usize) }
            } else {
                std::ptr::null_mut()
            };
        }
        let h = hash_bytes(bytes).max(1);
        // SAFETY: caller guarantees `FAST_STR`, non-null `index`, and valid `key_ptr`.
        let probe = unsafe { self.probe_str_ptr(key_ptr, bytes, h) };
        // SAFETY: `probe` came from probing `key_ptr` in the current table.
        unsafe { self.finish_find_probe(slice, h, key_word, probe) }
    }

    /// Dedicated fast path for single-byte ASCII slices (`0 <= start < stop <= n`,
    /// `stop - start == 1`): tail-called from [`TyDict::find_str_slice_uncached`]
    /// so its owned-key rebind and 1-byte hash stay out of the multi-byte path.
    ///
    /// # Safety
    ///
    /// * `self.fast` must be `FAST_STR`, `self.len > 0` (so `self.index` is
    ///   non-null), and `slice.base` must be a well-formed pure-ASCII `str`.
    /// * `byte` must be the ASCII byte (`< 0x80`) at `slice.base[slice.start]`,
    ///   with `slice.stop == slice.start + 1`.
    /// * The caller has already excluded a `CACHE_SLICE` match for `slice`.
    #[inline(never)]
    unsafe fn find_single_ascii(
        &mut self,
        s: *const u8,
        start: i64,
        stop: i64,
        byte: u8,
    ) -> *mut u8 {
        let slice = SliceRef::new(s, start, stop);
        let key_ptr = ascii_str_value(byte);
        let key_word = key_ptr as usize as u64;
        if self.cache.matches_owned_key(key_word) {
            self.cache.rebind_slice(slice, key_word);
            let entry = self.cache.entry;
            return if entry >= 0 {
                // SAFETY: valid owned-key cache hit names a live entry.
                unsafe { self.value_of(entry as usize) }
            } else {
                std::ptr::null_mut()
            };
        }
        let h = hash_bytes(&[byte]).max(1);
        // SAFETY: `self.fast == FAST_STR`, `self.index` is non-null, and every
        // stored key in a `FAST_STR` table is a well-formed `str` (so `byte_len == 1`
        // implies `stored.add(STR_HEADER)` is a valid readable byte).
        let probe = unsafe {
            self.probe_str_with(h, |stored| {
                stored == key_ptr || (read_u64(stored) == 1 && *stored.add(STR_HEADER) == byte)
            })
        };
        // SAFETY: `probe` came from probing `key_ptr` in the current table.
        unsafe { self.finish_find_probe(slice, h, key_word, probe) }
    }

    /// Out-of-line lookup for whole-string ASCII slices (`start == 0 && stop == n`).
    ///
    /// # Safety
    ///
    /// * `self.fast` must be `FAST_STR`, `self.len > 0` (`self.index` non-null),
    ///   and `s` a well-formed pure-ASCII `str` of `byte_len > 0` bytes.
    /// * The caller has already excluded a `CACHE_SLICE` match for `(s, start, stop)`.
    #[cold]
    #[inline(never)]
    unsafe fn find_whole_str(
        &mut self,
        s: *const u8,
        start: i64,
        stop: i64,
        byte_len: usize,
    ) -> *mut u8 {
        let slice = SliceRef::new(s, start, stop);
        // SAFETY: `s` is a well-formed `str` with `byte_len > 0` payload bytes.
        let bytes = unsafe { std::slice::from_raw_parts(s.add(STR_HEADER), byte_len) };
        // SAFETY: caller guarantees `FAST_STR`, non-null `index`, and valid `s`.
        unsafe { self.find_owned_slice(slice, s, bytes) }
    }

    /// Slow lookup fallback for non-ASCII base strings, negative/clamped bounds,
    /// and empty slices; delegates non-ASCII slices to [`ty_str_slice`].
    ///
    /// # Safety
    ///
    /// * `self.fast` must be `FAST_STR`, `self.len > 0` (`self.index` non-null),
    ///   and `s` must be a well-formed `str`.
    /// * The caller has already excluded a `CACHE_SLICE` match for `(s, start, stop)`.
    #[cold]
    #[inline(never)]
    unsafe fn find_str_slice_slow(&mut self, s: *const u8, start: i64, stop: i64) -> *mut u8 {
        let slice = SliceRef::new(s, start, stop);
        // SAFETY: caller guarantees `FAST_STR`, non-null `index`, and valid `str`.
        unsafe {
            match classify_slice(slice) {
                SliceKey::Owned(key_ptr) => {
                    let bytes = str_bytes(key_ptr);
                    self.find_owned_slice(slice, key_ptr, bytes)
                }
                SliceKey::BorrowedAscii(bytes) => {
                    let h = hash_bytes(bytes).max(1);
                    let probe = self.probe_bytes(bytes, h);
                    self.finish_find_probe(slice, h, 0, probe)
                }
            }
        }
    }

    /// Verifies the remaining cache fields after `self.cache.slice_start == start`,
    /// falling back to an uncached probe if the other fields differ.
    ///
    /// # Safety
    ///
    /// `self.fast` must be `FAST_STR` and `s` must be a well-formed `str`.
    #[cold]
    #[inline(never)]
    unsafe fn find_str_slice_maybe_cached(
        &mut self,
        s: *const u8,
        start: i64,
        stop: i64,
    ) -> *mut u8 {
        if self.cache.slice_stop == stop
            && self.cache.kind == CACHE_SLICE
            && self.cache.word == s as usize as u64
        {
            let entry = self.cache.entry;
            return if entry >= 0 {
                // SAFETY: valid slice-cache hit names a live entry.
                unsafe { self.value_of(entry as usize) }
            } else {
                std::ptr::null_mut()
            };
        }
        // SAFETY: caller guarantees `FAST_STR` and well-formed `s`.
        unsafe { self.find_str_slice_uncached(s, start, stop) }
    }

    /// Uncached lookup for `(s, start, stop)`: pure-ASCII in-bounds multi-byte
    /// subslices hash and probe inline with no calls; single-ASCII, whole-string,
    /// clamped, empty, and non-ASCII slices tail-call out-of-line helpers.
    ///
    /// # Safety
    ///
    /// * `self.fast` must be `FAST_STR` and `s` must be a well-formed `str`.
    /// * The caller has already excluded a `CACHE_SLICE` match for `(s, start, stop)`.
    #[inline(always)]
    unsafe fn find_str_slice_uncached(&mut self, s: *const u8, start: i64, stop: i64) -> *mut u8 {
        if self.len == 0 {
            return std::ptr::null_mut();
        }
        // SAFETY: caller guarantees `s` is a well-formed `str` and `self.fast`
        // is `FAST_STR`; `len > 0` implies `self.index` is non-null.
        unsafe {
            let byte_len = read_u64(s) as i64;
            let char_len = str_char_len(s);
            if byte_len != char_len
                || (stop as u64) > (byte_len as u64)
                || (start as u64) >= (stop as u64)
            {
                return self.find_str_slice_slow(s, start, stop);
            }
            // Guaranteed: `0 <= start < stop <= byte_len == char_len`.
            let len = (stop - start) as usize;
            if len == 1 {
                let byte = *s.add(STR_HEADER + start as usize);
                return self.find_single_ascii(s, start, stop, byte);
            }
            if len == byte_len as usize {
                return self.find_whole_str(s, start, stop, byte_len as usize);
            }
            let bytes = std::slice::from_raw_parts(s.add(STR_HEADER + start as usize), len);
            let h = hash_bytes(bytes).max(1);
            let probe = self.probe_bytes(bytes, h);
            self.finish_find_probe(SliceRef::new(s, start, stop), h, 0, probe)
        }
    }

    /// Materializes `slice` if `key_word == 0` (pure-ASCII borrowed slice),
    /// appends the entry, and refreshes `self.cache`.
    ///
    /// # Safety
    ///
    /// As for [`TyDict::insert_entry`], plus `slice.base` is a well-formed `str`
    /// and when `key_word == 0`, `slice.base` is pure ASCII with clamped `a < b`.
    #[inline(always)]
    unsafe fn finish_slice_insert(
        &mut self,
        slice: SliceRef,
        h: u64,
        pos: usize,
        key_word: u64,
    ) -> *mut u8 {
        // SAFETY: caller upholds `slice`, `key_word`, `h`, and `pos` invariants.
        unsafe {
            let key_word = if key_word != 0 {
                key_word
            } else {
                let n = str_char_len(slice.base);
                let bytes = if (slice.stop as u64) <= (n as u64)
                    && (slice.start as u64) < (slice.stop as u64)
                {
                    std::slice::from_raw_parts(
                        slice.base.add(STR_HEADER + slice.start as usize),
                        (slice.stop - slice.start) as usize,
                    )
                } else {
                    let a = clamp_bound(slice.start, n) as usize;
                    let b = clamp_bound(slice.stop, n) as usize;
                    &str_bytes(slice.base)[a..b]
                };
                str_new_with_char_len(bytes, bytes.len() as i64) as usize as u64
            };
            let (val_slot, final_pos, entry) = self.insert_entry(key_word, h, pos);
            self.cache.remember_slice(SliceCacheEntry {
                base_word: slice.base_word(),
                start: slice.start,
                stop: slice.stop,
                hash: h,
                pos: final_pos,
                entry: entry as i64,
                key_word,
            });
            val_slot
        }
    }

    /// Promotes a cached `CACHE_SLICE` miss directly into a new entry without
    /// re-checking `matches_slice` or re-probing.
    ///
    /// # Safety
    ///
    /// * `self.fast` must be `FAST_STR` and `slice.base` must be a well-formed `str`.
    /// * The caller must have already verified
    ///   `self.cache.matches_slice(slice.base_word(), slice.start, slice.stop)`
    ///   and `self.cache.entry < 0` (excluding cache hits and non-matching cache
    ///   records), so `self.cache` holds a valid `(hash, pos, slice_key)` for
    ///   `slice` and `self.index` is non-null.
    #[inline(never)]
    unsafe fn insert_str_slice_cached_miss(
        &mut self,
        s: *const u8,
        start: i64,
        stop: i64,
    ) -> *mut u8 {
        let slice = SliceRef::new(s, start, stop);
        let (h, pos, key_word) = (
            self.cache.hash,
            self.cache.pos as usize,
            self.cache.slice_key,
        );
        // SAFETY: caller guarantees the cached miss holds valid `(h, pos, key_word)`
        // for `slice`, with `key_word == 0` only for pure-ASCII subslices (`a < b`).
        unsafe { self.finish_slice_insert(slice, h, pos, key_word) }
    }

    /// Uncached path of `insert_str_slice`: ensures the index exists, classifies
    /// and probes `(s, start, stop)`, and either refreshes the cache on a hit or
    /// inserts on a miss.
    ///
    /// # Safety
    ///
    /// * `self.fast` must be `FAST_STR` and `s` must be a well-formed `str`.
    /// * The caller has already excluded a `CACHE_SLICE` match for `(s, start, stop)`.
    #[inline(never)]
    unsafe fn insert_str_slice_uncached(&mut self, s: *const u8, start: i64, stop: i64) -> *mut u8 {
        let slice = SliceRef::new(s, start, stop);
        // SAFETY: `s` is well-formed (caller); `rebuild(8)` guarantees
        // a non-null index before probing and `insert_entry`.
        unsafe {
            if self.index.is_null() {
                self.rebuild(8);
            }
            let (h, key_word, probe) = self.probe_classified(classify_slice(slice));
            match probe {
                Probe::Hit { pos, entry } => {
                    self.cache.remember_slice(SliceCacheEntry {
                        base_word: slice.base_word(),
                        start: slice.start,
                        stop: slice.stop,
                        hash: h,
                        pos,
                        entry: entry as i64,
                        key_word,
                    });
                    self.value_of(entry)
                }
                Probe::Miss { pos } => self.finish_slice_insert(slice, h, pos, key_word),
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
        if self.cache.matches_slice(s as usize as u64, start, stop) {
            let entry = self.cache.entry;
            if entry >= 0 {
                // SAFETY: valid slice-cache hit names a live entry.
                return unsafe { self.value_of(entry as usize) };
            }
            // SAFETY: `matches_slice` holds and `entry < 0` excludes cache hits.
            return unsafe { self.insert_str_slice_cached_miss(s, start, stop) };
        }
        // SAFETY: caller guarantees `FAST_STR` and well-formed `s`.
        unsafe { self.insert_str_slice_uncached(s, start, stop) }
    }

    /// Removes the entry whose `str` key equals `slice`, returning its entry
    /// index (value still readable until the next insertion) or `None`.
    ///
    /// # Safety
    ///
    /// `self.fast` must be `FAST_STR` and `slice.base` must be a well-formed `str`.
    unsafe fn remove_str_slice(&mut self, slice: SliceRef) -> Option<usize> {
        if self.len == 0 {
            return None;
        }
        let (pos, entry) = if self
            .cache
            .matches_slice(slice.base_word(), slice.start, slice.stop)
        {
            let entry = usize::try_from(self.cache.entry).ok()?;
            (self.cache.pos as usize, entry)
        } else {
            // SAFETY: caller guarantees `slice.base` is a well-formed `str` and
            // `self.fast` is `FAST_STR`; `len > 0` implies `self.index` is
            // non-null.
            let (_, _, probe) = unsafe { self.probe_classified(classify_slice(slice)) };
            match probe {
                Probe::Hit { pos, entry } => (pos, entry),
                Probe::Miss { .. } => return None,
            }
        };
        // SAFETY: `(pos, entry)` is a live entry/slot pair in the current table.
        unsafe { self.delete_at(pos, entry) };
        Some(entry)
    }

    /// Panics with `key not found: <repr of slice>`.
    ///
    /// # Safety
    ///
    /// `slice.base` must be a well-formed `str`.
    #[cold]
    #[inline(never)]
    unsafe fn missing_str_slice(&self, slice: SliceRef) -> ! {
        // SAFETY: caller guarantees `slice.base` is a well-formed `str`; `msg`
        // outlives `ty_panic`, which never returns.
        unsafe {
            let key_ptr = ty_str_slice(slice.base, slice.start, slice.stop);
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
        if d.cache.slice_start == start {
            return d.find_str_slice_maybe_cached(s, start, stop);
        }
        d.find_str_slice_uncached(s, start, stop)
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
        let slot = if d.cache.matches_slice(s as usize as u64, start, stop) {
            let entry = d.cache.entry;
            if entry >= 0 {
                d.value_of(entry as usize)
            } else {
                std::ptr::null_mut()
            }
        } else {
            d.find_str_slice_uncached(s, start, stop)
        };
        if !slot.is_null() {
            return slot;
        }
        d.missing_str_slice(SliceRef::new(s, start, stop))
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
        match d.remove_str_slice(SliceRef::new(s, start, stop)) {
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
        let slice = SliceRef::new(s, start, stop);
        match d.remove_str_slice(slice) {
            Some(entry) => d.value_of(entry),
            None => d.missing_str_slice(slice),
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "dict_slice_tests.rs"]
mod tests;

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "dict_slice_miss_tests.rs"]
mod miss_tests;
