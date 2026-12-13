//! Standard library I/O runtime (RFC-0006 §4.2–§4.6, §4.8–§4.9).
//!
//! One source serves both the native static library and `typhoon_rt.wasm`:
//!
//! * [`str_from_utf8`] is the single validating string constructor every IO
//!   input passes through, and [`str_from_utf8_lossy`] decodes non-UTF-8
//!   arguments (and future C strings) with U+FFFD replacement through the same
//!   path.
//! * [`TyIoError`] is the runtime record behind `std.io.IoError`: a fixed error
//!   kind integer and a message `str`, formatted from a fixed English table so
//!   both backends produce byte-identical output.
//! * [`StdinReader`] owns the single 64 KiB stdin buffer shared by
//!   `std.io.read_stdin` and `std.io.read_line`, flushing pending stdout before
//!   every host read.
//! * `std.env.args` decodes arguments once into a GC-traced cached list and
//!   returns a fresh copy on every call.
//! * `std.fs.read_text` and `read_stdin` read a whole input into a
//!   [`Staging`] area of fixed-size chunks, validate it as UTF-8 across the
//!   chunks, and copy it once into the `str`; `read_text` rejects NUL bytes in
//!   paths before touching the host.

use std::io::Write;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Mutex, MutexGuard};

#[cfg(not(target_arch = "wasm32"))]
use std::ffi::{CStr, c_char};
#[cfg(not(target_arch = "wasm32"))]
use std::io::{self, Read};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::AtomicI32;

use crate::{TyList, str_bytes, str_new_with_char_len, ty_alloc, ty_list_new, ty_rt_flush_stdout};

/// Size of the stdin buffer and of each [`Staging`] chunk, and so the most
/// that one host read asks for (RFC-0006 §4.3 #1, §4.13 #4).
pub(crate) const IO_CHUNK_SIZE: usize = 64 * 1024;

// The six I/O host imports added for wasm beside `host_write` and `host_exit`
// (RFC-0006 §4.9 #1).
#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "env")]
unsafe extern "C" {
    fn host_read(fd: i32, ptr: *mut u8, len: i32) -> i32;
    fn host_open(ptr: *const u8, len: i32) -> i32;
    fn host_close(fd: i32);
    fn host_args_count() -> i32;
    fn host_arg_len(i: i32) -> i32;
    fn host_arg_copy(i: i32, ptr: *mut u8);
}

// ---------------------------------------------------------------------------
// Validating string construction (RFC-0006 §4.6)
// ---------------------------------------------------------------------------

/// Validates `bytes` as UTF-8 and counts its Unicode scalar values in a single
/// pass, returning `None` if any byte sequence is malformed (RFC 3629).
pub(crate) fn validate_utf8_and_count(bytes: &[u8]) -> Option<i64> {
    let mut i = 0usize;
    let mut chars = 0i64;
    let len = bytes.len();

    while i < len {
        // Fast path: 8 ASCII bytes at a time.
        if i + 8 <= len {
            let chunk: [u8; 8] = [
                bytes[i],
                bytes[i + 1],
                bytes[i + 2],
                bytes[i + 3],
                bytes[i + 4],
                bytes[i + 5],
                bytes[i + 6],
                bytes[i + 7],
            ];
            if (u64::from_ne_bytes(chunk) & 0x8080_8080_8080_8080) == 0 {
                i += 8;
                chars += 8;
                continue;
            }
        }

        let b0 = bytes[i];
        if b0 < 0x80 {
            i += 1;
            chars += 1;
            continue;
        }
        match b0 {
            0xC2..=0xDF => {
                if i + 1 >= len || !is_cont(bytes[i + 1]) {
                    return None;
                }
                i += 2;
            }
            0xE0 => {
                if i + 2 >= len || !(0xA0..=0xBF).contains(&bytes[i + 1]) || !is_cont(bytes[i + 2])
                {
                    return None;
                }
                i += 3;
            }
            0xE1..=0xEC | 0xEE..=0xEF => {
                if i + 2 >= len || !is_cont(bytes[i + 1]) || !is_cont(bytes[i + 2]) {
                    return None;
                }
                i += 3;
            }
            0xED => {
                // Rejects UTF-16 surrogates U+D800..=U+DFFF.
                if i + 2 >= len || !(0x80..=0x9F).contains(&bytes[i + 1]) || !is_cont(bytes[i + 2])
                {
                    return None;
                }
                i += 3;
            }
            0xF0 => {
                if i + 3 >= len
                    || !(0x90..=0xBF).contains(&bytes[i + 1])
                    || !is_cont(bytes[i + 2])
                    || !is_cont(bytes[i + 3])
                {
                    return None;
                }
                i += 4;
            }
            0xF1..=0xF3 => {
                if i + 3 >= len
                    || !is_cont(bytes[i + 1])
                    || !is_cont(bytes[i + 2])
                    || !is_cont(bytes[i + 3])
                {
                    return None;
                }
                i += 4;
            }
            0xF4 => {
                // Rejects code points above U+10FFFF.
                if i + 3 >= len
                    || !(0x80..=0x8F).contains(&bytes[i + 1])
                    || !is_cont(bytes[i + 2])
                    || !is_cont(bytes[i + 3])
                {
                    return None;
                }
                i += 4;
            }
            _ => return None,
        }
        chars += 1;
    }

    Some(chars)
}

