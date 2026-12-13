//! Unified `str` construction and UTF-8 validation (DESIGN §4.6, RFC-0006 §4.6).
//!
//! Every `str` allocated at runtime flows through [`str_from_valid_pieces`]
//! (or [`str_alloc_mapped`] for in-place byte transforms): one `ty_alloc_atomic`
//! allocation, one `{ byte_len, char_len }` header write, and one copy of the
//! payload bytes. External byte inputs — contiguous slices, multi-chunk I/O
//! staging buffers, and lossily decoded arguments/C strings — enter through
//! [`str_from_utf8_pieces`], which validates UTF-8 and counts code points in a
//! single pass before delegating to [`str_from_valid_pieces`].

use std::ptr;
use std::str::Utf8Chunks;

use crate::{
    STR_CHAR_LEN_OFFSET, STR_HEADER, TyList, out_of_memory, str_bytes, str_char_len,
    ty_alloc_atomic,
};

/// The bytes a `str` with `byte_len` payload bytes takes with its header, or
/// `None` when that overflows `usize`.
pub(crate) const fn str_size(byte_len: usize) -> Option<usize> {
    STR_HEADER.checked_add(byte_len)
}

/// Allocates an uninitialised string of `byte_len` bytes whose header already
/// records `char_len` code points, and returns the header pointer.
///
/// A length whose header and payload overflow `usize` aborts via
/// [`out_of_memory`], like any other unsatisfiable allocation.
///
/// # Safety
///
/// The caller must initialise all `byte_len` payload bytes before exposing the
/// returned pointer, and `char_len` must be the exact code point count of those
/// bytes.
unsafe fn str_alloc(byte_len: usize, char_len: i64) -> *mut u8 {
    let Some(size) = str_size(byte_len) else {
        out_of_memory()
    };
    let p = ty_alloc_atomic(size);
    // SAFETY: `ty_alloc_atomic(size)` returns a non-null writable block of at
    // least `STR_HEADER + byte_len` bytes; both header writes stay inside the
    // 16-byte header (`STR_CHAR_LEN_OFFSET == 8`).
    unsafe {
        ptr::write_unaligned(p as *mut i64, byte_len as i64);
        ptr::write_unaligned(p.add(STR_CHAR_LEN_OFFSET) as *mut i64, char_len);
    }
    p
}

/// Allocates one `ty_alloc_atomic` string block of `byte_len` bytes and copies
/// `pieces` sequentially into its payload in a single pass.
///
/// # Safety
///
/// `pieces` must yield valid UTF-8 whose concatenated byte length is **exactly**
/// `byte_len` and whose Unicode scalar value count is `char_len`. Passing a
/// `byte_len` larger than the yielded bytes leaves uninitialised payload bytes
/// in the returned `str`.
pub(crate) unsafe fn str_from_valid_pieces<'a>(
    pieces: impl IntoIterator<Item = &'a [u8]>,
    byte_len: usize,
    char_len: i64,
) -> *mut u8 {
    // SAFETY: `str_alloc` allocates `STR_HEADER + byte_len` writable bytes;
    // the caller guarantees the pieces sum to exactly `byte_len` valid UTF-8
    // bytes with `char_len` code points, so the loop initialises all `byte_len`
    // payload bytes without exceeding the allocation and `pieces` cannot alias
    // the fresh block.
    unsafe {
        let p = str_alloc(byte_len, char_len);
        let mut dst = p.add(STR_HEADER);
        let mut remaining = byte_len;
        for piece in pieces {
            let n = piece.len();
            debug_assert!(n <= remaining, "piece bytes exceeded declared byte_len");
            let take = n.min(remaining);
            if take > 0 {
                ptr::copy_nonoverlapping(piece.as_ptr(), dst, take);
                dst = dst.add(take);
                remaining -= take;
            }
        }
        debug_assert_eq!(remaining, 0, "piece bytes fell short of declared byte_len");
        p
    }
}

/// Allocates a string of `src.len()` bytes with `char_len` code points and
/// fills its payload by mapping each byte of `src` through `map`.
///
/// `map` must preserve UTF-8 validity and code point count (e.g. ASCII case
/// mappings that leave bytes `>= 0x80` untouched).
pub(crate) fn str_alloc_mapped(src: &[u8], char_len: i64, map: fn(&u8) -> u8) -> *mut u8 {
    // SAFETY: `str_alloc` returns `STR_HEADER + src.len()` writable bytes in a
    // fresh block distinct from `src`; every payload byte is initialised below.
    unsafe {
        let out = str_alloc(src.len(), char_len);
        let dst = std::slice::from_raw_parts_mut(out.add(STR_HEADER), src.len());
        for (d, b) in dst.iter_mut().zip(src) {
            *d = map(b);
        }
        out
    }
}

