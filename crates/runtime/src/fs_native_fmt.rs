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
//! * `typhoon_fmt_inspect_path`: `"F:<dev>:<ino>"` / `"D:<dev>:<ino>"` /
//!   `"L:"` / `"O:"` / `"E:<errno>:<reason>"`.
//! * `typhoon_fmt_list_dir_nofollow`: `"OK\n"` followed by one
//!   `"<kind> <dev> <ino> <byte_len>:<name>\n"` per entry, sorted by name.
//!   The payload is strictly UTF-8; a `d_name` that is not UTF-8 fails
//!   the whole call with `"E:invalid UTF-8 in directory entry"`.
//! * `typhoon_fmt_read_nofollow`: `"OK:<dev>:<ino>:<mode>\n<contents>"` or
//!   `"E:<reason>"`. The header carries the identity triple the caller
//!   must hand back to `replace_file` so the final rename refuses to
//!   publish on top of a mid-flight swap.
//! * `typhoon_fmt_replace_file`: `""` on success or `"E:<reason>"`. Uses
//!   a private `0o700` staging directory next to the source, propagates
//!   the original `(uid, gid, mode)`, refuses a file carrying an
//!   extended ACL, and verifies `(dev, ino, mode, bytes, nlink)` through
//!   both the pinned write fd and a fresh `fstatat` on the directory
//!   entry before calling `renameat`.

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
    // Linux's `O_PATH` lets us traverse `+--x` (search-only) ancestor
    // directories we could not open with `O_RDONLY`. The final directory
    // (the one we may `fdopendir` or re-stat through) still needs
    // `O_RDONLY`, so the per-component flag below applies only to the
    // intermediate hops.
    #[cfg(target_os = "linux")]
    let intermediate_flags = libc::O_PATH | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC;
    // macOS has no `O_PATH`; `O_RDONLY` is what we have. (`O_SEARCH` is a
    // POSIX.1-2008 extension not exported by Darwin's libc crate.)
    #[cfg(not(target_os = "linux"))]
    let intermediate_flags = O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC;
    let final_flags = O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC;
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
        let nfd = unsafe { libc::openat(cur.0, cname.as_ptr().cast(), intermediate_flags) };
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
    let _ = final_flags; // kept for documentation; callers promote if needed
    Ok(cur)
}