#[inline]
fn is_cont(b: u8) -> bool {
    (b & 0xC0) == 0x80
}

/// The length of the character that `b` starts, or 0 when no character starts
/// with `b`.
fn utf8_width(b: u8) -> usize {
    match b {
        0x00..=0x7F => 1,
        0xC2..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF4 => 4,
        _ => 0,
    }
}

/// How many bytes at the end of `bytes` start a character that `bytes` cuts
/// off: a lead byte followed by fewer continuation bytes than it needs (1 to
/// 3), or 0. Malformed endings count as 0 and are left to the validator.
fn incomplete_tail(bytes: &[u8]) -> usize {
    for back in 1..=bytes.len().min(3) {
        let b = bytes[bytes.len() - back];
        if !is_cont(b) {
            return if utf8_width(b) > back { back } else { 0 };
        }
    }
    0
}

/// [`validate_utf8_and_count`] over the concatenation of `pieces`, without
/// joining them: a character cut off at the end of one piece is carried over
/// and completed with the start of the next (RFC-0006 §4.6 #1).
pub(crate) fn validate_pieces<'a>(pieces: impl IntoIterator<Item = &'a [u8]>) -> Option<i64> {
    let mut chars = 0i64;
    // The start of a character that the previous pieces cut off; `width` is
    // its full length once `carried > 0`.
    let mut carry = [0u8; 4];
    let mut carried = 0usize;
    for piece in pieces {
        let mut rest = piece;
        if carried > 0 {
            let width = utf8_width(carry[0]);
            let take = (width - carried).min(rest.len());
            carry[carried..carried + take].copy_from_slice(&rest[..take]);
            carried += take;
            rest = &rest[take..];
            if carried < width {
                continue;
            }
            chars += validate_utf8_and_count(&carry[..width])?;
        }
        let cut = incomplete_tail(rest);
        let (whole, tail) = rest.split_at(rest.len() - cut);
        chars += validate_utf8_and_count(whole)?;
        carry[..cut].copy_from_slice(tail);
        carried = cut;
    }
    // Input that ends inside a character is malformed.
    (carried == 0).then_some(chars)
}

/// The single validating string constructor (RFC-0006 §4.6 #1): validates
/// `bytes` and counts code points in one pass, then copies into a fresh
/// `ty_alloc_atomic` string block. Returns `None` if `bytes` is not valid UTF-8.
pub(crate) fn str_from_utf8(bytes: &[u8]) -> Option<*mut u8> {
    let char_len = validate_utf8_and_count(bytes)?;
    Some(str_new_with_char_len(bytes, char_len))
}

/// Decodes `bytes` into a valid Typhoon `str`, replacing each maximal invalid
/// UTF-8 subsequence with U+FFFD (RFC-0006 §4.2 #3, §4.6 #2).
pub(crate) fn str_from_utf8_lossy(bytes: &[u8]) -> *mut u8 {
    if let Some(s) = str_from_utf8(bytes) {
        return s;
    }
    // A `String` is valid UTF-8 by construction, so only its code points
    // remain to be counted.
    let decoded = String::from_utf8_lossy(bytes);
    str_new_with_char_len(decoded.as_bytes(), decoded.chars().count() as i64)
}

// ---------------------------------------------------------------------------
// IoError (RFC-0006 §4.5)
// ---------------------------------------------------------------------------

