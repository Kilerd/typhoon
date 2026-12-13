//! Runtime support for `bytes`, `ord`, and `chr` (RFC-0009 §4.4–§4.11).
//!
//! A `bytes` value shares the 24-byte [`TyList`] header `{ len, cap, data }`
//! with `list<T>`, with an element size of 1 and an unscanned (`atomic`) data
//! block allocated via [`crate::ty_alloc_atomic`]. When `cap == 0`, `data` is
//! null and zero-length operations never dereference it.

use std::io::{self as stdio, Write};
use std::ptr;

use crate::slice::clamp_bound;
use crate::str_build::{str_from_utf8, str_from_utf8_lossy};
use crate::{
    STR_HEADER, TyList, ascii_str_value, bytes as raw_bytes, out, out_of_memory, str_bytes,
    str_char_len, str_new_with_char_len, ty_list_grow, ty_list_new, ty_panic,
};

/// A static ASCII error `str`, matching the heap `str` header layout.
#[repr(C, align(8))]
struct StaticStr<const N: usize> {
    byte_len: i64,
    char_len: i64,
    bytes: [u8; N],
}

const fn static_str<const N: usize>(text: &[u8; N]) -> StaticStr<N> {
    StaticStr {
        byte_len: N as i64,
        char_len: N as i64,
        bytes: *text,
    }
}

const _: () = {
    let probe = static_str(b"x");
    assert!(probe.byte_len == 1 && probe.char_len == 1 && probe.bytes[0] == b'x');
    assert!(std::mem::offset_of!(StaticStr<1>, bytes) == STR_HEADER);
};

/// Fixed error message returned by `b.decode()` on invalid UTF-8 (RFC-0009 §4.5 #2).
static INVALID_UTF8: StaticStr<13> = static_str(b"invalid UTF-8");

/// Reads the live bytes of a `bytes` object, tolerating a null `data` pointer
/// when `len == 0`.
///
/// # Safety
///
/// `b` must point at a well-formed `bytes` [`TyList`] header.
pub unsafe fn bytes_slice<'a>(b: *const TyList) -> &'a [u8] {
    // SAFETY: Caller guarantees `b` is a valid `TyList` whose `data` holds at
    // least `len` readable bytes whenever `len > 0`.
    unsafe {
        let len = (*b).len.max(0) as usize;
        raw_bytes((*b).data, len)
    }
}

/// Allocates a new `bytes` holding a copy of `src`.
pub fn bytes_from_slice(src: &[u8]) -> *mut TyList {
    let Some(n) = i64::try_from(src.len()).ok() else {
        out_of_memory()
    };
    let b = ty_list_new(1, 1, n);
    if !src.is_empty() {
        // SAFETY: `ty_list_new(1, 1, n)` allocated `n` writable bytes at
        // `(*b).data`, distinct from `src`.
        unsafe {
            ptr::copy_nonoverlapping(src.as_ptr(), (*b).data, src.len());
            (*b).len = n;
        }
    }
    b
}

/// Allocates a new `bytes` holding the concatenation of `pieces`, whose total
/// byte length is `total`.
pub(crate) fn bytes_from_pieces<'a>(
    pieces: impl IntoIterator<Item = &'a [u8]>,
    total: usize,
) -> *mut TyList {
    let Some(n) = i64::try_from(total).ok() else {
        out_of_memory()
    };
    let b = ty_list_new(1, 1, n);
    if total > 0 {
        // SAFETY: `ty_list_new(1, 1, n)` allocated `total` writable bytes at
        // `(*b).data`, and the pieces come from a separate staging buffer.
        unsafe {
            let mut dst = (*b).data;
            let mut remaining = total;
            for piece in pieces {
                let take = piece.len().min(remaining);
                if take > 0 {
                    ptr::copy_nonoverlapping(piece.as_ptr(), dst, take);
                    dst = dst.add(take);
                    remaining -= take;
                }
            }
            debug_assert_eq!(remaining, 0);
            (*b).len = n;
        }
    }
    b
}

