//! `typhoon-runtime` — the C-ABI runtime linked into every Typhoon binary.
//!
//! See `docs/DESIGN.md` §5 (memory management) and §6.1 (crate layout).
//!
//! The crate is built as a `staticlib` (`libtyphoon_runtime.a`). Generated LLVM
//! IR declares the `ty_*` symbols below and `clang` links the archive together
//! with Boehm GC (`-lgc`) into the final executable:
//!
//! ```sh
//! clang -O2 out.ll libtyphoon_runtime.a -lgc -o out
//! ```
//!
//! # Calling contract
//!
//! * [`ty_rt_init`] must be called once, first, from `main`.
//! * `print(a, b)` is lowered to `print_a` / [`ty_print_sep`] / `print_b` /
//!   [`ty_print_end`] (DESIGN §4.6: single space separator, trailing newline);
//!   a `str` inside a container is printed with [`ty_print_str_repr`] instead.
//! * a `str` value is a pointer to `{ byte_len: i64, char_len: i64, bytes }`
//!   and a `list<T>` value a pointer to a [`TyList`]; both layouts are part of
//!   the ABI and are documented where they are defined.
//! * stdout is buffered process-wide; it is flushed by [`ty_rt_exit`],
//!   [`ty_panic`] and by an `atexit` hook installed by [`ty_rt_init`], so a
//!   plain `return 0` from `main` still produces complete output.

use std::io::{self, Write};
use std::sync::{Mutex, MutexGuard, OnceLock};

#[cfg(not(target_arch = "wasm32"))]
use std::ffi::{c_int, c_void};
#[cfg(not(target_arch = "wasm32"))]
use std::io::{BufWriter, Stdout};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Once;

// Boehm-Demers-Weiser GC. Declared only: the archive does not link it, the
// final `clang` invocation does (`-lgc`). The wasm build has no GC at all
// (DESIGN §6.2.1), so it does not declare these symbols either.
#[cfg(not(target_arch = "wasm32"))]
unsafe extern "C" {
    fn GC_init();
    // Unused in `cfg(test)`, where allocation goes through Rust's allocator;
    // see `raw_alloc`.
    #[cfg_attr(test, allow(dead_code))]
    fn GC_malloc(n: usize) -> *mut c_void;
    #[cfg_attr(test, allow(dead_code))]
    fn GC_malloc_atomic(n: usize) -> *mut c_void;
    fn atexit(cb: extern "C" fn()) -> c_int;
}

// The two functions the wasm build imports from its host (DESIGN §6.2.1).
//
// `wasm32-unknown-unknown` has no operating system: there is no `stdout` to
// write to and no process to exit, so the embedder (the JS loader in
// `crates/driver/assets/loader.js`, or the `wasmtime` harness in the golden
// tests) supplies both:
//
// * `host_write(fd, ptr, len)` writes `len` bytes of the module's memory to
//   file descriptor `fd` (1 = stdout, 2 = stderr);
// * `host_exit(code)` reports the program's exit code; the host is expected to
//   unwind or terminate, and the runtime traps right afterwards in case it
//   returns.
//
// They are imported from the `env` module, which is where an undecorated
// `extern "C"` block lands.
#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "env")]
unsafe extern "C" {
    fn host_write(fd: i32, ptr: *const u8, len: usize);
    fn host_exit(code: i32);
}

/// Exit code used for every runtime panic (matches Rust's own convention).
pub const PANIC_EXIT_CODE: i32 = 101;

// ---------------------------------------------------------------------------
// Buffered stdout
// ---------------------------------------------------------------------------

/// The buffered sink `print` writes to: the process's stdout natively, and a
/// buffer drained through [`host_write`] on wasm.
#[cfg(not(target_arch = "wasm32"))]
type OutSink = BufWriter<Stdout>;
#[cfg(target_arch = "wasm32")]
type OutSink = HostOut;

/// A buffered writer over the host's `host_write` (wasm only).
///
/// The buffer is drained when it grows past [`HostOut::CAPACITY`], at the end
/// of every `print` (see [`ty_print_end`]) and on exit, so a browser or a test
/// harness sees output line by line rather than only when the program stops.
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
            unsafe { host_write(self.fd, self.buf.as_ptr(), self.buf.len()) };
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

impl Write for Output {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        match self.captures.last_mut() {
            Some(Some(buf)) => {
                buf.extend_from_slice(data);
                Ok(data.len())
            }
            Some(None) | None => self.sink.write(data),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.sink.flush()
    }
}

static OUT: OnceLock<Mutex<Output>> = OnceLock::new();

