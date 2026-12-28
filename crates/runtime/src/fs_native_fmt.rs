//! Native primitives behind the `typhoon fmt` subcommand (RFC-0017 §4.8).
//!
//! Symbols use the `typhoon_fmt_*` prefix rather than the usual `ty_*` since
//! user-level `extern` blocks are the only client; `ty_*` is reserved for
//! the compiler/runtime's own bridge.
//!
//! Each primitive walks the path a component at a time with
//! `O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC` so no intermediate
//! symbolic link is resolved, surfaces per-component errors (`EACCES`,
//! `ENOENT`, `ENOTDIR`) verbatim, and returns a GC-managed NUL-terminated
//! c_str for [`ty_ffi_c_to_str`] to decode on the Typhoon side. Results use
//! a small tagged grammar so the formatter never has to translate `errno`
//! itself and never collapses an unknown failure into a "False" verdict.
//!
//! * `ty_fmt_inspect_path`: `"F:<dev>:<ino>"` / `"D:<dev>:<ino>"` /
//!   `"L:"` / `"O:"` / `"E:<errno>:<reason>"`.
//! * `ty_fmt_list_dir_nofollow`: `"OK\n"` followed by one
//!   `"<kind> <dev> <ino> <byte_len>:<name>\n"` per entry, sorted by name.
//! * `ty_fmt_read_nofollow`: `"OK\n<contents>"` or `"E:<reason>"`.
//! * `ty_fmt_replace_file`: `""` on success or `"E:<reason>"`.

// `libc::stat::st_dev`/`st_ino` already are `u64` on Linux glibc but `i32`/`u64`
// (and various other widths) on macOS and other Unixes. One `as u64` cast
// covers every platform, at the cost of a no-op on Linux glibc.
#![allow(clippy::unnecessary_cast)]

use std::ffi::CStr;

use super::{DirGuard, RawFdGuard, fstatat_nofollow, strip_all_trailing_slashes, to_c_path};
use crate::io::IoErrKind;
use crate::ty_rt_flush_stdout;

/// Copies `bytes` into a fresh GC-allocated NUL-terminated c_str. Callers
/// ensure `bytes` is NUL-free: any payload that could carry an interior NUL
/// is rejected earlier with `"E:contains NUL"`.
fn alloc_c_str(bytes: &[u8]) -> *const u8 {
    let out = crate::ty_alloc_atomic(bytes.len() + 1);
    // SAFETY: `ty_alloc_atomic` returns `bytes.len() + 1` writable bytes;
    // `bytes` does not overlap the fresh allocation.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), out, bytes.len());
        *out.add(bytes.len()) = 0;
    }
    out
}

/// `"E:<errno>:<reason>"` encoded as a GC c_str.
fn err_tag(errno: libc::c_int) -> *const u8 {
    let reason = IoErrKind::from_errno(errno).reason();
    alloc_c_str(format!("E:{errno}:{reason}").as_bytes())
}

/// `"E:<reason>"` for failures that do not carry an `errno` (UTF-8 decoding,
/// non-regular-file, multi-hardlink, mid-flight change).
fn err_reason(reason: &str) -> *const u8 {
    alloc_c_str(format!("E:{reason}").as_bytes())
}

/// `"E:<reason>: <cleanup>"` after a staging-file unlink that itself failed.
fn err_with_cleanup(reason: &str, cleanup_errno: libc::c_int) -> *const u8 {
    let cr = IoErrKind::from_errno(cleanup_errno).reason();
    alloc_c_str(format!("E:{reason}: cleanup failed: {cr}").as_bytes())
}

