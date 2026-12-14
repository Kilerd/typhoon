//! Graceful shutdown signal handling (`std.signal`, native only, RFC-0010 §4.5).
//!
//! `catch_shutdown()` installs an async-signal-safe handler for `SIGTERM` and
//! `SIGINT` backed by a non-blocking, close-on-exec internal pipe. The first
//! delivery sets `SHUTDOWN_REQUESTED` and writes one byte to the pipe; any
//! second delivery ends the process via [`crate::process::end_by_signal`]
//! (§4.4 #7), which also handles PID 1 in a container PID namespace.

use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

static SHUTDOWN_INSTALLED: AtomicBool = AtomicBool::new(false);
static SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);
static SHUTDOWN_PIPE_READ: AtomicI32 = AtomicI32::new(-1);
static SHUTDOWN_PIPE_WRITE: AtomicI32 = AtomicI32::new(-1);

/// Async-signal-safe core of the shutdown signal handler (RFC-0010 §4.5 #3–#4):
/// saves and restores `errno`, performs one atomic swap to decide first vs.
/// second delivery, writes one byte to `pipe_write` on the first delivery, and
/// invokes `on_second(sig)` on any subsequent delivery.
#[cfg(unix)]
pub(crate) fn shutdown_handler_core<F>(
    sig: libc::c_int,
    requested: &AtomicBool,
    pipe_write: &AtomicI32,
    on_second: F,
) where
    F: FnOnce(libc::c_int),
{
    let saved_errno = crate::errno::get();
    let already_requested = requested.swap(true, Ordering::AcqRel);
    if !already_requested {
        let fd = pipe_write.load(Ordering::Acquire);
        if fd >= 0 {
            let byte: u8 = 1;
            // SAFETY: `fd` is the non-blocking pipe write end stored before
            // the handler was installed and never closed once installed;
            // `libc::write` is async-signal-safe and `byte` is 1 readable byte.
            let _ = unsafe { libc::write(fd, (&raw const byte).cast(), 1) };
        }
        crate::errno::set(saved_errno);
    } else {
        on_second(sig);
    }
}

/// The real POSIX signal handler installed for `SIGTERM` and `SIGINT`.
#[cfg(unix)]
extern "C" fn shutdown_handler(sig: libc::c_int) {
    shutdown_handler_core(sig, &SHUTDOWN_REQUESTED, &SHUTDOWN_PIPE_WRITE, |s| {
        crate::process::end_by_signal(s)
    });
}

/// Creates a non-blocking, close-on-exec pipe `(read_fd, write_fd)`.
///
/// Uses atomic `pipe2(O_CLOEXEC | O_NONBLOCK)` on Linux so a concurrent FFI
/// `fork` / `exec` cannot inherit either descriptor.
#[cfg(target_os = "linux")]
pub(crate) fn create_nonblocking_cloexec_pipe() -> Result<(libc::c_int, libc::c_int), ()> {
    let mut fds = [-1 as libc::c_int; 2];
    // SAFETY: `fds` is a valid writable 2-element `c_int` array.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } != 0 {
        return Err(());
    }
    Ok((fds[0], fds[1]))
}

/// Creates a non-blocking, close-on-exec pipe `(read_fd, write_fd)` on macOS.
#[cfg(all(unix, not(target_os = "linux")))]
pub(crate) fn create_nonblocking_cloexec_pipe() -> Result<(libc::c_int, libc::c_int), ()> {
    let mut fds = [-1 as libc::c_int; 2];
    // SAFETY: `fds` is a valid writable 2-element `c_int` array.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(());
    }
    for &fd in &fds {
        // SAFETY: `fd` is an open pipe descriptor returned by `libc::pipe`.
        let set_cloexec = unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
        // SAFETY: `fd` is an open pipe descriptor; `F_GETFL` takes no extra args.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        let set_nonblock = if flags >= 0 {
            // SAFETY: `fd` is an open pipe descriptor and `flags` came from `F_GETFL`.
            unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) }
        } else {
            -1
        };
        if set_cloexec < 0 || flags < 0 || set_nonblock < 0 {
            // SAFETY: Both descriptors came from `libc::pipe` above and are not yet shared.
            unsafe {
                libc::close(fds[0]);
                libc::close(fds[1]);
            }
            return Err(());
        }
    }
    Ok((fds[0], fds[1]))
}

