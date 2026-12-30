//! Allocation-free `str`-slice key probing for [`TyDict`] (native only).
//!
//! For pure-ASCII base strings (`byte_len == char_len`), multi-byte slices
//! probe the table using borrowed bytes without allocating a `str`, materializing
//! a key only when inserting an absent key; single-byte ASCII slices reuse the
//! static `ASCII_STRS` pointer so key equality short-circuits on pointer
//! identity. Non-ASCII base strings fall back to [`ty_str_slice`] once and cache
//! the resulting key across a `find`/`get` → `insert` pair.
//!
//! Slice lookups record `CACHE_SLICE` entries in the table's [`LookupCache`]
//! so `counts[key] = counts.get(key, 0) + 1` probes and hashes once without
//! re-slicing. The wasm backend never calls these entry points, so the whole
//! module is compiled for native targets only.

use super::cache::{CACHE_SLICE, CACHE_WORD, LookupCache};
use super::{FAST_STR, Probe, TyDict, hash_bytes, read_ptr, read_u64};
use crate::slice::{clamp_bound, ty_str_slice};
use crate::{
    STR_HEADER, ascii_str_value, str_bytes, str_char_len, str_new_with_char_len, ty_panic,
    write_str_repr,
};

/// Static empty string header (`{ byte_len: 0, char_len: 0 }`) used when
/// materializing empty ASCII slices without allocating.
static EMPTY_SLICE_STR: [i64; 2] = [0, 0];

impl LookupCache {
    #[inline(always)]
    fn matches_slice(&self, base_word: u64, start: i64, stop: i64) -> bool {
        self.slice.start == start
            && self.slice.stop == stop
            && self.kind == CACHE_SLICE
            && self.word == base_word
    }

    #[inline(always)]
    fn matches_owned_key(&self, key_word: u64) -> bool {
        (self.kind == CACHE_SLICE && self.slice.key == key_word)
            || (self.kind == CACHE_WORD && self.word == key_word)
    }

    #[inline(always)]
    fn rebind_slice(&mut self, slice: SliceRef, key_word: u64) {
        self.kind = CACHE_SLICE;
        self.word = slice.base_word();
        self.slice.start = slice.start;
        self.slice.stop = slice.stop;
        self.slice.key = key_word;
    }

    #[inline(always)]
    fn record_slice(&mut self, slice: SliceCacheEntry) {
        self.kind = CACHE_SLICE;
        self.word = slice.base_word;
        self.hash = slice.hash;
        self.pos = slice.pos as u64;
        self.entry = slice.entry;
        self.slice.start = slice.start;
        self.slice.stop = slice.stop;
        self.slice.key = slice.key_word;
    }
}

/// Coordinates of an unevaluated `s[start:stop]` key.
#[derive(Clone, Copy)]
struct SliceRef {
    base: *const u8,
    start: i64,
    stop: i64,
}

impl SliceRef {
    #[inline(always)]
    fn new(base: *const u8, start: i64, stop: i64) -> Self {
        Self { base, start, stop }
    }

    #[inline(always)]
    fn base_word(self) -> u64 {
        self.base as usize as u64
    }

    /// Whether `0 <= start < stop <= n`: a non-empty slice of a base of `n`
    /// code points that Python's clamping leaves as it is.
    #[inline(always)]
    fn is_plain(self, n: i64) -> bool {
        (self.stop as u64) <= (n as u64) && (self.start as u64) < (self.stop as u64)
    }

    /// The clamped bounds `(a, b)` on a base of `n` code points; `a >= b` for
    /// an empty slice.
    #[inline(always)]
    fn clamped(self, n: i64) -> (usize, usize) {
        if self.is_plain(n) {
            (self.start as usize, self.stop as usize)
        } else {
            (
                clamp_bound(self.start, n) as usize,
                clamp_bound(self.stop, n) as usize,
            )
        }
    }
}

/// Fields written to [`LookupCache`] for one `CACHE_SLICE` record.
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

