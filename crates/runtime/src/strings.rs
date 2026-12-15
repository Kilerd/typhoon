//! `str` values (DESIGN §4.1, §4.6): the header layout, UTF-8 counting,
//! construction, comparison and search, the transforms that return a new
//! string, and the container (`repr`) form and hash of a string.
//!
//! The header layout is part of the ABI, shared with both code generators;
//! allocating and filling a string lives in `str_build`.

use std::io::{self as stdio, Write};

use crate::str_build::{
    str_alloc_mapped, str_concat_direct, str_from_valid_pieces, str_join_direct,
};
use crate::{TyList, bytes, dict, format_float, itoa, out};
// Only for the `STR_HEADER` doc link.
#[cfg(doc)]
use crate::ty_alloc_atomic;

// ---------------------------------------------------------------------------
// Strings
// ---------------------------------------------------------------------------

/// A `str` value: a pointer to `{ byte_len: i64, char_len: i64, bytes: [u8;
/// byte_len] }` on the GC heap.
///
/// The header is what the compiler passes around; string literals are emitted
/// as private LLVM constants with exactly this layout, so a literal costs no
/// allocation at all. The payload holds no pointers, so it is allocated with
/// [`ty_alloc_atomic`] and never scanned.
///
/// Both lengths are stored as `i64` to match the `int` type and to keep the
/// bytes 8-byte aligned. `char_len` is the number of Unicode code points, i.e.
/// exactly what `len(s)` returns (DESIGN §4.1: `str` is an immutable UTF-8
/// value with Python semantics); caching it keeps `len` O(1) while every
/// internal operation still works on bytes.
pub(super) const STR_HEADER: usize = 16;

/// Byte offset of the `char_len` field inside a string header.
pub(super) const STR_CHAR_LEN_OFFSET: usize = 8;

/// The number of Unicode code points in well-formed UTF-8 `bytes`.
///
/// Every code point starts at a byte that is *not* a continuation byte
/// (`0b10xx_xxxx`), so one branch-free pass over the payload is enough.
///
/// ```
/// # use typhoon_runtime::char_count;
/// assert_eq!(char_count("台风".as_bytes()), 2);
/// ```
pub fn char_count(bytes: &[u8]) -> i64 {
    bytes.iter().filter(|b| (*b & 0xC0) != 0x80).count() as i64
}

/// The length in bytes of the UTF-8 sequence introduced by the lead byte
/// `lead` (1..=4).
///
/// Continuation bytes and the invalid lead bytes `0xF8..=0xFF` report `1`, so
/// that a malformed string still advances one byte at a time instead of
/// looping forever or running off the end.
pub fn utf8_seq_len(lead: u8) -> usize {
    match lead {
        0x00..=0xBF => 1,
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF7 => 4,
        _ => 1,
    }
}

/// Copies `bytes` into a fresh GC-allocated string, counting its code points.
pub fn str_new(bytes: &[u8]) -> *mut u8 {
    str_new_with_char_len(bytes, char_count(bytes))
}

/// Copies `bytes` into a fresh GC-allocated string whose code point count is
/// already known — an ASCII rendering, a concatenation, a case mapping.
///
/// `char_len` must be the true code point count of `bytes`; anything else
/// makes `len(s)` lie.
pub fn str_new_with_char_len(bytes: &[u8], char_len: i64) -> *mut u8 {
    // SAFETY: the single-piece view `[bytes]` has exact total length
    // `bytes.len()`, and the caller supplies valid UTF-8 with `char_len` code
    // points.
    unsafe { str_from_valid_pieces([bytes], bytes.len(), char_len) }
}

/// Copies pure-ASCII `bytes` — the rendering of an `int`, a `float` or a
/// `bool` — into a fresh string, where one byte is always one code point.
fn ascii_str_new(bytes: &[u8]) -> *mut u8 {
    debug_assert!(bytes.is_ascii());
    str_new_with_char_len(bytes, bytes.len() as i64)
}

