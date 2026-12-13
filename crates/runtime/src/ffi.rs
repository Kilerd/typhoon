//! C FFI runtime helpers for the native target (RFC-0007 §4.3, §4.7, §4.12).
//!
//! * [`ty_ffi_str_to_c`] / [`ty_ffi_str_opt_to_c`]: copy a Typhoon `str` into a
//!   fresh NUL-terminated pointer-free GC block, panicking if the string
//!   contains a NUL byte (§4.3 #6).
//! * [`ty_ffi_c_to_str`] / [`ty_ffi_c_to_str_opt`]: read a C `const char *` up
//!   to its NUL terminator and construct a new Typhoon `str` through the
//!   runtime's validating/lossy UTF-8 constructor (§4.3 #7).
//! * [`ty_ffi_keep_alive`]: opaque barrier called after result conversion so
//!   argument copies stay live through the call and result conversion (§4.7 #3,
//!   §4.12 #1).

use std::ffi::{CStr, c_char};
use std::ptr;
use std::slice;

use crate::str_build::str_from_utf8_lossy;
use crate::{str_bytes, ty_alloc_atomic, ty_panic};

/// Copies `bytes` into a fresh NUL-terminated pointer-free block, returning
/// `None` if `bytes` contains an interior NUL byte.
pub(crate) fn copy_str_to_c_bytes(bytes: &[u8]) -> Option<*mut u8> {
    if bytes.contains(&0) {
        return None;
    }
    let out = ty_alloc_atomic(bytes.len() + 1);
    // SAFETY: `ty_alloc_atomic` never returns null and allocates `bytes.len() + 1`
    // writable bytes; `bytes` does not overlap the fresh allocation.
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), out, bytes.len());
        *out.add(bytes.len()) = 0;
    }
    Some(out)
}

/// Decodes a UTF-8 display name `(ptr, len)` emitted by codegen.
///
/// # Safety
/// `ptr` must point to `len` readable UTF-8 bytes.
unsafe fn display_name<'a>(ptr: *const u8, len: usize) -> &'a str {
    if len == 0 {
        return "";
    }
    // SAFETY: caller guarantees `(ptr, len)` is a valid byte slice of a static
    // codegen global.
    let bytes = unsafe { slice::from_raw_parts(ptr, len) };
    std::str::from_utf8(bytes).unwrap_or("")
}

/// Panics with a formatted runtime message via [`ty_panic`].
fn panic_formatted(msg: &str) -> ! {
    // SAFETY: `msg` is a valid readable slice for the duration of `ty_panic`.
    unsafe { ty_panic(msg.as_ptr(), msg.len()) }
}

/// Copies a non-null Typhoon `str` into a fresh NUL-terminated pointer-free GC
/// block for a `c_str` argument (RFC-0007 §4.3 #6).
///
/// Panics if the string contains a NUL byte, before the C function is called.
///
/// # Safety
/// `s` must be a valid Typhoon `str` pointer; `(fn_name, fn_name_len)` must
/// point to valid UTF-8 bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_ffi_str_to_c(
    s: *const u8,
    fn_name: *const u8,
    fn_name_len: usize,
) -> *mut u8 {
    // SAFETY: caller guarantees `s` is a valid Typhoon `str` pointer.
    let bytes = unsafe { str_bytes(s) };
    match copy_str_to_c_bytes(bytes) {
        Some(buf) => buf,
        None => {
            // SAFETY: caller guarantees `(fn_name, fn_name_len)` is valid UTF-8.
            let name = unsafe { display_name(fn_name, fn_name_len) };
            panic_formatted(&format!(
                "string passed to C function {name} contains a NUL byte"
            ));
        }
    }
}

/// Copies a nullable Typhoon `str | None` for a `c_str | None` argument:
/// `None` (null) becomes `NULL`, otherwise delegates to [`ty_ffi_str_to_c`].
///
/// # Safety
/// `s` must be null or a valid Typhoon `str` pointer; `(fn_name, fn_name_len)`
/// must point to valid UTF-8 bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_ffi_str_opt_to_c(
    s: *const u8,
    fn_name: *const u8,
    fn_name_len: usize,
) -> *mut u8 {
    if s.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `s` is non-null and caller guarantees it is a valid Typhoon `str`.
    unsafe { ty_ffi_str_to_c(s, fn_name, fn_name_len) }
}

/// Converts a non-NULL C `const char *` result to a new Typhoon `str`,
/// replacing invalid UTF-8 with U+FFFD (RFC-0007 §4.3 #7).
///
/// Panics if `p` is NULL.
///
/// # Safety
/// `p` must be null or a valid NUL-terminated C string; `(fn_name, fn_name_len)`
/// must point to valid UTF-8 bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_ffi_c_to_str(
    p: *const u8,
    fn_name: *const u8,
    fn_name_len: usize,
) -> *mut u8 {
    if p.is_null() {
        // SAFETY: caller guarantees `(fn_name, fn_name_len)` is valid UTF-8.
        let name = unsafe { display_name(fn_name, fn_name_len) };
        panic_formatted(&format!("C function {name} returned NULL"));
    }
    // SAFETY: `p` is non-null and caller guarantees a NUL-terminated C string.
    let bytes = unsafe { CStr::from_ptr(p.cast::<c_char>()).to_bytes() };
    str_from_utf8_lossy(bytes)
}

/// Converts a nullable C `const char *` result to a Typhoon `str | None`
/// (RFC-0007 §4.3 #7): NULL becomes `None` (null), otherwise copies and decodes
/// lossily to U+FFFD.
///
/// # Safety
/// `p` must be null or a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_ffi_c_to_str_opt(p: *const u8) -> *mut u8 {
    if p.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `p` is non-null and caller guarantees a NUL-terminated C string.
    let bytes = unsafe { CStr::from_ptr(p.cast::<c_char>()).to_bytes() };
    str_from_utf8_lossy(bytes)
}

/// Opaque keep-alive barrier so argument copies stay reachable from the
/// calling frame until result conversion finishes (RFC-0007 §4.7 #3, §4.12 #1).
#[unsafe(no_mangle)]
pub extern "C" fn ty_ffi_keep_alive(p: *const u8) {
    std::hint::black_box(p);
}

#[cfg(test)]
#[path = "ffi_tests.rs"]
mod tests;