/// A fresh buffered stdout.
#[cfg(not(target_arch = "wasm32"))]
fn new_out() -> Mutex<Output> {
    Mutex::new(Output {
        sink: BufWriter::with_capacity(64 * 1024, io::stdout()),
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
fn out() -> MutexGuard<'static, Output> {
    OUT.get_or_init(new_out)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Flushes the buffered stdout, ignoring errors (nothing sensible to do).
fn flush_out() {
    let _ = out().flush();
}

#[cfg(not(target_arch = "wasm32"))]
extern "C" fn flush_at_exit() {
    flush_out();
}

// ---------------------------------------------------------------------------
// Lifecycle
// ---------------------------------------------------------------------------

/// Initialises the runtime: starts Boehm GC and installs the stdout flush hook.
///
/// Must be the first runtime call made by a Typhoon program. Calling it more
/// than once, or from several threads at once, is harmless: the work happens
/// exactly once (Boehm's `GC_init` is not itself reentrant).
#[cfg(not(target_arch = "wasm32"))]
#[unsafe(no_mangle)]
pub extern "C" fn ty_rt_init() {
    static INIT: Once = Once::new();
    INIT.call_once(|| unsafe {
        GC_init();
        atexit(flush_at_exit);
    });
}

/// Initialises the runtime. On wasm there is nothing to do: memory comes from
/// the module's own allocator and the host owns the exit path, so the entry
/// point still calls this only to keep both backends' `_start` identical.
#[cfg(target_arch = "wasm32")]
#[unsafe(no_mangle)]
pub extern "C" fn ty_rt_init() {}

/// Flushes stdout and terminates the process with `code`.
#[cfg(not(target_arch = "wasm32"))]
#[unsafe(no_mangle)]
pub extern "C" fn ty_rt_exit(code: i32) -> ! {
    flush_out();
    std::process::exit(code)
}

/// Flushes stdout, reports `code` to the host and traps.
///
/// wasm has no process to exit: the host is told the exit code through
/// `host_exit` (the JS loader throws a sentinel there, the test harness
/// records it) and the module then traps, so nothing after the call can run
/// even if the host returns.
#[cfg(target_arch = "wasm32")]
#[unsafe(no_mangle)]
pub extern "C" fn ty_rt_exit(code: i32) -> ! {
    flush_out();
    unsafe { host_exit(code) };
    core::arch::wasm32::unreachable()
}

// ---------------------------------------------------------------------------
// Allocation
// ---------------------------------------------------------------------------

/// The raw block allocator behind [`ty_alloc`] and [`ty_alloc_atomic`].
///
/// In a real Typhoon binary this is Boehm GC. Under `cargo test` it is Rust's
/// allocator instead, because `cargo test` runs every test on its own thread
/// and those threads are not registered with the GC — a Typhoon program is
/// single-threaded, so the runtime never calls `GC_register_my_thread`, and
/// allocating from an unregistered thread makes Boehm collect live objects and
/// abort in `thread_suspend`. The GC path itself is covered end to end by the
/// golden suite (`tests/run/gc_stress.ty` in particular), which runs real
/// compiled programs.
#[cfg(all(not(test), not(target_arch = "wasm32")))]
fn raw_alloc(size: usize, atomic: bool) -> *mut u8 {
    unsafe {
        if atomic {
            GC_malloc_atomic(size) as *mut u8
        } else {
            GC_malloc(size) as *mut u8
        }
    }
}

/// The allocator used by `cargo test` and by the wasm build.
///
/// On wasm it is the whole story: v1 of the wasm backend has no collector
/// (DESIGN §6.2.1), so memory is allocated from Rust's global allocator and
/// never given back. A program that allocates without bound therefore runs out
/// of memory instead of collecting; those golden cases carry `# wasm: skip`.
#[cfg(any(test, target_arch = "wasm32"))]
fn raw_alloc(size: usize, _atomic: bool) -> *mut u8 {
    // Leaked on purpose: a test process is short lived, and a Typhoon value
    // is never freed explicitly.
    let layout = std::alloc::Layout::from_size_align(size.max(1), 8).expect("a valid layout");
    unsafe { std::alloc::alloc(layout) }
}

/// Allocates `size` GC-traced bytes. The block *is* scanned for pointers.
///
/// Aborts the process with `panic: out of memory` when the GC cannot satisfy
/// the request. Never returns null.
#[unsafe(no_mangle)]
pub extern "C" fn ty_alloc(size: usize) -> *mut u8 {
    let p = raw_alloc(size, false);
    if p.is_null() {
        out_of_memory();
    }
    p
}

/// Allocates `size` GC-managed bytes that are known to contain no pointers
/// (string bytes, `list<int>` payloads, …). The block is *not* scanned.
///
/// Aborts the process with `panic: out of memory` when the GC cannot satisfy
/// the request. Never returns null.
#[unsafe(no_mangle)]
pub extern "C" fn ty_alloc_atomic(size: usize) -> *mut u8 {
    let p = raw_alloc(size, true);
    if p.is_null() {
        out_of_memory();
    }
    p
}

fn out_of_memory() -> ! {
    let msg = b"out of memory";
    unsafe { ty_panic(msg.as_ptr(), msg.len()) }
}

// ---------------------------------------------------------------------------
// Panics
// ---------------------------------------------------------------------------

/// Aborts the program with `panic: <msg>` on stderr and exit code 101.
///
/// # Safety
///
/// `msg_ptr` must point to `msg_len` readable bytes (UTF-8 is expected but not
/// required; the bytes are written verbatim).
#[cfg(not(target_arch = "wasm32"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_panic(msg_ptr: *const u8, msg_len: usize) -> ! {
    flush_out();
    let msg = unsafe { bytes(msg_ptr, msg_len) };
    let mut err = io::stderr().lock();
    let _ = write_panic(&mut err, msg);
    let _ = err.flush();
    std::process::exit(PANIC_EXIT_CODE)
}

/// Aborts the program with `panic: <msg>` on the host's stderr and exit code
/// 101, then traps.
///
/// # Safety
///
/// `msg_ptr` must point to `msg_len` readable bytes.
#[cfg(target_arch = "wasm32")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_panic(msg_ptr: *const u8, msg_len: usize) -> ! {
    flush_out();
    // Deliberately *not* [`write_panic`]: the most likely reason a wasm program
    // panics is that it ran out of memory (v1 has no collector), and at that
    // point even the seven bytes of `panic: ` cannot be buffered — the
    // allocation would fail, Rust would call the allocation error handler, and
    // the program would abort with an opaque `unreachable` trap instead of
    // reporting the panic. Three writes straight to the host allocate nothing.
    unsafe {
        host_write(2, b"panic: ".as_ptr(), 7);
        if msg_len > 0 {
            host_write(2, msg_ptr, msg_len);
        }
        host_write(2, b"\n".as_ptr(), 1);
        host_exit(PANIC_EXIT_CODE);
    }
    core::arch::wasm32::unreachable()
}

/// Renders a panic message: `panic: <msg>\n`.
pub fn write_panic(w: &mut impl Write, msg: &[u8]) -> io::Result<()> {
    w.write_all(b"panic: ")?;
    w.write_all(msg)?;
    w.write_all(b"\n")
}

// ---------------------------------------------------------------------------
// print
// ---------------------------------------------------------------------------

/// Writes an `int` in decimal (DESIGN §4.6).
pub fn write_int(w: &mut impl Write, value: i64) -> io::Result<()> {
    let mut buf = itoa(value);
    w.write_all(buf.as_bytes_mut())
}

/// Writes a `float` using Python's `repr(float)` spelling (DESIGN §4.6).
pub fn write_float(w: &mut impl Write, value: f64) -> io::Result<()> {
    w.write_all(format_float(value).as_bytes())
}

/// Writes a `bool` as `True` / `False` (DESIGN §4.6).
pub fn write_bool(w: &mut impl Write, value: u8) -> io::Result<()> {
    w.write_all(if value != 0 {
        b"True" as &[u8]
    } else {
        b"False"
    })
}

/// Writes a `str` verbatim, without quotes (DESIGN §4.6).
pub fn write_str(w: &mut impl Write, value: &[u8]) -> io::Result<()> {
    w.write_all(value)
}

/// Writes `None` (DESIGN §4.6).
pub fn write_none(w: &mut impl Write) -> io::Result<()> {
    w.write_all(b"None")
}

/// Writes the separator between two `print` arguments: a single space.
pub fn write_sep(w: &mut impl Write) -> io::Result<()> {
    w.write_all(b" ")
}

/// Writes the terminator of a `print` call: a newline.
pub fn write_end(w: &mut impl Write) -> io::Result<()> {
    w.write_all(b"\n")
}

/// Prints an `int`.
#[unsafe(no_mangle)]
pub extern "C" fn ty_print_int(value: i64) {
    let _ = write_int(&mut *out(), value);
}

/// Prints a `float` in Python `repr` form.
#[unsafe(no_mangle)]
pub extern "C" fn ty_print_float(value: f64) {
    let _ = write_float(&mut *out(), value);
}

/// Prints a `bool` as `True` / `False`.
#[unsafe(no_mangle)]
pub extern "C" fn ty_print_bool(value: u8) {
    let _ = write_bool(&mut *out(), value);
}

/// Prints a `str` given as pointer + byte length.
///
/// # Safety
///
/// `ptr` must point to `len` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_print_str(ptr: *const u8, len: usize) {
    let s = unsafe { bytes(ptr, len) };
    let _ = write_str(&mut *out(), s);
}

