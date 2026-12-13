//! File writing, directory listing, and file-type queries (`std.fs`, RFC-0010 §4.8–§4.9).
//!
//! Every entry point flushes pending standard output before touching the file
//! system (§4.2 #8) and rejects empty paths or paths containing NUL bytes
//! before calling the OS or wasm host (§4.8 #4).

use crate::io::{IoErrKind, TyIoError, io_error_with_verb, succeed};
use crate::str_build::str_from_utf8;
use crate::{TyList, str_bytes, ty_list_new, ty_rt_flush_stdout};

#[cfg(target_arch = "wasm32")]
use crate::env::take_pending;

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "env")]
unsafe extern "C" {
    fn host_write_file(
        path_ptr: *const u8,
        path_len: i32,
        data_ptr: *const u8,
        data_len: i32,
    ) -> i32;
    fn host_list_dir(ptr: *const u8, len: i32) -> i32;
    fn host_stat(ptr: *const u8, len: i32) -> i32;
}

/// Whether `path` can name a file-system entry (RFC-0010 §4.8 #4): non-empty
/// and containing no NUL byte.
pub(crate) fn is_valid_fs_path(path: &[u8]) -> bool {
    !path.is_empty() && !path.contains(&0)
}

/// Maps a raw POSIX `errno` value to an [`IoErrKind`] (RFC-0006 §4.5 #4,
/// RFC-0010 §4.8 #5, §4.9 #3).
#[cfg(unix)]
pub(crate) fn kind_from_errno(errno: libc::c_int) -> IoErrKind {
    match errno {
        libc::ENOENT | libc::ENOTDIR => IoErrKind::NotFound,
        libc::EACCES | libc::EPERM => IoErrKind::PermissionDenied,
        libc::EISDIR => IoErrKind::IsADirectory,
        _ => IoErrKind::Other,
    }
}

/// Runs the checked open → write → close sequence of RFC-0010 §4.8 #6:
///
/// * an open failure returns immediately without closing;
/// * a write failure still closes the handle, ignores any close error, and
///   returns the write error;
/// * a close failure after all bytes were written is returned.
#[cfg(any(test, unix))]
pub(crate) fn write_file_ops<H, O, W, C>(
    data: &[u8],
    open: O,
    mut write_all: W,
    close: C,
) -> Result<(), IoErrKind>
where
    O: FnOnce() -> Result<H, IoErrKind>,
    W: FnMut(&mut H, &[u8]) -> Result<(), IoErrKind>,
    C: FnOnce(H) -> Result<(), IoErrKind>,
{
    let mut handle = open()?;
    let write_res = write_all(&mut handle, data);
    let close_res = close(handle);
    match write_res {
        Err(err) => Err(err),
        Ok(()) => close_res,
    }
}

/// Appends a terminating NUL byte to a validated path slice.
#[cfg(unix)]
fn to_c_path(path: &[u8]) -> Vec<u8> {
    let mut c_path = Vec::with_capacity(path.len() + 1);
    c_path.extend_from_slice(path);
    c_path.push(0);
    c_path
}