/// Concatenates two valid `str` values directly through [`str_from_valid_pieces`].
///
/// # Safety
///
/// `a` and `b` must point at well-formed string headers.
pub(crate) unsafe fn str_concat_direct(a: *const u8, b: *const u8) -> *mut u8 {
    // SAFETY: caller guarantees `a` and `b` are well-formed strings.
    let (a_bytes, b_bytes, char_len) = unsafe {
        (
            str_bytes(a),
            str_bytes(b),
            str_char_len(a) + str_char_len(b),
        )
    };
    let Some(byte_len) = a_bytes.len().checked_add(b_bytes.len()) else {
        out_of_memory()
    };
    // SAFETY: `a_bytes` and `b_bytes` come from valid strings, their lengths
    // sum to `byte_len`, and their code point counts sum to `char_len`.
    unsafe { str_from_valid_pieces([a_bytes, b_bytes], byte_len, char_len) }
}

/// Zero-allocation piece iterator for `sep.join(parts)`: yields `parts[0]`,
/// `sep`, `parts[1]`, `sep`, ..., skipping empty separators.
struct JoinPieces<'a> {
    sep: &'a [u8],
    parts: &'a [*const u8],
    index: usize,
    emit_sep: bool,
}

impl<'a> JoinPieces<'a> {
    fn new(sep: &'a [u8], parts: &'a [*const u8]) -> Self {
        Self {
            sep,
            parts,
            index: 0,
            emit_sep: false,
        }
    }
}

impl<'a> Iterator for JoinPieces<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<Self::Item> {
        if self.index >= self.parts.len() {
            return None;
        }
        if self.emit_sep {
            self.emit_sep = false;
            return Some(self.sep);
        }
        let part = self.parts[self.index];
        self.index += 1;
        if !self.sep.is_empty() && self.index < self.parts.len() {
            self.emit_sep = true;
        }
        // SAFETY: `JoinPieces` is constructed only in `str_join_direct`, where
        // every element of `parts` is a well-formed string header valid for `'a`.
        Some(unsafe { str_bytes(part) })
    }
}

/// Joins `parts` with `sep` in one GC allocation and one copy, with no
/// intermediate heap buffers.
///
/// # Safety
///
/// `sep` must point at a well-formed string header and `parts` at a well-formed
/// [`TyList`] whose elements are pointers to well-formed string headers.
pub(crate) unsafe fn str_join_direct(sep: *const u8, parts: *const TyList) -> *mut u8 {
    // SAFETY: caller guarantees `sep` is a well-formed string and `parts` is a
    // well-formed `TyList` of `count` initialised string pointers.
    let (sep_bytes, sep_chars, elems) = unsafe {
        let count = (*parts).len.max(0) as usize;
        let data = (*parts).data as *const *const u8;
        let elems = if count == 0 || data.is_null() {
            &[]
        } else {
            std::slice::from_raw_parts(data, count)
        };
        (str_bytes(sep), str_char_len(sep), elems)
    };
    if elems.is_empty() {
        // SAFETY: empty piece list has 0 bytes and 0 code points.
        return unsafe { str_from_valid_pieces([], 0, 0) };
    }
    let sep_count = elems.len() - 1;
    let Some(mut byte_len) = sep_bytes.len().checked_mul(sep_count) else {
        out_of_memory()
    };
    // Valid UTF-8 has `0 <= char_len <= byte_len`; use checked arithmetic on
    // both sums so `char_len` and `byte_len` handle overflow identically.
    let Some(sep_count_i64) = i64::try_from(sep_count).ok() else {
        out_of_memory()
    };
    let Some(mut char_len) = sep_chars.checked_mul(sep_count_i64) else {
        out_of_memory()
    };
    for &part in elems {
        // SAFETY: every element of `elems` is a well-formed string header.
        let (pb, pc) = unsafe { (str_bytes(part), str_char_len(part)) };
        let Some(next_len) = byte_len.checked_add(pb.len()) else {
            out_of_memory()
        };
        let Some(next_chars) = char_len.checked_add(pc) else {
            out_of_memory()
        };
        byte_len = next_len;
        char_len = next_chars;
    }
    // SAFETY: `JoinPieces` yields every element of `elems` interleaved with
    // `sep_count` copies of `sep_bytes` (omitting empty separators, which add
    // 0 bytes), so the yielded valid UTF-8 pieces sum to `byte_len` and
    // `char_len`.
    unsafe { str_from_valid_pieces(JoinPieces::new(sep_bytes, elems), byte_len, char_len) }
}

