//! Unit tests for the C FFI runtime conversion helpers.

use std::ffi::CStr;

use super::{copy_str_to_c_bytes, ty_ffi_c_to_str, ty_ffi_c_to_str_opt, ty_ffi_keep_alive};
use crate::{str_bytes, str_new};

#[test]
fn copy_str_to_c_appends_nul_and_rejects_interior_nul() {
    let ptr = copy_str_to_c_bytes(b"hello").expect("valid bytes");
    // SAFETY: `copy_str_to_c_bytes` returns a NUL-terminated buffer.
    let cstr = unsafe { CStr::from_ptr(ptr.cast()) };
    assert_eq!(cstr.to_bytes(), b"hello");

    let empty = copy_str_to_c_bytes(b"").expect("empty bytes");
    // SAFETY: `copy_str_to_c_bytes` returns a NUL-terminated buffer.
    let empty_cstr = unsafe { CStr::from_ptr(empty.cast()) };
    assert_eq!(empty_cstr.to_bytes(), b"");

    assert!(copy_str_to_c_bytes(b"a\0b").is_none());
    assert!(copy_str_to_c_bytes(b"\0").is_none());
}

#[test]
fn c_to_str_copies_and_replaces_invalid_utf8() {
    let valid = b"na\xc3\xafve\0";
    // SAFETY: `valid` is NUL-terminated.
    let s = unsafe { ty_ffi_c_to_str(valid.as_ptr(), b"libc.f".as_ptr(), 6) };
    // SAFETY: `s` is a valid Typhoon `str`.
    assert_eq!(unsafe { str_bytes(s) }, "naïve".as_bytes());

    let bad = b"hi\xff!\0";
    // SAFETY: `bad` is NUL-terminated.
    let lossy = unsafe { ty_ffi_c_to_str(bad.as_ptr(), b"libc.f".as_ptr(), 6) };
    // SAFETY: `lossy` is a valid Typhoon `str`.
    assert_eq!(unsafe { str_bytes(lossy) }, "hi\u{FFFD}!".as_bytes());
}

#[test]
fn c_to_str_opt_handles_null_and_non_null() {
    // SAFETY: null is explicitly handled by `ty_ffi_c_to_str_opt`.
    let none = unsafe { ty_ffi_c_to_str_opt(std::ptr::null()) };
    assert!(none.is_null());

    let c = b"abc\0";
    // SAFETY: `c` is NUL-terminated.
    let some = unsafe { ty_ffi_c_to_str_opt(c.as_ptr()) };
    // SAFETY: `some` is a valid Typhoon `str`.
    assert_eq!(unsafe { str_bytes(some) }, b"abc");
}

#[test]
fn keep_alive_accepts_pointer() {
    let s = str_new(b"x");
    ty_ffi_keep_alive(s);
}