/// Fixed error kinds of `std.io.IoError` (RFC-0006 §4.5 #4).
#[repr(i64)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IoErrKind {
    /// `ENOENT`, `ENOTDIR`, or a path containing a NUL byte.
    NotFound = 1,
    /// `EACCES`, `EPERM`.
    PermissionDenied = 2,
    /// `EISDIR`.
    IsADirectory = 3,
    /// Input failed strict UTF-8 validation.
    InvalidUtf8 = 4,
    /// Host lacks the required capability (e.g. file system in the playground).
    /// Only a wasm host reports it, through `host_open`.
    #[cfg_attr(
        not(any(test, target_arch = "wasm32")),
        expect(dead_code, reason = "a native host always has a file system")
    )]
    NotSupported = 5,
    /// Any other OS or host error.
    Other = 6,
}

impl IoErrKind {
    /// The fixed English reason text of RFC-0006 §4.5 #4.
    pub(crate) fn reason(self) -> &'static str {
        match self {
            IoErrKind::NotFound => "not found",
            IoErrKind::PermissionDenied => "permission denied",
            IoErrKind::IsADirectory => "is a directory",
            IoErrKind::InvalidUtf8 => "invalid UTF-8",
            IoErrKind::NotSupported => "not supported on this host",
            IoErrKind::Other => "other error",
        }
    }

    /// Maps a negative wasm host error code (RFC-0006 §4.9 #1) to an [`IoErrKind`].
    #[cfg(any(test, target_arch = "wasm32"))]
    pub(crate) fn from_host_code(code: i32) -> IoErrKind {
        match code {
            -1 => IoErrKind::NotFound,
            -2 => IoErrKind::PermissionDenied,
            -3 => IoErrKind::IsADirectory,
            -4 => IoErrKind::NotSupported,
            _ => IoErrKind::Other,
        }
    }

    /// Maps a native `std::io::Error` to an [`IoErrKind`] per RFC-0006 §4.5 #4.
    ///
    /// On Unix the standard library decodes exactly `ENOENT`, `ENOTDIR`,
    /// `EACCES` / `EPERM` and `EISDIR` into the four kinds matched here, so
    /// every other `errno` is `other error`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn from_io_error(err: &io::Error) -> IoErrKind {
        match err.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => IoErrKind::NotFound,
            io::ErrorKind::PermissionDenied => IoErrKind::PermissionDenied,
            io::ErrorKind::IsADirectory => IoErrKind::IsADirectory,
            _ => IoErrKind::Other,
        }
    }
}

/// Runtime layout of `std.io.IoError`: a traced GC record holding the error
/// kind and message `str` (RFC-0006 §4.5 #1).
#[repr(C)]
pub struct TyIoError {
    /// The numeric kind from RFC-0006 §4.5 #4 (`1..=6`).
    pub kind: i64,
    /// The formatted message `str`: `read <subject>: <reason>`.
    pub message: *mut u8,
}

/// Allocates a new `TyIoError` with message `read <subject>: <reason>`.
pub(crate) fn io_error_new(kind: IoErrKind, subject: &[u8]) -> *mut TyIoError {
    let reason = kind.reason().as_bytes();
    let mut staging = Vec::with_capacity(5 + subject.len() + 2 + reason.len());
    staging.extend_from_slice(b"read ");
    staging.extend_from_slice(subject);
    staging.extend_from_slice(b": ");
    staging.extend_from_slice(reason);
    let message = str_from_utf8_lossy(&staging);
    let ptr = ty_alloc(size_of::<TyIoError>()) as *mut TyIoError;
    // SAFETY: `ty_alloc` returns a valid writable block of at least `size_of::<TyIoError>()`
    // bytes on the traced GC heap.
    unsafe {
        std::ptr::write(
            ptr,
            TyIoError {
                kind: kind as i64,
                message,
            },
        );
    }
    ptr
}

/// `e.message()` on `std.io.IoError` (RFC-0006 §4.8 #1).
///
/// # Safety
///
/// `e` must point at a valid [`TyIoError`] record.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_io_error_message(e: *const TyIoError) -> *mut u8 {
    // SAFETY: Caller guarantees `e` is a valid pointer to a `TyIoError`.
    unsafe { (*e).message }
}

/// Prints `IoError("<escaped message>")` to the current output sink (stdout or
/// an active `repr` capture) (RFC-0006 §4.5 #3, §4.8 #1).
///
/// # Safety
///
/// `e` must point at a valid [`TyIoError`] record.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_print_io_error(e: *const TyIoError) {
    // SAFETY: Caller guarantees `e` is a valid `TyIoError` whose `message` is a valid `str`.
    let msg = unsafe { str_bytes((*e).message) };
    let mut sink = crate::out();
    let _ = sink.write_all(b"IoError(");
    let _ = crate::write_str_repr(&mut *sink, msg);
    let _ = sink.write_all(b")");
}