/// Opens every `/`-separated component of `path` with
/// `O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC` starting at `/` for
/// absolute paths and at the current directory otherwise. `.` and `..`
/// resolve through `openat` without touching any symbolic link. An
/// intermediate link therefore surfaces as `ELOOP`, never gets followed.
fn walk_dir_nofollow(path: &[u8]) -> Result<RawFdGuard, libc::c_int> {
    use libc::{O_CLOEXEC, O_DIRECTORY, O_NOFOLLOW, O_RDONLY};
    let flags = O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC;
    let abs = !path.is_empty() && path[0] == b'/';
    let start_name = if abs { c"/" } else { c"." };
    // SAFETY: `start_name` is a static NUL-terminated byte string.
    let fd = unsafe { libc::open(start_name.as_ptr(), O_RDONLY | O_DIRECTORY | O_CLOEXEC) };
    if fd < 0 {
        return Err(crate::errno::get());
    }
    let mut cur = RawFdGuard(fd);
    let mut i = 0;
    while i < path.len() {
        while i < path.len() && path[i] == b'/' {
            i += 1;
        }
        let s = i;
        while i < path.len() && path[i] != b'/' {
            i += 1;
        }
        if s == i {
            break;
        }
        let comp = &path[s..i];
        if comp.contains(&0) {
            return Err(libc::ENOENT);
        }
        let cname = to_c_path(comp);
        // SAFETY: `cname` is NUL-terminated and `cur.0` is an open directory fd.
        let nfd = unsafe { libc::openat(cur.0, cname.as_ptr().cast(), flags) };
        if nfd < 0 {
            let errno = crate::errno::get();
            // Linux's `openat(O_DIRECTORY | O_NOFOLLOW)` on a symbolic link
            // returns `ENOTDIR` instead of the documented `ELOOP` because
            // the directory check runs first. Promote `ENOTDIR` (and the
            // documented `ELOOP`) to `ELOOP` when the component itself is
            // a symlink so an intermediate link is always detected.
            if (errno == libc::ENOTDIR || errno == libc::ELOOP) && is_symlink_entry(cur.0, &cname) {
                return Err(libc::ELOOP);
            }
            return Err(errno);
        }
        cur = RawFdGuard(nfd);
    }
    Ok(cur)
}

/// Whether the entry named `cname` under `dirfd` is itself a symbolic link
/// (no symlink following). Used to disambiguate Linux's `ENOTDIR` reply from
/// a middle-of-path symlink.
fn is_symlink_entry(dirfd: libc::c_int, cname: &[u8]) -> bool {
    // SAFETY: zero-init stat buffer is valid.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `dirfd` is an open directory fd; `cname` is NUL-terminated; `st`
    // is writable.
    if unsafe {
        libc::fstatat(
            dirfd,
            cname.as_ptr().cast(),
            &mut st,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        return false;
    }
    (st.st_mode & libc::S_IFMT) == libc::S_IFLNK
}

/// `(parent_fd, base_name)` for `path`, where every directory on the way is
/// opened per [`walk_dir_nofollow`].
fn open_parent_and_base(path: &[u8]) -> Result<(RawFdGuard, Vec<u8>), libc::c_int> {
    if path.is_empty() || path.contains(&0) {
        return Err(libc::ENOENT);
    }
    let trimmed = strip_all_trailing_slashes(path);
    if trimmed.is_empty() {
        return Err(libc::EISDIR);
    }
    let (parent_part, base): (&[u8], &[u8]) = match trimmed.iter().rposition(|&b| b == b'/') {
        None => (b"", trimmed),
        Some(0) => (b"/", &trimmed[1..]),
        Some(idx) => (&trimmed[..idx], &trimmed[idx + 1..]),
    };
    let dir = walk_dir_nofollow(parent_part)?;
    Ok((dir, to_c_path(base)))
}

/// `ty_fmt_inspect_path(path: c_str) -> c_str`
///
/// # Safety
///
/// `path` must be NUL-terminated or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn typhoon_fmt_inspect_path(path: *const u8) -> *const u8 {
    ty_rt_flush_stdout();
    if path.is_null() {
        return err_reason("empty path");
    }
    // SAFETY: Caller guarantees `path` is NUL-terminated.
    let bytes = unsafe { CStr::from_ptr(path.cast()) }.to_bytes();
    if bytes.is_empty() {
        return err_reason("empty path");
    }
    let (parent_fd, base) = match open_parent_and_base(bytes) {
        Ok(p) => p,
        Err(libc::ELOOP) => return alloc_c_str(b"L:"),
        Err(errno) => return err_tag(errno),
    };
    let st = match fstatat_nofollow(parent_fd.0, &base) {
        Ok(s) => s,
        Err(errno) => return err_tag(errno),
    };
    let dev = st.st_dev as u64;
    let ino = st.st_ino as u64;
    let tag = match st.st_mode & libc::S_IFMT {
        libc::S_IFLNK => return alloc_c_str(b"L:"),
        libc::S_IFREG => "F",
        libc::S_IFDIR => "D",
        _ => "O",
    };
    alloc_c_str(format!("{tag}:{dev}:{ino}").as_bytes())
}

