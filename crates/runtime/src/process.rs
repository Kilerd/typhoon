//! Process lifecycle, start-up hooks, and `std.process.exit` (RFC-0010 §4.3–§4.4).
//!
//! Natively, [`init_process`] runs at the start of `ty_rt_init` (before Boehm
//! GC): it reopens any closed standard descriptor (0, 1, 2) on `/dev/null` and
//! ignores `SIGPIPE` so writes to closed pipes or sockets report `EPIPE`.
//! Writes to standard output or standard error that meet `EPIPE` end the
//! process via [`end_by_signal`], which also handles PID 1 in a container PID
//! namespace where the kernel discards signals with default disposition.
//!
//! On WebAssembly, [`ty_rt_exit_reason`] reports why the program ended so hosts
//! and the playground do not have to guess from the exit status alone.

#[cfg(target_arch = "wasm32")]
use std::sync::atomic::{AtomicI32, Ordering};

/// Exit reason reported by [`ty_rt_exit_reason`] when `main` returns normally.
#[cfg(target_arch = "wasm32")]
pub(crate) const EXIT_REASON_RETURN: i32 = 0;
/// Exit reason reported when the program called `std.process.exit`.
#[cfg(target_arch = "wasm32")]
pub(crate) const EXIT_REASON_EXIT: i32 = 1;
/// Exit reason reported when `main` returned `Err`.
#[cfg(target_arch = "wasm32")]
pub(crate) const EXIT_REASON_MAIN_ERROR: i32 = 2;
/// Exit reason reported when the program panicked.
#[cfg(target_arch = "wasm32")]
pub(crate) const EXIT_REASON_PANIC: i32 = 3;

#[cfg(target_arch = "wasm32")]
static EXIT_REASON: AtomicI32 = AtomicI32::new(EXIT_REASON_RETURN);

/// Records why the wasm program ended (RFC-0010 §4.12 #3).
///
/// Stores one integer and allocates nothing, so an out-of-memory panic still
/// reports [`EXIT_REASON_PANIC`].
#[cfg(target_arch = "wasm32")]
pub(crate) fn set_exit_reason(reason: i32) {
    EXIT_REASON.store(reason, Ordering::Relaxed);
}

/// Resets the exit reason to [`EXIT_REASON_RETURN`] on start-up.
#[cfg(target_arch = "wasm32")]
pub(crate) fn reset_exit_reason() {
    EXIT_REASON.store(EXIT_REASON_RETURN, Ordering::Relaxed);
}

/// Reports why the wasm program ended (RFC-0010 §4.12 #3, §4.13 #5):
/// `0` return from `main`, `1` `process.exit`, `2` `Err` from `main`, `3` panic.
#[cfg(target_arch = "wasm32")]
#[unsafe(no_mangle)]
pub extern "C" fn ty_rt_exit_reason() -> i32 {
    EXIT_REASON.load(Ordering::Relaxed)
}

/// Validates that an exit code lies in `0..=255` (RFC-0010 §4.3 #3).
pub(crate) fn exit_code_in_range(code: i64) -> Option<i32> {
    if (0..=255).contains(&code) {
        Some(code as i32)
    } else {
        None
    }
}

/// `std.process.exit(code)`: checks `0 <= code <= 255`, flushes stdout, and
/// terminates the program with `code` (RFC-0010 §4.3 #2–#3).
#[unsafe(no_mangle)]
pub extern "C" fn ty_process_exit(code: i64) -> ! {
    let Some(status) = exit_code_in_range(code) else {
        let msg = b"exit code must be in range(0, 256)";
        // SAFETY: `msg` points to a static byte slice of `msg.len()` bytes.
        unsafe { crate::ty_panic(msg.as_ptr(), msg.len()) }
    };
    #[cfg(target_arch = "wasm32")]
    set_exit_reason(EXIT_REASON_EXIT);
    crate::ty_rt_exit(status)
}

