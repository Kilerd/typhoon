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

/// Resolves `s[start:stop]` into `(bytes, char_len)` borrowing `s`'s payload,
/// with Python's negative-offset and clamping rules. Allocates nothing.
///
/// # Safety
///
/// `s` must point at a well-formed string header valid for `'a`.
#[inline]
pub(crate) unsafe fn resolve_str_slice<'a>(s: *const u8, start: i64, stop: i64) -> (&'a [u8], i64) {
    // SAFETY: caller guarantees `s` is a well-formed string header valid for
    // `'a`, so `str_char_len` and `str_bytes` read its header and payload.
    unsafe {
        let n = str_char_len(s);
        let a = clamp_bound(start, n);
        let b = clamp_bound(stop, n);
        if a >= b {
            return (b"", 0);
        }
        let bytes = str_bytes(s);
        if bytes.len() as i64 == n {
            let (a, b) = (a as usize, b as usize);
            return (&bytes[a..b], (b - a) as i64);
        }
        let (lo, hi) = char_range_to_bytes(bytes, a, b);
        (&bytes[lo..hi], b - a)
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