/// Prints `None`.
#[unsafe(no_mangle)]
pub extern "C" fn ty_print_none() {
    let _ = write_none(&mut *out());
}

/// Prints the single-space separator between `print` arguments.
#[unsafe(no_mangle)]
pub extern "C" fn ty_print_sep() {
    let _ = write_sep(&mut *out());
}

/// Prints the trailing newline of a `print` call.
///
/// On wasm the buffer is handed to the host here, so that output streams line
/// by line (a browser playground shows a long-running program's progress, and
/// a program killed by a timeout still shows what it printed).
#[unsafe(no_mangle)]
pub extern "C" fn ty_print_end() {
    let mut sink = out();
    let _ = write_end(&mut *sink);
    #[cfg(target_arch = "wasm32")]
    let _ = sink.flush();
}

/// Reads `len` bytes at `ptr` as a slice, tolerating a null pointer when
/// `len == 0`.
///
/// # Safety
///
/// `ptr` must point to `len` readable bytes (or `len` must be zero).
unsafe fn bytes<'a>(ptr: *const u8, len: usize) -> &'a [u8] {
    if len == 0 {
        return &[];
    }
    debug_assert!(!ptr.is_null());
    unsafe { std::slice::from_raw_parts(ptr, len) }
}

// ---------------------------------------------------------------------------
// Integer formatting
// ---------------------------------------------------------------------------

/// A tiny stack buffer holding the decimal spelling of an `i64`.
struct IntBuf {
    buf: [u8; 20],
    len: usize,
}

impl IntBuf {
    fn as_bytes_mut(&mut self) -> &[u8] {
        &self.buf[..self.len]
    }
}

/// Formats `value` in decimal without allocating.
fn itoa(value: i64) -> IntBuf {
    let mut tmp = [0u8; 20];
    let mut n = 0usize;
    let negative = value < 0;
    // Use the unsigned magnitude so that i64::MIN is handled correctly.
    let mut mag = value.unsigned_abs();
    loop {
        tmp[n] = b'0' + (mag % 10) as u8;
        n += 1;
        mag /= 10;
        if mag == 0 {
            break;
        }
    }
    let mut buf = [0u8; 20];
    let mut len = 0usize;
    if negative {
        buf[0] = b'-';
        len = 1;
    }
    while n > 0 {
        n -= 1;
        buf[len] = tmp[n];
        len += 1;
    }
    IntBuf { buf, len }
}

// ---------------------------------------------------------------------------
// Float formatting (Python `repr(float)`)
// ---------------------------------------------------------------------------

/// Splits a Rust `LowerExp` rendering (`d[.ddd]e<exp>`) into mantissa and
/// decimal exponent.
fn split_exp(repr: &str) -> (&str, i32) {
    let (mantissa, exp) = repr.split_once('e').expect("LowerExp always emits `e`");
    let exp = exp
        .parse()
        .expect("LowerExp always emits an integer exponent");
    (mantissa, exp)
}

/// Formats `value` exactly the way CPython's `repr(float)` does.
///
/// The rules (DESIGN §4.6) are:
///
/// * shortest representation that round-trips through `f64`;
/// * fixed notation while `-4 < decpt <= 16`, where `decpt` is the position of
///   the decimal point (`value = 0.<digits> * 10^decpt`), otherwise exponent
///   notation with a signed, at-least-two-digit exponent (`1e+16`, `1e-05`);
/// * the result always contains a `.` or an `e`, so `5.0` never prints as `5`;
/// * `inf`, `-inf`, `nan`, and a signed `-0.0`.
///
/// ```
/// # use typhoon_runtime::format_float;
/// assert_eq!(format_float(5.0), "5.0");
/// assert_eq!(format_float(1e16), "1e+16");
/// assert_eq!(format_float(1e-5), "1e-05");
/// ```
pub fn format_float(value: f64) -> String {
    if value.is_nan() {
        return "nan".to_string();
    }
    if value.is_infinite() {
        return if value < 0.0 { "-inf" } else { "inf" }.to_string();
    }

    let negative = value.is_sign_negative();
    let sign = if negative { "-" } else { "" };
    if value == 0.0 {
        return format!("{sign}0.0");
    }

    // Rust's `LowerExp` for f64 emits the shortest round-trip digit string as
    // `d[.ddd]e<exp>`. It agrees with CPython's `dtoa` everywhere except on an
    // exact tie, where two equally-short, equally-distant decimals both
    // round-trip: Rust rounds half away from zero, CPython rounds half to even
    // (`repr(-2227059643032627.25)` is `-2227059643032627.2`, not `...3`).
    //
    // A tie can only be resolved differently when Rust's last digit came out
    // odd, so in that case we re-render the same number of significant digits
    // with `{:.*e}`, which *does* round half to even, and use that instead.
    let repr = format!("{:e}", value.abs());
    let (mantissa, exp) = split_exp(&repr);
    let significant = mantissa.len() - usize::from(mantissa.contains('.'));
    let owned;
    let (mantissa, exp) = if mantissa.as_bytes()[mantissa.len() - 1] % 2 == 1 {
        owned = format!("{:.*e}", significant - 1, value.abs());
        split_exp(&owned)
    } else {
        (mantissa, exp)
    };

    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let digits = digits.trim_end_matches('0');
    let digits = if digits.is_empty() { "0" } else { digits };

    // `decpt` counts the digits that belong in front of the decimal point.
    let decpt = exp + 1;

    if decpt <= -4 || decpt > 16 {
        // Exponent notation. CPython does not pad the mantissa with `.0` here.
        let e = decpt - 1;
        let (esign, emag) = if e < 0 { ("-", -e) } else { ("+", e) };
        let mut s = String::with_capacity(digits.len() + 8);
        s.push_str(sign);
        s.push_str(&digits[..1]);
        if digits.len() > 1 {
            s.push('.');
            s.push_str(&digits[1..]);
        }
        s.push('e');
        s.push_str(esign);
        if emag < 10 {
            s.push('0');
        }
        s.push_str(&emag.to_string());
        return s;
    }

    let mut s = String::with_capacity(digits.len() + 20);
    s.push_str(sign);
    if decpt <= 0 {
        s.push_str("0.");
        for _ in 0..-decpt {
            s.push('0');
        }
        s.push_str(digits);
    } else {
        let decpt = decpt as usize;
        if decpt >= digits.len() {
            s.push_str(digits);
            for _ in 0..(decpt - digits.len()) {
                s.push('0');
            }
            s.push_str(".0");
        } else {
            s.push_str(&digits[..decpt]);
            s.push('.');
            s.push_str(&digits[decpt..]);
        }
    }
    s
}

