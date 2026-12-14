//! Environment variable lookup (`std.env.get`, RFC-0010 §4.6) and the wasm
//! host pending-result transfer protocol (RFC-0010 §4.13 #2).

use crate::str_build::str_from_utf8_lossy;
use crate::str_bytes;

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "env")]
unsafe extern "C" {
    fn host_env_get(ptr: *const u8, len: i32) -> i32;
    fn host_list_dir(ptr: *const u8, len: i32) -> i32;
    fn host_take(ptr: *mut u8);
}

/// Host imports that stage a pending result consumed via `host_take`
/// (RFC-0010 §4.13 #2).
#[cfg(target_arch = "wasm32")]
pub(crate) enum PendingHostCall {
    EnvGet,
    ListDir,
}

/// Host return code indicating that a pending result exceeded `i32::MAX` bytes
/// (RFC-0010 §4.13 #1–#2).
#[cfg(any(test, target_arch = "wasm32"))]
pub(crate) const HOST_ERR_TOO_LONG: i32 = -6;

/// Whether `name` can name an environment variable (RFC-0010 §4.6 #2):
/// non-empty, containing neither `=` nor a NUL byte.
pub(crate) fn is_valid_env_name(name: &[u8]) -> bool {
    !name.is_empty() && !name.contains(&b'=') && !name.contains(&0)
}

/// Executes the wasm pending-result protocol (RFC-0010 §4.13 #2):
///
/// * `len == -6` calls `on_oom` (result longer than `2^31 - 1` bytes);
/// * any other negative `len` returns `Err(len)` without calling `take`;
/// * `len >= 0` reserves `len` bytes (calling `on_oom` on allocation failure)
///   and **always** calls `take`, even for `len == 0`, so the pending result
///   is consumed.
#[cfg(any(test, target_arch = "wasm32"))]
pub(crate) fn take_pending_with<G, T, O>(get_len: G, take: T, on_oom: O) -> Result<Vec<u8>, i32>
where
    G: FnOnce() -> i32,
    T: FnOnce(&mut [u8]),
    O: FnOnce(),
{
    let len = get_len();
    if len == HOST_ERR_TOO_LONG {
        on_oom();
        return Err(HOST_ERR_TOO_LONG);
    }
    if len < 0 {
        return Err(len);
    }
    let size = len as usize;
    let mut buf = Vec::new();
    if buf.try_reserve_exact(size).is_err() {
        on_oom();
        return Err(HOST_ERR_TOO_LONG);
    }
    buf.resize(size, 0);
    take(&mut buf);
    Ok(buf)
}

/// Invokes a pending-result host import with `arg` and copies its staged bytes
/// into an exact-sized buffer via `host_take` (RFC-0010 §4.13 #2).
#[cfg(target_arch = "wasm32")]
pub(crate) fn take_pending(call: PendingHostCall, arg: &[u8]) -> Result<Vec<u8>, i32> {
    let Ok(arg_len) = i32::try_from(arg.len()) else {
        return Err(-5);
    };
    take_pending_with(
        || match call {
            PendingHostCall::EnvGet => {
                // SAFETY: `arg` points to `arg_len` readable bytes in wasm memory.
                unsafe { host_env_get(arg.as_ptr(), arg_len) }
            }
            PendingHostCall::ListDir => {
                // SAFETY: `arg` points to `arg_len` readable bytes in wasm memory.
                unsafe { host_list_dir(arg.as_ptr(), arg_len) }
            }
        },
        |buf| {
            // SAFETY: `buf` was allocated with length equal to the non-negative
            // pending byte length staged by `call` above.
            unsafe { host_take(buf.as_mut_ptr()) };
        },
        || crate::out_of_memory(),
    )
}

/// Looks up `name` in the native process environment via `getenv` and decodes
/// its bytes lossily into a fresh `str` (RFC-0010 §4.6 #1–#4).
#[cfg(unix)]
fn host_env_lookup(name: &[u8]) -> *mut u8 {
    let mut c_name = Vec::with_capacity(name.len() + 1);
    c_name.extend_from_slice(name);
    c_name.push(0);
    // SAFETY: `c_name` is a NUL-terminated byte buffer containing no interior
    // NUL (checked by `is_valid_env_name`); Typhoon programs are single-threaded.
    let raw = unsafe { libc::getenv(c_name.as_ptr().cast()) };
    if raw.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: `raw` is a non-null NUL-terminated C string returned by `getenv`.
    let bytes = unsafe { std::ffi::CStr::from_ptr(raw) }.to_bytes();
    str_from_utf8_lossy(bytes)
}

/// Non-Unix native fallback via `std::env::var_os`.
#[cfg(all(not(unix), not(target_arch = "wasm32")))]
fn host_env_lookup(name: &[u8]) -> *mut u8 {
    let Ok(name_str) = std::str::from_utf8(name) else {
        return std::ptr::null_mut();
    };
    let Some(val) = std::env::var_os(name_str) else {
        return std::ptr::null_mut();
    };
    str_from_utf8_lossy(val.to_string_lossy().as_bytes())
}

/// Looks up `name` via the wasm host imports `host_env_get` and `host_take`
/// (RFC-0010 §4.13 #1–#2).
#[cfg(target_arch = "wasm32")]
fn host_env_lookup(name: &[u8]) -> *mut u8 {
    match take_pending(PendingHostCall::EnvGet, name) {
        Ok(bytes) => str_from_utf8_lossy(&bytes),
        Err(_) => std::ptr::null_mut(),
    }
}

/// `std.env.get(name: str) -> str | None` (RFC-0010 §4.6, §4.12 #3).
///
/// Returns a fresh `str` or null for `None`.
///
/// # Safety
///
/// `name` must point at a well-formed string header.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_env_get(name: *const u8) -> *mut u8 {
    // SAFETY: Caller guarantees `name` is a well-formed `str` value.
    let raw_name = unsafe { str_bytes(name) };
    if !is_valid_env_name(raw_name) {
        return std::ptr::null_mut();
    }
    host_env_lookup(raw_name)
}

#[cfg(test)]
#[path = "env_tests.rs"]
mod tests;