/// Enables Boehm interior-pointer recognition before `GC_init` and verifies
/// that it remained active after initialization (required by string/bytes
/// slice and FFI helpers that keep payload pointers live across allocations).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn init_gc_with(
    set_interior: impl FnOnce(std::ffi::c_int),
    init: impl FnOnce(),
    get_interior: impl FnOnce() -> std::ffi::c_int,
) -> bool {
    set_interior(1);
    init();
    get_interior() != 0
}

/// Performs native process start-up before GC initialization (RFC-0010 §4.4 #8):
/// ensures standard descriptors 0, 1, 2 are open, then ignores `SIGPIPE`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn init_process() {
    #[cfg(unix)]
    {
        ensure_standard_fds();
        ignore_sigpipe();
    }
    #[cfg(not(unix))]
    compile_error!("typhoon-runtime std.process requires a Unix target");
}

/// Reopens any closed standard descriptor (0, 1, or 2) on `/dev/null`
/// (RFC-0010 §4.4 #5, #8).
#[cfg(unix)]
pub(crate) fn ensure_standard_fds() {
    for fd in 0..=2 {
        // SAFETY: `fcntl(fd, F_GETFD)` takes no pointer and checks whether `fd`
        // refers to an open file descriptor.
        let rc = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        if rc < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EBADF) {
            // SAFETY: `c"/dev/null"` is a valid static NUL-terminated path.
            let opened = unsafe { libc::open(c"/dev/null".as_ptr(), libc::O_RDWR) };
            if opened < 0 {
                // SAFETY: `libc::abort` has no preconditions and immediately terminates the process.
                unsafe { libc::abort() };
            }
            if opened != fd {
                // SAFETY: `opened` is a valid open descriptor and `fd` is in `0..=2`.
                let duped = unsafe { libc::dup2(opened, fd) };
                // SAFETY: `opened` is a distinct open descriptor no longer needed.
                unsafe { libc::close(opened) };
                if duped < 0 {
                    // SAFETY: `libc::abort` has no preconditions and immediately terminates the process.
                    unsafe { libc::abort() };
                }
            }
        }
    }
}

/// Sets the process-wide disposition of `SIGPIPE` to `SIG_IGN` (RFC-0010 §4.4 #1).
#[cfg(unix)]
pub(crate) fn ignore_sigpipe() {
    // SAFETY: `sigaction` is initialized to zeros with `SIG_IGN`, an empty mask,
    // and zero flags; `SIGPIPE` is a valid signal number.
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = libc::SIG_IGN;
        libc::sigemptyset(&mut sa.sa_mask);
        sa.sa_flags = 0;
        libc::sigaction(libc::SIGPIPE, &sa, std::ptr::null_mut());
    }
}

/// Ends the process by signal `sig` using only async-signal-safe calls
/// (RFC-0010 §4.4 #7): resets `sig` to `SIG_DFL`, unblocks `sig` in the
/// calling thread's mask, raises `sig`, and falls back to `_exit(128 + sig)`
/// when the kernel discards the signal (such as PID 1 in a container).
#[cfg(unix)]
pub(crate) fn end_by_signal(sig: libc::c_int) -> ! {
    // SAFETY: Every call below (`sigemptyset`, `sigaction`, `sigaddset`,
    // `pthread_sigmask`, `raise`, `_exit`) is async-signal-safe per POSIX and
    // touches only stack-local initialized values.
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = libc::SIG_DFL;
        libc::sigemptyset(&mut sa.sa_mask);
        sa.sa_flags = 0;
        libc::sigaction(sig, &sa, std::ptr::null_mut());

        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, sig);
        libc::pthread_sigmask(libc::SIG_UNBLOCK, &set, std::ptr::null_mut());

        libc::raise(sig);
        libc::_exit(128 + sig);
    }
}

#[cfg(all(not(unix), not(target_arch = "wasm32")))]
compile_error!("typhoon-runtime std.process requires a Unix or wasm32 target");

#[cfg(test)]
#[path = "process_tests.rs"]
mod tests;