// ---------------------------------------------------------------------------
// Command-line arguments (RFC-0006 §4.2, §4.8 #3)
// ---------------------------------------------------------------------------

#[cfg(not(target_arch = "wasm32"))]
static ARGS_ARGC: AtomicI32 = AtomicI32::new(0);
#[cfg(not(target_arch = "wasm32"))]
static ARGS_ARGV: AtomicPtr<*const c_char> = AtomicPtr::new(std::ptr::null_mut());

/// Cached GC-traced `TyList` of decoded argument `str` pointers, stored in a
/// static root so Boehm GC keeps both the list and every `str` alive.
static ARGS_CACHE: AtomicPtr<TyList> = AtomicPtr::new(std::ptr::null_mut());

/// Records C's `argc` and `argv` on native entry (RFC-0006 §4.8 #3).
///
/// # Safety
///
/// `argv` must either be null or point to at least `argc` valid C-string
/// pointers that remain live for the duration of the process.
#[cfg(not(target_arch = "wasm32"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_rt_set_args(argc: i32, argv: *const *const c_char) {
    ARGS_ARGC.store(argc, Ordering::Release);
    ARGS_ARGV.store(argv as *mut *const c_char, Ordering::Release);
}

/// Builds a `list<str>` from raw argument bytes, decoding each element
/// lossily via [`str_from_utf8_lossy`] (RFC-0006 §4.2 #3).
pub(crate) fn build_args_list(raw_args: &[&[u8]]) -> *mut TyList {
    let count = raw_args.len() as i64;
    let list = ty_list_new(size_of::<*mut u8>() as i64, 0, count);
    if count > 0 {
        // SAFETY: `ty_list_new` allocated room for `count` pointer elements at
        // `(*list).data`, and `list` stays reachable from this frame while the
        // elements are allocated.
        unsafe {
            let slots = (*list).data as *mut *mut u8;
            for (i, arg) in raw_args.iter().enumerate() {
                slots.add(i).write(str_from_utf8_lossy(arg));
            }
            (*list).len = count;
        }
    }
    list
}

/// Copies a cached `list<str>` into a fresh `TyList` sharing the same immutable
/// `str` elements (RFC-0006 §4.2 #1).
fn clone_str_list(src: *const TyList) -> *mut TyList {
    let elem_size = size_of::<*mut u8>() as i64;
    // SAFETY: `src` is a valid `TyList` of `*mut u8` elements.
    let len = unsafe { (*src).len };
    let dst = ty_list_new(elem_size, 0, len);
    if len > 0 {
        // SAFETY: Both `(*src).data` and `(*dst).data` hold at least `len` pointers.
        unsafe {
            std::ptr::copy_nonoverlapping(
                (*src).data,
                (*dst).data,
                (len as usize) * size_of::<*mut u8>(),
            );
            (*dst).len = len;
        }
    }
    dst
}

/// The arguments after the program name, from the `argc` and `argv` that
/// [`ty_rt_set_args`] recorded.
#[cfg(not(target_arch = "wasm32"))]
fn host_args() -> *mut TyList {
    let argc = usize::try_from(ARGS_ARGC.load(Ordering::Acquire)).unwrap_or(0);
    let argv = ARGS_ARGV.load(Ordering::Acquire) as *const *const c_char;
    if argv.is_null() {
        return build_args_list(&[]);
    }
    let args: Vec<&[u8]> = (1..argc)
        .map(|i| {
            // SAFETY: C's `main` received `argc` pointers in `argv`, each null or
            // a NUL-terminated string that lives as long as the process.
            unsafe {
                let arg = *argv.add(i);
                if arg.is_null() {
                    &[][..]
                } else {
                    CStr::from_ptr(arg).to_bytes()
                }
            }
        })
        .collect();
    build_args_list(&args)
}

/// The arguments after the program name, copied from the host (RFC-0006 §4.9 #1).
#[cfg(target_arch = "wasm32")]
fn host_args() -> *mut TyList {
    // SAFETY: the argument imports have no preconditions, and `host_arg_copy`
    // writes exactly `host_arg_len(i)` bytes, the length of `arg`.
    let args: Vec<Vec<u8>> = unsafe {
        (0..host_args_count().max(0))
            .map(|i| {
                let mut arg = vec![0; usize::try_from(host_arg_len(i)).unwrap_or(0)];
                if !arg.is_empty() {
                    host_arg_copy(i, arg.as_mut_ptr());
                }
                arg
            })
            .collect()
    };
    let slices: Vec<&[u8]> = args.iter().map(Vec::as_slice).collect();
    build_args_list(&slices)
}