// ---------------------------------------------------------------------------
// Strings
// ---------------------------------------------------------------------------

/// A `str` value: a pointer to `{ byte_len: i64, char_len: i64, bytes: [u8;
/// byte_len] }` on the GC heap.
///
/// The header is what the compiler passes around; string literals are emitted
/// as private LLVM constants with exactly this layout, so a literal costs no
/// allocation at all. The payload holds no pointers, so it is allocated with
/// [`ty_alloc_atomic`] and never scanned.
///
/// Both lengths are stored as `i64` to match the `int` type and to keep the
/// bytes 8-byte aligned. `char_len` is the number of Unicode code points, i.e.
/// exactly what `len(s)` returns (DESIGN §4.1: `str` is an immutable UTF-8
/// value with Python semantics); caching it keeps `len` O(1) while every
/// internal operation still works on bytes.
const STR_HEADER: usize = 16;

/// Byte offset of the `char_len` field inside a string header.
const STR_CHAR_LEN_OFFSET: usize = 8;

/// The number of Unicode code points in well-formed UTF-8 `bytes`.
///
/// Every code point starts at a byte that is *not* a continuation byte
/// (`0b10xx_xxxx`), so one branch-free pass over the payload is enough.
///
/// ```
/// # use typhoon_runtime::char_count;
/// assert_eq!(char_count("台风".as_bytes()), 2);
/// ```
pub fn char_count(bytes: &[u8]) -> i64 {
    bytes.iter().filter(|b| (*b & 0xC0) != 0x80).count() as i64
}

/// The length in bytes of the UTF-8 sequence introduced by the lead byte
/// `lead` (1..=4).
///
/// Continuation bytes and the invalid lead bytes `0xF8..=0xFF` report `1`, so
/// that a malformed string still advances one byte at a time instead of
/// looping forever or running off the end.
pub fn utf8_seq_len(lead: u8) -> usize {
    match lead {
        0x00..=0xBF => 1,
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF7 => 4,
        _ => 1,
    }
}

/// Allocates an uninitialised string of `byte_len` bytes whose header already
/// records `char_len` code points, and returns the header.
///
/// # Safety
///
/// The caller must initialise all `byte_len` payload bytes before the value is
/// handed to any other function, and `char_len` must be the true code point
/// count of those bytes.
unsafe fn str_alloc(byte_len: usize, char_len: i64) -> *mut u8 {
    let p = ty_alloc_atomic(STR_HEADER + byte_len);
    unsafe {
        std::ptr::write_unaligned(p as *mut i64, byte_len as i64);
        std::ptr::write_unaligned(p.add(STR_CHAR_LEN_OFFSET) as *mut i64, char_len);
    }
    p
}

/// Copies `bytes` into a fresh GC-allocated string, counting its code points.
pub fn str_new(bytes: &[u8]) -> *mut u8 {
    str_new_with_char_len(bytes, char_count(bytes))
}

/// Copies `bytes` into a fresh GC-allocated string whose code point count is
/// already known — an ASCII rendering, a concatenation, a case mapping.
///
/// `char_len` must be the true code point count of `bytes`; anything else
/// makes `len(s)` lie.
pub fn str_new_with_char_len(bytes: &[u8], char_len: i64) -> *mut u8 {
    unsafe {
        let p = str_alloc(bytes.len(), char_len);
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p.add(STR_HEADER), bytes.len());
        p
    }
}

/// Copies pure-ASCII `bytes` — the rendering of an `int`, a `float` or a
/// `bool` — into a fresh string, where one byte is always one code point.
fn ascii_str_new(bytes: &[u8]) -> *mut u8 {
    debug_assert!(bytes.is_ascii());
    str_new_with_char_len(bytes, bytes.len() as i64)
}

/// The payload of a string value.
///
/// # Safety
///
/// `s` must point at a well-formed string header.
pub unsafe fn str_bytes<'a>(s: *const u8) -> &'a [u8] {
    unsafe {
        let len = std::ptr::read_unaligned(s as *const i64) as usize;
        bytes(s.add(STR_HEADER), len)
    }
}

/// The number of Unicode code points in a string value: `len(s)`, in O(1).
///
/// # Safety
///
/// `s` must point at a well-formed string header.
pub unsafe fn str_char_len(s: *const u8) -> i64 {
    unsafe { std::ptr::read_unaligned(s.add(STR_CHAR_LEN_OFFSET) as *const i64) }
}

/// A statically allocated one-byte string, laid out exactly like a heap one:
/// `byte_len`, `char_len`, the payload byte, and padding back up to the
/// 8-byte alignment every string header has.
#[repr(C, align(8))]
#[derive(Clone, Copy)]
struct AsciiStr {
    byte_len: i64,
    char_len: i64,
    byte: u8,
    _padding: [u8; 7],
}

