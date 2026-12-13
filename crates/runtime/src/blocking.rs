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

/// Outcome of one write attempt under the standard-stream write policy
/// (RFC-0010 §4.2 #9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StreamWriteError {
    /// `EINTR` — retry immediately.
    Interrupted,
    /// `EAGAIN` / `EWOULDBLOCK` — wait for writability and retry.
    WouldBlock,
    /// `EPIPE` — reader closed the pipe; end the process by `SIGPIPE`.
    BrokenPipe,
    /// Any other I/O error — discard the rest of the request and continue.
    Other,
}

/// Applies the standard-stream write policy (RFC-0010 §4.2 #9) to `data`:
/// continues after partial writes, retries on `EINTR`, waits via `wait` on
/// `EAGAIN`, invokes `on_broken_pipe` on `EPIPE`, and discards the rest of the
/// request on any other error or a 0-byte write.
pub(crate) fn write_stream_with<W, Wait, Pipe>(
    mut data: &[u8],
    mut write_once: W,
    mut wait: Wait,
    mut on_broken_pipe: Pipe,
) where
    W: FnMut(&[u8]) -> Result<usize, StreamWriteError>,
    Wait: FnMut() -> bool,
    Pipe: FnMut(),
{
    while !data.is_empty() {
        match write_once(data) {
            Ok(0) => return,
            Ok(n) => {
                let step = n.min(data.len());
                data = &data[step..];
            }
            Err(StreamWriteError::Interrupted) => {}
            Err(StreamWriteError::WouldBlock) => {
                if !wait() {
                    return;
                }
            }
            Err(StreamWriteError::BrokenPipe) => {
                on_broken_pipe();
                return;
            }
            Err(StreamWriteError::Other) => return,
        }
    }
}

#[cfg(unix)]
fn raw_write_fd(fd: c_int, data: &[u8]) -> Result<usize, StreamWriteError> {
    // SAFETY: `data` points to `data.len()` readable bytes; `fd` is a standard
    // stream descriptor (1 or 2).
    let n = unsafe { libc::write(fd, data.as_ptr().cast(), data.len()) };
    if n >= 0 {
        return Ok(n as usize);
    }
    match io::Error::last_os_error().kind() {
        io::ErrorKind::Interrupted => Err(StreamWriteError::Interrupted),
        io::ErrorKind::WouldBlock => Err(StreamWriteError::WouldBlock),
        io::ErrorKind::BrokenPipe => Err(StreamWriteError::BrokenPipe),
        _ => Err(StreamWriteError::Other),
    }
}

/// Writes `data` to standard stream descriptor `fd` (1 or 2) under the policy
/// of RFC-0010 §4.2 #9 and §4.4 #2.
#[cfg(unix)]
pub(crate) fn write_standard_fd(fd: c_int, data: &[u8]) {
    write_stream_with(
        data,
        |chunk| raw_write_fd(fd, chunk),
        || wait_for(fd, POLLOUT).is_ok(),
        || crate::process::end_by_signal(libc::SIGPIPE),
    );
}

#[cfg(all(not(unix), not(target_arch = "wasm32")))]
pub(crate) fn write_standard_fd(fd: c_int, data: &[u8]) {
    let mut handle: Box<dyn Write> = if fd == 2 {
        Box::new(io::stderr().lock())
    } else {
        Box::new(io::stdout().lock())
    };
    let _ = handle.write_all(data);
}

/// A writer for standard descriptor `fd` (1 or 2) implementing RFC-0010 §4.2 #9.
pub(crate) struct StandardFdWriter {
    fd: c_int,
}

impl StandardFdWriter {
    /// Creates a writer targeting descriptor `fd` (1 = stdout, 2 = stderr).
    pub(crate) const fn new(fd: c_int) -> StandardFdWriter {
        StandardFdWriter { fd }
    }
}

impl Write for StandardFdWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        write_standard_fd(self.fd, data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A writer over the stream on descriptor `fd` that waits for it to drain
/// instead of failing when it is in non-blocking mode and full.
#[cfg(test)]
pub(crate) struct Blocking<W> {
    fd: c_int,
    inner: W,
}

#[cfg(test)]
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

#[cfg(test)]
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
