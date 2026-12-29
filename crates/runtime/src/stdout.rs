//! The buffered stdout that `print` writes to, and the `repr` captures that
//! borrow it (DESIGN §3.11, §4.6).
//!
//! Natively the sink is a 64 KiB [`BufWriter`] over the process's stdout,
//! which waits for a full pipe in non-blocking mode to drain rather than drop
//! output (RFC-0006 §4.11); on wasm it is [`HostOut`], drained through the
//! host's `host_write`. It is
//! flushed when it fills, at exit, before a `panic:` or `error:` message, and
//! before every refill of standard input (RFC-0006 §4.3 #7).

use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

#[cfg(not(target_arch = "wasm32"))]
use std::io::BufWriter;

#[cfg(not(target_arch = "wasm32"))]
use crate::blocking::{StandardFdWriter, write_standard_fd};

use crate::str_new;

/// The buffered sink `print` writes to: the process's stdout natively, and a
/// buffer drained through `host_write` on wasm.
#[cfg(not(target_arch = "wasm32"))]
type OutSink = BufWriter<StandardFdWriter>;
#[cfg(target_arch = "wasm32")]
type OutSink = HostOut;

/// A buffered writer over the host's `host_write` (wasm only).
///
/// The buffer is drained when it grows past [`HostOut::CAPACITY`], at the end
/// of every `print` (see [`crate::ty_print_end`]) and on exit, so a browser or
/// a test harness sees output line by line rather than only when the program
/// stops.
#[cfg(target_arch = "wasm32")]
pub struct HostOut {
    fd: i32,
    buf: Vec<u8>,
}

#[cfg(target_arch = "wasm32")]
impl HostOut {
    /// How many bytes accumulate before the buffer is handed to the host.
    const CAPACITY: usize = 8 * 1024;

    /// A writer for file descriptor `fd` (1 = stdout, 2 = stderr).
    const fn new(fd: i32) -> HostOut {
        HostOut {
            fd,
            buf: Vec::new(),
        }
    }
}

#[cfg(target_arch = "wasm32")]
impl Write for HostOut {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(data);
        if self.buf.len() >= HostOut::CAPACITY {
            self.flush()?;
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if !self.buf.is_empty() {
            // SAFETY: `buf` holds `buf.len()` initialised bytes of this
            // module's memory, which is all `host_write` reads.
            unsafe { crate::host_write(self.fd, self.buf.as_ptr(), self.buf.len()) };
            self.buf.clear();
        }
        Ok(())
    }
}

/// Zero-allocation writer directly to wasm `host_write` (used on panic and
/// `main` error paths so an out-of-memory panic still writes its message).
#[cfg(target_arch = "wasm32")]
pub(crate) struct DirectHostWriter(pub(crate) i32);

#[cfg(target_arch = "wasm32")]
impl Write for DirectHostWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if !data.is_empty() {
            // SAFETY: `data` points to `data.len()` readable bytes in wasm memory.
            unsafe { crate::host_write(self.0, data.as_ptr(), data.len()) };
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Where `print` writes: the buffered stdout, or — between [`ty_repr_begin`]
/// and [`ty_repr_end`] — the innermost capture buffer, which is how `repr(x)`
/// reuses the printer to render any value into a `str` (DESIGN §3.11).
///
/// User code that runs while a capture is open — a `__repr__` called for an
/// element — is bracketed by [`ty_repr_suspend`] / [`ty_repr_resume`], which
/// push a `None` level: its own `print`s go to stdout, as in Python, and a
/// `repr(x)` inside it opens a fresh capture on top.
pub struct Output {
    sink: OutSink,
    captures: Vec<Option<Vec<u8>>>,
}

impl Output {
    /// Whether the sink holds bytes that have not reached the host yet.
    fn has_pending(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        let pending = self.sink.buffer();
        #[cfg(target_arch = "wasm32")]
        let pending = &self.sink.buf;
        !pending.is_empty()
    }