/// Byte offset of the first occurrence of `needle` in `haystack`, or `-1`.
///
/// An empty `needle` is found at offset `0` (RFC-0009 §4.4 #1).
pub fn bytes_find(haystack: &[u8], needle: &[u8]) -> i64 {
    if needle.is_empty() {
        return 0;
    }
    if needle.len() > haystack.len() {
        return -1;
    }
    let first = needle[0];
    if needle.len() == 1 {
        return haystack
            .iter()
            .position(|&b| b == first)
            .map_or(-1, |i| i as i64);
    }
    let last_start = haystack.len() - needle.len();
    let mut i = 0usize;
    while i <= last_start {
        let Some(rel) = haystack[i..=last_start].iter().position(|&b| b == first) else {
            return -1;
        };
        let pos = i + rel;
        if &haystack[pos..pos + needle.len()] == needle {
            return pos as i64;
        }
        i = pos + 1;
    }
    -1
}

/// Writes the ASCII `b"..."` representation of `data` (RFC-0009 §4.8 #2).
///
/// Printable ASCII bytes (`0x20..=0x7E`) other than `\` and `"` are written
/// verbatim; `\`, `"`, `\n`, `\t`, and `\r` take their short escapes; every
/// other byte (`0x00..=0x1F`, `0x7F`, `0x80..=0xFF`) is written `\xNN` in
/// lower-case hexadecimal.
pub fn write_bytes_repr(w: &mut impl Write, data: &[u8]) -> stdio::Result<()> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    w.write_all(b"b\"")?;
    let mut verbatim = 0usize;
    for (i, &b) in data.iter().enumerate() {
        let short: [u8; 2] = match b {
            b'\\' => *b"\\\\",
            b'"' => *b"\\\"",
            b'\n' => *b"\\n",
            b'\t' => *b"\\t",
            b'\r' => *b"\\r",
            0x20..=0x7E => continue,
            _ => {
                w.write_all(&data[verbatim..i])?;
                verbatim = i + 1;
                w.write_all(&[b'\\', b'x', HEX[(b >> 4) as usize], HEX[(b & 0xF) as usize]])?;
                continue;
            }
        };
        w.write_all(&data[verbatim..i])?;
        verbatim = i + 1;
        w.write_all(&short)?;
    }
    w.write_all(&data[verbatim..])?;
    w.write_all(b"\"")
}

/// Decodes the single Unicode scalar value in `text` (whose pre-computed code
/// point count is `char_len`), or returns the panic message when `char_len != 1`.
pub fn ord_checked(text: &[u8], char_len: i64) -> Result<i64, String> {
    if char_len != 1 {
        return Err(format!(
            "ord() expected a character, but string of length {char_len} found"
        ));
    }
    // SAFETY/INVARIANT: every Typhoon `str` holds valid UTF-8 with `char_len`
    // scalar values, so `from_utf8` and `.chars().next()` succeed.
    let c = std::str::from_utf8(text)
        .ok()
        .and_then(|s| s.chars().next())
        .ok_or_else(|| "ord() expected a character, but string of length 0 found".to_string())?;
    Ok(c as i64)
}

/// Validates that `n` is a Unicode scalar value (`0..=0x10FFFF`, excluding
/// `0xD800..=0xDFFF`).
pub fn chr_scalar(n: i64) -> Option<char> {
    u32::try_from(n).ok().and_then(char::from_u32)
}

// ---------------------------------------------------------------------------
// C-ABI entry points (RFC-0009 §4.11 #2)
// ---------------------------------------------------------------------------

/// Creates a new `bytes` holding a copy of `n` bytes at `src`.
///
/// # Safety
///
/// `src` must point to `n` readable bytes (or `n <= 0`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_bytes_from(src: *const u8, n: i64) -> *mut TyList {
    // SAFETY: Caller guarantees `src` is valid for `n.max(0)` bytes.
    let slice = unsafe { raw_bytes(src, n.max(0) as usize) };
    bytes_from_slice(slice)
}