/// The static string holding the single byte `byte`.
const fn ascii_str(byte: u8) -> AsciiStr {
    AsciiStr {
        byte_len: 1,
        char_len: 1,
        byte,
        _padding: [0; 7],
    }
}

// The layout of an entry has to match a heap string exactly, because
// `ty_str_char_at` hands entries out as ordinary `str` values. This also reads
// the fields, which are otherwise only ever observed through a raw pointer.
const _: () = {
    let entry = ascii_str(b'A');
    assert!(entry.byte_len == 1 && entry.char_len == 1 && entry.byte == b'A');
    assert!(size_of::<AsciiStr>() == STR_HEADER + 8);
    assert!(align_of::<AsciiStr>() == 8);
};

/// The 128 one-byte ASCII strings, so that iterating over ASCII text
/// ([`ty_str_char_at`]) allocates nothing at all.
static ASCII_STRS: [AsciiStr; 128] = {
    let mut table = [ascii_str(0); 128];
    let mut i = 0usize;
    while i < 128 {
        table[i] = ascii_str(i as u8);
        i += 1;
    }
    table
};

/// The static one-byte `str` for the ASCII byte `byte` (which must be < 0x80).
fn ascii_str_value(byte: u8) -> *const u8 {
    debug_assert!(byte < 0x80);
    &raw const ASCII_STRS[byte as usize] as *const u8
}

/// Concatenates two strings into a new one (`str` is immutable).
///
/// # Safety
///
/// Both arguments must point at well-formed string headers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_str_concat(a: *const u8, b: *const u8) -> *mut u8 {
    unsafe {
        let char_len = str_char_len(a) + str_char_len(b);
        let (a, b) = (str_bytes(a), str_bytes(b));
        let out = str_alloc(a.len() + b.len(), char_len);
        std::ptr::copy_nonoverlapping(a.as_ptr(), out.add(STR_HEADER), a.len());
        std::ptr::copy_nonoverlapping(b.as_ptr(), out.add(STR_HEADER + a.len()), b.len());
        out
    }
}

/// Byte-wise string equality, `1` for equal.
///
/// # Safety
///
/// Both arguments must point at well-formed string headers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_str_eq(a: *const u8, b: *const u8) -> u8 {
    unsafe { u8::from(str_bytes(a) == str_bytes(b)) }
}

/// Renders an `int` the way `print` does.
#[unsafe(no_mangle)]
pub extern "C" fn ty_str_from_int(value: i64) -> *mut u8 {
    let mut buf = itoa(value);
    ascii_str_new(buf.as_bytes_mut())
}

/// Renders a `float` the way `print` does (shortest round-trip, always a `.`).
#[unsafe(no_mangle)]
pub extern "C" fn ty_str_from_float(value: f64) -> *mut u8 {
    ascii_str_new(format_float(value).as_bytes())
}

/// Renders a `bool` as `True` / `False`.
#[unsafe(no_mangle)]
pub extern "C" fn ty_str_from_bool(value: u8) -> *mut u8 {
    ascii_str_new(if value != 0 { b"True" } else { b"False" })
}

/// Renders a `float` with exactly `precision` digits after the point, the
/// `{x:.Nf}` format spec of DESIGN section 3.7.
///
/// Non-finite values ignore the precision and render as `inf`, `-inf`, `nan`,
/// which is what Python's `format` does.
#[unsafe(no_mangle)]
pub extern "C" fn ty_str_from_float_fixed(value: f64, precision: i64) -> *mut u8 {
    ascii_str_new(format_fixed(value, precision).as_bytes())
}

/// The text of `{value:.<precision>f}`.
pub fn format_fixed(value: f64, precision: i64) -> String {
    if !value.is_finite() {
        return format_float(value);
    }
    let precision = precision.clamp(0, 32) as usize;
    format!("{value:.precision$}")
}

// ---------------------------------------------------------------------------
// String queries
// ---------------------------------------------------------------------------

/// Byte-wise lexicographic comparison: `-1`, `0` or `1`.
///
/// UTF-8 orders code points and their encodings the same way, so this is also
/// the code point order Python compares strings by.
pub fn str_cmp(a: &[u8], b: &[u8]) -> i64 {
    match a.cmp(b) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    }
}

/// The byte offset of the first occurrence of `needle` in `haystack`.
///
/// An empty needle occurs at offset `0`, as in Python.
pub fn str_find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// `haystack.find(needle)`: the index of the first occurrence **in code
/// points**, or `-1` when there is none.
pub fn str_find_chars(haystack: &[u8], needle: &[u8]) -> i64 {
    match str_find_bytes(haystack, needle) {
        Some(offset) => char_count(&haystack[..offset]),
        None => -1,
    }
}

/// Whether `b` is one of the ASCII characters Python's `str.strip()` removes:
/// space, `\t`, `\n`, `\r`, `\x0b`, `\x0c`.
///
/// This is deliberately *not* `u8::is_ascii_whitespace`, which leaves `\x0b`
/// in place.
pub fn is_ascii_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

/// `s.strip()`: `bytes` without the ASCII whitespace at either end.
pub fn str_strip(bytes: &[u8]) -> &[u8] {
    let mut start = 0usize;
    let mut end = bytes.len();
    while start < end && is_ascii_space(bytes[start]) {
        start += 1;
    }
    while end > start && is_ascii_space(bytes[end - 1]) {
        end -= 1;
    }
    &bytes[start..end]
}

/// Byte-wise lexicographic comparison of two strings: `-1`, `0` or `1`.
///
/// # Safety
///
/// Both arguments must point at well-formed string headers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_str_cmp(a: *const u8, b: *const u8) -> i64 {
    unsafe { str_cmp(str_bytes(a), str_bytes(b)) }
}

/// `1` when `needle` is a substring of `s`; an empty needle is contained in
/// every string.
///
/// # Safety
///
/// Both arguments must point at well-formed string headers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_str_contains(s: *const u8, needle: *const u8) -> u8 {
    unsafe { u8::from(str_find_bytes(str_bytes(s), str_bytes(needle)).is_some()) }
}

/// `1` when `s` starts with `prefix`.
///
/// # Safety
///
/// Both arguments must point at well-formed string headers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_str_startswith(s: *const u8, prefix: *const u8) -> u8 {
    unsafe { u8::from(str_bytes(s).starts_with(str_bytes(prefix))) }
}