/// Promotes an `O_PATH` directory fd (Linux) to a fully readable one, by
/// reopening via `openat(fd, ".", O_RDONLY | O_DIRECTORY | O_CLOEXEC)`. On
/// macOS the walk already uses `O_RDONLY`, so this is a no-op (we still
/// return the same fd).
#[cfg(target_os = "linux")]
fn promote_to_rdonly(fd: RawFdGuard) -> Result<RawFdGuard, libc::c_int> {
    // SAFETY: `fd.0` is an open directory fd; `c"."` is static.
    let nfd = unsafe {
        libc::openat(
            fd.0,
            c".".as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if nfd < 0 {
        return Err(crate::errno::get());
    }
    Ok(RawFdGuard(nfd))
}

#[cfg(not(target_os = "linux"))]
fn promote_to_rdonly(fd: RawFdGuard) -> Result<RawFdGuard, libc::c_int> {
    Ok(fd)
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
    // A pure-slash path names the filesystem root. Classify it directly as
    // a directory; the `open_parent_and_base` path walker would otherwise
    // reject it with `EISDIR`.
    let only_slashes = bytes.iter().all(|&b| b == b'/');
    if only_slashes {
        let dir = match walk_dir_nofollow(bytes) {
            Ok(g) => g,
            Err(errno) => return err_tag(errno),
        };
        // SAFETY: zero-init stat buffer is valid.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `dir.0` is an open fd; `st` is writable.
        if unsafe { libc::fstat(dir.0, &mut st) } != 0 {
            return err_tag(crate::errno::get());
        }
        return alloc_c_str(format!("D:{}:{}", st.st_dev as u64, st.st_ino as u64).as_bytes());
    }
    let must_be_dir = bytes.last() == Some(&b'/');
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
    let kind = st.st_mode & libc::S_IFMT;
    // `fmt a.ty/` — trailing slash — is only legal on a directory; a path
    // ending in `/` that names a regular file or anything else is
    // `ENOTDIR`, never silently written.
    if must_be_dir && kind != libc::S_IFDIR && kind != libc::S_IFLNK {
        return err_tag(libc::ENOTDIR);
    }
    let tag = match kind {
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
    let walk_fd = match walk_dir_nofollow(bytes) {
        Ok(g) => g,
        Err(libc::ELOOP) => return alloc_c_str(b"L:"),
        Err(errno) => return err_tag(errno),
    };
    let dir = match promote_to_rdonly(walk_fd) {
        Ok(g) => g,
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
        // `readdir`/`closedir`. `&raw const` avoids an unaligned reference to
        // the packed `dirent` field — the array itself is byte-aligned, which
        // is all `CStr::from_ptr` needs.
        let raw =
            unsafe { CStr::from_ptr((&raw const (*ent).d_name).cast::<libc::c_char>()) }.to_bytes();
        if raw == b"." || raw == b".." {
            continue;
        }
        // Strict UTF-8 here, so the Typhoon side's lossy decoder never sees a
        // byte sequence to replace with `U+FFFD` (which would silently collapse
        // two distinct filenames onto the same display).
        if std::str::from_utf8(raw).is_err() {
            return err_reason("invalid UTF-8 in directory entry");
        }
        let name_bytes = raw.to_vec();
        let cname = to_c_path(raw);
        let st = match fstatat_nofollow(dirfd, &cname) {
            Ok(s) => s,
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

/// `ty_fmt_read_nofollow(path: c_str) -> c_str` — returns the file identity
/// (so `replace_file` can require it match on the final verification) and
/// then the file content: `"OK:<dev>:<ino>:<mode>\n<contents>"`.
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
    // SAFETY: both arguments to `openat` are valid. `O_NONBLOCK` prevents
    // a FIFO/socket/device named via a regular path from blocking on open.
    let fd = unsafe {
        libc::openat(
            parent_fd.0,
            base.as_ptr().cast(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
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
    // `O_NONBLOCK` is only needed for the `open` race; clear it now so
    // short reads from an ordinary file don't surface as `EAGAIN`.
    // SAFETY: `fd_guard.0` is an open fd we own.
    let fl = unsafe { libc::fcntl(fd_guard.0, libc::F_GETFL) };
    if fl >= 0 {
        // SAFETY: as above.
        let _ = unsafe { libc::fcntl(fd_guard.0, libc::F_SETFL, fl & !libc::O_NONBLOCK) };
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
    let dev = st.st_dev as u64;
    let ino = st.st_ino as u64;
    let mode = st.st_mode & 0o7777;
    let header = format!("OK:{dev}:{ino}:{mode}\n");
    let mut out = Vec::with_capacity(header.len() + buf.len());
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(&buf);
    alloc_c_str(&out)
}

/// Writes `data` to `fd` under the standard write policy — retry on `EINTR`,
/// split long writes at `MAX_WRITE_CHUNK` (macOS caps `write` at `INT_MAX`
/// bytes), surface every other error.
fn write_all_chunked(fd: libc::c_int, data: &[u8]) -> Result<(), libc::c_int> {
    use crate::blocking::MAX_WRITE_CHUNK;
    let mut rest = data;
    while !rest.is_empty() {
        let step = rest.len().min(MAX_WRITE_CHUNK);
        // SAFETY: `fd` is open; `rest` is a readable slice.
        let n = unsafe { libc::write(fd, rest.as_ptr().cast(), step) };
        if n < 0 {
            let e = crate::errno::get();
            if e == libc::EINTR {
                continue;
            }
            return Err(e);
        }
        if n == 0 {
            return Err(libc::EIO);
        }
        rest = &rest[n as usize..];
    }
    Ok(())
}

/// Generates the next random 16-hex suffix for a staging-directory name,
/// mixing `CLOCK_REALTIME`, the pid and a per-call counter so repeated
/// `EEXIST` retries diverge quickly.
fn next_stage_suffix(counter: &mut u64) -> Vec<u8> {
    let mut name = Vec::with_capacity(24);
    name.extend_from_slice(b".ty-fmt-");
    // SAFETY: `ts` is a zero-initialised writable timespec.
    let mut ts: libc::timespec = unsafe { std::mem::zeroed() };
    // SAFETY: both arguments are valid.
    unsafe { libc::clock_gettime(libc::CLOCK_REALTIME, &mut ts) };
    // SAFETY: `getpid` is always safe.
    let pid = unsafe { libc::getpid() } as u64;
    *counter = counter.wrapping_add(1);
    let seed: u64 = (ts.tv_sec as u64).wrapping_mul(1_000_000_007)
        ^ (ts.tv_nsec as u64)
        ^ (pid << 17)
        ^ (*counter).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    for i in 0..16 {
        let nib = ((seed >> (i * 4)) & 0xF) as u8;
        name.push(if nib < 10 {
            b'0' + nib
        } else {
            b'a' + (nib - 10)
        });
    }
    name.push(0);
    name
}

/// Creates a private `0o700` staging directory under `parent`, opens it with
/// `O_NOFOLLOW` and verifies that `fstat` says it is a directory, owned by
/// the effective uid, mode `0o700`. Returns `(stage_dir_fd, stage_dir_name)`.
fn create_stage_dir(parent: libc::c_int) -> Result<(RawFdGuard, Vec<u8>), libc::c_int> {
    let mut counter: u64 = 0;
    for _ in 0..64 {
        let stage_name = next_stage_suffix(&mut counter);
        // SAFETY: `parent` is a valid dir fd; `stage_name` is NUL-terminated.
        if unsafe { libc::mkdirat(parent, stage_name.as_ptr().cast(), 0o700) } != 0 {
            let e = crate::errno::get();
            if e == libc::EEXIST {
                continue;
            }
            return Err(e);
        }
        // SAFETY: `parent` is valid; `stage_name` is NUL-terminated.
        let fd = unsafe {
            libc::openat(
                parent,
                stage_name.as_ptr().cast(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            let e = crate::errno::get();
            // SAFETY: parent + stage_name remain valid.
            unsafe {
                libc::unlinkat(parent, stage_name.as_ptr().cast(), libc::AT_REMOVEDIR);
            }
            return Err(e);
        }
        let guard = RawFdGuard(fd);
        // SAFETY: zero-init stat buffer is valid.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `guard.0` is open; `st` is writable.
        if unsafe { libc::fstat(guard.0, &mut st) } != 0 {
            let e = crate::errno::get();
            unsafe {
                libc::unlinkat(parent, stage_name.as_ptr().cast(), libc::AT_REMOVEDIR);
            }
            return Err(e);
        }
        // SAFETY: `geteuid` is always safe.
        let me = unsafe { libc::geteuid() };
        if (st.st_mode & libc::S_IFMT) != libc::S_IFDIR
            || (st.st_mode & 0o7777) != 0o700
            || st.st_uid != me
        {
            unsafe {
                libc::unlinkat(parent, stage_name.as_ptr().cast(), libc::AT_REMOVEDIR);
            }
            return Err(libc::EPERM);
        }
        return Ok((guard, stage_name));
    }
    Err(libc::EEXIST)
}

/// Whether the file described by `fd` carries a non-trivial extended ACL
/// — a POSIX `system.posix_acl_access` on Linux or an `ACL_TYPE_EXTENDED`
/// list on Darwin — so the rewrite never silently drops the ACL. The
/// probe is deliberately narrow: generic user xattrs (`user.*`), SELinux
/// labels (`security.selinux`), and macOS metadata attributes
/// (`com.apple.quarantine`, `com.apple.provenance`) are *not* ACLs and
/// must not refuse an otherwise-ordinary file.
#[cfg(target_os = "linux")]
fn has_extended_acl(fd: libc::c_int) -> bool {
    // SAFETY: `fd` is an open fd; the probe passes a null buffer / zero
    // size, which is the documented way to ask for the attribute size
    // alone. A successful call means `system.posix_acl_access` exists.
    let rc = unsafe {
        libc::fgetxattr(
            fd,
            c"system.posix_acl_access".as_ptr(),
            std::ptr::null_mut(),
            0,
        )
    };
    if rc >= 0 {
        return true;
    }
    let e = crate::errno::get();
    // `ENODATA` — no ACL attribute. `ENOTSUP` — filesystem has no xattr
    // support. (`EOPNOTSUPP == ENOTSUP` on Linux, so one arm is enough.)
    // Anything else (`EACCES`, `ERANGE`, …) is an unexpected result:
    // treat conservatively as "has ACL" so we refuse rather than silently
    // publish over something we cannot verify.
    !matches!(e, libc::ENODATA | libc::ENOTSUP)
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    // libSystem C-ABI entries; declared here because `libc` doesn't carry
    // them on this crate's minimum-supported version.
    fn acl_get_fd_np(fd: libc::c_int, ty: libc::c_int) -> *mut libc::c_void;
    fn acl_free(obj: *mut libc::c_void) -> libc::c_int;
}

#[cfg(target_os = "macos")]
const ACL_TYPE_EXTENDED: libc::c_int = 0x0000_0100;

#[cfg(target_os = "macos")]
fn has_extended_acl(fd: libc::c_int) -> bool {
    // SAFETY: `fd` is an open fd; a NULL return is the documented "no
    // ACL" result, so we must check it before dereferencing.
    let acl = unsafe { acl_get_fd_np(fd, ACL_TYPE_EXTENDED) };
    if !acl.is_null() {
        // SAFETY: `acl` was returned non-null by `acl_get_fd_np`; we
        // never dereference it, only hand it back for freeing.
        unsafe { acl_free(acl) };
        return true;
    }
    let e = crate::errno::get();
    // `ENOENT` / `EINVAL` — no extended ACL on this file. `ENOTSUP` —
    // filesystem has no ACL support. Anything else is unexpected;
    // refuse conservatively as above.
    !matches!(e, libc::ENOENT | libc::EINVAL | libc::ENOTSUP)
}

// No `wasm32` build path — `fs_native` is already `#[cfg(not(wasm32))]`.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn has_extended_acl(_fd: libc::c_int) -> bool {
    // On BSDs / unknown hosts, be strict: without a verified probe we
    // cannot promise the rewrite preserves ACLs, so refuse.
    true
}

/// Unlinks the staging artefact(s) from the parent directory, bubbling up
/// the first cleanup `errno` so the caller can report it.
fn cleanup_stage(
    parent: libc::c_int,
    stage_dir_fd: libc::c_int,
    stage_dir_name: &[u8],
    tmp_name: &[u8],
) -> Option<libc::c_int> {
    let mut first: Option<libc::c_int> = None;
    // SAFETY: args valid.
    if unsafe { libc::unlinkat(stage_dir_fd, tmp_name.as_ptr().cast(), 0) } != 0 {
        let e = crate::errno::get();
        if e != libc::ENOENT && first.is_none() {
            first = Some(e);
        }
    }
    if unsafe { libc::unlinkat(parent, stage_dir_name.as_ptr().cast(), libc::AT_REMOVEDIR) } != 0 {
        let e = crate::errno::get();
        if first.is_none() {
            first = Some(e);
        }
    }
    first
}

/// Emits `"E:<errno>:<reason>"` (with a trailing `"; cleanup failed: ..."`
/// suffix when a staging-directory unlink itself failed).
fn abort_with(
    parent: libc::c_int,
    stage_dir_fd: libc::c_int,
    stage_dir_name: &[u8],
    tmp_name: &[u8],
    errno: libc::c_int,
) -> *const u8 {
    let reason = IoErrKind::from_errno(errno).reason();
    match cleanup_stage(parent, stage_dir_fd, stage_dir_name, tmp_name) {
        None => alloc_c_str(format!("E:{errno}:{reason}").as_bytes()),
        Some(c) => {
            let cr = IoErrKind::from_errno(c).reason();
            alloc_c_str(format!("E:{errno}:{reason}: cleanup failed: {cr}").as_bytes())
        }
    }
}

fn abort_with_reason(
    parent: libc::c_int,
    stage_dir_fd: libc::c_int,
    stage_dir_name: &[u8],
    tmp_name: &[u8],
    reason: &str,
) -> *const u8 {
    match cleanup_stage(parent, stage_dir_fd, stage_dir_name, tmp_name) {
        None => err_reason(reason),
        Some(c) => err_with_cleanup(reason, c),
    }
}

/// Parses `expected_identity` of the shape `"<dev>:<ino>:<mode>"` from
/// Typhoon (where the snapshot stored those exact three decimal tokens).
fn parse_identity(s: &[u8]) -> Option<(u64, u64, u32)> {
    let text = std::str::from_utf8(s).ok()?;
    let mut parts = text.splitn(3, ':');
    let dev: u64 = parts.next()?.parse().ok()?;
    let ino: u64 = parts.next()?.parse().ok()?;
    let mode: u32 = parts.next()?.parse().ok()?;
    Some((dev, ino, mode))
}

/// `ty_fmt_replace_file(path, expected_identity, expected_old, new_text) -> c_str`
///
/// `expected_identity` is `"<dev>:<ino>:<mode>"` as produced by the matching
/// `read_nofollow` snapshot. The call succeeds only when, at the pre-rename
/// verification, `base` still names the same regular file with that
/// identity, `st_nlink == 1`, no extended ACL beyond the basic triple, and
/// the on-disk bytes equal `expected_old`.
///
/// # Safety
///
/// All pointers must be NUL-terminated or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn typhoon_fmt_replace_file(
    path: *const u8,
    expected_identity: *const u8,
    expected_old: *const u8,
    new_text: *const u8,
) -> *const u8 {
    ty_rt_flush_stdout();
    if path.is_null() || expected_identity.is_null() || expected_old.is_null() || new_text.is_null()
    {
        return err_reason("null argument");
    }
    // SAFETY: Caller guarantees all pointers are NUL-terminated.
    let path_b = unsafe { CStr::from_ptr(path.cast()) }.to_bytes();
    let identity_b = unsafe { CStr::from_ptr(expected_identity.cast()) }.to_bytes();
    let expected_b = unsafe { CStr::from_ptr(expected_old.cast()) }.to_bytes();
    let new_b = unsafe { CStr::from_ptr(new_text.cast()) }.to_bytes();
    if path_b.is_empty() {
        return err_reason("empty path");
    }
    let Some((exp_dev, exp_ino, exp_mode)) = parse_identity(identity_b) else {
        return err_reason("malformed identity token");
    };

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
    let orig_mode = st.st_mode & 0o7777;
    if orig_mode & 0o222 == 0 {
        return err_reason("read-only file");
    }
    if (st.st_mode & 0o7000) != 0 {
        return err_reason("refusing to replace setuid/setgid/sticky file");
    }
    let orig_dev = st.st_dev;
    let orig_ino = st.st_ino;
    let orig_uid = st.st_uid;
    let orig_gid = st.st_gid;

    // Writability probe. `O_RDWR | O_NOFOLLOW` rejects `0o444` for non-root;
    // `geteuid() == 0` plus the earlier mode check covers root. The fd
    // doubles as the handle we re-use for the pre-rename verification, so
    // nothing can swap `base` out from under us after this point.
    // SAFETY: both arguments valid.
    let verify_fd = unsafe {
        libc::openat(
            parent,
            base.as_ptr().cast(),
            libc::O_RDWR | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if verify_fd < 0 {
        let e = crate::errno::get();
        if e == libc::EACCES || e == libc::EROFS || e == libc::EPERM {
            return err_reason("read-only file");
        }
        return err_tag(e);
    }
    let vg = RawFdGuard(verify_fd);
    // Refuse any file with an ACL beyond the basic owner/group/other
    // triple: `fchmod` would silently drop entries, leaving the rewritten
    // file more permissive or less restricted than the original.
    if has_extended_acl(vg.0) {
        return err_reason("refusing to replace file with extended ACL");
    }

    // Create a 0o700 private staging directory next to the source so the
    // replacement content is never readable by other users on the system,
    // even transiently.
    let (stage_dir, stage_dir_name) = match create_stage_dir(parent) {
        Ok(v) => v,
        Err(e) => return err_tag(e),
    };
    let stage_dir_fd = stage_dir.0;

    // Create the output file inside the staging directory as `out`.
    let out_name: &[u8] = b"out\0";
    // SAFETY: `stage_dir_fd` is a valid dir fd; `out_name` is NUL-terminated.
    let tmp_fd = unsafe {
        libc::openat(
            stage_dir_fd,
            out_name.as_ptr().cast(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600 as libc::c_uint,
        )
    };
    if tmp_fd < 0 {
        let e = crate::errno::get();
        return abort_with(parent, stage_dir_fd, &stage_dir_name, out_name, e);
    }
    let tmp_guard = RawFdGuard(tmp_fd);

    if let Err(e) = write_all_chunked(tmp_guard.0, new_b) {
        drop(tmp_guard);
        return abort_with(parent, stage_dir_fd, &stage_dir_name, out_name, e);
    }
    // Propagate the original ownership — the staging file is created as
    // the effective uid/gid; if the source belongs to someone else we
    // `fchown` here (root only; unprivileged users would get `EPERM`).
    // SAFETY: zero-init stat buffer is valid.
    let mut tmp_st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `tmp_guard.0` is open and `tmp_st` is writable.
    if unsafe { libc::fstat(tmp_guard.0, &mut tmp_st) } != 0 {
        let e = crate::errno::get();
        drop(tmp_guard);
        return abort_with(parent, stage_dir_fd, &stage_dir_name, out_name, e);
    }
    if tmp_st.st_uid != orig_uid || tmp_st.st_gid != orig_gid {
        // SAFETY: `tmp_guard.0` is open.
        if unsafe { libc::fchown(tmp_guard.0, orig_uid, orig_gid) } != 0 {
            let e = crate::errno::get();
            drop(tmp_guard);
            return abort_with(parent, stage_dir_fd, &stage_dir_name, out_name, e);
        }
        // Re-stat to confirm `fchown` stuck.
        // SAFETY: as above.
        if unsafe { libc::fstat(tmp_guard.0, &mut tmp_st) } != 0 {
            let e = crate::errno::get();
            drop(tmp_guard);
            return abort_with(parent, stage_dir_fd, &stage_dir_name, out_name, e);
        }
        if tmp_st.st_uid != orig_uid || tmp_st.st_gid != orig_gid {
            drop(tmp_guard);
            return abort_with_reason(
                parent,
                stage_dir_fd,
                &stage_dir_name,
                out_name,
                "could not restore owner/group",
            );
        }
    }
    // SAFETY: `tmp_guard.0` is open.
    if unsafe { libc::fchmod(tmp_guard.0, orig_mode & 0o777) } != 0 {
        let e = crate::errno::get();
        drop(tmp_guard);
        return abort_with(parent, stage_dir_fd, &stage_dir_name, out_name, e);
    }
    // SAFETY: as above.
    if unsafe { libc::fstat(tmp_guard.0, &mut tmp_st) } != 0 {
        let e = crate::errno::get();
        drop(tmp_guard);
        return abort_with(parent, stage_dir_fd, &stage_dir_name, out_name, e);
    }
    if (tmp_st.st_mode & 0o777) != (orig_mode & 0o777)
        || (tmp_st.st_mode & libc::S_IFMT) != libc::S_IFREG
        || tmp_st.st_nlink != 1
    {
        drop(tmp_guard);
        return abort_with_reason(
            parent,
            stage_dir_fd,
            &stage_dir_name,
            out_name,
            "staging file lost its mode",
        );
    }
    // SAFETY: `into_raw` transfers ownership.
    if unsafe { libc::close(tmp_guard.into_raw()) } != 0 {
        let e = crate::errno::get();
        return abort_with(parent, stage_dir_fd, &stage_dir_name, out_name, e);
    }

    // Pre-rename verification: through the fd we held across the probe,
    // confirm `(dev, ino, mode)` match the identity we snapshotted and the
    // bytes still equal `expected_old`. `fstatat(parent, base,
    // AT_SYMLINK_NOFOLLOW)` on top confirms the directory entry currently
    // resolves to the same inode — catching a concurrent unlink/relink.
    // SAFETY: zero-init stat buffer is valid.
    let mut vst: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `vg.0` is open and `vst` is writable.
    if unsafe { libc::fstat(vg.0, &mut vst) } != 0 {
        let e = crate::errno::get();
        return abort_with(parent, stage_dir_fd, &stage_dir_name, out_name, e);
    }
    if (vst.st_dev as u64) != exp_dev
        || (vst.st_ino as u64) != exp_ino
        || ((vst.st_mode & 0o7777) as u32) != exp_mode
        || (vst.st_mode & libc::S_IFMT) != libc::S_IFREG
        || vst.st_nlink != 1
        || vst.st_dev != orig_dev
        || vst.st_ino != orig_ino
    {
        return abort_with_reason(
            parent,
            stage_dir_fd,
            &stage_dir_name,
            out_name,
            "file changed on disk during formatting",
        );
    }
    let cur_bytes = match read_all(vg.0) {
        Ok(b) => b,
        Err(e) => return abort_with(parent, stage_dir_fd, &stage_dir_name, out_name, e),
    };
    if cur_bytes != expected_b {
        return abort_with_reason(
            parent,
            stage_dir_fd,
            &stage_dir_name,
            out_name,
            "file changed on disk during formatting",
        );
    }
    // Directory-entry re-check: the fd pins the inode, but the entry
    // itself could have been unlinked or pointed at a different inode.
    let dir_st = match fstatat_nofollow(parent, &base) {
        Ok(s) => s,
        Err(e) => return abort_with(parent, stage_dir_fd, &stage_dir_name, out_name, e),
    };
    if dir_st.st_dev != orig_dev
        || dir_st.st_ino != orig_ino
        || (dir_st.st_mode & 0o7777) != orig_mode
        || dir_st.st_nlink != 1
    {
        return abort_with_reason(
            parent,
            stage_dir_fd,
            &stage_dir_name,
            out_name,
            "file changed on disk during formatting",
        );
    }

    // Publish by renaming `<stage_dir>/out -> <parent>/<base>`.
    // SAFETY: all four arguments are valid.
    if unsafe {
        libc::renameat(
            stage_dir_fd,
            out_name.as_ptr().cast(),
            parent,
            base.as_ptr().cast(),
        )
    } != 0
    {
        let e = crate::errno::get();
        return abort_with(parent, stage_dir_fd, &stage_dir_name, out_name, e);
    }
    // The `out` entry no longer exists; take down the staging directory.
    // SAFETY: parent + stage_dir_name valid.
    if unsafe { libc::unlinkat(parent, stage_dir_name.as_ptr().cast(), libc::AT_REMOVEDIR) } != 0 {
        let e = crate::errno::get();
        let cr = IoErrKind::from_errno(e).reason();
        return alloc_c_str(format!("E:{e}:{cr}").as_bytes());
    }
    drop(vg);
    drop(stage_dir);
    alloc_c_str(b"")
}
