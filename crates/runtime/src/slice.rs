//! `s[a:b]`: slicing a `str`.
//!
//! The offsets are **code points**, the unit `len(s)` and `s.find(sub)` already
//! use, so `s[s.find(x):]` means what it says. Python's rules apply: a negative
//! offset counts from the end, an out-of-range one is clamped rather than an
//! error, an omitted bound is the start or the end, and an empty range is the
//! empty string. Because every code point offset lies on a UTF-8 boundary, a
//! slice can never cut a character in half.
//!
//! The cost is O(b - a) for ASCII text — `char_len == byte_len` means the code
//! point offsets *are* byte offsets — and one O(n) scan otherwise. A one-byte
//! ASCII result comes from the static table `for c in s` uses, and the whole
//! string is returned as itself, so neither allocates.

use crate::{ascii_str_value, str_bytes, str_char_len, str_new_with_char_len};

/// Python's clamping of one slice bound against a length of `n`.
///
/// ```
/// # use typhoon_runtime::slice::clamp_bound;
/// assert_eq!(clamp_bound(-2, 5), 3);
/// assert_eq!(clamp_bound(-9, 5), 0);
/// assert_eq!(clamp_bound(7, 5), 5);
/// ```
pub fn clamp_bound(index: i64, n: i64) -> i64 {
    if index < 0 {
        index.saturating_add(n).max(0)
    } else {
        index.min(n)
    }
}

/// The byte offsets of the code points `a` and `b` (`a <= b`) of `bytes`.
#[inline]
pub fn char_range_to_bytes(bytes: &[u8], a: i64, b: i64) -> (usize, usize) {
    let mut start = bytes.len();
    let mut end = bytes.len();
    let mut chars = 0i64;
    for (at, byte) in bytes.iter().enumerate() {
        if byte & 0xC0 == 0x80 {
            continue;
        }
        if chars == a {
            start = at;
        }
        if chars == b {
            end = at;
            break;
        }
        chars += 1;
    }
    (start.min(end), end)
}

/// The empty string, statically: `{ byte_len: 0, char_len: 0 }`.
static EMPTY_STR: [i64; 2] = [0, 0];

/// A resolved code-point slice of a `str` payload.
///
/// `byte_lo..byte_hi` is the exact UTF-8 byte range of the slice, `char_len`
/// is its code point count, `clamped_start` is the clamped start code point
/// (whose exact byte offset in the base string is `byte_lo`), and `utf8_scan`
/// marks whether the base string is non-ASCII (so the byte offsets cannot be
/// recomputed in O(1) from `(start, stop)` alone).
#[derive(Clone, Copy)]
pub(crate) struct ResolvedSlice {
    pub(crate) byte_lo: usize,
    pub(crate) byte_hi: usize,
    pub(crate) char_len: i64,
    pub(crate) clamped_start: i64,
    pub(crate) utf8_scan: bool,
}

impl ResolvedSlice {
    #[inline(always)]
    pub(crate) const fn empty() -> Self {
        Self {
            byte_lo: 0,
            byte_hi: 0,
            char_len: 0,
            clamped_start: 0,
            utf8_scan: false,
        }
    }

    #[inline(always)]
    pub(crate) const fn ascii(a: i64, b: i64) -> Self {
        Self {
            byte_lo: a as usize,
            byte_hi: b as usize,
            char_len: b - a,
            clamped_start: a,
            utf8_scan: false,
        }
    }
}

/// Resolves a non-empty, clamped code-point range `a..b` on a non-ASCII UTF-8
/// string `bytes` (of `n` code points), optionally resuming from a verified
/// UTF-8 code-point boundary `hint = Some((hint_char, hint_byte))`.
#[inline(never)]
pub(crate) fn resolve_utf8_slice_from(
    bytes: &[u8],
    n: i64,
    a: i64,
    b: i64,
    hint: Option<(i64, usize)>,
) -> ResolvedSlice {
    if a == 0 && b == n {
        return ResolvedSlice {
            byte_lo: 0,
            byte_hi: bytes.len(),
            char_len: n,
            clamped_start: 0,
            utf8_scan: true,
        };
    }
    let (lo, hi) = match hint {
        Some((hint_char, hint_byte)) if a >= hint_char && hint_byte <= bytes.len() => {
            let (dlo, dhi) = char_range_to_bytes(&bytes[hint_byte..], a - hint_char, b - hint_char);
            (hint_byte + dlo, hint_byte + dhi)
        }
        _ => char_range_to_bytes(bytes, a, b),
    };
    ResolvedSlice {
        byte_lo: lo,
        byte_hi: hi,
        char_len: b - a,
        clamped_start: a,
        utf8_scan: true,
    }
}