/// Builds a `sigset_t` containing `SIGTERM` and `SIGINT`.
#[cfg(unix)]
fn shutdown_sigset() -> Result<libc::sigset_t, ()> {
    // SAFETY: `sigset_t` is a POD C struct initialized by `sigemptyset`/`sigaddset`.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        if libc::sigemptyset(&mut set) != 0
            || libc::sigaddset(&mut set, libc::SIGTERM) != 0
            || libc::sigaddset(&mut set, libc::SIGINT) != 0
        {
            return Err(());
        }
        Ok(set)
    }
}

/// Builds the `sigaction` struct for `shutdown_handler` with `SA_RESTART` and
/// both `SIGTERM` and `SIGINT` masked while the handler runs (RFC-0010 §4.5 #1).
#[cfg(unix)]
fn build_shutdown_action() -> Result<libc::sigaction, ()> {
    let mask = shutdown_sigset()?;
    // SAFETY: `sigaction` is a POD C struct; `shutdown_handler` is an `extern "C"` fn.
    let mut sa: libc::sigaction = unsafe { std::mem::zeroed() };
    sa.sa_sigaction = shutdown_handler as *const () as usize;
    sa.sa_mask = mask;
    sa.sa_flags = libc::SA_RESTART;
    Ok(sa)
}

/// Testable setup hooks for [`setup_shutdown_with`] (RFC-0010 §4.5 #1, §4.20 #4).
#[cfg(unix)]
pub(crate) struct SetupHooks {
    pub(crate) install_term: fn(&libc::sigaction, &mut libc::sigaction) -> libc::c_int,
    pub(crate) install_int: fn(&libc::sigaction, &mut libc::sigaction) -> libc::c_int,
}

#[cfg(unix)]
fn real_install_term(new: &libc::sigaction, old: &mut libc::sigaction) -> libc::c_int {
    // SAFETY: `new` and `old` are valid `sigaction` pointers and `SIGTERM` is valid.
    unsafe { libc::sigaction(libc::SIGTERM, new, old) }
}

#[cfg(unix)]
fn real_install_int(new: &libc::sigaction, old: &mut libc::sigaction) -> libc::c_int {
    // SAFETY: `new` and `old` are valid `sigaction` pointers and `SIGINT` is valid.
    unsafe { libc::sigaction(libc::SIGINT, new, old) }
}