/// `std.env.args() -> list<str>`: returns a fresh list of the arguments after
/// the program name, sharing the immutable `str` elements (RFC-0006 §4.2).
#[unsafe(no_mangle)]
pub extern "C" fn ty_env_args() -> *mut TyList {
    let mut cached = ARGS_CACHE.load(Ordering::Acquire);
    if cached.is_null() {
        cached = host_args();
        ARGS_CACHE.store(cached, Ordering::Release);
    }
    clone_str_list(cached)
}

// ---------------------------------------------------------------------------
// Staging (RFC-0006 §4.6 #1, §4.13 #4)
// ---------------------------------------------------------------------------

/// The bytes of one read, staged before they are validated and published as
/// a `str` (RFC-0006 §4.6 #1).
///
/// Input of unknown length is staged in chunks of [`IO_CHUNK_SIZE`] bytes,
/// each filled before the next is allocated, so the staged bytes are never
/// moved: N bytes of input occupy about N bytes here and N more in the `str`
/// they become (§4.13 #4). A growing `Vec` would also hold its old blocks while
/// it reallocates, which wasm's allocator does by copying.
pub(crate) struct Staging {
    /// Chunks that are completely filled, in order.
    full: Vec<Vec<u8>>,
    /// The total length of `full`.
    full_len: usize,
    /// The chunk being filled: its first `open_len` bytes are staged.
    open: Vec<u8>,
    open_len: usize,
}

impl Default for Staging {
    fn default() -> Self {
        Self::new()
    }
}

impl Staging {
    /// An empty staging area; it allocates nothing until bytes arrive.
    pub(crate) const fn new() -> Staging {
        Staging {
            full: Vec::new(),
            full_len: 0,
            open: Vec::new(),
            open_len: 0,
        }
    }

    /// Stages `bytes` read in one piece, such as a whole file of known size.
    pub(crate) fn from_vec(bytes: Vec<u8>) -> Staging {
        Staging {
            open_len: bytes.len(),
            open: bytes,
            ..Staging::new()
        }
    }

    /// The number of staged bytes.
    pub(crate) fn len(&self) -> usize {
        self.full_len + self.open_len
    }

    /// Whether nothing is staged.
    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The staged bytes, in order.
    pub(crate) fn pieces(&self) -> impl Iterator<Item = &[u8]> {
        self.full
            .iter()
            .map(Vec::as_slice)
            .chain(std::iter::once(&self.open[..self.open_len]))
    }

    /// The unfilled room of the open chunk, opening a fresh chunk of
    /// [`IO_CHUNK_SIZE`] bytes when it is full (or there is none yet).
    fn spare(&mut self) -> &mut [u8] {
        if self.open_len == self.open.len() {
            let mut fresh = Vec::new();
            if fresh.try_reserve_exact(IO_CHUNK_SIZE).is_err() {
                crate::out_of_memory();
            }
            fresh.resize(IO_CHUNK_SIZE, 0);
            let done = std::mem::replace(&mut self.open, fresh);
            if !done.is_empty() {
                self.full_len += done.len();
                self.full.push(done);
            }
            self.open_len = 0;
        }
        &mut self.open[self.open_len..]
    }

    /// Stages a copy of `bytes`.
    pub(crate) fn extend_from_slice(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            let spare = self.spare();
            let n = spare.len().min(bytes.len());
            spare[..n].copy_from_slice(&bytes[..n]);
            self.open_len += n;
            bytes = &bytes[n..];
        }
    }

    /// Stages everything `read` yields, reading straight into the open chunk,
    /// until `read` returns 0. On an error, the bytes read before it stay.
    pub(crate) fn read_to_end(
        &mut self,
        mut read: impl FnMut(&mut [u8]) -> Result<usize, IoErrKind>,
    ) -> Result<(), IoErrKind> {
        loop {
            let spare = self.spare();
            let room = spare.len();
            let n = read(spare)?.min(room);
            if n == 0 {
                return Ok(());
            }
            self.open_len += n;
        }
    }

    /// Removes one `\r` from the end of the staged bytes, if they end in one.
    fn strip_cr(&mut self) {
        if self.open_len > 0 && self.open[self.open_len - 1] == b'\r' {
            self.open_len -= 1;
        }
    }

    /// Validates the staged bytes and copies them into a fresh `str`, or
    /// returns `None` if they are not valid UTF-8 (RFC-0006 §4.6 #1).
    pub(crate) fn to_str(&self) -> Option<*mut u8> {
        let char_len = validate_pieces(self.pieces())?;
        // SAFETY: `str_alloc` returns a block with room for `len()` payload
        // bytes after the header; the pieces hold exactly `len()` bytes, which
        // are copied in order, and `char_len` is their code point count.
        unsafe {
            let s = crate::str_alloc(self.len(), char_len);
            let mut dst = s.add(crate::STR_HEADER);
            for piece in self.pieces() {
                std::ptr::copy_nonoverlapping(piece.as_ptr(), dst, piece.len());
                dst = dst.add(piece.len());
            }
            Some(s)
        }
    }
}

