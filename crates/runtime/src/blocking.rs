//! Waiting on a standard stream that is in non-blocking mode (native only).
//!
//! A parent process can hand a program a pipe in non-blocking mode. A read
//! that finds no data yet, or a write to a full pipe, then fails with `EAGAIN`
//! instead of waiting. The Node.js loader retries; natively the runtime waits
//! for the descriptor with `poll` and tries again, so both backends behave as
//! on a blocking descriptor: reads wait for input and no output is dropped
//! (RFC-0006 §4.3 #2, #6, #7, §4.11).

use std::ffi::{c_int, c_short};
use std::io::{self, Write};

/// `POLLIN`, the same on every Unix.
pub(crate) const POLLIN: c_short = 0x1;
/// `POLLOUT`, the same on every Unix.
pub(crate) const POLLOUT: c_short = 0x4;

/// Blocks until descriptor `fd` is ready for `events`, has hung up or has
/// failed; the read or write that follows reports which.
#[cfg(unix)]
pub(crate) fn wait_for(fd: c_int, events: c_short) -> io::Result<()> {
    /// `struct pollfd` of `<poll.h>`.
    #[repr(C)]
    struct PollFd {
        fd: c_int,
        events: c_short,
        revents: c_short,
    }
    /// `nfds_t`: `unsigned long` in glibc and musl, `unsigned int` elsewhere.
    #[cfg(target_os = "linux")]
    type NFds = std::ffi::c_ulong;
    #[cfg(not(target_os = "linux"))]
    type NFds = std::ffi::c_uint;
    unsafe extern "C" {
        fn poll(fds: *mut PollFd, nfds: NFds, timeout: c_int) -> c_int;
    }

    let mut entry = PollFd {
        fd,
        events,
        revents: 0,
    };
    loop {
        // SAFETY: `entry` is one valid `pollfd` that lives across the call,
        // `nfds` is 1, and a negative timeout waits without a limit.
        if unsafe { poll(&mut entry, 1, -1) } >= 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

/// Hosts without `poll` have no non-blocking stream to wait for.
#[cfg(not(unix))]
pub(crate) fn wait_for(_fd: c_int, _events: c_short) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

/// A writer over the stream on descriptor `fd` that waits for it to drain
/// instead of failing when it is in non-blocking mode and full.
pub(crate) struct Blocking<W> {
    fd: c_int,
    inner: W,
}

impl<W> Blocking<W> {
    /// Wraps `inner`, which writes to descriptor `fd`.
    pub(crate) const fn new(fd: c_int, inner: W) -> Blocking<W> {
        Blocking { fd, inner }
    }

    /// Runs `op` until it neither would block nor is interrupted.
    fn retry<T>(&mut self, mut op: impl FnMut(&mut W) -> io::Result<T>) -> io::Result<T> {
        loop {
            match op(&mut self.inner) {
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    wait_for(self.fd, POLLOUT)?;
                }
                result => return result,
            }
        }
    }
}

impl<W: Write> Write for Blocking<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.retry(|inner| inner.write(data))
    }

    fn flush(&mut self) -> io::Result<()> {
        self.retry(W::flush)
    }
}

#[cfg(test)]
#[path = "blocking_tests.rs"]
mod tests;
