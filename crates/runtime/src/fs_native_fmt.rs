//! Native primitives behind the `typhoon fmt` subcommand (RFC-0017 §4.8), and
//! two for the language server that go the same way.
//!
//! Symbols use the `typhoon_fmt_*` prefix (`typhoon_lsp_*` for the language
//! server) rather than the usual `ty_*` since user-level `extern` blocks are
//! the only client; `ty_*` is reserved for the compiler/runtime's own bridge.
//!
//! Each primitive walks the path a component at a time with
//! `O_PATH | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC` on Linux and
//! `O_SEARCH | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC` on macOS, so no
//! intermediate symbolic link is resolved and a `+--x` (search-only)
//! ancestor directory does not need an `O_RDONLY` capability we cannot
//! obtain. Per-component errors (`EACCES`, `ENOENT`, `ENOTDIR`) surface
//! verbatim, and results come back as a GC-managed NUL-terminated c_str
//! for [`ty_ffi_c_to_str`] to decode on the Typhoon side. The tagged
//! grammar keeps the formatter from having to translate `errno` itself
//! and never collapses an unknown failure into a "False" verdict.
//!
//! * `typhoon_fmt_inspect_path`: `"F:<dev>:<ino>"` / `"D:<dev>:<ino>"` /
//!   `"L:"` / `"O:"` / `"E:<errno>:<reason>"`.
//! * `typhoon_fmt_list_dir_nofollow`: `"OK D <dev> <ino>\n"` (the identity
//!   of the directory we actually opened, so the caller can refuse a
//!   mid-flight parent-symlink flip even when the `O_NOFOLLOW` walk
//!   succeeded on every component) followed by one
//!   `"<kind> <dev> <ino> <byte_len>:<name>\n"` per entry, sorted by name.
//!   `<kind>` is `F` for a regular file, `D` for a directory, `L` for a
//!   symbolic link, which is never followed, and `O` for anything else. Names
//!   and kinds come from one directory fd, opened once, so they stay those of
//!   that directory when something else takes its path meanwhile.
//!   The payload is strictly UTF-8; a `d_name` that is not UTF-8 fails
//!   the whole call with `"E:invalid UTF-8 in directory entry"`.
//! * `typhoon_fmt_read_nofollow`: `"OK:<dev>:<ino>:<mode>\n<contents>"` or
//!   `"E:<reason>"`. The header carries the identity triple the caller
//!   must hand back to `replace_file` so the final rename refuses to
//!   publish on top of a mid-flight swap.
//! * `typhoon_fmt_replace_file`: `""` on success, `"E:<reason>"` on a
//!   failure that leaves the source bytes intact. The primitive
//!   creates a single staging regular file next to the source via one
//!   `openat(O_RDWR | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC,
//!   0o600)` call, propagates the original `(uid, gid, mode)`,
//!   refuses either the source *or* the fresh staging entry when
//!   either carries a non-trivial extended ACL, and re-reads full
//!   `(dev, ino, mode, size, uid, gid, mtime-ns, ctime-ns, nlink==1)`
//!   metadata before and after the read-back against the pinned
//!   write fd, backed by a fresh `fstatat` on the directory entry.
//!   `fstatat`+`renameat` is a best-effort detection, not a CAS: a
//!   concurrent racer may still slip between the final verification
//!   and the rename, which this guard cannot prevent.
//! * `typhoon_lsp_probe_write`: `"W:<dev>:<ino>"` / `"R:"` / `"L:"` / `"N:"` /
//!   `"E:<reason>"`, see there.
//! * `typhoon_lsp_read_at_most`: what `typhoon_fmt_read_nofollow` replies, or
//!   `"B:"` for a file that is too long.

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
    crate::c_str_reply::alloc_c_str(&[bytes])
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