/// Resolves `s[start:stop]` into a [`ResolvedSlice`] borrowing `s`'s payload,
/// with Python's negative-offset and clamping rules. Allocates nothing.
///
/// `hint` is evaluated lazily only on non-ASCII strings; when it returns
/// `Some((hint_char, hint_byte))`, `hint_byte <= str_bytes(s).len()` must be
/// the exact UTF-8 byte offset of code point `hint_char` in `s`.
///
/// # Safety
///
/// `s` must point at a well-formed string header, and any `Some((hint_char,
/// hint_byte))` yielded by `hint` must name an exact UTF-8 boundary of `s`.
#[inline(always)]
pub(crate) unsafe fn resolve_str_slice_from(
    s: *const u8,
    start: i64,
    stop: i64,
    hint: impl FnOnce() -> Option<(i64, usize)>,
) -> ResolvedSlice {
    // SAFETY: caller guarantees `s` is a well-formed string header, so
    // `str_char_len` and `str_bytes` read its header and payload.
    unsafe {
        let n = str_char_len(s);
        let a = clamp_bound(start, n);
        let b = clamp_bound(stop, n);
        if a >= b {
            return ResolvedSlice::empty();
        }
        let bytes = str_bytes(s);
        if bytes.len() as i64 == n {
            return ResolvedSlice::ascii(a, b);
        }
        resolve_utf8_slice_from(bytes, n, a, b, hint())
    }
}

/// Resolves `s[start:stop]` into `(bytes, char_len)` borrowing `s`'s payload,
/// with Python's negative-offset and clamping rules. Allocates nothing.
///
/// # Safety
///
/// `s` must point at a well-formed string header valid for `'a`.
#[inline]
pub(crate) unsafe fn resolve_str_slice<'a>(s: *const u8, start: i64, stop: i64) -> (&'a [u8], i64) {
    // SAFETY: caller guarantees `s` is a well-formed string header valid for
    // `'a`; `resolve_str_slice_from` returns in-bounds offsets into `str_bytes(s)`.
    unsafe {
        let r = resolve_str_slice_from(s, start, stop, || None);
        (&str_bytes(s)[r.byte_lo..r.byte_hi], r.char_len)
    }
}

/// Turns an already-resolved slice `(bytes, char_len)` of `s` into a `str`
/// value, reusing the static empty string, `s` itself, or a static one-byte
/// ASCII entry before allocating a fresh GC string.
///
/// # Safety
///
/// `s` must be a well-formed string header and `(bytes, char_len)` must have
/// been produced by [`resolve_str_slice`] on `s`.
#[inline]
pub(crate) unsafe fn materialize_str_slice(s: *const u8, bytes: &[u8], char_len: i64) -> *const u8 {
    if bytes.is_empty() {
        return EMPTY_STR.as_ptr() as *const u8;
    }
    // SAFETY: caller guarantees `s` is a well-formed string header; comparing
    // byte lengths identifies a whole-string slice without scanning.
    let full_len = unsafe { str_bytes(s).len() };
    if bytes.len() == full_len {
        return s;
    }
    if bytes.len() == 1 && bytes[0] < 0x80 {
        return ascii_str_value(bytes[0]);
    }
    str_new_with_char_len(bytes, char_len)
}

/// `s[start:stop]` in code points, with Python's negative offsets and
/// clamping. An omitted start is passed as `0` and an omitted stop as
/// `i64::MAX`.
///
/// # Safety
///
/// `s` must point at a well-formed string header: its `byte_len` payload
/// bytes follow it, initialised. For the result to be well-formed too, the
/// payload must be UTF-8 and `char_len` its true code point count, as every
/// string the runtime builds guarantees.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_str_slice(s: *const u8, start: i64, stop: i64) -> *const u8 {
    // SAFETY: `s` is a well-formed string (caller). `bytes` borrows `s`
    // while `materialize_str_slice` copies it; Boehm GC keeps `s` alive via
    // the stack/register holding `s` and `bytes`.
    unsafe {
        let (bytes, char_len) = resolve_str_slice(s, start, stop);
        materialize_str_slice(s, bytes, char_len)
    }
}

#[cfg(test)]
#[path = "slice_tests.rs"]
mod tests;