/// Appends `n` bytes from `src` to `b`, growing `b` if needed.
///
/// `src` may alias `b`'s data block (e.g. `b.extend(b)`): `n` was read before
/// growth, the old data block remains live while `src` is in scope, and
/// `ptr::copy` handles in-place copies without growth.
///
/// # Safety
///
/// `b` must point at a well-formed `bytes` header and `src` at `n` readable
/// bytes (or `n <= 0`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_bytes_extend(b: *mut TyList, src: *const u8, n: i64) {
    let n = n.max(0);
    if n == 0 {
        return;
    }
    // SAFETY: Caller guarantees `b` is a valid `TyList` and `src` points to `n`
    // readable bytes (even if `ty_list_grow` replaces `(*b).data`, the old
    // GC-managed block stays live while `src` is live on the stack).
    unsafe {
        let old_len = (*b).len.max(0);
        let Some(needed) = old_len.checked_add(n) else {
            out_of_memory()
        };
        ty_list_grow(b, 1, 1, needed);
        let dst = (*b).data.add(old_len as usize);
        ptr::copy(src, dst, n as usize);
        (*b).len = needed;
    }
}

/// `b.find(x)`: byte offset of the first occurrence of `src[..n]` in `b`, or `-1`.
///
/// # Safety
///
/// `b` must point at a well-formed `bytes` header and `src` at `n` readable
/// bytes (or `n <= 0`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_bytes_find(b: *const TyList, src: *const u8, n: i64) -> i64 {
    // SAFETY: Caller guarantees `b` and `src[..n]` are valid.
    unsafe { bytes_find(bytes_slice(b), raw_bytes(src, n.max(0) as usize)) }
}

/// `b.startswith(x)`: `1` when `b` begins with `src[..n]`, else `0`.
///
/// # Safety
///
/// `b` must point at a well-formed `bytes` header and `src` at `n` readable
/// bytes (or `n <= 0`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_bytes_startswith(b: *const TyList, src: *const u8, n: i64) -> u8 {
    // SAFETY: Caller guarantees `b` and `src[..n]` are valid.
    unsafe { u8::from(bytes_slice(b).starts_with(raw_bytes(src, n.max(0) as usize))) }
}

/// `b.endswith(x)`: `1` when `b` ends with `src[..n]`, else `0`.
///
/// # Safety
///
/// `b` must point at a well-formed `bytes` header and `src` at `n` readable
/// bytes (or `n <= 0`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_bytes_endswith(b: *const TyList, src: *const u8, n: i64) -> u8 {
    // SAFETY: Caller guarantees `b` and `src[..n]` are valid.
    unsafe { u8::from(bytes_slice(b).ends_with(raw_bytes(src, n.max(0) as usize))) }
}

/// `a == c`: `1` when both `bytes` values have the same length and contents.
///
/// # Safety
///
/// Both arguments must point at well-formed `bytes` headers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_bytes_eq(a: *const TyList, c: *const TyList) -> u8 {
    // SAFETY: Caller guarantees `a` and `c` are well-formed `bytes` headers.
    unsafe { u8::from(bytes_slice(a) == bytes_slice(c)) }
}

/// `a + c`: a fresh `bytes` holding the bytes of `a` followed by those of `c`.
///
/// # Safety
///
/// Both arguments must point at well-formed `bytes` headers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_bytes_concat(a: *const TyList, c: *const TyList) -> *mut TyList {
    // SAFETY: Caller guarantees `a` and `c` are well-formed `bytes` headers.
    unsafe {
        let a_bytes = bytes_slice(a);
        let c_bytes = bytes_slice(c);
        let Some(total) = a_bytes.len().checked_add(c_bytes.len()) else {
            out_of_memory()
        };
        bytes_from_pieces([a_bytes, c_bytes], total)
    }
}