/// The payload of a string value.
///
/// # Safety
///
/// `s` must point at a well-formed string header.
/// The payload must stay valid and unmodified for the caller-chosen `'a`: strings are
/// immutable and never moved by the GC, so `s` must stay reachable (or static) that long.
pub unsafe fn str_bytes<'a>(s: *const u8) -> &'a [u8] {
    // SAFETY: `s` is a well-formed string header (caller): 16 readable bytes, read unaligned,
    // followed by `byte_len` initialised payload bytes.
    unsafe {
        let len = std::ptr::read_unaligned(s as *const i64) as usize;
        bytes(s.add(STR_HEADER), len)
    }
}

/// The number of Unicode code points in a string value: `len(s)`, in O(1).
///
/// # Safety
///
/// `s` must point at a well-formed string header.
pub unsafe fn str_char_len(s: *const u8) -> i64 {
    // SAFETY: `s` is a well-formed string header (caller); its bytes 8..16 hold `char_len`.
    unsafe { std::ptr::read_unaligned(s.add(STR_CHAR_LEN_OFFSET) as *const i64) }
}

/// A statically allocated one-byte string, laid out exactly like a heap one:
/// `byte_len`, `char_len`, the payload byte, and padding back up to the
/// 8-byte alignment every string header has.
#[repr(C, align(8))]
#[derive(Clone, Copy)]
struct AsciiStr {
    byte_len: i64,
    char_len: i64,
    byte: u8,
    _padding: [u8; 7],
}

/// The static string holding the single byte `byte`.
const fn ascii_str(byte: u8) -> AsciiStr {
    AsciiStr {
        byte_len: 1,
        char_len: 1,
        byte,
        _padding: [0; 7],
    }
}

// The layout of an entry has to match a heap string exactly, because
// `ty_str_char_at` hands entries out as ordinary `str` values. This also reads
// the fields, which are otherwise only ever observed through a raw pointer.
const _: () = {
    let entry = ascii_str(b'A');
    assert!(entry.byte_len == 1 && entry.char_len == 1 && entry.byte == b'A');
    assert!(size_of::<AsciiStr>() == STR_HEADER + 8);
    assert!(align_of::<AsciiStr>() == 8);
};

/// The 128 one-byte ASCII strings, so that iterating over ASCII text
/// ([`ty_str_char_at`]) allocates nothing at all.
static ASCII_STRS: [AsciiStr; 128] = {
    let mut table = [ascii_str(0); 128];
    let mut i = 0usize;
    while i < 128 {
        table[i] = ascii_str(i as u8);
        i += 1;
    }
    table
};

/// The static one-byte `str` for the ASCII byte `byte` (which must be < 0x80).
pub(super) fn ascii_str_value(byte: u8) -> *const u8 {
    debug_assert!(byte < 0x80);
    &raw const ASCII_STRS[byte as usize] as *const u8
}

/// Concatenates two strings into a new one (`str` is immutable).
///
/// # Safety
///
/// Both arguments must point at well-formed string headers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_str_concat(a: *const u8, b: *const u8) -> *mut u8 {
    // SAFETY: caller guarantees `a` and `b` point at well-formed string headers.
    unsafe { str_concat_direct(a, b) }
}

/// Byte-wise string equality, `1` for equal.
///
/// # Safety
///
/// Both arguments must point at well-formed string headers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_str_eq(a: *const u8, b: *const u8) -> u8 {
    // SAFETY: `a` and `b` are well-formed string headers (caller), and comparing allocates
    // nothing, so no collection can run while their payloads are borrowed.
    unsafe { u8::from(str_bytes(a) == str_bytes(b)) }
}

/// Renders an `int` the way `print` does.
#[unsafe(no_mangle)]
pub extern "C" fn ty_str_from_int(value: i64) -> *mut u8 {
    let mut buf = itoa(value);
    ascii_str_new(buf.as_bytes_mut())
}

/// Renders a `float` the way `print` does (shortest round-trip, always a `.`).
#[unsafe(no_mangle)]
pub extern "C" fn ty_str_from_float(value: f64) -> *mut u8 {
    ascii_str_new(format_float(value).as_bytes())
}

/// Renders a `bool` as `True` / `False`.
#[unsafe(no_mangle)]
pub extern "C" fn ty_str_from_bool(value: u8) -> *mut u8 {
    ascii_str_new(if value != 0 { b"True" } else { b"False" })
}

