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

use std::io::{self as stdio, Write};

#[cfg(not(target_arch = "wasm32"))]
use std::ffi::{c_int, c_void};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Once;

pub use bytes::{
    ty_bytes_concat, ty_bytes_decode, ty_bytes_decode_lossy, ty_bytes_endswith, ty_bytes_eq,
    ty_bytes_extend, ty_bytes_find, ty_bytes_from, ty_bytes_slice, ty_bytes_startswith, ty_chr,
    ty_ord, ty_print_bytes,
};
#[cfg(not(target_arch = "wasm32"))]
pub use dict::slice_keys::{
    ty_dict_find_str_slice, ty_dict_get_str_slice, ty_dict_insert_str_slice, ty_dict_pop_str_slice,
    ty_dict_remove_str_slice,
};
pub use env::ty_env_get;
#[cfg(not(target_arch = "wasm32"))]
pub use ffi::{
    ty_ffi_c_to_str, ty_ffi_c_to_str_opt, ty_ffi_keep_alive, ty_ffi_str_opt_to_c, ty_ffi_str_to_c,
};
pub use fs::{ty_fs_kind, ty_fs_list_dir, ty_fs_write};
#[cfg(not(target_arch = "wasm32"))]
pub use io::ty_rt_set_args;
pub use io::{
    TyIoError, ty_env_args, ty_fs_read_bytes, ty_fs_read_text, ty_io_error_message,
    ty_io_read_line, ty_io_read_stdin, ty_io_read_stdin_bytes, ty_print_io_error,
};
pub use process::ty_process_exit;
#[cfg(target_arch = "wasm32")]
pub use process::ty_rt_exit_reason;
#[cfg(not(target_arch = "wasm32"))]
pub use signal::{ty_signal_catch_shutdown, ty_signal_shutdown_requested};
#[cfg(not(target_arch = "wasm32"))]
use stdout::flush_at_exit;
use stdout::{flush_out, out};
pub use stdout::{
    ty_eprint_begin, ty_eprint_end, ty_io_write, ty_io_write_err, ty_repr_begin, ty_repr_end,
    ty_repr_resume, ty_repr_suspend, ty_rt_flush_stdout,
};
pub use time::{ty_time_ns, ty_time_secs};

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
    INIT.call_once(|| {
        process::init_process();
        // SAFETY: `GC_init` runs once via `Once` before any allocation, and
        // `flush_at_exit` is a valid `extern "C"` callback for `atexit`.
        unsafe {
            GC_init();
            atexit(flush_at_exit);
        }
    });
}

