//! Native-only environment primitive (`std.env.current_exe`, RFC-0017 §4.8 #6).
//!
//! Compiled strictly outside `wasm32` so `typhoon_rt.wasm` adds zero bytes and
//! keeps its export table and function bodies byte-identical.

use crate::io::{IoErrKind, TyIoError, io_error_with_verb, succeed};
use crate::str_build::str_from_utf8;

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn _NSGetExecutablePath(buf: *mut libc::c_char, bufsize: *mut u32) -> libc::c_int;
}

/// Reads the current executable path from `/proc/self/exe` on Linux using a
/// doubling buffer (256 B up to 64 KiB).
#[cfg(target_os = "linux")]
fn current_exe_bytes() -> Result<Vec<u8>, IoErrKind> {
    const INITIAL_CAP: usize = 256;
    const MAX_CAP: usize = 64 * 1024;

    let mut cap = INITIAL_CAP;
    loop {
        let mut buf = vec![0u8; cap];
        // SAFETY: `"/proc/self/exe\0"` is a static NUL-terminated path and `buf`
        // has `cap` writable bytes.
        let n = unsafe { libc::readlink(c"/proc/self/exe".as_ptr(), buf.as_mut_ptr().cast(), cap) };
        if n < 0 {
            let errno = crate::errno::get();
            if errno == libc::EINTR {
                continue;
            }
            return Err(IoErrKind::from_errno(errno));
        }
        let len = n as usize;
        if len < cap {
            buf.truncate(len);
            return Ok(buf);
        }
        if cap >= MAX_CAP {
            return Err(IoErrKind::Other);
        }
        cap = (cap * 2).min(MAX_CAP);
    }
}

/// Reads the current executable path via `_NSGetExecutablePath` on macOS and
/// normalizes it with `realpath` (falling back to the raw path if `realpath`
/// fails, e.g., when the executable was unlinked after launch).
#[cfg(target_os = "macos")]
fn current_exe_bytes() -> Result<Vec<u8>, IoErrKind> {
    let mut buf = vec![0u8; 1024];
    let mut size = buf.len() as u32;
    // SAFETY: `buf` has `size` writable bytes and `size` is a valid mutable `u32`.
    let rc = unsafe { _NSGetExecutablePath(buf.as_mut_ptr().cast(), &mut size) };
    if rc == -1 {
        if size == 0 {
            return Err(IoErrKind::Other);
        }
        buf.resize(size as usize, 0);
        // SAFETY: `buf` was resized to the required `size` bytes reported above.
        if unsafe { _NSGetExecutablePath(buf.as_mut_ptr().cast(), &mut size) } != 0 {
            return Err(IoErrKind::Other);
        }
    } else if rc != 0 {
        return Err(IoErrKind::Other);
    }
    let nul_pos = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    let mut c_raw = Vec::with_capacity(nul_pos + 1);
    c_raw.extend_from_slice(&buf[..nul_pos]);
    c_raw.push(0);
    // SAFETY: `c_raw` is NUL-terminated; passing null asks `realpath` to allocate.
    let resolved = unsafe { libc::realpath(c_raw.as_ptr().cast(), std::ptr::null_mut()) };
    if !resolved.is_null() {
        // SAFETY: `resolved` is a non-null NUL-terminated string from `realpath`.
        let bytes = unsafe { std::ffi::CStr::from_ptr(resolved) }
            .to_bytes()
            .to_vec();
        // SAFETY: `resolved` was allocated by `libc::realpath(..., NULL)`.
        unsafe { libc::free(resolved.cast()) };
        return Ok(bytes);
    }
    Ok(buf[..nul_pos].to_vec())
}

/// `std.env.current_exe() -> Result<str, io.IoError>` (RFC-0017 §4.8 #6).
///
/// # Safety
///
/// `out` must point at a writable pointer slot.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_env_current_exe(out: *mut *mut u8) -> *mut TyIoError {
    let bytes = match current_exe_bytes() {
        Ok(bytes) => bytes,
        Err(kind) => return io_error_with_verb("current_exe", kind, b"executable"),
    };
    match str_from_utf8(&bytes) {
        // SAFETY: `out` is this function's own argument, a writable pointer slot.
        Some(s) => unsafe { succeed(out, s) },
        None => io_error_with_verb("current_exe", IoErrKind::InvalidUtf8, b"executable"),
    }
}

#[cfg(test)]
#[path = "env_native_tests.rs"]
mod tests;