/// `ty_fmt_list_dir_nofollow(path: c_str) -> c_str`
///
/// # Safety
///
/// `path` must be NUL-terminated or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn typhoon_fmt_list_dir_nofollow(path: *const u8) -> *const u8 {
    ty_rt_flush_stdout();
    if path.is_null() {
        return err_reason("empty path");
    }
    // SAFETY: Caller guarantees `path` is NUL-terminated.
    let bytes = unsafe { CStr::from_ptr(path.cast()) }.to_bytes();
    if bytes.is_empty() {
        return err_reason("empty path");
    }
    let dir = match walk_dir_nofollow(bytes) {
        Ok(g) => g,
        Err(libc::ELOOP) => return alloc_c_str(b"L:"),
        Err(errno) => return err_tag(errno),
    };
    let dir_fd_num = dir.0;
    // SAFETY: `fdopendir` takes ownership of the fd only on success.
    let dirp = unsafe { libc::fdopendir(dir_fd_num) };
    if dirp.is_null() {
        return err_tag(crate::errno::get());
    }
    let _ = dir.into_raw();
    let dir_guard = DirGuard(dirp);
    // SAFETY: `dir_guard.0` is a valid DIR*.
    let dirfd = unsafe { libc::dirfd(dir_guard.0) };

    let mut entries: Vec<(Vec<u8>, &'static str, u64, u64)> = Vec::new();
    loop {
        crate::errno::set(0);
        // SAFETY: `dir_guard.0` is a valid open DIR*.
        let ent = unsafe { libc::readdir(dir_guard.0) };
        if ent.is_null() {
            let e = crate::errno::get();
            if e != 0 {
                return err_tag(e);
            }
            break;
        }
        // SAFETY: `ent` is non-null; `d_name` is NUL-terminated until the next
        // `readdir`/`closedir`.
        let raw = unsafe { CStr::from_ptr((*ent).d_name.as_ptr()) }.to_bytes();
        if raw == b"." || raw == b".." {
            continue;
        }
        let name_bytes = raw.to_vec();
        let cname = to_c_path(raw);
        let st = match fstatat_nofollow(dirfd, &cname) {
            Ok(s) => s,
            Err(libc::ENOENT) => continue,
            Err(e) => return err_tag(e),
        };
        let tag = match st.st_mode & libc::S_IFMT {
            libc::S_IFLNK => continue,
            libc::S_IFREG => "F",
            libc::S_IFDIR => "D",
            _ => "O",
        };
        entries.push((name_bytes, tag, st.st_dev as u64, st.st_ino as u64));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    let mut out: Vec<u8> = Vec::from(&b"OK\n"[..]);
    for (name, tag, dev, ino) in entries {
        if name.contains(&0) {
            continue;
        }
        let header = format!("{tag} {dev} {ino} {}:", name.len());
        out.extend_from_slice(header.as_bytes());
        out.extend_from_slice(&name);
        out.push(b'\n');
    }
    alloc_c_str(&out)
}

/// Reads an entire open fd until EOF, retrying on `EINTR`.
fn read_all(fd: libc::c_int) -> Result<Vec<u8>, libc::c_int> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 8192];
    loop {
        // SAFETY: `fd` is open and `tmp` is writable.
        let n = unsafe { libc::read(fd, tmp.as_mut_ptr().cast(), tmp.len()) };
        if n < 0 {
            let e = crate::errno::get();
            if e == libc::EINTR {
                continue;
            }
            return Err(e);
        }
        if n == 0 {
            return Ok(buf);
        }
        buf.extend_from_slice(&tmp[..n as usize]);
    }
}