/// `b[start:stop]`: a fresh `bytes` holding a copy of the clamped byte range.
///
/// # Safety
///
/// `b` must point at a well-formed `bytes` header.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_bytes_slice(b: *const TyList, start: i64, stop: i64) -> *mut TyList {
    // SAFETY: Caller guarantees `b` is a well-formed `bytes` header.
    unsafe {
        let src = bytes_slice(b);
        let n = src.len() as i64;
        let a = clamp_bound(start, n);
        let c = clamp_bound(stop, n);
        if a >= c {
            return ty_list_new(1, 1, 0);
        }
        bytes_from_slice(&src[a as usize..c as usize])
    }
}

/// `b.decode()`: writes the validated `str` to `*out` and returns null, or
/// returns the static error `str` `"invalid UTF-8"` without allocating.
///
/// # Safety
///
/// `b` must point at a well-formed `bytes` header and `out` at a writable
/// pointer slot.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_bytes_decode(b: *const TyList, out_slot: *mut *mut u8) -> *const u8 {
    // SAFETY: Caller guarantees `b` is a well-formed `bytes` header and
    // `out_slot` is a writable pointer slot.
    let src = unsafe { bytes_slice(b) };
    match str_from_utf8(src) {
        Some(s) => {
            // SAFETY: Caller guarantees `out_slot` points to a writable pointer
            // slot (an entry-block `alloca ptr` natively, or the module's
            // parse scratch cell on wasm).
            unsafe { out_slot.write_unaligned(s) };
            ptr::null()
        }
        None => &raw const INVALID_UTF8 as *const u8,
    }
}

/// `b.decode_lossy()`: decodes `b` into a `str`, replacing each maximal invalid
/// UTF-8 subsequence with U+FFFD.
///
/// # Safety
///
/// `b` must point at a well-formed `bytes` header.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_bytes_decode_lossy(b: *const TyList) -> *mut u8 {
    // SAFETY: Caller guarantees `b` is a well-formed `bytes` header.
    str_from_utf8_lossy(unsafe { bytes_slice(b) })
}

/// Prints a `bytes` value in its ASCII `b"..."` form to the current output sink.
///
/// # Safety
///
/// `b` must point at a well-formed `bytes` header.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_print_bytes(b: *const TyList) {
    // SAFETY: Caller guarantees `b` is a well-formed `bytes` header.
    let data = unsafe { bytes_slice(b) };
    let _ = write_bytes_repr(&mut *out(), data);
}

/// `ord(s)` for a non-literal `str` argument (RFC-0009 §4.6 #1).
///
/// # Safety
///
/// `s` must point at a well-formed string header.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_ord(s: *const u8) -> i64 {
    // SAFETY: Caller guarantees `s` is a well-formed string header.
    let (data, char_len) = unsafe { (str_bytes(s), str_char_len(s)) };
    match ord_checked(data, char_len) {
        Ok(code) => code,
        // SAFETY: `msg` is a live `String` of `msg.len()` valid UTF-8 bytes
        // for the duration of the non-returning `ty_panic` call.
        Err(msg) => unsafe { ty_panic(msg.as_ptr(), msg.len()) },
    }
}

/// `chr(n)` (RFC-0009 §4.6 #2): returns a static one-byte ASCII string for
/// `0 <= n < 128`, or allocates a one-character UTF-8 `str`; panics otherwise.
#[unsafe(no_mangle)]
pub extern "C" fn ty_chr(n: i64) -> *const u8 {
    let Some(c) = chr_scalar(n) else {
        let msg = b"chr() arg is not a Unicode scalar value";
        // SAFETY: `msg` is a static byte slice of `msg.len()` readable bytes.
        unsafe { ty_panic(msg.as_ptr(), msg.len()) }
    };
    if (c as u32) < 128 {
        return ascii_str_value(c as u8);
    }
    let mut buf = [0u8; 4];
    let encoded = c.encode_utf8(&mut buf);
    str_new_with_char_len(encoded.as_bytes(), 1) as *const u8
}

#[cfg(test)]
#[path = "bytes_tests.rs"]
mod tests;