/// `1` when `s` ends with `suffix`.
///
/// # Safety
///
/// Both arguments must point at well-formed string headers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_str_endswith(s: *const u8, suffix: *const u8) -> u8 {
    unsafe { u8::from(str_bytes(s).ends_with(str_bytes(suffix))) }
}

/// `s.find(needle)`: the code point index of the first occurrence, or `-1`.
///
/// # Safety
///
/// Both arguments must point at well-formed string headers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_str_find(s: *const u8, needle: *const u8) -> i64 {
    unsafe { str_find_chars(str_bytes(s), str_bytes(needle)) }
}

// ---------------------------------------------------------------------------
// String transforms (`str` is immutable: every one returns a new string)
// ---------------------------------------------------------------------------

/// Copies `s` through a byte-wise map that preserves both lengths.
///
/// # Safety
///
/// `s` must point at a well-formed string header, and `map` must map every
/// byte to one that keeps the payload's UTF-8 structure intact — which, for
/// the ASCII case mappings, means leaving every byte >= 0x80 alone.
unsafe fn str_map(s: *const u8, map: fn(&u8) -> u8) -> *mut u8 {
    unsafe {
        let src = str_bytes(s);
        let out = str_alloc(src.len(), str_char_len(s));
        let dst = std::slice::from_raw_parts_mut(out.add(STR_HEADER), src.len());
        for (d, b) in dst.iter_mut().zip(src) {
            *d = map(b);
        }
        out
    }
}

/// `s.upper()`, ASCII-only: `a`..`z` are upper-cased, every other byte —
/// including all of UTF-8's multi-byte sequences — passes through unchanged.
///
/// # Safety
///
/// `s` must point at a well-formed string header.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_str_upper(s: *const u8) -> *mut u8 {
    unsafe { str_map(s, u8::to_ascii_uppercase) }
}

/// `s.lower()`, ASCII-only: `A`..`Z` are lower-cased, every other byte passes
/// through unchanged.
///
/// # Safety
///
/// `s` must point at a well-formed string header.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_str_lower(s: *const u8) -> *mut u8 {
    unsafe { str_map(s, u8::to_ascii_lowercase) }
}

/// `s.strip()`: a new string without the ASCII whitespace at either end.
///
/// # Safety
///
/// `s` must point at a well-formed string header.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_str_strip(s: *const u8) -> *mut u8 {
    unsafe {
        let src = str_bytes(s);
        let kept = str_strip(src);
        // Only ASCII bytes are stripped, and each of them is one code point.
        let char_len = str_char_len(s) - (src.len() - kept.len()) as i64;
        str_new_with_char_len(kept, char_len)
    }
}

/// `s.replace(old, new)`: every non-overlapping occurrence, left to right.
///
/// An empty `old` matches before every code point and once at the end, the way
/// Python does it: `"ab".replace("", "-") == "-a-b-"`.
pub fn str_replace(s: &[u8], old: &[u8], new: &[u8]) -> Vec<u8> {
    if old.is_empty() {
        let slots = char_count(s) as usize + 1;
        let mut out = Vec::with_capacity(s.len() + new.len() * slots);
        out.extend_from_slice(new);
        let mut at = 0usize;
        while at < s.len() {
            let n = utf8_seq_len(s[at]).min(s.len() - at);
            out.extend_from_slice(&s[at..at + n]);
            out.extend_from_slice(new);
            at += n;
        }
        return out;
    }
    let mut out = Vec::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = str_find_bytes(rest, old) {
        out.extend_from_slice(&rest[..at]);
        out.extend_from_slice(new);
        rest = &rest[at + old.len()..];
    }
    out.extend_from_slice(rest);
    out
}

/// `s.replace(old, new)` (DESIGN §4.6), Python semantics.
///
/// # Safety
///
/// All three arguments must point at well-formed string headers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_str_replace(s: *const u8, old: *const u8, new: *const u8) -> *mut u8 {
    unsafe { str_new(&str_replace(str_bytes(s), str_bytes(old), str_bytes(new))) }
}

/// `s.split(sep)`, or `None` when `sep` is empty (which Python rejects).
///
/// The result always holds at least one part: `"".split(",") == [""]`, and
/// every run between two separators becomes a part of its own, so
/// `"a,,b".split(",") == ["a", "", "b"]`.
pub fn str_split_checked<'a>(s: &'a [u8], sep: &[u8]) -> Option<Vec<&'a [u8]>> {
    if sep.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    let mut rest = s;
    while let Some(at) = str_find_bytes(rest, sep) {
        parts.push(&rest[..at]);
        rest = &rest[at + sep.len()..];
    }
    parts.push(rest);
    Some(parts)
}

/// `sep.join(parts)`: the parts in order, with `sep` between neighbours.
pub fn str_join(sep: &[u8], parts: &[&[u8]]) -> Vec<u8> {
    let total: usize =
        parts.iter().map(|p| p.len()).sum::<usize>() + sep.len() * parts.len().saturating_sub(1);
    let mut out = Vec::with_capacity(total);
    for (i, part) in parts.iter().enumerate() {
        if i > 0 {
            out.extend_from_slice(sep);
        }
        out.extend_from_slice(part);
    }
    out
}

/// `s.split(sep)` as a `list<str>` (DESIGN §4.6).
///
/// Panics with `empty separator` when `sep` is empty.
///
/// # Safety
///
/// Both arguments must point at well-formed string headers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_str_split(s: *const u8, sep: *const u8) -> *mut TyList {
    unsafe {
        let Some(parts) = str_split_checked(str_bytes(s), str_bytes(sep)) else {
            let msg = b"empty separator";
            ty_panic(msg.as_ptr(), msg.len())
        };
        // A `list<str>` stores pointers, so its buffer has to be scanned.
        let list = ty_list_new(size_of::<*mut u8>() as i64, 0, parts.len() as i64);
        let data = (*list).data as *mut *mut u8;
        for (i, part) in parts.iter().enumerate() {
            std::ptr::write(data.add(i), str_new(part));
        }
        (*list).len = parts.len() as i64;
        list
    }
}

