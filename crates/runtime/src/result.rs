//! The runtime half of `Result<T, E>` (RFC-0004): `int.parse` /
//! `float.parse` (§4.6 #3) and the `error:` exit of a `main` that returned an
//! `Err` (§4.7 #6).
//!
//! Neither parse entry point allocates. The number is written to a cell the
//! caller owns — an entry-block `alloca` natively, an 8-byte scratch cell in
//! linear memory on wasm — and a failure returns one of the static error
//! strings below, laid out exactly like a heap `str`, as the one-byte strings
//! of `ty_str_char_at` are.

use crate::{STR_HEADER, str_bytes};

/// Exit code of a `main` that returned an `Err`, distinct from a panic's 101.
pub const MAIN_ERROR_EXIT_CODE: i32 = 1;

/// A static ASCII error message, laid out like a heap `str`: `byte_len`,
/// `char_len`, then the bytes.
#[repr(C, align(8))]
struct StaticStr<const N: usize> {
    byte_len: i64,
    char_len: i64,
    bytes: [u8; N],
}

/// The static `str` holding the ASCII `text`.
const fn static_str<const N: usize>(text: &[u8; N]) -> StaticStr<N> {
    StaticStr {
        byte_len: N as i64,
        char_len: N as i64,
        bytes: *text,
    }
}

// The payload has to sit right after the header, where generated code and
// `str_bytes` read it.
const _: () = {
    let probe = static_str(b"x");
    assert!(probe.byte_len == 1 && probe.char_len == 1 && probe.bytes[0] == b'x');
    assert!(std::mem::offset_of!(StaticStr<1>, bytes) == STR_HEADER);
};

static EMPTY_STRING: StaticStr<12> = static_str(b"empty string");
static INVALID_DIGIT: StaticStr<13> = static_str(b"invalid digit");
static OUT_OF_RANGE: StaticStr<12> = static_str(b"out of range");
static INVALID_FLOAT: StaticStr<21> = static_str(b"invalid float literal");

/// Why a string is not a number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseError {
    /// `""`.
    Empty,
    /// Not `sign? digit+`, checked before the range.
    InvalidDigit,
    /// A well-formed integer outside `[-2**63, 2**63 - 1]`.
    OutOfRange,
    /// Not a float literal.
    InvalidFloat,
}

impl ParseError {
    /// The static `str` value carrying the message.
    pub fn as_str(self) -> *const u8 {
        match self {
            ParseError::Empty => &raw const EMPTY_STRING as *const u8,
            ParseError::InvalidDigit => &raw const INVALID_DIGIT as *const u8,
            ParseError::OutOfRange => &raw const OUT_OF_RANGE as *const u8,
            ParseError::InvalidFloat => &raw const INVALID_FLOAT as *const u8,
        }
    }
}

/// Splits an optional leading `+` or `-` off `text`, returning whether it
/// was `-`.
fn split_sign(text: &[u8]) -> (bool, &[u8]) {
    match text.split_first() {
        Some((b'-', rest)) => (true, rest),
        Some((b'+', rest)) => (false, rest),
        _ => (false, text),
    }
}

/// The number of leading ASCII digits of `text`, and the rest.
fn split_digits(text: &[u8]) -> (usize, &[u8]) {
    let count = text.iter().take_while(|b| b.is_ascii_digit()).count();
    (count, text.get(count..).unwrap_or_default())
}

/// `int.parse`: exactly `sign? digit+`, with no whitespace, `_` or radix
/// prefix. The grammar is checked before the range, so an overlong number
/// with trailing junk is an invalid digit rather than out of range.
pub fn parse_int(text: &[u8]) -> Result<i64, ParseError> {
    if text.is_empty() {
        return Err(ParseError::Empty);
    }
    let (negative, digits) = split_sign(text);
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return Err(ParseError::InvalidDigit);
    }
    // Accumulating towards the sign reaches `-2**63`, whose magnitude does
    // not fit in an `i64`.
    let mut value: i64 = 0;
    for digit in digits.iter().map(|d| i64::from(d - b'0')) {
        let shifted = value.checked_mul(10);
        let next = match shifted {
            Some(v) if negative => v.checked_sub(digit),
            Some(v) => v.checked_add(digit),
            None => None,
        };
        value = next.ok_or(ParseError::OutOfRange)?;
    }
    Ok(value)
}

/// Whether `body` (sign already removed) is
/// `(digit+ ('.' digit*)? | '.' digit+) (('e' | 'E') sign? digit+)?`.
fn is_decimal_literal(body: &[u8]) -> bool {
    let (whole, rest) = split_digits(body);
    let (fraction, rest) = match rest.split_first() {
        Some((b'.', after)) => split_digits(after),
        _ => (0, rest),
    };
    if whole + fraction == 0 {
        return false;
    }
    match rest.split_first() {
        None => true,
        Some((b'e' | b'E', exponent)) => {
            let (_, exponent) = split_sign(exponent);
            let (digits, rest) = split_digits(exponent);
            digits > 0 && rest.is_empty()
        }
        Some(_) => false,
    }
}

