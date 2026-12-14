//! Thread-local POSIX `errno` accessors (async-signal-safe on Linux and macOS).

/// Returns a pointer to the current thread's `errno` (async-signal-safe).
#[cfg(target_os = "linux")]
pub(crate) fn ptr() -> *mut libc::c_int {
    // SAFETY: `__errno_location` is an async-signal-safe TLS accessor on Linux.
    unsafe { libc::__errno_location() }
}

/// Returns a pointer to the current thread's `errno` (async-signal-safe).
#[cfg(target_os = "macos")]
pub(crate) fn ptr() -> *mut libc::c_int {
    // SAFETY: `__error` is an async-signal-safe TLS accessor on macOS.
    unsafe { libc::__error() }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
compile_error!("typhoon-runtime errno accessor only supports Linux and macOS");

/// Reads the current thread's `errno`.
pub(crate) fn get() -> libc::c_int {
    // SAFETY: `ptr()` returns a valid pointer to this thread's `errno`.
    unsafe { *ptr() }
}

/// Sets the current thread's `errno`.
pub(crate) fn set(value: libc::c_int) {
    // SAFETY: `ptr()` returns a valid pointer to this thread's `errno`.
    unsafe { *ptr() = value };
}