// ---------------------------------------------------------------------------
// Standard input (RFC-0006 §4.3)
// ---------------------------------------------------------------------------

/// The single buffered stdin reader shared by `read_line` and `read_stdin`
/// (RFC-0006 §4.3 #1).
///
/// The host is reached only through the `read_chunk` and `flush` callbacks,
/// so the buffering rules are tested without a process.
pub(crate) struct StdinReader {
    buf: Vec<u8>,
    pos: usize,
    eof: bool,
}

impl Default for StdinReader {
    fn default() -> Self {
        Self::new()
    }
}

impl StdinReader {
    /// Creates an empty stdin reader.
    pub(crate) const fn new() -> StdinReader {
        StdinReader {
            buf: Vec::new(),
            pos: 0,
            eof: false,
        }
    }

    /// Issues one read to the host into `dst`, after flushing pending stdout
    /// (RFC-0006 §4.3 #4, #6, #7). Once the end of the input has been seen it
    /// returns 0 without asking the host or flushing.
    fn read_host<R, F>(
        &mut self,
        dst: &mut [u8],
        read_chunk: &mut R,
        flush: &mut F,
    ) -> Result<usize, IoErrKind>
    where
        R: FnMut(&mut [u8]) -> Result<usize, IoErrKind>,
        F: FnMut(),
    {
        if self.eof {
            return Ok(0);
        }
        flush();
        match read_chunk(dst) {
            Ok(0) => {
                self.eof = true;
                Ok(0)
            }
            Ok(n) => Ok(n),
            // Every read failure is `other error` and ends the input (§4.3 #6).
            Err(_) => {
                self.eof = true;
                Err(IoErrKind::Other)
            }
        }
    }

    /// Refills the empty buffer with one host read of up to [`IO_CHUNK_SIZE`]
    /// bytes, returning how many arrived.
    fn refill<R, F>(&mut self, read_chunk: &mut R, flush: &mut F) -> Result<usize, IoErrKind>
    where
        R: FnMut(&mut [u8]) -> Result<usize, IoErrKind>,
        F: FnMut(),
    {
        let mut buf = std::mem::take(&mut self.buf);
        buf.resize(IO_CHUNK_SIZE, 0);
        let read = self.read_host(&mut buf, read_chunk, flush);
        buf.truncate(*read.as_ref().unwrap_or(&0));
        self.buf = buf;
        self.pos = 0;
        read
    }

    /// Reads one line through the next `\n` (stripping `\n` and one preceding
    /// `\r`), or through the end of the input (stripping nothing), returning
    /// `Ok(None)` at the end of the input before any byte (RFC-0006 §4.3 #3–#6).
    pub(crate) fn read_line_with<R, F>(
        &mut self,
        read_chunk: &mut R,
        flush: &mut F,
    ) -> Result<Option<*mut u8>, IoErrKind>
    where
        R: FnMut(&mut [u8]) -> Result<usize, IoErrKind>,
        F: FnMut(),
    {
        // The bytes of a line that spans refills; empty while the line lies
        // within the buffer, which is then validated in place.
        let mut line = Staging::new();
        loop {
            let unread = &self.buf[self.pos..];
            if let Some(newline) = unread.iter().position(|&b| b == b'\n') {
                self.pos += newline + 1;
                let piece = &unread[..newline];
                if line.is_empty() {
                    let piece = piece.strip_suffix(b"\r").unwrap_or(piece);
                    return str_from_utf8(piece).map(Some).ok_or(IoErrKind::InvalidUtf8);
                }
                line.extend_from_slice(piece);
                line.strip_cr();
                return line.to_str().map(Some).ok_or(IoErrKind::InvalidUtf8);
            }
            line.extend_from_slice(unread);
            if self.refill(read_chunk, flush)? == 0 {
                if line.is_empty() {
                    return Ok(None);
                }
                return line.to_str().map(Some).ok_or(IoErrKind::InvalidUtf8);
            }
        }
    }