/// Opens every `/`-separated component of `path` with a search-only flag
/// set so a `+--x` ancestor (search but no read) still lets the walker
/// descend: Linux's `O_PATH | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC`,
/// macOS's `O_SEARCH | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC` (with
/// `O_SEARCH == O_EXEC | O_DIRECTORY` in `libc 0.2.189`). `.` and `..`
/// resolve through `openat` without touching any symbolic link, so an
/// intermediate link always surfaces as `ELOOP` instead of being
/// followed. Callers that need to `fdopendir` or `readdir` the final
/// directory use [`promote_to_rdonly`]; for a single `fstat` /
/// `openat(child)` the search-only fd is enough.
fn walk_dir_nofollow(path: &[u8]) -> Result<RawFdGuard, libc::c_int> {
    use libc::{O_CLOEXEC, O_DIRECTORY, O_NOFOLLOW};
    #[cfg(target_os = "linux")]
    let component_flags = libc::O_PATH | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC;
    #[cfg(target_os = "macos")]
    let component_flags = libc::O_SEARCH | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC;
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let component_flags = libc::O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC;
    let abs = !path.is_empty() && path[0] == b'/';
    let start_name = if abs { c"/" } else { c"." };
    // SAFETY: `start_name` is a static NUL-terminated byte string.
    let fd = unsafe { libc::open(start_name.as_ptr(), component_flags) };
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
        let nfd = unsafe { libc::openat(cur.0, cname.as_ptr().cast(), component_flags) };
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

/// Promotes a search-only directory fd (`O_PATH` on Linux, `O_SEARCH` on
/// macOS) to a fully readable one, by reopening via
/// `openat(fd, ".", O_RDONLY | O_DIRECTORY | O_CLOEXEC)`. Only called
/// immediately before `fdopendir` / `readdir`; one-off `fstat` /
/// `openat(child, ...)` work directly against the search-only fd.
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

/// `typhoon_fmt_inspect_path(path: c_str) -> c_str`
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

/// `typhoon_fmt_list_dir_nofollow(path: c_str) -> c_str`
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
    replace::fire("after_open_list_dir");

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
            libc::S_IFLNK => "L",
            libc::S_IFREG => "F",
            libc::S_IFDIR => "D",
            _ => "O",
        };
        entries.push((name_bytes, tag, st.st_dev as u64, st.st_ino as u64));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    // Capture the identity of the directory we actually opened, so the
    // caller can confirm the `(dev, ino)` it recorded at inspect time is
    // still the same inode we are listing — a parent symlink flip would
    // have resolved differently here even though the `O_NOFOLLOW` walk
    // succeeded on every component.
    let dir_st = match fstat_dir(dirfd) {
        Ok(s) => s,
        Err(e) => return err_tag(e),
    };
    alloc_c_str(&listing(&dir_st, &entries))
}

/// The reply for the directory `dir` with `entries`: name, kind, device, inode.
fn listing(dir: &libc::stat, entries: &[(Vec<u8>, &str, u64, u64)]) -> Vec<u8> {
    let head = format!("OK D {} {}\n", dir.st_dev as u64, dir.st_ino as u64);
    let mut out: Vec<u8> = head.into_bytes();
    for (name, tag, dev, ino) in entries {
        if name.contains(&0) {
            continue;
        }
        let header = format!("{tag} {dev} {ino} {}:", name.len());
        out.extend_from_slice(header.as_bytes());
        out.extend_from_slice(name);
        out.push(b'\n');
    }
    out
}

/// `fstat` against an open fd.
fn fstat_dir(fd: libc::c_int) -> Result<libc::stat, libc::c_int> {
    // SAFETY: zero-init stat buffer is valid.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `fd` is an open fd; `st` is writable.
    if unsafe { libc::fstat(fd, &mut st) } != 0 {
        return Err(crate::errno::get());
    }
    Ok(st)
}

/// Reads an entire open fd until EOF, retrying on `EINTR`. When
/// `after_first_chunk` is non-empty, it fires `fmt_prims::replace::fire`
/// exactly once — after the first non-empty `read(2)` has returned —
/// so tests can race a mutation into the exact window between the
/// pre-read `fstat` and the subsequent chunks.
pub(super) fn read_all_with_hook(
    fd: libc::c_int,
    after_first_chunk: &'static str,
) -> Result<Vec<u8>, libc::c_int> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let mut fired = false;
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
        if !fired && !after_first_chunk.is_empty() {
            fired = true;
            replace::fire(after_first_chunk);
        }
    }
}