    /// Writes `data` directly to the stdout sink, bypassing any open capture
    /// buffer (used by `io.write`, RFC-0010 §4.2 #3).
    fn write_stdout_raw(&mut self, data: &[u8]) {
        let _ = self.sink.write_all(data);
        #[cfg(target_arch = "wasm32")]
        let _ = self.sink.flush();
        PENDING.store(self.has_pending(), Ordering::Relaxed);
    }
}

impl Write for Output {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        match self.captures.last_mut() {
            Some(Some(buf)) => {
                buf.extend_from_slice(data);
                Ok(data.len())
            }
            Some(None) | None => {
                let written = self.sink.write(data);
                PENDING.store(self.has_pending(), Ordering::Relaxed);
                written
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        let flushed = self.sink.flush();
        PENDING.store(self.has_pending(), Ordering::Relaxed);
        flushed
    }
}

static OUT: OnceLock<Mutex<Output>> = OnceLock::new();

/// Whether the sink of [`OUT`] holds unflushed bytes, so that
/// [`ty_rt_flush_stdout`] can return without taking the lock when it does
/// not. Only written while the lock is held.
static PENDING: AtomicBool = AtomicBool::new(false);

/// A fresh buffered stdout.
#[cfg(not(target_arch = "wasm32"))]
fn new_out() -> Mutex<Output> {
    Mutex::new(Output {
        sink: BufWriter::with_capacity(64 * 1024, StandardFdWriter::new(1)),
        captures: Vec::new(),
    })
}

#[cfg(target_arch = "wasm32")]
fn new_out() -> Mutex<Output> {
    Mutex::new(Output {
        sink: HostOut::new(1),
        captures: Vec::new(),
    })
}

/// Locks the process-global buffered stdout, recovering from poisoning.
pub(crate) fn out() -> MutexGuard<'static, Output> {
    OUT.get_or_init(new_out)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Flushes the buffered stdout, ignoring errors (nothing sensible to do).
pub(crate) fn flush_out() {
    let _ = out().flush();
}

/// Flushes the buffered stdout if it holds any bytes: one load and a branch
/// when it does not, and no lock or system call (RFC-0006 §4.3 #7).
///
/// The standard library calls it before every refill of standard input; it is
/// exported so that generated code can flush at other points too (`RFC-0007`
/// §4.8 #3, before each C call).
#[unsafe(no_mangle)]
pub extern "C" fn ty_rt_flush_stdout() {
    if PENDING.load(Ordering::Relaxed) {
        flush_out();
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) extern "C" fn flush_at_exit() {
    flush_out();
}

/// Starts capturing `print` output for `repr(x)`: until the matching
/// [`ty_repr_end`], everything printed goes into a fresh buffer instead of
/// stdout. Captures nest, so a `__repr__` may itself use `repr`.
#[unsafe(no_mangle)]
pub extern "C" fn ty_repr_begin() {
    out().captures.push(Some(Vec::new()));
}

/// Ends the innermost capture started by [`ty_repr_begin`] and returns what
/// was printed into it as a fresh `str`.
#[unsafe(no_mangle)]
pub extern "C" fn ty_repr_end() -> *mut u8 {
    let captured = out().captures.pop().flatten().unwrap_or_default();
    str_new(&captured)
}

/// Lets user code write to stdout while a capture is open: the generated
/// code calls it before a `__repr__` it runs to render an element, so that
/// the method's own `print`s are not mistaken for the element's text
/// (DESIGN §3.11). Paired with [`ty_repr_resume`]; nests with captures.
#[unsafe(no_mangle)]
pub extern "C" fn ty_repr_suspend() {
    out().captures.push(None);
}

/// Writes `data` unbuffered to standard error in one request under the
/// standard-stream write policy (RFC-0010 §4.2 #1, #9).
pub(crate) fn write_stderr_raw(data: &[u8]) {
    if data.is_empty() {
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    write_standard_fd(2, data);
    #[cfg(target_arch = "wasm32")]
    let _ = DirectHostWriter(2).write(data);
}

/// Starts assembling an `eprint` line (RFC-0010 §4.2 #2, §4.12 #3–#4).
#[unsafe(no_mangle)]
pub extern "C" fn ty_eprint_begin() {
    out().captures.push(Some(Vec::new()));
}

/// Appends the trailing newline to the `eprint` line buffer, flushes pending
/// standard output, and writes the complete line to standard error in one
/// request (RFC-0010 §4.2 #1–#2, #4).
#[unsafe(no_mangle)]
pub extern "C" fn ty_eprint_end() {
    let mut line = out().captures.pop().flatten().unwrap_or_default();
    line.push(b'\n');
    ty_rt_flush_stdout();
    write_stderr_raw(&line);
}

/// `std.io.write(data: bytes | str)`: writes `n` raw bytes to buffered
/// standard output without a newline (RFC-0010 §4.2 #3).
///
/// # Safety
///
/// `data` must point to `n` readable bytes when `n > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_io_write(data: *const u8, n: i64) {
    let Ok(len) = usize::try_from(n) else {
        return;
    };
    if len == 0 {
        return;
    }
    // SAFETY: Caller guarantees `data` points to `len` readable bytes.
    let slice = unsafe { crate::bytes(data, len) };
    out().write_stdout_raw(slice);
}

/// `std.io.write_err(data: bytes | str)`: flushes pending standard output and
/// writes `n` raw bytes to unbuffered standard error in one request
/// (RFC-0010 §4.2 #3–#4).
///
/// # Safety
///
/// `data` must point to `n` readable bytes when `n > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_io_write_err(data: *const u8, n: i64) {
    let Ok(len) = usize::try_from(n) else {
        return;
    };
    if len == 0 {
        return;
    }
    // SAFETY: Caller guarantees `data` points to `len` readable bytes.
    let slice = unsafe { crate::bytes(data, len) };
    ty_rt_flush_stdout();
    write_stderr_raw(slice);
}

/// Ends the innermost [`ty_repr_suspend`]: printing goes back to the capture
/// that was open, if any.
#[unsafe(no_mangle)]
pub extern "C" fn ty_repr_resume() {
    out().captures.pop();
}

/// Writes a NUL-terminated C string directly to file descriptor 1, bypassing
/// the buffered sink and the capture stack, so `typhoon fmt` can report write
/// errors (full pipes, `/dev/full`, closed readers) without the buffering layer
/// swallowing them (RFC-0010 §4.2 #9).
///
/// Flushes the buffered stdout first so this output arrives after anything
/// `print` emitted. Short writes, `EINTR` and `EAGAIN`/`EWOULDBLOCK` are
/// retried (the last via `poll(POLLOUT)`); a broken pipe ends the process with
/// `SIGPIPE`; every other error returns `-errno` so the caller can report it.
/// Returns `0` on success.
///
/// # Safety
///
/// `text` must point at a NUL-terminated C string.
#[cfg(not(target_arch = "wasm32"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn typhoon_fmt_write_stdout(text: *const u8) -> libc::c_int {
    use crate::blocking::{MAX_WRITE_CHUNK, POLLOUT, StreamWriteError, raw_write_with, wait_for};
    use std::ffi::{CStr, c_char};