/// Writes `data` to `path` natively with `O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC`,
/// retrying `EINTR`, continuing after partial writes, and checking `close`
/// (RFC-0010 §4.8 #6, #8).
#[cfg(unix)]
fn write_file_host(path: &[u8], data: &[u8]) -> Result<(), IoErrKind> {
    let c_path = to_c_path(path);

    let open = || loop {
        // SAFETY: `c_path` is a valid NUL-terminated byte string with no
        // interior NUL bytes (validated by `is_valid_fs_path`).
        let fd = unsafe {
            libc::open(
                c_path.as_ptr().cast(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_CLOEXEC,
                0o666 as libc::c_uint,
            )
        };
        if fd >= 0 {
            return Ok(fd);
        }
        let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
        if errno == libc::EINTR {
            continue;
        }
        return Err(kind_from_errno(errno));
    };

    let write_all = |fd: &mut libc::c_int, mut remaining: &[u8]| {
        while !remaining.is_empty() {
            let chunk = remaining.len().min(isize::MAX as usize);
            // SAFETY: `*fd` is an open writable descriptor and `remaining`
            // holds at least `chunk` readable bytes.
            let n = unsafe { libc::write(*fd, remaining.as_ptr().cast(), chunk) };
            if n > 0 {
                remaining = &remaining[n as usize..];
                continue;
            }
            if n == 0 {
                return Err(IoErrKind::Other);
            }
            let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            if errno == libc::EINTR {
                continue;
            }
            return Err(kind_from_errno(errno));
        }
        Ok(())
    };

    let close = |fd: libc::c_int| {
        // SAFETY: `fd` is the open descriptor returned by `open` above and is
        // closed exactly once here.
        if unsafe { libc::close(fd) } == 0 {
            Ok(())
        } else {
            let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            Err(kind_from_errno(errno))
        }
    };

    write_file_ops(data, open, write_all, close)
}

#[cfg(all(not(unix), not(target_arch = "wasm32")))]
fn write_file_host(path: &[u8], data: &[u8]) -> Result<(), IoErrKind> {
    use std::io::Write;
    let path_str = std::str::from_utf8(path).map_err(|_| IoErrKind::NotFound)?;
    let mut file = std::fs::File::create(path_str).map_err(|e| IoErrKind::from_io_error(&e))?;
    file.write_all(data)
        .map_err(|e| IoErrKind::from_io_error(&e))
}

#[cfg(target_arch = "wasm32")]
fn write_file_host(path: &[u8], data: &[u8]) -> Result<(), IoErrKind> {
    let path_len = i32::try_from(path.len()).map_err(|_| IoErrKind::Other)?;
    let data_len = i32::try_from(data.len()).map_err(|_| IoErrKind::Other)?;
    // SAFETY: `path` and `data` point to `path_len` and `data_len` readable
    // bytes in linear memory.
    let rc = unsafe { host_write_file(path.as_ptr(), path_len, data.as_ptr(), data_len) };
    if rc == 0 {
        Ok(())
    } else {
        Err(IoErrKind::from_host_code(rc))
    }
}

/// `std.fs.write_text(path, text)` and `std.fs.write_bytes(path, data)`
/// (RFC-0010 §4.8, §4.12 #3).
///
/// Returns null on success or a [`TyIoError`] with verb `write` on failure.
///
/// # Safety
///
/// `path` must point at a well-formed `str` header. When `n > 0`, `data` must
/// point to at least `n` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_fs_write(path: *const u8, data: *const u8, n: i64) -> *mut TyIoError {
    // RFC-0010 §4.2 #8: flush pending stdout before every `std.fs` operation.
    ty_rt_flush_stdout();
    // SAFETY: Caller guarantees `path` is a well-formed `str` value.
    let path_bytes = unsafe { str_bytes(path) };
    if !is_valid_fs_path(path_bytes) {
        return io_error_with_verb("write", IoErrKind::NotFound, path_bytes);
    }
    let slice = if n <= 0 {
        &[]
    } else {
        // SAFETY: Caller guarantees `data` points to `n` readable bytes when `n > 0`.
        unsafe { std::slice::from_raw_parts(data, n as usize) }
    };
    match write_file_host(path_bytes, slice) {
        Ok(()) => std::ptr::null_mut(),
        Err(kind) => io_error_with_verb("write", kind, path_bytes),
    }
}

/// Splits a NUL-terminated directory listing buffer from `host_list_dir`
/// into individual raw entry names (RFC-0010 §4.13 #1).
#[cfg(any(test, target_arch = "wasm32"))]
pub(crate) fn split_nul_terminated_names(buf: &[u8]) -> Vec<Vec<u8>> {
    if buf.is_empty() {
        return Vec::new();
    }
    let trimmed = buf.strip_suffix(b"\0").unwrap_or(buf);
    trimmed.split(|&b| b == 0).map(|s| s.to_vec()).collect()
}

