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

#[cfg(not(any(target_arch = "wasm32", target_os = "linux", target_os = "macos")))]
compile_error!("typhoon-runtime only supports Linux, macOS, and wasm32 targets");

use std::io::{self as stdio, Write};

#[cfg(not(target_arch = "wasm32"))]
use std::ffi::c_int;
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
pub use io::{
    TyIoError, ty_env_args, ty_fs_read_bytes, ty_fs_read_text, ty_io_error_message,
    ty_io_read_line, ty_io_read_stdin, ty_io_read_stdin_bytes, ty_print_io_error,
};
#[cfg(not(target_arch = "wasm32"))]
pub use io::{ty_env_args_bytes, ty_rt_set_args};
pub use list::{
    LIST_CAP_OFFSET, LIST_DATA_OFFSET, LIST_LEN_OFFSET, TyList, ty_list_concat, ty_list_grow,
    ty_list_insert_slot, ty_list_new,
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
#[cfg(test)]
use str_build::str_size;
pub use str_split::ty_str_split;
use strings::{STR_CHAR_LEN_OFFSET, STR_HEADER, ascii_str_value};
pub use strings::{
    char_count, format_fixed, is_ascii_space, str_bytes, str_char_len, str_cmp, str_find_bytes,
    str_find_chars, str_new, str_new_with_char_len, str_replace, str_strip, ty_print_str_repr,
    ty_str_char_at, ty_str_cmp, ty_str_concat, ty_str_contains, ty_str_endswith, ty_str_eq,
    ty_str_find, ty_str_from_bool, ty_str_from_float, ty_str_from_float_fixed, ty_str_from_int,
    ty_str_hash, ty_str_join, ty_str_lower, ty_str_replace, ty_str_startswith, ty_str_strip,
    ty_str_upper, utf8_seq_len, write_str_repr,
};
pub use time::{ty_time_ns, ty_time_secs};

#[cfg(not(target_arch = "wasm32"))]
unsafe extern "C" {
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

/// Initialises the runtime once: sets up process fds/signals, enables Boehm
/// interior pointers before `GC_init` (and verifies they stayed enabled), and
/// registers the stdout flush hook.
#[cfg(not(target_arch = "wasm32"))]
#[unsafe(no_mangle)]
pub extern "C" fn ty_rt_init() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        process::init_process();
        // SAFETY: Runs once via `Once` before any GC allocation.
        if !unsafe { gc::init() } {
            let msg = b"Boehm GC interior pointers must be enabled";
            // SAFETY: `msg` is a static literal of `msg.len()` readable bytes.
            unsafe { ty_panic(msg.as_ptr(), msg.len()) }
        }
        // SAFETY: `flush_at_exit` is a valid `extern "C"` callback for `atexit`.
        unsafe { atexit(flush_at_exit) };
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
    // SAFETY: `ty_rt_init` ran `gc::init` first (calling contract) on the program's only
    // thread; `gc::malloc` returns null on failure, which the callers check.
    unsafe { gc::malloc(size, atomic) }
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

/// Allocates a fixed-size, GC-scanned block through the custom-kind fast
/// path (DESIGN §5.2): no interior-pointer padding byte (so a 16-byte struct
/// takes 16 bytes, not 32) and a per-size free list keeps the common path
/// off `GC_malloc_kind`. `size` must be the exact stored size of the object
/// the caller is about to write into; the backend emits this call only for
/// a fixed-size `struct` or heap union variant
/// (`compiler/codegen/data.ty` and `compiler/codegen/enums.ty`).
///
/// Aborts the process with `panic: out of memory` when the GC cannot satisfy
/// the request. Never returns null.
#[unsafe(no_mangle)]
pub extern "C" fn ty_alloc_fixed(size: usize) -> *mut u8 {
    let p = fixed_alloc(size, false);
    if p.is_null() {
        out_of_memory();
    }
    p
}

/// [`ty_alloc_fixed`] for blocks that hold no pointers (an atomic struct or
/// heap variant: every field is an `int`, `float`, `bool` or other
/// pointer-free scalar). The block is *not* scanned.
#[unsafe(no_mangle)]
pub extern "C" fn ty_alloc_fixed_atomic(size: usize) -> *mut u8 {
    let p = fixed_alloc(size, true);
    if p.is_null() {
        out_of_memory();
    }
    p
}

/// The raw block allocator behind [`ty_alloc_fixed`] and
/// [`ty_alloc_fixed_atomic`]. In a real Typhoon binary this goes through the
/// custom-kind fast path (`gc::alloc_fixed`); under `cargo test` and on
/// wasm it reuses [`raw_alloc`], as the custom kinds are a Boehm-only
/// mechanism (DESIGN §5.2 and §6.2.1).
#[cfg(all(not(test), not(target_arch = "wasm32")))]
fn fixed_alloc(size: usize, atomic: bool) -> *mut u8 {
    // SAFETY: `ty_rt_init` ran `gc::init` first (calling contract) on the
    // program's only thread, which ran `gc::init_fixed`; the custom kinds
    // and bucket free lists are therefore ready.
    unsafe { gc::alloc_fixed(size, atomic) }
}

/// On a target without the Boehm custom kinds (the test harness and the wasm
/// build), fall back to Rust's allocator. The scanned entry point's LLVM
/// attributes declare `allockind("alloc,zeroed")`, so this fallback must
/// clear the block before returning: `alloc_zeroed` matches that contract so
/// the compiler is free to assume a fresh field is zero. The atomic entry
/// point's `allockind("alloc,uninitialized")` does not require clearing and
/// stays on `raw_alloc`, which keeps `cargo test` performance in line with
/// `ty_alloc`.
#[cfg(any(test, target_arch = "wasm32"))]
fn fixed_alloc(size: usize, atomic: bool) -> *mut u8 {
    if atomic {
        return raw_alloc(size, true);
    }
    let Ok(layout) = std::alloc::Layout::from_size_align(size.max(1), 8) else {
        return std::ptr::null_mut();
    };
    // SAFETY: `layout` has a non-zero size.
    unsafe { std::alloc::alloc_zeroed(layout) }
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
    let _ = write_panic(&mut blocking::StandardFdWriter::new(2), msg);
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
    // SAFETY: Caller guarantees `msg_ptr` points to `msg_len` readable bytes.
    let msg = unsafe { bytes(msg_ptr, msg_len) };
    // `DirectHostWriter` writes straight to `host_write` without allocating,
    // so an out-of-memory panic still reports its message.
    let _ = write_panic(&mut stdout::DirectHostWriter(2), msg);
    // SAFETY: the host supplies `env.host_exit`, which takes one `i32`.
    unsafe { host_exit(PANIC_EXIT_CODE) };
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
// dict / set, sorted(), str slicing and splitting, `int.parse` and `main`'s `Err` exit
// ---------------------------------------------------------------------------

#[cfg(not(target_arch = "wasm32"))]
mod blocking;
mod bytes;
#[cfg(not(target_arch = "wasm32"))]
mod c_str_reply;
pub mod dict;
mod env;
#[cfg(unix)]
mod errno;
#[cfg(not(target_arch = "wasm32"))]
mod ffi;
mod fs;
#[cfg(not(target_arch = "wasm32"))]
mod gc;
mod io;
mod list;
mod process;
pub mod result;
#[cfg(not(target_arch = "wasm32"))]
mod signal;
pub mod slice;
pub mod sort;
mod stdout;
mod str_build;
mod str_split;
mod strings;
mod time;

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

#[cfg(not(target_arch = "wasm32"))]
mod net;
#[cfg(not(target_arch = "wasm32"))]
mod process_spawn;

#[cfg(not(target_arch = "wasm32"))]
mod env_native;
#[cfg(not(target_arch = "wasm32"))]
mod fs_native;
#[cfg(not(target_arch = "wasm32"))]
mod lsp_native;

#[cfg(test)]
mod tests;