// ---------------------------------------------------------------------------
// Validating string construction (RFC-0006 §4.6)
// ---------------------------------------------------------------------------

/// Validates `bytes` as UTF-8 and counts its Unicode scalar values in a single
/// pass, returning `None` if any byte sequence is malformed (RFC 3629).
pub(crate) fn validate_utf8_and_count(bytes: &[u8]) -> Option<i64> {
    let mut i = 0usize;
    let mut chars = 0i64;
    let len = bytes.len();

    while i < len {
        // Fast path: 8 ASCII bytes at a time.
        if i + 8 <= len {
            let chunk: [u8; 8] = [
                bytes[i],
                bytes[i + 1],
                bytes[i + 2],
                bytes[i + 3],
                bytes[i + 4],
                bytes[i + 5],
                bytes[i + 6],
                bytes[i + 7],
            ];
            if (u64::from_ne_bytes(chunk) & 0x8080_8080_8080_8080) == 0 {
                i += 8;
                chars += 8;
                continue;
            }
        }

        let b0 = bytes[i];
        if b0 < 0x80 {
            i += 1;
            chars += 1;
            continue;
        }
        i += utf8_multibyte_step(bytes, i, b0)?;
        chars += 1;
    }

    Some(chars)
}

/// Validates one non-ASCII UTF-8 sequence starting at `bytes[i]` (`b0 >= 0x80`)
/// and returns its byte width (2..=4), or `None` if malformed.
#[inline]
fn utf8_multibyte_step(bytes: &[u8], i: usize, b0: u8) -> Option<usize> {
    let len = bytes.len();
    match b0 {
        0xC2..=0xDF => (i + 1 < len && is_cont(bytes[i + 1])).then_some(2),
        0xE0 => (i + 2 < len && (0xA0..=0xBF).contains(&bytes[i + 1]) && is_cont(bytes[i + 2]))
            .then_some(3),
        0xE1..=0xEC | 0xEE..=0xEF => {
            (i + 2 < len && is_cont(bytes[i + 1]) && is_cont(bytes[i + 2])).then_some(3)
        }
        // Rejects UTF-16 surrogates U+D800..=U+DFFF.
        0xED => (i + 2 < len && (0x80..=0x9F).contains(&bytes[i + 1]) && is_cont(bytes[i + 2]))
            .then_some(3),
        0xF0 => (i + 3 < len
            && (0x90..=0xBF).contains(&bytes[i + 1])
            && is_cont(bytes[i + 2])
            && is_cont(bytes[i + 3]))
        .then_some(4),
        0xF1..=0xF3 => {
            (i + 3 < len && is_cont(bytes[i + 1]) && is_cont(bytes[i + 2]) && is_cont(bytes[i + 3]))
                .then_some(4)
        }
        // Rejects code points above U+10FFFF.
        0xF4 => (i + 3 < len
            && (0x80..=0x8F).contains(&bytes[i + 1])
            && is_cont(bytes[i + 2])
            && is_cont(bytes[i + 3]))
        .then_some(4),
        _ => None,
    }
}

#[inline]
fn is_cont(b: u8) -> bool {
    (b & 0xC0) == 0x80
}

/// The length of the character that `b` starts, or 0 when no character starts
/// with `b`.
fn utf8_width(b: u8) -> usize {
    match b {
        0x00..=0x7F => 1,
        0xC2..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF4 => 4,
        _ => 0,
    }
}

/// How many bytes at the end of `bytes` start a character that `bytes` cuts
/// off: a lead byte followed by fewer continuation bytes than it needs (1 to
/// 3), or 0. Malformed endings count as 0 and are left to the validator.
fn incomplete_tail(bytes: &[u8]) -> usize {
    for back in 1..=bytes.len().min(3) {
        let b = bytes[bytes.len() - back];
        if !is_cont(b) {
            return if utf8_width(b) > back { back } else { 0 };
        }
    }
    0
}