/// `float.parse`: a decimal literal, or `inf` / `infinity` / `nan` in any
/// case, each with an optional sign. The result is correctly rounded;
/// magnitudes beyond `float` range become `inf` or `0.0`, keeping the sign.
pub fn parse_float(text: &[u8]) -> Result<f64, ParseError> {
    if text.is_empty() {
        return Err(ParseError::Empty);
    }
    let (negative, body) = split_sign(text);
    let magnitude = if body.eq_ignore_ascii_case(b"inf") || body.eq_ignore_ascii_case(b"infinity") {
        f64::INFINITY
    } else if body.eq_ignore_ascii_case(b"nan") {
        // Printed as `nan` whatever its sign, so there is no `-nan`.
        return Ok(f64::NAN);
    } else if is_decimal_literal(body) {
        // The grammar above is a subset of what `f64::from_str` accepts, and
        // its result is correctly rounded (round half to even).
        std::str::from_utf8(body)
            .ok()
            .and_then(|s| s.parse::<f64>().ok())
            .ok_or(ParseError::InvalidFloat)?
    } else {
        return Err(ParseError::InvalidFloat);
    };
    Ok(if negative { -magnitude } else { magnitude })
}

/// `int.parse(s)`: writes the number to `*out` and returns null, or returns
/// a static error `str` and leaves `*out` untouched.
///
/// # Safety
///
/// `s` must point at a well-formed string header and `out` at 8 writable
/// bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_int_parse(s: *const u8, out: *mut i64) -> *const u8 {
    // SAFETY: `s` points at a well-formed string header (caller), so
    // `str_bytes` reads its `byte_len` initialised payload bytes. `parse_int`
    // allocates nothing, so no collection can run while it borrows them.
    match parse_int(unsafe { str_bytes(s) }) {
        Ok(value) => {
            // SAFETY: `out` points at 8 writable bytes (caller): an entry-block
            // `alloca` natively, the `.parse` scratch cell on wasm.
            // `write_unaligned` needs no alignment, and the only reference made
            // here, to `s`'s payload, ended with `parse_int`.
            unsafe { out.write_unaligned(value) };
            std::ptr::null()
        }
        Err(error) => error.as_str(),
    }
}

/// `float.parse(s)`: writes the number to `*out` and returns null, or
/// returns a static error `str` and leaves `*out` untouched.
///
/// # Safety
///
/// `s` must point at a well-formed string header and `out` at 8 writable
/// bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_float_parse(s: *const u8, out: *mut f64) -> *const u8 {
    // SAFETY: as in `ty_int_parse`: `s` is a well-formed string (caller), and
    // `parse_float` allocates nothing while it borrows the payload.
    match parse_float(unsafe { str_bytes(s) }) {
        Ok(value) => {
            // SAFETY: as in `ty_int_parse`: `out` points at 8 writable bytes
            // (caller), written unaligned, and no borrow of `s` is live.
            unsafe { out.write_unaligned(value) };
            std::ptr::null()
        }
        Err(error) => error.as_str(),
    }
}

/// Renders the report of a `main` that returned `Err(e)`: `error: <msg>\n`,
/// `msg` being `repr(e)`.
pub fn write_main_error(w: &mut impl std::io::Write, msg: &[u8]) -> std::io::Result<()> {
    w.write_all(b"error: ")?;
    w.write_all(msg)?;
    w.write_all(b"\n")
}

/// Flushes stdout, writes `error: <msg>` to stderr and exits with code 1.
///
/// # Safety
///
/// `msg_ptr` must point to `msg_len` readable bytes.
#[cfg(not(target_arch = "wasm32"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_main_error(msg_ptr: *const u8, msg_len: usize) -> ! {
    crate::flush_out();
    // SAFETY: `msg_ptr` points to `msg_len` readable bytes (caller): the
    // payload of the `repr(e)` string the entry point just built. Nothing below
    // allocates from the collector, so no collection can run while `msg`
    // borrows those bytes.
    let msg = unsafe { crate::bytes(msg_ptr, msg_len) };
    crate::stdout::write_stderr_raw(b"error: ");
    crate::stdout::write_stderr_raw(msg);
    crate::stdout::write_stderr_raw(b"\n");
    crate::ty_rt_exit(MAIN_ERROR_EXIT_CODE)
}

/// Flushes stdout, writes `error: <msg>` to the host's stderr and reports
/// exit code 1 through `host_exit`, then traps.
///
/// Like `ty_panic`, the message goes straight to the host in three writes,
/// so the report allocates nothing.
///
/// # Safety
///
/// `msg_ptr` must point to `msg_len` readable bytes.
#[cfg(target_arch = "wasm32")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_main_error(msg_ptr: *const u8, msg_len: usize) -> ! {
    crate::flush_out();
    // SAFETY: `host_write` only reads the `len` bytes of this module's memory
    // it is given, copying them before it returns: the 7 bytes of `b"error: "`,
    // the `msg_len` readable bytes at `msg_ptr` (caller; skipped when empty, as
    // in `ty_panic`), and the 1 byte of `b"\n"`.
    unsafe {
        crate::host_write(2, b"error: ".as_ptr(), 7);
        if msg_len > 0 {
            crate::host_write(2, msg_ptr, msg_len);
        }
        crate::host_write(2, b"\n".as_ptr(), 1);
    }
    crate::process::set_exit_reason(crate::process::EXIT_REASON_MAIN_ERROR);
    crate::ty_rt_exit(MAIN_ERROR_EXIT_CODE)
}

#[cfg(test)]
mod tests;