/// Renders a `float` with exactly `precision` digits after the point, the
/// `{x:.Nf}` format spec of DESIGN section 3.7.
///
/// Non-finite values ignore the precision and render as `inf`, `-inf`, `nan`,
/// which is what Python's `format` does.
#[unsafe(no_mangle)]
pub extern "C" fn ty_str_from_float_fixed(value: f64, precision: i64) -> *mut u8 {
    ascii_str_new(format_fixed(value, precision).as_bytes())
}

/// The text of `{value:.<precision>f}`.
pub fn format_fixed(value: f64, precision: i64) -> String {
    if !value.is_finite() {
        return format_float(value);
    }
    let precision = precision.clamp(0, 32) as usize;
    format!("{value:.precision$}")
}

// ---------------------------------------------------------------------------
// String queries
// ---------------------------------------------------------------------------

/// Byte-wise lexicographic comparison: `-1`, `0` or `1`.
///
/// UTF-8 orders code points and their encodings the same way, so this is also
/// the code point order Python compares strings by.
pub fn str_cmp(a: &[u8], b: &[u8]) -> i64 {
    match a.cmp(b) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    }
}

/// The byte offset of the first occurrence of `needle` in `haystack`.
///
/// An empty needle occurs at offset `0`, as in Python.
pub fn str_find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// `haystack.find(needle)`: the index of the first occurrence **in code
/// points**, or `-1` when there is none.
pub fn str_find_chars(haystack: &[u8], needle: &[u8]) -> i64 {
    match str_find_bytes(haystack, needle) {
        Some(offset) => char_count(&haystack[..offset]),
        None => -1,
    }
}

/// Whether `b` is one of the ASCII characters Python's `str.strip()` removes:
/// space, `\t`, `\n`, `\r`, `\x0b`, `\x0c`.
///
/// This is deliberately *not* `u8::is_ascii_whitespace`, which leaves `\x0b`
/// in place.
pub fn is_ascii_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

/// `s.strip()`: `bytes` without the ASCII whitespace at either end.
pub fn str_strip(bytes: &[u8]) -> &[u8] {
    let mut start = 0usize;
    let mut end = bytes.len();
    while start < end && is_ascii_space(bytes[start]) {
        start += 1;
    }
    while end > start && is_ascii_space(bytes[end - 1]) {
        end -= 1;
    }
    &bytes[start..end]
}

/// Byte-wise lexicographic comparison of two strings: `-1`, `0` or `1`.
///
/// # Safety
///
/// Both arguments must point at well-formed string headers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_str_cmp(a: *const u8, b: *const u8) -> i64 {
    // SAFETY: as in `ty_str_eq`: well-formed strings (caller); `str_cmp` allocates nothing.
    unsafe { str_cmp(str_bytes(a), str_bytes(b)) }
}

/// `1` when `needle` is a substring of `s`; an empty needle is contained in
/// every string.
///
/// # Safety
///
/// Both arguments must point at well-formed string headers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_str_contains(s: *const u8, needle: *const u8) -> u8 {
    // SAFETY: as in `ty_str_eq`: well-formed strings (caller); the search allocates nothing.
    unsafe { u8::from(str_find_bytes(str_bytes(s), str_bytes(needle)).is_some()) }
}

/// `1` when `s` starts with `prefix`.
///
/// # Safety
///
/// Both arguments must point at well-formed string headers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_str_startswith(s: *const u8, prefix: *const u8) -> u8 {
    // SAFETY: as in `ty_str_eq`: well-formed strings (caller); `starts_with` allocates nothing.
    unsafe { u8::from(str_bytes(s).starts_with(str_bytes(prefix))) }
}

/// `1` when `s` ends with `suffix`.
///
/// # Safety
///
/// Both arguments must point at well-formed string headers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_str_endswith(s: *const u8, suffix: *const u8) -> u8 {
    // SAFETY: as in `ty_str_eq`: well-formed strings (caller); `ends_with` allocates nothing.
    unsafe { u8::from(str_bytes(s).ends_with(str_bytes(suffix))) }
}

/// `s.find(needle)`: the code point index of the first occurrence, or `-1`.
///
/// # Safety
///
/// Both arguments must point at well-formed string headers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_str_find(s: *const u8, needle: *const u8) -> i64 {
    // SAFETY: as in `ty_str_eq`: well-formed strings (caller); `str_find_chars` allocates nothing.
    unsafe { str_find_chars(str_bytes(s), str_bytes(needle)) }
}