/// Initialises the runtime. On wasm there is nothing to do: memory comes from
/// the module's own allocator and the host owns the exit path, so the entry
/// point still calls this only to keep both backends' `_start` identical.
#[cfg(target_arch = "wasm32")]
#[unsafe(no_mangle)]
pub extern "C" fn ty_rt_init() {
    process::reset_exit_reason();
}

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
    // SAFETY: the host supplies `env.host_exit` (the import block above), which takes one
    // `i32` and no pointer into this module's memory.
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
    // SAFETY: `ty_rt_init` ran `GC_init` first (calling contract) on the program's only
    // thread; both calls take any `size` and return null on failure, which the callers check.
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
///
/// A size no layout can describe (above `isize::MAX` once aligned) is a
/// failed allocation: null, which [`ty_alloc`] turns into `out of memory`.
#[cfg(any(test, target_arch = "wasm32"))]
fn raw_alloc(size: usize, _atomic: bool) -> *mut u8 {
    // Leaked on purpose: a test process is short lived, and a Typhoon value
    // is never freed explicitly.
    let Ok(layout) = std::alloc::Layout::from_size_align(size.max(1), 8) else {
        return std::ptr::null_mut();
    };
    // SAFETY: `layout` has a non-zero size.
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
    // SAFETY: `msg` is a static literal: `msg.len()` readable bytes at `msg.as_ptr()`.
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
    // SAFETY: Caller guarantees `msg_ptr` points to `msg_len` readable bytes.
    let msg = unsafe { bytes(msg_ptr, msg_len) };
    stdout::write_stderr_raw(b"panic: ");
    stdout::write_stderr_raw(msg);
    stdout::write_stderr_raw(b"\n");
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
    process::set_exit_reason(process::EXIT_REASON_PANIC);
    // Deliberately *not* [`write_panic`]: the most likely reason a wasm program
    // panics is that it ran out of memory (v1 has no collector), and at that
    // point even the seven bytes of `panic: ` cannot be buffered — the
    // allocation would fail, Rust would call the allocation error handler, and
    // the program would abort with an opaque `unreachable` trap instead of
    // reporting the panic. Three writes straight to the host allocate nothing.
    // SAFETY: `host_write` only reads the given bytes in wasm memory, and
    // `host_exit` reports the panic status before trapping.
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
pub fn write_panic(w: &mut impl Write, msg: &[u8]) -> stdio::Result<()> {
    w.write_all(b"panic: ")?;
    w.write_all(msg)?;
    w.write_all(b"\n")
}

// ---------------------------------------------------------------------------
// print
// ---------------------------------------------------------------------------

/// Writes an `int` in decimal (DESIGN §4.6).
pub fn write_int(w: &mut impl Write, value: i64) -> stdio::Result<()> {
    let mut buf = itoa(value);
    w.write_all(buf.as_bytes_mut())
}

/// Writes a `float` using Python's `repr(float)` spelling (DESIGN §4.6).
pub fn write_float(w: &mut impl Write, value: f64) -> stdio::Result<()> {
    w.write_all(format_float(value).as_bytes())
}

/// Writes a `bool` as `True` / `False` (DESIGN §4.6).
pub fn write_bool(w: &mut impl Write, value: u8) -> stdio::Result<()> {
    w.write_all(if value != 0 {
        b"True" as &[u8]
    } else {
        b"False"
    })
}

/// Writes a `str` verbatim, without quotes (DESIGN §4.6).
pub fn write_str(w: &mut impl Write, value: &[u8]) -> stdio::Result<()> {
    w.write_all(value)
}

/// Writes `None` (DESIGN §4.6).
pub fn write_none(w: &mut impl Write) -> stdio::Result<()> {
    w.write_all(b"None")
}

/// Writes the separator between two `print` arguments: a single space.
pub fn write_sep(w: &mut impl Write) -> stdio::Result<()> {
    w.write_all(b" ")
}

/// Writes the terminator of a `print` call: a newline.
pub fn write_end(w: &mut impl Write) -> stdio::Result<()> {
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
    // SAFETY: `ptr` points to `len` readable bytes (caller); copying them into the stdout
    // buffer allocates nothing from the collector, so no collection can run meanwhile.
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
/// The caller chooses `'a` and must keep the bytes valid and unmodified for all of it; a
/// Typhoon string is immutable and never moved by the GC, so it only has to stay reachable.
unsafe fn bytes<'a>(ptr: *const u8, len: usize) -> &'a [u8] {
    if len == 0 {
        return &[];
    }
    debug_assert!(!ptr.is_null());
    // SAFETY: `len > 0`, so `ptr` is non-null and points to `len` initialised bytes of one
    // object (caller), valid for `'a`; a `u8` slice needs no alignment.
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

#[cfg(test)]
use str_build::str_size;
use str_build::{str_alloc_mapped, str_concat_direct, str_from_valid_pieces, str_join_direct};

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
    // SAFETY: the single-piece view `[bytes]` has exact total length
    // `bytes.len()`, and the caller supplies valid UTF-8 with `char_len` code
    // points.
    unsafe { str_from_valid_pieces([bytes], bytes.len(), char_len) }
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
/// The payload must stay valid and unmodified for the caller-chosen `'a`: strings are
/// immutable and never moved by the GC, so `s` must stay reachable (or static) that long.
pub unsafe fn str_bytes<'a>(s: *const u8) -> &'a [u8] {
    // SAFETY: `s` is a well-formed string header (caller): 16 readable bytes, read unaligned,
    // followed by `byte_len` initialised payload bytes.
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
    // SAFETY: `s` is a well-formed string header (caller); its bytes 8..16 hold `char_len`.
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
    // SAFETY: caller guarantees `a` and `b` point at well-formed string headers.
    unsafe { str_concat_direct(a, b) }
}

/// Byte-wise string equality, `1` for equal.
///
/// # Safety
///
/// Both arguments must point at well-formed string headers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_str_eq(a: *const u8, b: *const u8) -> u8 {
    // SAFETY: `a` and `b` are well-formed string headers (caller), and comparing allocates
    // nothing, so no collection can run while their payloads are borrowed.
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
    // SAFETY: as in `ty_str_eq`: well-formed strings (caller); `str_cmp` allocates nothing.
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
    // SAFETY: as in `ty_str_eq`: well-formed strings (caller); the search allocates nothing.
    unsafe { u8::from(str_find_bytes(str_bytes(s), str_bytes(needle)).is_some()) }
}

/// `1` when `s` starts with `prefix`.
///
/// # Safety
///
/// Both arguments must point at well-formed string headers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_str_startswith(s: *const u8, prefix: *const u8) -> u8 {
    // SAFETY: as in `ty_str_eq`: well-formed strings (caller); `starts_with` allocates nothing.
    unsafe { u8::from(str_bytes(s).starts_with(str_bytes(prefix))) }
}

/// `1` when `s` ends with `suffix`.
///
/// # Safety
///
/// Both arguments must point at well-formed string headers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_str_endswith(s: *const u8, suffix: *const u8) -> u8 {
    // SAFETY: as in `ty_str_eq`: well-formed strings (caller); `ends_with` allocates nothing.
    unsafe { u8::from(str_bytes(s).ends_with(str_bytes(suffix))) }
}