/// `ty_fmt_read_nofollow(path: c_str) -> c_str`
///
/// # Safety
///
/// `path` must be NUL-terminated or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn typhoon_fmt_read_nofollow(path: *const u8) -> *const u8 {
    ty_rt_flush_stdout();
    if path.is_null() {
        return err_reason("empty path");
    }
    // SAFETY: Caller guarantees `path` is NUL-terminated.
    let bytes = unsafe { CStr::from_ptr(path.cast()) }.to_bytes();
    if bytes.is_empty() {
        return err_reason("empty path");
    }
    let (parent_fd, base) = match open_parent_and_base(bytes) {
        Ok(p) => p,
        Err(libc::ELOOP) => return err_reason("symlink"),
        Err(errno) => return err_tag(errno),
    };
    // SAFETY: both arguments to `openat` are valid.
    let fd = unsafe {
        libc::openat(
            parent_fd.0,
            base.as_ptr().cast(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        let e = crate::errno::get();
        if e == libc::ELOOP {
            return err_reason("symlink");
        }
        return err_tag(e);
    }
    let fd_guard = RawFdGuard(fd);
    // SAFETY: zero-init stat buffer is valid.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `fd_guard.0` is open and `st` is writable.
    if unsafe { libc::fstat(fd_guard.0, &mut st) } != 0 {
        return err_tag(crate::errno::get());
    }
    if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
        return err_reason("not a regular file");
    }
    let buf = match read_all(fd_guard.0) {
        Ok(b) => b,
        Err(e) => return err_tag(e),
    };
    if buf.contains(&0) {
        return err_reason("contains NUL");
    }
    if std::str::from_utf8(&buf).is_err() {
        return err_reason("invalid UTF-8");
    }
    let mut out = Vec::with_capacity(buf.len() + 3);
    out.extend_from_slice(b"OK\n");
    out.extend_from_slice(&buf);
    alloc_c_str(&out)
}