// ---------------------------------------------------------------------------
// String transforms (`str` is immutable: every one returns a new string)
// ---------------------------------------------------------------------------

/// Copies `s` through a byte-wise map that preserves both lengths.
///
/// # Safety
///
/// `s` must point at a well-formed string header, and `map` must map every
/// byte to one that keeps the payload's UTF-8 structure intact — which, for
/// the ASCII case mappings, means leaving every byte >= 0x80 alone.
unsafe fn str_map(s: *const u8, map: fn(&u8) -> u8) -> *mut u8 {
    // SAFETY: caller guarantees `s` is a well-formed string header and `map`
    // preserves UTF-8 validity and code point count.
    unsafe { str_alloc_mapped(str_bytes(s), str_char_len(s), map) }
}

/// `s.upper()`, ASCII-only: `a`..`z` are upper-cased, every other byte —
/// including all of UTF-8's multi-byte sequences — passes through unchanged.
///
/// # Safety
///
/// `s` must point at a well-formed string header.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_str_upper(s: *const u8) -> *mut u8 {
    // SAFETY: `s` is well-formed (caller); `to_ascii_uppercase` leaves bytes >= 0x80 alone.
    unsafe { str_map(s, u8::to_ascii_uppercase) }
}

/// `s.lower()`, ASCII-only: `A`..`Z` are lower-cased, every other byte passes
/// through unchanged.
///
/// # Safety
///
/// `s` must point at a well-formed string header.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_str_lower(s: *const u8) -> *mut u8 {
    // SAFETY: `s` is well-formed (caller); `to_ascii_lowercase` leaves bytes >= 0x80 alone.
    unsafe { str_map(s, u8::to_ascii_lowercase) }
}

/// `s.strip()`: a new string without the ASCII whitespace at either end.
///
/// # Safety
///
/// `s` must point at a well-formed string header.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_str_strip(s: *const u8) -> *mut u8 {
    // SAFETY: `s` is well-formed (caller); `kept`, its payload cut at ASCII bytes, is UTF-8 and
    // stays live across the allocation, so the collector keeps `s`'s block (interior pointer).
    unsafe {
        let src = str_bytes(s);
        let kept = str_strip(src);
        // Only ASCII bytes are stripped, and each of them is one code point.
        let char_len = str_char_len(s) - (src.len() - kept.len()) as i64;
        str_new_with_char_len(kept, char_len)
    }
}

/// `s.replace(old, new)`: every non-overlapping occurrence, left to right.
///
/// An empty `old` matches before every code point and once at the end, the way
/// Python does it: `"ab".replace("", "-") == "-a-b-"`.
pub fn str_replace(s: &[u8], old: &[u8], new: &[u8]) -> Vec<u8> {
    if old.is_empty() {
        let slots = char_count(s) as usize + 1;
        let mut out = Vec::with_capacity(s.len() + new.len() * slots);
        out.extend_from_slice(new);
        let mut at = 0usize;
        while at < s.len() {
            let n = utf8_seq_len(s[at]).min(s.len() - at);
            out.extend_from_slice(&s[at..at + n]);
            out.extend_from_slice(new);
            at += n;
        }
        return out;
    }
    let mut out = Vec::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = str_find_bytes(rest, old) {
        out.extend_from_slice(&rest[..at]);
        out.extend_from_slice(new);
        rest = &rest[at + old.len()..];
    }
    out.extend_from_slice(rest);
    out
}

/// `s.replace(old, new)` (DESIGN §4.6), Python semantics.
///
/// # Safety
///
/// All three arguments must point at well-formed string headers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_str_replace(s: *const u8, old: *const u8, new: *const u8) -> *mut u8 {
    // SAFETY: all three are well-formed strings (caller), borrowed only until `str_replace`
    // returns an owned copy, before `str_new` allocates.
    unsafe { str_new(&str_replace(str_bytes(s), str_bytes(old), str_bytes(new))) }
}