/// Alias for the public-use path (`read_nofollow` doesn't need hooks).
fn read_all(fd: libc::c_int) -> Result<Vec<u8>, libc::c_int> {
    read_all_with_hook(fd, "")
}

/// Reads `fd` until EOF, but `most` bytes at most, and asks for no byte more than that:
/// the file offset stays where the last of them ends. In between a test may change the file.
pub(super) fn read_capped(fd: libc::c_int, most: usize) -> Result<Vec<u8>, libc::c_int> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    while buf.len() < most {
        let step = tmp.len().min(most - buf.len());
        // SAFETY: `fd` is open and `tmp` has `step` writable bytes.
        let n = unsafe { libc::read(fd, tmp.as_mut_ptr().cast(), step) };
        if n < 0 {
            let e = crate::errno::get();
            if e == libc::EINTR {
                continue;
            }
            return Err(e);
        }
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n as usize]);
        replace::fire("after_capped_chunk");
    }
    Ok(buf)
}

/// Opens the regular file at `path` for reading, with no symbolic link followed, or returns
/// the reply that says why not.
///
/// # Safety
///
/// `path` must be NUL-terminated or null.
unsafe fn open_to_read(path: *const u8) -> Result<(RawFdGuard, libc::stat), *const u8> {
    if path.is_null() {
        return Err(err_reason("empty path"));
    }
    // SAFETY: Caller guarantees `path` is NUL-terminated.
    let bytes = unsafe { CStr::from_ptr(path.cast()) }.to_bytes();
    if bytes.is_empty() {
        return Err(err_reason("empty path"));
    }
    let (parent_fd, base) = match open_parent_and_base(bytes) {
        Ok(p) => p,
        Err(libc::ELOOP) => return Err(err_reason("symlink")),
        Err(errno) => return Err(err_tag(errno)),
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
            return Err(err_reason("symlink"));
        }
        return Err(err_tag(e));
    }
    let fd_guard = RawFdGuard(fd);
    let st = fstat_dir(fd_guard.0).map_err(err_tag)?;
    if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
        return Err(err_reason("not a regular file"));
    }
    // `O_NONBLOCK` is only needed for the `open` race; clear it now so
    // short reads from an ordinary file don't surface as `EAGAIN`.
    // SAFETY: `fd_guard.0` is an open fd we own.
    let fl = unsafe { libc::fcntl(fd_guard.0, libc::F_GETFL) };
    if fl >= 0 {
        // SAFETY: as above.
        let _ = unsafe { libc::fcntl(fd_guard.0, libc::F_SETFL, fl & !libc::O_NONBLOCK) };
    }
    Ok((fd_guard, st))
}

/// The reply for the file `st` with all of its text in `buf`:
/// `"OK:<dev>:<ino>:<mode>\n<contents>"`, or why that is no text.
fn text_reply(st: &libc::stat, buf: &[u8]) -> *const u8 {
    if buf.contains(&0) {
        return err_reason("contains NUL");
    }
    if std::str::from_utf8(buf).is_err() {
        return err_reason("invalid UTF-8");
    }
    let dev = st.st_dev as u64;
    let ino = st.st_ino as u64;
    let mode = st.st_mode & 0o7777;
    let header = format!("OK:{dev}:{ino}:{mode}\n");
    let mut out = Vec::with_capacity(header.len() + buf.len());
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(buf);
    alloc_c_str(&out)
}

/// `typhoon_fmt_read_nofollow(path: c_str) -> c_str` — returns the file identity
/// (so `replace_file` can require it match on the final verification) and
/// then the file content: `"OK:<dev>:<ino>:<mode>\n<contents>"`.
///
/// # Safety
///
/// `path` must be NUL-terminated or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn typhoon_fmt_read_nofollow(path: *const u8) -> *const u8 {
    ty_rt_flush_stdout();
    // SAFETY: the caller guarantees the same about `path`.
    let (fd, st) = match unsafe { open_to_read(path) } {
        Ok(opened) => opened,
        Err(reply) => return reply,
    };
    match read_all(fd.0) {
        Ok(buf) => text_reply(&st, &buf),
        Err(e) => err_tag(e),
    }
}

