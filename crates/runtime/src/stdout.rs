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
use std::io::{BufWriter, Stdout};

#[cfg(not(target_arch = "wasm32"))]
use crate::blocking::Blocking;

use crate::str_new;

/// The buffered sink `print` writes to: the process's stdout natively, and a
/// buffer drained through `host_write` on wasm.
#[cfg(not(target_arch = "wasm32"))]
type OutSink = BufWriter<Blocking<Stdout>>;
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
        sink: BufWriter::with_capacity(64 * 1024, Blocking::new(1, io::stdout())),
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

/// Ends the innermost [`ty_repr_suspend`]: printing goes back to the capture
/// that was open, if any.
#[unsafe(no_mangle)]
pub extern "C" fn ty_repr_resume() {
    out().captures.pop();
}