/// Validates every entry name as UTF-8, sorts the names in ascending code-point
/// (UTF-8 byte) order, and allocates a fresh `list<str>` (RFC-0010 §4.9 #1–#2).
pub(crate) fn build_sorted_dir_list(mut names: Vec<Vec<u8>>) -> Result<*mut TyList, IoErrKind> {
    for name in &names {
        if std::str::from_utf8(name).is_err() {
            return Err(IoErrKind::InvalidUtf8);
        }
    }
    names.sort_unstable();
    let count = names.len() as i64;
    let list = ty_list_new(size_of::<*mut u8>() as i64, 0, count);
    if count > 0 {
        // SAFETY: `ty_list_new` allocated room for `count` pointer elements at
        // `(*list).data`, and `list` stays reachable from this frame while each
        // `str` is allocated.
        unsafe {
            let slots = (*list).data as *mut *mut u8;
            for (i, name) in names.iter().enumerate() {
                let Some(s) = str_from_utf8(name) else {
                    return Err(IoErrKind::InvalidUtf8);
                };
                slots.add(i).write(s);
            }
            (*list).len = count;
        }
    }
    Ok(list)
}

/// Reads directory entry names directly via `opendir` / `readdir` / `closedir`
/// so native binaries do not pull in `std::fs::read_dir` (RFC-0010 §4.9 #1, §4.17 #6).
#[cfg(unix)]
fn read_dir_names(path: &[u8]) -> Result<Vec<Vec<u8>>, IoErrKind> {
    let c_path = to_c_path(path);
    // SAFETY: `c_path` is NUL-terminated with no interior NULs (`is_valid_fs_path`).
    let dir = unsafe { libc::opendir(c_path.as_ptr().cast()) };
    if dir.is_null() {
        // SAFETY: `errno_ptr` returns this thread's valid `errno` slot.
        let errno = unsafe { *crate::signal::errno_ptr() };
        return Err(kind_from_errno(errno));
    }
    let mut names = Vec::new();
    let res = loop {
        // SAFETY: `errno_ptr` returns this thread's valid `errno` slot.
        unsafe { *crate::signal::errno_ptr() = 0 };
        // SAFETY: `dir` is an open `DIR*` returned by `opendir` above.
        let entry = unsafe { libc::readdir(dir) };
        if entry.is_null() {
            // SAFETY: `errno_ptr` returns this thread's valid `errno` slot.
            let errno = unsafe { *crate::signal::errno_ptr() };
            if errno == 0 {
                break Ok(());
            }
            break Err(kind_from_errno(errno));
        }
        // SAFETY: `entry` is non-null and `d_name` is a NUL-terminated C string
        // valid until the next `readdir` or `closedir` call.
        let raw = unsafe { std::ffi::CStr::from_ptr((*entry).d_name.as_ptr()) }.to_bytes();
        if raw != b"." && raw != b".." {
            names.push(raw.to_vec());
        }
    };
    // SAFETY: `dir` was returned by `opendir` above and is closed once here.
    unsafe { libc::closedir(dir) };
    res?;
    Ok(names)
}

#[cfg(all(not(unix), not(target_arch = "wasm32")))]
fn read_dir_names(path: &[u8]) -> Result<Vec<Vec<u8>>, IoErrKind> {
    let path_str = std::str::from_utf8(path).map_err(|_| IoErrKind::NotFound)?;
    let entries = std::fs::read_dir(path_str).map_err(|e| IoErrKind::from_io_error(&e))?;
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| IoErrKind::from_io_error(&e))?;
        let raw = entry
            .file_name()
            .to_str()
            .ok_or(IoErrKind::InvalidUtf8)?
            .as_bytes()
            .to_vec();
        names.push(raw);
    }
    Ok(names)
}