/// `s.find(needle)`: the code point index of the first occurrence, or `-1`.
///
/// # Safety
///
/// Both arguments must point at well-formed string headers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_str_find(s: *const u8, needle: *const u8) -> i64 {
    // SAFETY: as in `ty_str_eq`: well-formed strings (caller); `str_find_chars` allocates nothing.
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
    // SAFETY: caller guarantees `s` is a well-formed string header and `map`
    // preserves UTF-8 validity and code point count.
    unsafe { str_alloc_mapped(str_bytes(s), str_char_len(s), map) }
}

/// `s.upper()`, ASCII-only: `a`..`z` are upper-cased, every other byte —
/// including all of UTF-8's multi-byte sequences — passes through unchanged.
///
/// # Safety
///
/// `s` must point at a well-formed string header.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_str_upper(s: *const u8) -> *mut u8 {
    // SAFETY: `s` is well-formed (caller); `to_ascii_uppercase` leaves bytes >= 0x80 alone.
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
    // SAFETY: `s` is well-formed (caller); `to_ascii_lowercase` leaves bytes >= 0x80 alone.
    unsafe { str_map(s, u8::to_ascii_lowercase) }
}

/// `s.strip()`: a new string without the ASCII whitespace at either end.
///
/// # Safety
///
/// `s` must point at a well-formed string header.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_str_strip(s: *const u8) -> *mut u8 {
    // SAFETY: `s` is well-formed (caller); `kept`, its payload cut at ASCII bytes, is UTF-8 and
    // stays live across the allocation, so the collector keeps `s`'s block (interior pointer).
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
    // SAFETY: all three are well-formed strings (caller), borrowed only until `str_replace`
    // returns an owned copy, before `str_new` allocates.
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