    /// Reads every remaining byte up to the end of the input and validates it
    /// as UTF-8 (RFC-0006 §4.3 #2, #4–#6).
    pub(crate) fn read_all_with<R, F>(
        &mut self,
        read_chunk: &mut R,
        flush: &mut F,
    ) -> Result<*mut u8, IoErrKind>
    where
        R: FnMut(&mut [u8]) -> Result<usize, IoErrKind>,
        F: FnMut(),
    {
        let mut staging = Staging::new();
        staging.extend_from_slice(&self.buf[self.pos..]);
        self.buf.clear();
        self.pos = 0;
        staging.read_to_end(|dst| self.read_host(dst, read_chunk, flush))?;
        staging.to_str().ok_or(IoErrKind::InvalidUtf8)
    }
}

static STDIN: Mutex<StdinReader> = Mutex::new(StdinReader::new());

/// Locks the process-global stdin reader, recovering from poisoning.
fn stdin_lock() -> MutexGuard<'static, StdinReader> {
    STDIN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// One read of standard input, retried when a signal interrupts it.
///
/// A descriptor in non-blocking mode that has no data yet (`EAGAIN`) is not a
/// read failure: the read waits until input arrives, as on a blocking
/// descriptor and as the Node.js loader does by retrying (RFC-0006 §4.3 #2,
/// #6, §4.11).
#[cfg(not(target_arch = "wasm32"))]
fn read_host_stdin(dst: &mut [u8]) -> Result<usize, IoErrKind> {
    let mut stdin = io::stdin().lock();
    loop {
        match stdin.read(dst) {
            Ok(n) => return Ok(n),
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                crate::blocking::wait_for(0, crate::blocking::POLLIN)
                    .map_err(|_| IoErrKind::Other)?;
            }
            Err(_) => return Err(IoErrKind::Other),
        }
    }
}

/// One `host_read` of descriptor `fd` into `dst` (RFC-0006 §4.9 #1).
#[cfg(target_arch = "wasm32")]
fn host_read_into(fd: i32, dst: &mut [u8]) -> Result<usize, IoErrKind> {
    let len = i32::try_from(dst.len()).unwrap_or(i32::MAX);
    // SAFETY: `dst` is at least `len` writable bytes of this module's memory.
    let n = unsafe { host_read(fd, dst.as_mut_ptr(), len) };
    usize::try_from(n)
        .map(|n| n.min(dst.len()))
        .map_err(|_| IoErrKind::from_host_code(n))
}

#[cfg(target_arch = "wasm32")]
fn read_host_stdin(dst: &mut [u8]) -> Result<usize, IoErrKind> {
    host_read_into(0, dst)
}

/// Completes a fallible call that succeeded: writes `value` to the caller's
/// out slot and returns no error (RFC-0006 §4.8 #2).
///
/// # Safety
///
/// `out` must point at a writable pointer slot.
unsafe fn succeed(out: *mut *mut u8, value: *mut u8) -> *mut TyIoError {
    // SAFETY: the caller hands on the `out` of a `ty_io_*` / `ty_fs_*` call,
    // which generated code points at a writable pointer-sized slot (RFC-0006
    // §4.8 #2): natively an 8-byte `alloca` in the calling function's frame,
    // live until that call returns; on wasm the 8-byte scratch cell `_start`
    // allocates once, which is never freed. `write_unaligned` needs no
    // alignment.
    unsafe { out.write_unaligned(value) };
    std::ptr::null_mut()
}

/// `std.io.read_stdin()` (RFC-0006 §4.3 #2, §4.8 #1–#2).
///
/// # Safety
///
/// `out` must point at a writable pointer slot.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_io_read_stdin(out: *mut *mut u8) -> *mut TyIoError {
    match stdin_lock().read_all_with(&mut read_host_stdin, &mut || ty_rt_flush_stdout()) {
        // SAFETY: `out` is this function's own argument, the writable pointer
        // slot its contract requires, which is all `succeed` asks for.
        Ok(text) => unsafe { succeed(out, text) },
        Err(kind) => io_error_new(kind, b"stdin"),
    }
}