#[cfg(target_arch = "wasm32")]
fn read_dir_names(path: &[u8]) -> Result<Vec<Vec<u8>>, IoErrKind> {
    let path_len = i32::try_from(path.len()).map_err(|_| IoErrKind::Other)?;
    let buf = take_pending(|| {
        // SAFETY: `path` points to `path_len` readable bytes in linear memory.
        unsafe { host_list_dir(path.as_ptr(), path_len) }
    })
    .map_err(IoErrKind::from_host_code)?;
    Ok(split_nul_terminated_names(&buf))
}

/// `std.fs.list_dir(path)` (RFC-0010 §4.9 #1–#3, §4.12 #3).
///
/// # Safety
///
/// `path` must point at a well-formed `str` header and `out` at a writable
/// pointer slot.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_fs_list_dir(path: *const u8, out: *mut *mut u8) -> *mut TyIoError {
    // RFC-0010 §4.2 #8: flush pending stdout before every `std.fs` operation.
    ty_rt_flush_stdout();
    // SAFETY: Caller guarantees `path` is a well-formed `str` value.
    let path_bytes = unsafe { str_bytes(path) };
    if !is_valid_fs_path(path_bytes) {
        return io_error_with_verb("list", IoErrKind::NotFound, path_bytes);
    }
    let names = match read_dir_names(path_bytes) {
        Ok(names) => names,
        Err(kind) => return io_error_with_verb("list", kind, path_bytes),
    };
    match build_sorted_dir_list(names) {
        // SAFETY: `out` is this function's own argument, a writable pointer slot.
        Ok(list) => unsafe { succeed(out, list as *mut u8) },
        Err(kind) => io_error_with_verb("list", kind, path_bytes),
    }
}

/// `std.fs.exists`, `is_file`, and `is_dir` runtime query (RFC-0010 §4.9 #4,
/// §4.12 #3): returns `0` for none or any error, `1` for a regular file,
/// `2` for a directory, and `3` for any other existing entry (following links).
///
/// # Safety
///
/// `path` must point at a well-formed `str` header.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_fs_kind(path: *const u8) -> i32 {
    // RFC-0010 §4.2 #8: flush pending stdout before every `std.fs` operation.
    ty_rt_flush_stdout();
    // SAFETY: Caller guarantees `path` is a well-formed `str` value.
    let path_bytes = unsafe { str_bytes(path) };
    if !is_valid_fs_path(path_bytes) {
        return 0;
    }
    fs_kind_host(path_bytes)
}

/// Queries entry type via `libc::stat` (following symlinks) so native binaries
/// do not pull in `std::fs::metadata` (RFC-0010 §4.9 #4, §4.17 #6).
#[cfg(unix)]
fn fs_kind_host(path: &[u8]) -> i32 {
    let c_path = to_c_path(path);
    // SAFETY: `libc::stat` is a POD C struct written by `libc::stat`.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `c_path` is NUL-terminated with no interior NULs (`is_valid_fs_path`)
    // and `st` is a writable `libc::stat` buffer.
    if unsafe { libc::stat(c_path.as_ptr().cast(), &mut st) } != 0 {
        return 0;
    }
    match st.st_mode & libc::S_IFMT {
        libc::S_IFREG => 1,
        libc::S_IFDIR => 2,
        _ => 3,
    }
}

#[cfg(all(not(unix), not(target_arch = "wasm32")))]
fn fs_kind_host(path: &[u8]) -> i32 {
    let Ok(path_str) = std::str::from_utf8(path) else {
        return 0;
    };
    match std::fs::metadata(path_str) {
        Ok(meta) if meta.is_file() => 1,
        Ok(meta) if meta.is_dir() => 2,
        Ok(_) => 3,
        Err(_) => 0,
    }
}

#[cfg(target_arch = "wasm32")]
fn fs_kind_host(path: &[u8]) -> i32 {
    let Ok(path_len) = i32::try_from(path.len()) else {
        return 0;
    };
    // SAFETY: `path` points to `path_len` readable bytes in linear memory.
    let rc = unsafe { host_stat(path.as_ptr(), path_len) };
    match rc {
        1..=3 => rc,
        _ => 0,
    }
}

#[cfg(test)]
#[path = "fs_tests.rs"]
mod tests;