/// `s.split(sep)` as a `list<str>` (DESIGN §4.6).
///
/// Panics with `empty separator` when `sep` is empty.
///
/// # Safety
///
/// Both arguments must point at well-formed string headers.
/// `s` must also stay reachable by the collector for the whole call: the split parts borrow
/// its payload from Rust's heap, which the collector does not scan, across every allocation.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_str_split(s: *const u8, sep: *const u8) -> *mut TyList {
    // SAFETY: both are well-formed strings, and `s` stays reachable for the whole call
    // (caller, see `# Safety`), so the payload `parts` borrows outlives `ty_list_new` and every
    // `str_new` below; `msg` is a static literal. The new list has room for `parts.len()`
    // pointers, each written once before `len` is set.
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
    // SAFETY: caller guarantees `sep` is a well-formed string header and
    // `parts` is a well-formed `TyList` of string pointers.
    unsafe { str_join_direct(sep, parts) }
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
    // SAFETY: `s` is well-formed (caller) and `byte_off` a lead-byte offset, so the piece is one
    // code point; it stays live across the allocation, so the collector keeps `s`'s block.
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
    let Ok(cap) = usize::try_from(cap.max(0)) else {
        out_of_memory()
    };
    let Ok(elem_size) = usize::try_from(elem_size.max(0)) else {
        out_of_memory()
    };
    let Some(size) = cap.checked_mul(elem_size) else {
        out_of_memory()
    };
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
    // SAFETY: `ty_alloc` returned a non-null, 8-aligned block of `size_of::<TyList>()` bytes.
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
    // SAFETY: `list` is well-formed (caller), so `old` holds `len <= cap` elements and stays
    // reachable through `list`; the new `data` is another block with room for `new_cap > cap`.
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
    // SAFETY: `list` is well-formed (caller) and grown to `cap > len`; with `0 <= index <= len`
    // the moved tail and the returned slot lie inside `data`.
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
    // SAFETY: `a` and `b` are well-formed (caller), holding `a_len` and `b_len` elements; the
    // new list, a different block, has room for both back to back.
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

#[cfg(not(target_arch = "wasm32"))]
mod blocking;
pub mod bytes;
pub mod dict;
mod env;
#[cfg(unix)]
mod errno;
#[cfg(not(target_arch = "wasm32"))]
mod ffi;
mod fs;
mod io;
mod process;
pub mod result;
#[cfg(not(target_arch = "wasm32"))]
mod signal;
pub mod slice;
pub mod sort;
mod stdout;
mod str_build;
mod time;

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
pub fn write_str_repr(w: &mut impl Write, bytes: &[u8]) -> stdio::Result<()> {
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

/// The hash of a `str`, `hash(s)` (DESIGN §3.11): the same function the
/// dict uses for its `str` keys.
///
/// # Safety
///
/// `s` must point at a well-formed string header.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_str_hash(s: *const u8) -> i64 {
    // SAFETY: `s` is well-formed (caller), and `hash_bytes` allocates nothing.
    dict::hash_bytes(unsafe { str_bytes(s) }) as i64
}

/// Prints a `str` in its container form: quoted and escaped (DESIGN §4.6).
///
/// # Safety
///
/// `s` must point at a well-formed string header.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_print_str_repr(s: *const u8) {
    // SAFETY: as in `ty_print_str`, for the payload of the well-formed string `s` (caller).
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
            // SAFETY: `msg` is a static literal: `msg.len()` readable bytes at `msg.as_ptr()`.
            unsafe { ty_panic(msg.as_ptr(), msg.len()) }
        }
    }
}

/// `base ** exp` on two `float`s.
///
/// Both backends (and compile-time constant folding) use `libm::pow` so that
/// floating-point powers produce identical results on native and wasm targets
/// regardless of the host C math library.
#[unsafe(no_mangle)]
pub extern "C" fn ty_float_pow(base: f64, exp: f64) -> f64 {
    libm::pow(base, exp)
}

#[cfg(test)]
mod tests;