/// Performs the exact setup sequence of RFC-0010 §4.5 #1:
///
/// 1. Block `SIGTERM` and `SIGINT` and save the previous mask.
/// 2. Create the internal non-blocking, close-on-exec pipe and publish its fds.
/// 3. Install the handler for `SIGTERM`, then `SIGINT` (saving both previous
///    dispositions).
/// 4. Unblock `SIGTERM` and `SIGINT` in the calling thread's mask.
///
/// On failure: restores any installed dispositions and the saved mask, closes
/// the pipe **only** if no handler was installed yet, and returns `Err(())`.
#[cfg(unix)]
pub(crate) fn setup_shutdown_with(hooks: &SetupHooks) -> Result<(), ()> {
    let block_set = shutdown_sigset()?;
    // SAFETY: `saved_mask` is a POD `sigset_t` written by `pthread_sigmask`.
    let mut saved_mask: libc::sigset_t = unsafe { std::mem::zeroed() };
    // SAFETY: `block_set` and `saved_mask` are valid `sigset_t` pointers.
    if unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, &block_set, &mut saved_mask) } != 0 {
        return Err(());
    }

    let Ok((read_fd, write_fd)) = create_nonblocking_cloexec_pipe() else {
        // SAFETY: `saved_mask` was filled by `pthread_sigmask` above.
        unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, &saved_mask, std::ptr::null_mut()) };
        return Err(());
    };
    SHUTDOWN_PIPE_READ.store(read_fd, Ordering::Release);
    SHUTDOWN_PIPE_WRITE.store(write_fd, Ordering::Release);

    let Ok(action) = build_shutdown_action() else {
        close_unused_pipe(read_fd, write_fd);
        // SAFETY: `saved_mask` was filled by `pthread_sigmask` above.
        unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, &saved_mask, std::ptr::null_mut()) };
        return Err(());
    };

    // SAFETY: `prev_term` is a POD `sigaction` struct.
    let mut prev_term: libc::sigaction = unsafe { std::mem::zeroed() };
    if (hooks.install_term)(&action, &mut prev_term) != 0 {
        // No handler installed yet: safe to close the pipe (RFC-0010 §4.5 #1).
        close_unused_pipe(read_fd, write_fd);
        // SAFETY: `saved_mask` was filled by `pthread_sigmask` above.
        unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, &saved_mask, std::ptr::null_mut()) };
        return Err(());
    }

    // SAFETY: `prev_int` is a POD `sigaction` struct.
    let mut prev_int: libc::sigaction = unsafe { std::mem::zeroed() };
    if (hooks.install_int)(&action, &mut prev_int) != 0 {
        // A handler for SIGTERM was already installed, so leave the pipe open
        // until process exit (RFC-0010 §4.5 #1).
        // SAFETY: `prev_term` is a valid `sigaction` saved by `install_term`
        // above and `saved_mask` is a valid `sigset_t` filled by
        // `pthread_sigmask` at the start of this function.
        unsafe {
            libc::sigaction(libc::SIGTERM, &prev_term, std::ptr::null_mut());
            libc::pthread_sigmask(libc::SIG_SETMASK, &saved_mask, std::ptr::null_mut());
        }
        return Err(());
    }

    SHUTDOWN_INSTALLED.store(true, Ordering::Release);
    // SAFETY: `block_set` contains `SIGTERM` and `SIGINT`.
    if unsafe { libc::pthread_sigmask(libc::SIG_UNBLOCK, &block_set, std::ptr::null_mut()) } != 0 {
        SHUTDOWN_INSTALLED.store(false, Ordering::Release);
        // Handlers were installed: restore dispositions and saved mask, leave pipe open.
        // SAFETY: `prev_int`, `prev_term`, and `saved_mask` were saved above.
        unsafe {
            libc::sigaction(libc::SIGINT, &prev_int, std::ptr::null_mut());
            libc::sigaction(libc::SIGTERM, &prev_term, std::ptr::null_mut());
            libc::pthread_sigmask(libc::SIG_SETMASK, &saved_mask, std::ptr::null_mut());
        }
        return Err(());
    }
    Ok(())
}

/// Closes an internal pipe that was created before any handler was installed.
#[cfg(unix)]
fn close_unused_pipe(read_fd: libc::c_int, write_fd: libc::c_int) {
    SHUTDOWN_PIPE_WRITE.store(-1, Ordering::Release);
    SHUTDOWN_PIPE_READ.store(-1, Ordering::Release);
    // SAFETY: No signal handler was ever installed, so neither fd is shared.
    unsafe {
        libc::close(read_fd);
        libc::close(write_fd);
    }
}

/// `std.signal.catch_shutdown()` (RFC-0010 §4.5 #1, §4.12 #3).
///
/// Subsequent calls after the first have no effect.
#[unsafe(no_mangle)]
pub extern "C" fn ty_signal_catch_shutdown() {
    if SHUTDOWN_INSTALLED.load(Ordering::Acquire) {
        return;
    }
    let hooks = SetupHooks {
        install_term: real_install_term,
        install_int: real_install_int,
    };
    if setup_shutdown_with(&hooks).is_err() {
        let msg = b"cannot catch shutdown signals";
        // SAFETY: `msg` points to a static byte slice of `msg.len()` bytes.
        unsafe { crate::ty_panic(msg.as_ptr(), msg.len()) }
    }
}

/// `std.signal.shutdown_requested() -> bool` (RFC-0010 §4.5 #2, §4.12 #3).
///
/// One atomic load with no system call.
#[unsafe(no_mangle)]
pub extern "C" fn ty_signal_shutdown_requested() -> u8 {
    u8::from(SHUTDOWN_REQUESTED.load(Ordering::Acquire))
}

/// Returns the read end of the shutdown signal self-pipe once
/// `std.signal.catch_shutdown()` has installed handlers (RFC-0010 §4.5 #4,
/// RFC-0013 §4.6 #4).
#[cfg(unix)]
pub(crate) fn signal_wakeup_fd() -> Option<libc::c_int> {
    if !SHUTDOWN_INSTALLED.load(Ordering::Acquire) {
        return None;
    }
    let fd = SHUTDOWN_PIPE_READ.load(Ordering::Acquire);
    (fd >= 0).then_some(fd)
}

#[cfg(test)]
#[path = "signal_tests.rs"]
mod tests;