    flush_out();
    if text.is_null() {
        return 0;
    }
    // SAFETY: Caller guarantees `text` is a NUL-terminated C string.
    let mut data: &[u8] = unsafe { CStr::from_ptr(text.cast::<c_char>()) }.to_bytes();
    while !data.is_empty() {
        let res = raw_write_with(data, MAX_WRITE_CHUNK, |ptr, len| {
            // SAFETY: `ptr` points to `len` readable bytes from `data`.
            unsafe { libc::write(1, ptr, len) }
        });
        match res {
            Ok(0) => return -libc::EIO,
            Ok(n) => {
                let step = n.min(data.len());
                data = &data[step..];
            }
            Err(StreamWriteError::Interrupted) => {}
            Err(StreamWriteError::WouldBlock) => {
                if wait_for(1, POLLOUT).is_err() {
                    return -crate::errno::get();
                }
            }
            Err(StreamWriteError::BrokenPipe) => {
                crate::process::end_by_signal(libc::SIGPIPE);
            }
            Err(StreamWriteError::Other) => return -crate::errno::get(),
        }
    }
    0
}

/// Whether standard error is a terminal: `1` if it is, `0` if it is not or is
/// closed. The compiler asks before it writes diagnostics in colour.
#[cfg(not(target_arch = "wasm32"))]
#[unsafe(no_mangle)]
pub extern "C" fn typhoon_stderr_is_tty() -> libc::c_int {
    // SAFETY: `isatty` takes any descriptor number and reports a bad one as `0`.
    unsafe { libc::isatty(libc::STDERR_FILENO) }
}

#[cfg(test)]
#[path = "stdout_tests.rs"]
mod tests;