/// `typhoon_fmt_read_nofollow` for a file of at most `limit` bytes. Of a longer one it reads
/// one byte more than that, whatever its size is said to be, and replies `"B:"`, also when
/// there is a NUL in it or no UTF-8. A negative `limit` is an error, and nothing is opened.
///
/// # Safety
///
/// `path` must be NUL-terminated or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn typhoon_lsp_read_at_most(
    path: *const u8,
    limit: libc::c_int,
) -> *const u8 {
    let most = match usize::try_from(limit) {
        Ok(limit) => limit.checked_add(1),
        Err(_) => None,
    };
    let Some(most) = most else {
        return err_reason("the limit is out of range");
    };
    // SAFETY: the caller guarantees the same about `path`.
    let (fd, st) = match unsafe { open_to_read(path) } {
        Ok(opened) => opened,
        Err(reply) => return reply,
    };
    match read_capped(fd.0, most) {
        // The last character may be cut, so what is in it says nothing.
        Ok(buf) if buf.len() == most => alloc_c_str(b"B:"),
        Ok(buf) => text_reply(&st, &buf),
        Err(e) => err_tag(e),
    }
}

/// What [`typhoon_lsp_probe_write`] replies to an `errno`.
fn probe_error(errno: libc::c_int) -> *const u8 {
    match errno {
        libc::ELOOP => alloc_c_str(b"L:"),
        libc::ENOENT => alloc_c_str(b"N:"),
        libc::EACCES | libc::EPERM | libc::EROFS => alloc_c_str(b"R:"),
        _ => err_tag(errno),
    }
}

/// Whether this process could write to the regular file at `path`, and which one it is:
/// `"W:<dev>:<ino>"`, or `"R:"` if it could not; `"L:"` if a symbolic link is in the way,
/// `"N:"` if there is nothing, or `"E:<errno>:<reason>"`, without the number for something
/// that is no regular file. Nothing is written.
///
/// # Safety
///
/// `path` must be NUL-terminated or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn typhoon_lsp_probe_write(path: *const u8) -> *const u8 {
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
        Err(errno) => return probe_error(errno),
    };
    let seen = match fstatat_nofollow(parent_fd.0, &base) {
        Ok(s) => s,
        Err(errno) => return probe_error(errno),
    };
    match seen.st_mode & libc::S_IFMT {
        libc::S_IFREG => {}
        libc::S_IFLNK => return alloc_c_str(b"L:"),
        _ => return err_reason("not a regular file"),
    }
    replace::fire("after_stat_probe");
    // Asking for the permission alone would be another question: `faccessat` cannot be
    // asked about a file that is open already. Without `O_CREAT` and `O_TRUNC` the file
    // stays as it is, and `O_NONBLOCK` is for a pipe that has taken its place meanwhile.
    // SAFETY: `parent_fd.0` is an open directory fd and `base` is NUL-terminated.
    let fd = unsafe {
        libc::openat(
            parent_fd.0,
            base.as_ptr().cast(),
            libc::O_WRONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return probe_error(crate::errno::get());
    }
    let fd_guard = RawFdGuard(fd);
    let st = match fstat_dir(fd_guard.0) {
        Ok(s) => s,
        Err(errno) => return err_tag(errno),
    };
    let (dev, ino) = (st.st_dev as u64, st.st_ino as u64);
    let is_same = (dev, ino) == (seen.st_dev as u64, seen.st_ino as u64);
    if (st.st_mode & libc::S_IFMT) != libc::S_IFREG || !is_same {
        return err_reason("the file has just been replaced");
    }
    alloc_c_str(format!("W:{dev}:{ino}").as_bytes())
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

#[path = "fs_native_fmt_replace.rs"]
mod replace;