/// What the non-empty slice `base[a..b]` of a pure-ASCII base is looked up as.
enum AsciiSlice<'a> {
    /// One byte: the static single-character `str` of [`ascii_str_value`].
    Single(u8),
    /// The whole base string, which is its own key.
    Whole,
    /// A proper multi-byte subslice, probed by its borrowed bytes.
    Sub(&'a [u8]),
}

/// Classifies the non-empty slice `base[a..b]` of a pure-ASCII base of `n`
/// bytes. Every lookup and insertion classifies a slice here, in this order,
/// so they all agree on the key a slice stands for.
///
/// # Safety
///
/// `base` must be a well-formed pure-ASCII `str` of `n` bytes, valid for
/// `'a`, and `0 <= a < b <= n`.
#[inline(always)]
unsafe fn ascii_slice<'a>(base: *const u8, a: usize, b: usize, n: usize) -> AsciiSlice<'a> {
    let len = b - a;
    // SAFETY: `a < b <= n`, so byte `a` and the `len` bytes from it lie in
    // the payload (caller).
    unsafe {
        if len == 1 {
            AsciiSlice::Single(*base.add(STR_HEADER + a))
        } else if len == n {
            AsciiSlice::Whole
        } else {
            AsciiSlice::Sub(std::slice::from_raw_parts(base.add(STR_HEADER + a), len))
        }
    }
}

/// Classifies `s[start:stop]` with any bounds: pure-ASCII multi-byte
/// subslices stay borrowed, single-ASCII / empty / whole-string reuse existing
/// pointers, and non-ASCII strings delegate to [`ty_str_slice`].
///
/// # Safety
///
/// `slice.base` must point at a well-formed string header valid for `'a`.
#[inline(always)]
unsafe fn classify_slice<'a>(slice: SliceRef) -> SliceKey<'a> {
    // SAFETY: caller guarantees `slice.base` is a well-formed string header
    // valid for `'a`; a pure-ASCII base has `n` payload bytes and the clamped
    // `a < b` lie within them.
    unsafe {
        let n = str_char_len(slice.base);
        if read_u64(slice.base) as i64 != n {
            return SliceKey::Owned(ty_str_slice(slice.base, slice.start, slice.stop));
        }
        let (a, b) = slice.clamped(n);
        if a >= b {
            return SliceKey::Owned(EMPTY_SLICE_STR.as_ptr() as *const u8);
        }
        match ascii_slice(slice.base, a, b, n as usize) {
            AsciiSlice::Single(byte) => SliceKey::Owned(ascii_str_value(byte)),
            AsciiSlice::Whole => SliceKey::Owned(slice.base),
            AsciiSlice::Sub(sub) => SliceKey::BorrowedAscii(sub),
        }
    }
}