/// `sep.join(parts)` where `parts` is a `list<str>` (DESIGN §4.6).
///
/// # Safety
///
/// `sep` must point at a well-formed string header and `parts` at a well-formed
/// [`TyList`] whose elements are pointers to well-formed string headers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_str_join(sep: *const u8, parts: *const TyList) -> *mut u8 {
    unsafe {
        let count = (*parts).len.max(0) as usize;
        let data = (*parts).data as *const *const u8;
        let mut slices: Vec<&[u8]> = Vec::with_capacity(count);
        let mut char_len = 0i64;
        for i in 0..count {
            let part = *data.add(i);
            slices.push(str_bytes(part));
            char_len += str_char_len(part);
        }
        char_len += str_char_len(sep) * (count as i64 - 1).max(0);
        str_new_with_char_len(&str_join(str_bytes(sep), &slices), char_len)
    }
}

/// The one-code-point `str` starting at byte offset `byte_off` of `s`.
///
/// The sequence length comes from the lead byte and is clamped so that it
/// never runs past the end of the payload; the caller advances its own byte
/// offset by the `byte_len` of the returned string, which is how `for c in s`
/// walks a string. An ASCII code point is answered with a pointer into a
/// static table, so iterating over ASCII text allocates nothing.
///
/// # Safety
///
/// `s` must point at a well-formed string header. `byte_off` should be the
/// offset of a lead byte within it; an offset past the end yields an empty
/// string rather than reading out of bounds.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_str_char_at(s: *const u8, byte_off: i64) -> *const u8 {
    unsafe {
        let src = str_bytes(s);
        let at = byte_off.max(0) as usize;
        if at >= src.len() {
            debug_assert!(false, "ty_str_char_at past the end of the string");
            return str_new_with_char_len(b"", 0);
        }
        let lead = src[at];
        if lead < 0x80 {
            return ascii_str_value(lead);
        }
        let len = utf8_seq_len(lead).min(src.len() - at);
        str_new_with_char_len(&src[at..at + len], 1)
    }
}

// ---------------------------------------------------------------------------
// Lists
// ---------------------------------------------------------------------------

/// The header of a `list<T>` value (DESIGN §4.1: a growable, contiguous,
/// mutable reference type).
///
/// The compiler passes a pointer to this 24-byte header around and reads
/// `len` / `data` inline for indexing; the header itself is allocated with
/// [`ty_alloc`], because `data` is a pointer the collector must be able to
/// see. The element buffer holds `cap * elem_size` bytes and is allocated with
/// [`ty_alloc_atomic`] whenever the element type contains no pointers.
///
/// `elem_size` and the atomicity are not stored: the compiler knows the
/// element type statically and passes both to every runtime entry point that
/// needs them.
#[repr(C)]
pub struct TyList {
    /// The number of elements currently stored in `data`.
    pub len: i64,
    /// The number of elements `data` has room for.
    pub cap: i64,
    /// The element buffer, or null while `cap` is zero.
    pub data: *mut u8,
}

/// Byte offset of a list's `len` field.
pub const LIST_LEN_OFFSET: usize = std::mem::offset_of!(TyList, len);
/// Byte offset of a list's `cap` field.
pub const LIST_CAP_OFFSET: usize = std::mem::offset_of!(TyList, cap);
/// Byte offset of a list's `data` field.
pub const LIST_DATA_OFFSET: usize = std::mem::offset_of!(TyList, data);

// Both backends hard-code these offsets, so they are pinned here rather than
// merely documented; the wasm build in CI checks the wasm32 column of the
// table below the same way this checks the native one.
//
// | field      | native (ptr 8) | wasm32 (ptr 4) |
// |------------|----------------|----------------|
// | `len`      | 0              | 0              |
// | `cap`      | 8              | 8              |
// | `data`     | 16             | 16             |
// | `size_of`  | 24             | 24 (20 rounded up to align 8) |
//
// The two layouts agree because `i64` is 8-byte aligned on both targets, so
// the narrower pointer only shows up as trailing padding. Keeping them equal
// is what lets one runtime serve both backends unchanged.
const _: () = {
    assert!(LIST_LEN_OFFSET == 0);
    assert!(LIST_CAP_OFFSET == 8);
    assert!(LIST_DATA_OFFSET == 16);
    assert!(size_of::<TyList>() == 24);
    assert!(align_of::<TyList>() == 8);
    assert!(STR_HEADER == 16);
    assert!(STR_CHAR_LEN_OFFSET == 8);
};

/// Allocates a `cap * elem_size` byte element buffer, scanned unless `atomic`.
fn list_alloc_data(cap: i64, elem_size: i64, atomic: u8) -> *mut u8 {
    let size = (cap.max(0) as usize).saturating_mul(elem_size.max(0) as usize);
    if atomic != 0 {
        ty_alloc_atomic(size)
    } else {
        ty_alloc(size)
    }
}

/// A fresh empty `list<T>` with room for `cap` elements.
///
/// `cap == 0` allocates no element buffer at all and leaves `data` null, which
/// is what an empty list literal lowers to.
#[unsafe(no_mangle)]
pub extern "C" fn ty_list_new(elem_size: i64, atomic: u8, cap: i64) -> *mut TyList {
    let cap = cap.max(0);
    let data = if cap == 0 {
        std::ptr::null_mut()
    } else {
        list_alloc_data(cap, elem_size, atomic)
    };
    let list = ty_alloc(size_of::<TyList>()) as *mut TyList;
    unsafe { std::ptr::write(list, TyList { len: 0, cap, data }) };
    list
}

/// Makes sure `list` can hold `needed` elements, growing geometrically.
///
/// The new capacity is `max(4, cap * 2, needed)`, so pushing one element at a
/// time stays amortised O(1). Does nothing when the capacity already suffices.
///
/// # Safety
///
/// `list` must point at a well-formed [`TyList`] whose elements are
/// `elem_size` bytes wide.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_list_grow(list: *mut TyList, elem_size: i64, atomic: u8, needed: i64) {
    unsafe {
        let cap = (*list).cap;
        if cap >= needed {
            return;
        }
        let new_cap = needed.max(4).max(cap.saturating_mul(2));
        let data = list_alloc_data(new_cap, elem_size, atomic);
        let len = (*list).len.max(0) as usize;
        let old = (*list).data;
        if !old.is_null() && len > 0 {
            std::ptr::copy_nonoverlapping(old, data, len * elem_size.max(0) as usize);
        }
        (*list).data = data;
        (*list).cap = new_cap;
    }
}