/// `std.io.read_line()` (RFC-0006 §4.3 #3, §4.8 #1–#2): writes the line, or
/// null for `None`, to `*out`.
///
/// # Safety
///
/// `out` must point at a writable pointer slot.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_io_read_line(out: *mut *mut u8) -> *mut TyIoError {
    match stdin_lock().read_line_with(&mut read_host_stdin, &mut || ty_rt_flush_stdout()) {
        // SAFETY: `out` is this function's own argument, the writable pointer
        // slot its contract requires, which is all `succeed` asks for.
        Ok(line) => unsafe { succeed(out, line.unwrap_or(std::ptr::null_mut())) },
        Err(kind) => io_error_new(kind, b"stdin"),
    }
}

// ---------------------------------------------------------------------------
// File reading: `std.fs.read_text` (RFC-0006 §4.4)
// ---------------------------------------------------------------------------

/// Reads the whole file at `path` into a staging buffer (RFC-0006 §4.8 #4):
/// one block of the file's size, so the read neither grows nor copies it.
#[cfg(not(target_arch = "wasm32"))]
fn read_file_bytes(path: &[u8]) -> Result<Staging, IoErrKind> {
    let to_kind = |err: io::Error| {
        if is_own_allocation_failure(&err) {
            crate::out_of_memory();
        }
        IoErrKind::from_io_error(&err)
    };
    // A `str` is valid UTF-8, so this never fails.
    let path = std::str::from_utf8(path).map_err(|_| IoErrKind::NotFound)?;
    let mut file = std::fs::File::open(path).map_err(to_kind)?;
    // The size only sets the initial capacity: reading always continues to
    // the end, so a file that grows, shrinks or reports size zero (a FIFO,
    // most of `/proc`) is still read completely.
    let mut staging = Vec::new();
    if let Ok(meta) = file.metadata()
        && let Ok(size) = usize::try_from(meta.len())
    {
        let _ = staging.try_reserve_exact(size);
    }
    file.read_to_end(&mut staging).map_err(to_kind)?;
    Ok(Staging::from_vec(staging))
}

/// Whether `err` is the staging buffer failing to grow, which is Typhoon
/// running out of memory like any other allocation, rather than an error the
/// operating system returned: `ENOMEM` from `open` or `read` carries its
/// `errno` and is `other error`, as on the other hosts (RFC-0006 §4.5 #4).
#[cfg(not(target_arch = "wasm32"))]
fn is_own_allocation_failure(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::OutOfMemory && err.raw_os_error().is_none()
}

/// A descriptor from `host_open`, released with `host_close` on drop.
#[cfg(target_arch = "wasm32")]
struct HostFd(i32);

#[cfg(target_arch = "wasm32")]
impl Drop for HostFd {
    fn drop(&mut self) {
        // SAFETY: `self.0` came from `host_open` and is closed only here.
        unsafe { host_close(self.0) };
    }
}

/// Reads the whole file at `path` through the host, 64 KiB at a time
/// (RFC-0006 §4.9 #1, §4.13 #4).
#[cfg(target_arch = "wasm32")]
fn read_file_bytes(path: &[u8]) -> Result<Staging, IoErrKind> {
    let len = i32::try_from(path.len()).map_err(|_| IoErrKind::Other)?;
    // SAFETY: `path` is `len` readable bytes of this module's memory.
    let fd = unsafe { host_open(path.as_ptr(), len) };
    if fd < 0 {
        return Err(IoErrKind::from_host_code(fd));
    }
    let file = HostFd(fd);
    let mut staging = Staging::new();
    staging.read_to_end(|dst| host_read_into(file.0, dst))?;
    Ok(staging)
}

/// `std.fs.read_text(path)` (RFC-0006 §4.4, §4.8 #1–#2).
///
/// # Safety
///
/// `path` must point at a well-formed string header and `out` at a writable
/// pointer slot.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_fs_read_text(path: *const u8, out: *mut *mut u8) -> *mut TyIoError {
    // SAFETY: by this function's contract `path` is a `str` value of the
    // program, a well-formed header followed by its payload bytes, which the
    // calling frame keeps alive for the whole call.
    let path = unsafe { str_bytes(path) };
    // A path with a NUL byte names no file; the host is not asked (§4.4 #1).
    if path.contains(&0) {
        return io_error_new(IoErrKind::NotFound, path);
    }
    let staging = match read_file_bytes(path) {
        Ok(bytes) => bytes,
        Err(kind) => return io_error_new(kind, path),
    };
    match staging.to_str() {
        // SAFETY: `out` is this function's own argument, the writable pointer
        // slot its contract requires, which is all `succeed` asks for.
        Some(text) => unsafe { succeed(out, text) },
        None => io_error_new(IoErrKind::InvalidUtf8, path),
    }
}

#[cfg(test)]
#[path = "io_tests.rs"]
mod tests;