/// `sep.join(parts)` where `parts` is a `list<str>` (DESIGN §4.6).
///
/// # Safety
///
/// `sep` must point at a well-formed string header and `parts` at a well-formed
/// [`TyList`] whose elements are pointers to well-formed string headers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_str_join(sep: *const u8, parts: *const TyList) -> *mut u8 {
    // SAFETY: caller guarantees `sep` is a well-formed string header and
    // `parts` is a well-formed `TyList` of string pointers.
    unsafe { str_join_direct(sep, parts) }
}

/// The one-code-point `str` starting at byte offset `byte_off` of `s`.
///
/// The sequence length comes from the lead byte and is clamped so that it
/// never runs past the end of the payload; the caller advances its own byte
/// offset by the `byte_len` of the returned string, which is how `for c in s`
/// walks a string. An ASCII code point is answered with a pointer into a
/// static table, so iterating over ASCII text allocates nothing.
///
/// # Safety
///
/// `s` must point at a well-formed string header. `byte_off` should be the
/// offset of a lead byte within it; an offset past the end yields an empty
/// string rather than reading out of bounds (including offsets `>= 2^32` on
/// `wasm32`, which do not truncate).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_str_char_at(s: *const u8, byte_off: i64) -> *const u8 {
    // SAFETY: `s` is well-formed (caller) and `byte_off` a lead-byte offset, so the piece is one
    // code point; it stays live across the allocation, so the collector keeps `s`'s block.
    unsafe {
        let src = str_bytes(s);
        let Ok(at) = usize::try_from(byte_off.max(0)) else {
            return str_new_with_char_len(b"", 0);
        };
        if at >= src.len() {
            return str_new_with_char_len(b"", 0);
        }
        let lead = src[at];
        if lead < 0x80 {
            return ascii_str_value(lead);
        }
        let len = utf8_seq_len(lead).min(src.len() - at);
        str_new_with_char_len(&src[at..at + len], 1)
    }
}

// ---------------------------------------------------------------------------
// Container printing
// ---------------------------------------------------------------------------

/// Writes the `repr` form of a `str`, the one DESIGN §4.6 prescribes for a
/// `str` nested in a container (`["a", "b"]`).
///
/// Unlike Python, which prefers `'`, the quote is always `"`. Inside it, `\`
/// and `"` are backslash-escaped, `\n` / `\t` / `\r` take their short form,
/// every other byte below `0x20` plus `0x7f` becomes `\xNN` with lower-case
/// hex, and everything else — including every byte of a multi-byte UTF-8
/// sequence — is written verbatim.
pub fn write_str_repr(w: &mut impl Write, bytes: &[u8]) -> stdio::Result<()> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    w.write_all(b"\"")?;
    // Bytes that need no escape are written in runs rather than one at a time.
    let mut verbatim = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        let short: [u8; 2] = match b {
            b'\\' => *b"\\\\",
            b'"' => *b"\\\"",
            b'\n' => *b"\\n",
            b'\t' => *b"\\t",
            b'\r' => *b"\\r",
            0x00..=0x1f | 0x7f => {
                w.write_all(&bytes[verbatim..i])?;
                verbatim = i + 1;
                w.write_all(&[b'\\', b'x', HEX[(b >> 4) as usize], HEX[(b & 0xf) as usize]])?;
                continue;
            }
            _ => continue,
        };
        w.write_all(&bytes[verbatim..i])?;
        verbatim = i + 1;
        w.write_all(&short)?;
    }
    w.write_all(&bytes[verbatim..])?;
    w.write_all(b"\"")
}

/// The hash of a `str`, `hash(s)` (DESIGN §3.11): the same function the
/// dict uses for its `str` keys.
///
/// # Safety
///
/// `s` must point at a well-formed string header.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_str_hash(s: *const u8) -> i64 {
    // SAFETY: `s` is well-formed (caller), and `hash_bytes` allocates nothing.
    dict::hash_bytes(unsafe { str_bytes(s) }) as i64
}

/// Prints a `str` in its container form: quoted and escaped (DESIGN §4.6).
///
/// # Safety
///
/// `s` must point at a well-formed string header.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_print_str_repr(s: *const u8) {
    // SAFETY: as in `ty_print_str`, for the payload of the well-formed string `s` (caller).
    let value = unsafe { str_bytes(s) };
    let _ = write_str_repr(&mut *out(), value);
}
