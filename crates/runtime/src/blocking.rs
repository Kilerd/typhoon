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
use std::sync::atomic::{AtomicBool, Ordering};

/// `POLLIN`, the same on every Unix.
pub(crate) const POLLIN: c_short = 0x1;
/// `POLLOUT`, the same on every Unix.
pub(crate) const POLLOUT: c_short = 0x4;

/// `struct pollfd` of `<poll.h>`, shared by standard-stream waiting and
/// `std.net.Poller` (RFC-0013 §4.6 #1).
#[cfg(unix)]
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct PollFd {
    pub(crate) fd: c_int,
    pub(crate) events: c_short,
    pub(crate) revents: c_short,
}

/// `nfds_t`: `unsigned long` in glibc and musl, `unsigned int` elsewhere
/// (RFC-0013 §4.6 #1, §4.11 #4).
#[cfg(all(unix, target_os = "linux"))]
pub(crate) type NFds = std::ffi::c_ulong;
/// `nfds_t` on non-Linux Unix targets (macOS).
#[cfg(all(unix, not(target_os = "linux")))]
pub(crate) type NFds = std::ffi::c_uint;

#[cfg(unix)]
unsafe extern "C" {
    pub(crate) fn poll(fds: *mut PollFd, nfds: NFds, timeout: c_int) -> c_int;
}

/// Blocks until descriptor `fd` is ready for `events`, has hung up or has
/// failed; the read or write that follows reports which.
#[cfg(unix)]
pub(crate) fn wait_for(fd: c_int, events: c_short) -> io::Result<()> {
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

/// Maximum byte count passed to a single POSIX `write(2)` call.
///
/// macOS rejects `nbyte > INT_MAX` with `EINVAL`; clamping to `c_int::MAX - 1`
/// matches `std`'s write ceiling so large writes loop cleanly.
#[cfg(unix)]
pub(crate) const fn max_write_chunk(is_macos: bool) -> usize {
    if is_macos {
        (libc::c_int::MAX - 1) as usize
    } else {
        isize::MAX as usize
    }
}

/// Active platform write-chunk ceiling for `libc::write`.
#[cfg(unix)]
pub(crate) const MAX_WRITE_CHUNK: usize = max_write_chunk(cfg!(target_os = "macos"));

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
pub(crate) fn raw_write_with<W>(
    data: &[u8],
    max_chunk: usize,
    write_once: W,
) -> Result<usize, StreamWriteError>
where
    W: FnOnce(*const libc::c_void, usize) -> isize,
{
    let chunk = data.len().min(max_chunk);
    let n = write_once(data.as_ptr().cast(), chunk);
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

#[cfg(unix)]
fn raw_write_fd(fd: c_int, data: &[u8]) -> Result<usize, StreamWriteError> {
    raw_write_with(data, MAX_WRITE_CHUNK, |ptr, len| {
        // SAFETY: `ptr` points to `len` readable bytes of `data`; `fd` is a
        // standard stream descriptor (1 or 2).
        unsafe { libc::write(fd, ptr, len) }
    })
}

/// Whether a broken pipe on fd 1 or 2 ends the process by `SIGPIPE`. It always
/// does (RFC-0010 §4.4 #2) but in `typhoon lsp`, see [`outlive_broken_pipes`].
#[cfg(unix)]
static BROKEN_PIPE_ENDS_PROCESS: AtomicBool = AtomicBool::new(true);

/// From now on, output that nobody reads any more is lost, and the process goes
/// on. A language server calls this: it has to end with an exit code of its own
/// even when its client closed both pipes and it can no longer say why.
#[cfg(unix)]
pub(crate) fn outlive_broken_pipes() {
    BROKEN_PIPE_ENDS_PROCESS.store(false, Ordering::Relaxed);
}

/// What [`write_standard_fd`] does about a broken pipe: `end` runs unless
/// `ends_process` is off.
#[cfg(unix)]
fn on_broken_pipe(ends_process: &AtomicBool, end: impl FnOnce()) {
    if ends_process.load(Ordering::Relaxed) {
        end();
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
        || {
            on_broken_pipe(&BROKEN_PIPE_ENDS_PROCESS, || {
                crate::process::end_by_signal(libc::SIGPIPE)
            });
        },
    );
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

#[cfg(test)]
#[path = "blocking_tests.rs"]
mod tests;