impl TyDict {
    /// Walks the probe sequence of `h`, invoking `matches(stored_str_ptr)` only
    /// when a live entry matches the full 64-bit hash `h`.
    ///
    /// # Safety
    ///
    /// `self.fast` must be `FAST_STR` and `self.index` must be non-null.
    #[inline(always)]
    unsafe fn probe_str_with(&self, h: u64, mut matches: impl FnMut(*const u8) -> bool) -> Probe {
        debug_assert_eq!(self.fast, FAST_STR);
        // SAFETY: `self.index` is non-null (caller), and the key of a live
        // entry in a `FAST_STR` table is one pointer to a well-formed `str`.
        unsafe {
            self.probe_with(
                h,
                #[inline(always)]
                |key| matches(read_ptr(key)),
            )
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

    /// The value slot of the cached entry, or null for a cached miss.
    ///
    /// # Safety
    ///
    /// `self.cache` must hold a record that matches the key being looked up,
    /// so it describes the current table (cache invariant).
    #[inline(always)]
    unsafe fn cached_slot(&self) -> *mut u8 {
        let entry = self.cache.entry;
        if entry >= 0 {
            // SAFETY: a valid record's non-negative entry is live (caller).
            unsafe { self.value_of(entry as usize) }
        } else {
            std::ptr::null_mut()
        }
    }

    /// When the cache holds the materialised key `key_word` (from a slice or
    /// a plain lookup), re-labels the record as `slice` and returns its value
    /// slot (null for a cached miss); `None` when it holds another key.
    ///
    /// # Safety
    ///
    /// `key_word` must be a well-formed `str` equal to `slice`.
    #[inline(always)]
    unsafe fn rebind_owned_hit(&mut self, slice: SliceRef, key_word: u64) -> Option<*mut u8> {
        if !self.cache.matches_owned_key(key_word) {
            return None;
        }
        self.cache.rebind_slice(slice, key_word);
        // SAFETY: the record matched `key_word`, which equals `slice`.
        Some(unsafe { self.cached_slot() })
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
                self.cache.record_slice(SliceCacheEntry {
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
                self.cache.record_slice(SliceCacheEntry {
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
        // SAFETY: `key_ptr` is a well-formed `str` equal to `slice` (caller).
        if let Some(slot) = unsafe { self.rebind_owned_hit(slice, key_word) } {
            return slot;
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
        // SAFETY: the static single-character `str` of `byte` equals `slice`.
        if let Some(slot) = unsafe { self.rebind_owned_hit(slice, key_word) } {
            return slot;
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

    /// Verifies the remaining cache fields after `self.cache.slice.start == start`,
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
        if self.cache.slice.stop == stop
            && self.cache.kind == CACHE_SLICE
            && self.cache.word == s as usize as u64
        {
            // SAFETY: the record matches `(s, start, stop)`.
            return unsafe { self.cached_slot() };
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
        let slice = SliceRef::new(s, start, stop);
        // SAFETY: caller guarantees `s` is a well-formed `str` and `self.fast`
        // is `FAST_STR`; `len > 0` implies `self.index` is non-null. Past the
        // check, `0 <= start < stop <= byte_len == char_len`.
        unsafe {
            let byte_len = read_u64(s) as i64;
            if byte_len != str_char_len(s) || !slice.is_plain(byte_len) {
                return self.find_str_slice_slow(s, start, stop);
            }
            match ascii_slice(s, start as usize, stop as usize, byte_len as usize) {
                AsciiSlice::Single(byte) => self.find_single_ascii(s, start, stop, byte),
                AsciiSlice::Whole => self.find_whole_str(s, start, stop, byte_len as usize),
                AsciiSlice::Sub(bytes) => {
                    let h = hash_bytes(bytes).max(1);
                    let probe = self.probe_bytes(bytes, h);
                    self.finish_find_probe(slice, h, 0, probe)
                }
            }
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
                let bytes = if slice.is_plain(n) {
                    let start = slice.start as usize;
                    std::slice::from_raw_parts(
                        slice.base.add(STR_HEADER + start),
                        slice.stop as usize - start,
                    )
                } else {
                    let (a, b) = slice.clamped(n);
                    &str_bytes(slice.base)[a..b]
                };
                str_new_with_char_len(bytes, bytes.len() as i64) as usize as u64
            };
            let (val_slot, final_pos, entry) = self.insert_entry(key_word, h, pos);
            self.cache.record_slice(SliceCacheEntry {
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
    ///   records), so `self.cache` holds a valid `(hash, pos, slice.key)` for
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
            self.cache.slice.key,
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
                Probe::Hit { .. } => self.finish_find_probe(slice, h, key_word, probe),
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
        if d.cache.slice.start == start {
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
            d.cached_slot()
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
/// entry when present and returns its value slot, to be read and zeroed by the
/// caller as for [`ty_dict_remove`](super::ty_dict_remove), or null when absent.
///
/// # Safety
///
/// As for [`ty_dict_find_str_slice`].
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
/// returns its value slot, to be read and zeroed by the caller as for
/// [`ty_dict_remove`](super::ty_dict_remove), or panics with `key not found`.
///
/// # Safety
///
/// As for [`ty_dict_find_str_slice`].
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

#[cfg(test)]
#[path = "slice_keys_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "slice_keys_miss_tests.rs"]
mod miss_tests;

#[cfg(test)]
#[path = "slice_keys_bytes_eq_tests.rs"]
mod bytes_eq_tests;