/// Builds a fresh staging-file name `.ty-fmt-<16 hex nibbles>\0` and tries to
/// `openat(O_WRONLY|O_CREAT|O_EXCL|O_NOFOLLOW|O_CLOEXEC, 0o600)` it in
/// `parent`. Retries forever on `EEXIST` since every retry mixes in a fresh
/// `CLOCK_REALTIME` timestamp.
fn create_tmp_file(parent: libc::c_int) -> Result<(libc::c_int, Vec<u8>), libc::c_int> {
    let mut tmp_name: Vec<u8> = Vec::new();
    loop {
        tmp_name.clear();
        tmp_name.extend_from_slice(b".ty-fmt-");
        // SAFETY: `ts` is a zero-initialised writable timespec.
        let mut ts: libc::timespec = unsafe { std::mem::zeroed() };
        // SAFETY: both arguments are valid for `clock_gettime`.
        unsafe { libc::clock_gettime(libc::CLOCK_REALTIME, &mut ts) };
        // SAFETY: `libc::getpid` is always safe.
        let pid = unsafe { libc::getpid() } as u64;
        let seed: u64 =
            (ts.tv_sec as u64).wrapping_mul(1_000_000_007) ^ (ts.tv_nsec as u64) ^ (pid << 17);
        for i in 0..16 {
            let nib = ((seed >> (i * 4)) & 0xF) as u8;
            tmp_name.push(if nib < 10 {
                b'0' + nib
            } else {
                b'a' + (nib - 10)
            });
        }
        tmp_name.push(0);
        // SAFETY: `parent` is a valid dir fd; `tmp_name` is NUL-terminated.
        let fd = unsafe {
            libc::openat(
                parent,
                tmp_name.as_ptr().cast(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600 as libc::c_uint,
            )
        };
        if fd >= 0 {
            return Ok((fd, tmp_name));
        }
        let e = crate::errno::get();
        if e != libc::EEXIST {
            return Err(e);
        }
    }
}

/// Unlinks `tmp_name` from `parent`; returns the cleanup `errno` on failure
/// so the caller can report both the original error and the cleanup failure.
fn cleanup_tmp(parent: libc::c_int, tmp_name: &[u8]) -> Option<libc::c_int> {
    // SAFETY: `parent` is a valid dir fd; `tmp_name` is NUL-terminated.
    if unsafe { libc::unlinkat(parent, tmp_name.as_ptr().cast(), 0) } == 0 {
        None
    } else {
        Some(crate::errno::get())
    }
}

/// Builds an error result and unlinks the staging file, reporting any
/// cleanup failure too.
fn abort_replace(parent: libc::c_int, tmp_name: &[u8], reason: &str) -> *const u8 {
    match cleanup_tmp(parent, tmp_name) {
        None => err_reason(reason),
        Some(c) => err_with_cleanup(reason, c),
    }
}

/// Like [`abort_replace`] but for an `errno`-shaped reason.
fn abort_replace_errno(parent: libc::c_int, tmp_name: &[u8], errno: libc::c_int) -> *const u8 {
    let reason = IoErrKind::from_errno(errno).reason();
    match cleanup_tmp(parent, tmp_name) {
        None => alloc_c_str(format!("E:{errno}:{reason}").as_bytes()),
        Some(c) => {
            let cr = IoErrKind::from_errno(c).reason();
            alloc_c_str(format!("E:{errno}:{reason}: cleanup failed: {cr}").as_bytes())
        }
    }
}

/// `ty_fmt_replace_file(path, expected_old, new_text) -> c_str`
///
/// # Safety
///
/// `path`, `expected_old` and `new_text` must be NUL-terminated or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn typhoon_fmt_replace_file(
    path: *const u8,
    expected_old: *const u8,
    new_text: *const u8,
) -> *const u8 {
    ty_rt_flush_stdout();
    if path.is_null() || expected_old.is_null() || new_text.is_null() {
        return err_reason("null argument");
    }
    // SAFETY: Caller guarantees all three pointers are NUL-terminated.
    let path_b = unsafe { CStr::from_ptr(path.cast()) }.to_bytes();
    let expected_b = unsafe { CStr::from_ptr(expected_old.cast()) }.to_bytes();
    let new_b = unsafe { CStr::from_ptr(new_text.cast()) }.to_bytes();
    if path_b.is_empty() {
        return err_reason("empty path");
    }

    let (parent_fd, base) = match open_parent_and_base(path_b) {
        Ok(p) => p,
        Err(libc::ELOOP) => return err_reason("symlink"),
        Err(errno) => return err_tag(errno),
    };
    let parent = parent_fd.0;
    let st = match fstatat_nofollow(parent, &base) {
        Ok(s) => s,
        Err(errno) => return err_tag(errno),
    };
    if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
        return err_reason("not a regular file");
    }
    if st.st_nlink != 1 {
        return err_reason("multiple hard links");
    }
    let orig_dev = st.st_dev;
    let orig_ino = st.st_ino;
    let orig_mode = st.st_mode & 0o7777;

    // Writability probe. `O_RDWR | O_NOFOLLOW` refuses `0o444` for non-root.
    // `root` always passes the DAC check, so also check the mode bits.
    // SAFETY: both arguments valid.
    let probe = unsafe {
        libc::openat(
            parent,
            base.as_ptr().cast(),
            libc::O_RDWR | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if probe < 0 {
        let e = crate::errno::get();
        if e == libc::EACCES || e == libc::EROFS || e == libc::EPERM {
            return err_reason("read-only file");
        }
        return err_tag(e);
    }
    // SAFETY: `probe` is a valid open fd.
    unsafe { libc::close(probe) };
    // SAFETY: `getuid` is always safe.
    if unsafe { libc::getuid() } == 0 && (orig_mode & 0o222) == 0 {
        return err_reason("read-only file");
    }

    let (tmp_fd, tmp_name) = match create_tmp_file(parent) {
        Ok(v) => v,
        Err(e) => return err_tag(e),
    };
    let tmp_guard = RawFdGuard(tmp_fd);

    // Write everything into the temp file.
    let mut to_write: &[u8] = new_b;
    while !to_write.is_empty() {
        // SAFETY: `tmp_guard.0` is a valid open fd.
        let n = unsafe { libc::write(tmp_guard.0, to_write.as_ptr().cast(), to_write.len()) };
        if n < 0 {
            let e = crate::errno::get();
            if e == libc::EINTR {
                continue;
            }
            drop(tmp_guard);
            return abort_replace_errno(parent, &tmp_name, e);
        }
        if n == 0 {
            drop(tmp_guard);
            return abort_replace(parent, &tmp_name, "short write");
        }
        to_write = &to_write[n as usize..];
    }
    // SAFETY: `tmp_guard.0` is open; `fchmod` is safe on an owned fd.
    if unsafe { libc::fchmod(tmp_guard.0, orig_mode) } != 0 {
        let e = crate::errno::get();
        drop(tmp_guard);
        return abort_replace_errno(parent, &tmp_name, e);
    }
    // SAFETY: `into_raw` transfers ownership; `close` consumes it.
    let close_rc = unsafe { libc::close(tmp_guard.into_raw()) };
    if close_rc != 0 {
        let e = crate::errno::get();
        return abort_replace_errno(parent, &tmp_name, e);
    }

    // Final verification: re-open `base` and compare identity + bytes.
    // SAFETY: both arguments valid.
    let verify_fd = unsafe {
        libc::openat(
            parent,
            base.as_ptr().cast(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if verify_fd < 0 {
        let e = crate::errno::get();
        return abort_replace_errno(parent, &tmp_name, e);
    }
    let vg = RawFdGuard(verify_fd);
    // SAFETY: zero-init stat buffer is valid.
    let mut vst: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `vg.0` is open; `vst` is writable.
    if unsafe { libc::fstat(vg.0, &mut vst) } != 0 {
        let e = crate::errno::get();
        return abort_replace_errno(parent, &tmp_name, e);
    }
    if vst.st_dev != orig_dev
        || vst.st_ino != orig_ino
        || (vst.st_mode & 0o7777) != orig_mode
        || (vst.st_mode & libc::S_IFMT) != libc::S_IFREG
    {
        return abort_replace(parent, &tmp_name, "file changed on disk during formatting");
    }
    let cur_bytes = match read_all(vg.0) {
        Ok(b) => b,
        Err(e) => return abort_replace_errno(parent, &tmp_name, e),
    };
    drop(vg);
    if cur_bytes != expected_b {
        return abort_replace(parent, &tmp_name, "file changed on disk during formatting");
    }
    // SAFETY: `parent` is a valid dir fd; `tmp_name` and `base` are both
    // NUL-terminated and reference entries in that directory.
    if unsafe {
        libc::renameat(
            parent,
            tmp_name.as_ptr().cast(),
            parent,
            base.as_ptr().cast(),
        )
    } != 0
    {
        let e = crate::errno::get();
        return abort_replace_errno(parent, &tmp_name, e);
    }
    alloc_c_str(b"")
}