/// Opens a slot for `list.insert(index, value)` and returns a pointer to it.
///
/// Index handling is Python's: a negative index counts from the end and then
/// clamps to `0`, an index past the end appends. The tail moves right by one
/// element and `len` grows; the slot itself is left uninitialised, and the
/// caller must store an element there before anything else looks at the list.
///
/// # Safety
///
/// `list` must point at a well-formed [`TyList`] whose elements are
/// `elem_size` bytes wide.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_list_insert_slot(
    list: *mut TyList,
    index: i64,
    elem_size: i64,
    atomic: u8,
) -> *mut u8 {
    unsafe {
        let len = (*list).len.max(0);
        let mut index = index;
        if index < 0 {
            index = (index + len).max(0);
        }
        if index > len {
            index = len;
        }
        ty_list_grow(list, elem_size, atomic, len + 1);
        let elem_size = elem_size.max(0) as usize;
        let data = (*list).data;
        let at = index as usize * elem_size;
        let tail = (len - index) as usize * elem_size;
        if tail > 0 {
            std::ptr::copy(data.add(at), data.add(at + elem_size), tail);
        }
        (*list).len = len + 1;
        data.add(at)
    }
}

/// `a + b`: a fresh list holding `a`'s elements followed by `b`'s.
///
/// # Safety
///
/// Both arguments must point at well-formed [`TyList`]s whose elements are
/// `elem_size` bytes wide.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_list_concat(
    a: *const TyList,
    b: *const TyList,
    elem_size: i64,
    atomic: u8,
) -> *mut TyList {
    unsafe {
        let (a_len, b_len) = ((*a).len.max(0), (*b).len.max(0));
        let list = ty_list_new(elem_size, atomic, a_len + b_len);
        let size = elem_size.max(0) as usize;
        let data = (*list).data;
        if a_len > 0 {
            std::ptr::copy_nonoverlapping((*a).data, data, a_len as usize * size);
        }
        if b_len > 0 {
            std::ptr::copy_nonoverlapping(
                (*b).data,
                data.add(a_len as usize * size),
                b_len as usize * size,
            );
        }
        (*list).len = a_len + b_len;
        list
    }
}

// ---------------------------------------------------------------------------
// dict / set, sorted(), str slicing, `int.parse` and `main`'s `Err` exit
// ---------------------------------------------------------------------------

pub mod dict;
pub mod result;
pub mod slice;
pub mod sort;

// ---------------------------------------------------------------------------
// Container printing
// ---------------------------------------------------------------------------

/// Writes the `repr` form of a `str`, the one DESIGN §4.6 prescribes for a
/// `str` nested in a container (`["a", "b"]`).
///
/// Unlike Python, which prefers `'`, the quote is always `"`. Inside it, `\`
/// and `"` are backslash-escaped, `\n` / `\t` / `\r` take their short form,
/// every other byte below `0x20` plus `0x7f` becomes `\xNN` with lower-case
/// hex, and everything else — including every byte of a multi-byte UTF-8
/// sequence — is written verbatim.
pub fn write_str_repr(w: &mut impl Write, bytes: &[u8]) -> io::Result<()> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    w.write_all(b"\"")?;
    // Bytes that need no escape are written in runs rather than one at a time.
    let mut verbatim = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        let short: [u8; 2] = match b {
            b'\\' => *b"\\\\",
            b'"' => *b"\\\"",
            b'\n' => *b"\\n",
            b'\t' => *b"\\t",
            b'\r' => *b"\\r",
            0x00..=0x1f | 0x7f => {
                w.write_all(&bytes[verbatim..i])?;
                verbatim = i + 1;
                w.write_all(&[b'\\', b'x', HEX[(b >> 4) as usize], HEX[(b & 0xf) as usize]])?;
                continue;
            }
            _ => continue,
        };
        w.write_all(&bytes[verbatim..i])?;
        verbatim = i + 1;
        w.write_all(&short)?;
    }
    w.write_all(&bytes[verbatim..])?;
    w.write_all(b"\"")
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

/// The hash of a `str`, `hash(s)` (DESIGN §3.11): the same function the
/// dict uses for its `str` keys.
///
/// # Safety
///
/// `s` must point at a well-formed string header.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_str_hash(s: *const u8) -> i64 {
    dict::hash_bytes(unsafe { str_bytes(s) }) as i64
}

/// Prints a `str` in its container form: quoted and escaped (DESIGN §4.6).
///
/// # Safety
///
/// `s` must point at a well-formed string header.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_print_str_repr(s: *const u8) {
    let value = unsafe { str_bytes(s) };
    let _ = write_str_repr(&mut *out(), value);
}

// ---------------------------------------------------------------------------
// Integer power
// ---------------------------------------------------------------------------

/// `base ** exp` by squaring, wrapping like every other `int` operation
/// (DESIGN section 4.3); `None` for a negative exponent.
pub fn int_pow_checked(base: i64, exp: i64) -> Option<i64> {
    if exp < 0 {
        return None;
    }
    let mut base = base;
    let mut exp = exp;
    let mut acc: i64 = 1;
    while exp > 0 {
        if exp & 1 == 1 {
            acc = acc.wrapping_mul(base);
        }
        exp >>= 1;
        if exp > 0 {
            base = base.wrapping_mul(base);
        }
    }
    Some(acc)
}

/// `base ** exp` for two `int`s; panics on a negative exponent.
#[unsafe(no_mangle)]
pub extern "C" fn ty_int_pow(base: i64, exp: i64) -> i64 {
    match int_pow_checked(base, exp) {
        Some(value) => value,
        None => {
            let msg = b"negative exponent in integer power";
            unsafe { ty_panic(msg.as_ptr(), msg.len()) }
        }
    }
}

/// `base ** exp` on two `float`s, i.e. C's `pow`.
///
/// The native backend lowers `**` to `llvm.pow.f64` and never calls this; the
/// wasm backend has no such instruction (wasm's floating point is add, sub,
/// mul, div, sqrt, floor, ceil, trunc, nearest, abs, neg, min, max, copysign
/// and nothing else), so it calls the runtime instead. Rust's `f64::powf` is
/// the same `pow` LLVM lowers its intrinsic to, so both backends agree.
#[unsafe(no_mangle)]
pub extern "C" fn ty_float_pow(base: f64, exp: f64) -> f64 {
    base.powf(exp)
}

#[cfg(test)]
mod tests;