/// Validates and counts `(byte_len, char_len)` over the concatenation of
/// `pieces` in one pass, carrying characters cut across piece boundaries.
fn validate_and_count_pieces<'a>(
    pieces: impl IntoIterator<Item = &'a [u8]>,
) -> Option<(usize, i64)> {
    let mut byte_len = 0usize;
    let mut chars = 0i64;
    let mut carry = [0u8; 4];
    let mut carried = 0usize;
    for piece in pieces {
        let Some(next_len) = byte_len.checked_add(piece.len()) else {
            out_of_memory()
        };
        byte_len = next_len;
        let mut rest = piece;
        if carried > 0 {
            let width = utf8_width(carry[0]);
            let take = (width - carried).min(rest.len());
            carry[carried..carried + take].copy_from_slice(&rest[..take]);
            carried += take;
            rest = &rest[take..];
            if carried < width {
                continue;
            }
            chars += validate_utf8_and_count(&carry[..width])?;
        }
        let cut = incomplete_tail(rest);
        let (whole, tail) = rest.split_at(rest.len() - cut);
        chars += validate_utf8_and_count(whole)?;
        carry[..cut].copy_from_slice(tail);
        carried = cut;
    }
    (carried == 0).then_some((byte_len, chars))
}

/// [`validate_utf8_and_count`] over the concatenation of `pieces`, without
/// joining them (RFC-0006 §4.6 #1).
#[cfg(test)]
pub(crate) fn validate_pieces<'a>(pieces: impl IntoIterator<Item = &'a [u8]>) -> Option<i64> {
    validate_and_count_pieces(pieces).map(|(_, chars)| chars)
}

/// The single validating string constructor for chunked byte views
/// (RFC-0006 §4.6 #1): validates UTF-8 and counts code points in one pass,
/// then copies once into a fresh `ty_alloc_atomic` string block.
///
/// Contiguous inputs pass a one-element view `[bytes]`; multi-chunk I/O
/// buffers pass their chunk iterator; lossy decoding passes [`LossyPieces`].
pub(crate) fn str_from_utf8_pieces<'a, I>(pieces: I) -> Option<*mut u8>
where
    I: IntoIterator<Item = &'a [u8]> + Clone,
{
    let (byte_len, char_len) = validate_and_count_pieces(pieces.clone())?;
    // SAFETY: `validate_and_count_pieces` just verified that `pieces` (cloned
    // from the same deterministic iterator) is valid UTF-8 of exact length
    // `byte_len` with `char_len` code points.
    Some(unsafe { str_from_valid_pieces(pieces, byte_len, char_len) })
}

/// Contiguous single-piece convenience wrapper over [`str_from_utf8_pieces`].
pub(crate) fn str_from_utf8(bytes: &[u8]) -> Option<*mut u8> {
    str_from_utf8_pieces([bytes])
}

const REPLACEMENT_UTF8: &[u8] = "\u{FFFD}".as_bytes();

/// Zero-allocation piece view of lossily decoded UTF-8 bytes: yields each
/// valid slice followed by U+FFFD for each maximal invalid subsequence.
#[derive(Clone)]
struct LossyPieces<'a> {
    chunks: Utf8Chunks<'a>,
    pending_replacement: bool,
}

impl<'a> LossyPieces<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            chunks: bytes.utf8_chunks(),
            pending_replacement: false,
        }
    }
}

impl<'a> Iterator for LossyPieces<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<Self::Item> {
        if self.pending_replacement {
            self.pending_replacement = false;
            return Some(REPLACEMENT_UTF8);
        }
        for chunk in self.chunks.by_ref() {
            let valid = chunk.valid().as_bytes();
            let has_invalid = !chunk.invalid().is_empty();
            if !valid.is_empty() {
                self.pending_replacement = has_invalid;
                return Some(valid);
            }
            if has_invalid {
                return Some(REPLACEMENT_UTF8);
            }
        }
        None
    }
}

/// Decodes `bytes` into a valid Typhoon `str`, replacing each maximal invalid
/// UTF-8 subsequence with U+FFFD through [`str_from_utf8_pieces`] with no
/// intermediate `String` allocation (RFC-0006 §4.2 #3, §4.6 #2).
pub(crate) fn str_from_utf8_lossy(bytes: &[u8]) -> *mut u8 {
    if let Some(s) = str_from_utf8_pieces([bytes]) {
        return s;
    }
    // Every piece yielded by `LossyPieces` is valid UTF-8 (a valid prefix or
    // U+FFFD), so `str_from_utf8_pieces` always returns `Some`; the fallback
    // avoids panicking without unwrapping.
    str_from_utf8_pieces(LossyPieces::new(bytes)).unwrap_or_else(|| {
        // SAFETY: empty piece list has 0 bytes and 0 code points.
        unsafe { str_from_valid_pieces([], 0, 0) }
    })
}

#[cfg(test)]
#[path = "str_build_tests.rs"]
mod tests;
