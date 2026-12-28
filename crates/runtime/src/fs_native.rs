//! Native-only driver filesystem primitives (`std.fs`, RFC-0017 §4.8 #1–#5).
//!
//! Compiled strictly outside `wasm32` so `typhoon_rt.wasm` adds zero bytes and
//! keeps its export table and function bodies byte-identical. Every entry point
//! flushes pending stdout before touching the filesystem (`RFC-0010` §4.2 #8),
//! rejects empty or NUL-containing paths via [`is_valid_fs_path`], and calls
//! `libc` directly on Unix to keep staticlib size minimal.

use std::ffi::CStr;

use crate::fs::is_valid_fs_path;
use crate::io::{IoErrKind, TyIoError, io_error_with_verb, succeed};
use crate::str_build::str_from_utf8;
use crate::{str_bytes, ty_rt_flush_stdout};

// RFC-0017 §4.7 #4: `IoError.not_found()` lowers inline as `TyIoError.kind == 1`
// at byte offset 0 on both LLVM and WebAssembly.
const _: () = assert!(std::mem::offset_of!(TyIoError, kind) == 0);
const _: () = assert!(IoErrKind::NotFound as i64 == 1);

/// Appends a terminating NUL byte to a byte slice without interior NULs.
fn to_c_path(path: &[u8]) -> Vec<u8> {
    let mut c_path = Vec::with_capacity(path.len() + 1);
    c_path.extend_from_slice(path);
    c_path.push(0);
    c_path
}

/// Strips trailing `'/'` bytes while preserving `"/"` when `path` consists
/// solely of `'/'` bytes.
pub(crate) fn strip_trailing_slashes_keep_root(path: &[u8]) -> &[u8] {
    let mut end = path.len();
    while end > 1 && path[end - 1] == b'/' {
        end -= 1;
    }
    &path[..end]
}

/// Strips all trailing `'/'` bytes (producing an empty slice for `"/"` / `"///"`).
pub(crate) fn strip_all_trailing_slashes(path: &[u8]) -> &[u8] {
    let mut end = path.len();
    while end > 0 && path[end - 1] == b'/' {
        end -= 1;
    }
    &path[..end]
}

// ---------------------------------------------------------------------------
// RAII POSIX guards
// ---------------------------------------------------------------------------

/// Owned POSIX file descriptor closed on drop unless transferred via `into_raw`.
#[cfg(unix)]
struct RawFdGuard(libc::c_int);

#[cfg(unix)]
impl RawFdGuard {
    fn into_raw(mut self) -> libc::c_int {
        let fd = self.0;
        self.0 = -1;
        fd
    }
}

#[cfg(unix)]
impl Drop for RawFdGuard {
    fn drop(&mut self) {
        if self.0 >= 0 {
            // SAFETY: `self.0` is an open file descriptor owned exclusively by this guard.
            unsafe { libc::close(self.0) };
        }
    }
}

/// Owned `DIR*` stream closed via `closedir` on drop.
#[cfg(unix)]
struct DirGuard(*mut libc::DIR);

#[cfg(unix)]
impl Drop for DirGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is an open `DIR*` returned by `fdopendir` and owned here.
            unsafe { libc::closedir(self.0) };
        }
    }
}

// ---------------------------------------------------------------------------
// std.fs.create_dir_all (RFC-0017 §4.8 #1)
// ---------------------------------------------------------------------------

#[cfg(unix)]
fn mkdir_retry_eintr(path: &[u8]) -> Result<(), libc::c_int> {
    let c_path = to_c_path(path);
    loop {
        // SAFETY: `c_path` is NUL-terminated with no interior NULs.
        if unsafe { libc::mkdir(c_path.as_ptr().cast(), 0o777) } == 0 {
            return Ok(());
        }
        let errno = crate::errno::get();
        if errno != libc::EINTR {
            return Err(errno);
        }
    }
}

#[cfg(unix)]
fn stat_is_dir(path: &[u8]) -> bool {
    let c_path = to_c_path(path);
    // SAFETY: An all-zero bit pattern is a valid representation for `libc::stat`.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `c_path` is NUL-terminated with no interior NULs and `st` is writable.
    if unsafe { libc::stat(c_path.as_ptr().cast(), &mut st) } != 0 {
        return false;
    }
    (st.st_mode & libc::S_IFMT) == libc::S_IFDIR
}

/// Computes the parent slice of `path` for iterative `create_dir_all`, or `None`
/// if `path` has no further creatable parent.
pub(crate) fn create_dir_parent(path: &[u8]) -> Option<&[u8]> {
    let idx = path.iter().rposition(|&b| b == b'/')?;
    let raw = if idx == 0 { b"/" } else { &path[..idx] };
    let parent = strip_trailing_slashes_keep_root(raw);
    if parent.is_empty() || parent == b"/" || parent == b"." || parent == path {
        return None;
    }
    Some(parent)
}

#[cfg(unix)]
fn create_dir_all_unix(path: &[u8]) -> Result<(), IoErrKind> {
    let norm = strip_trailing_slashes_keep_root(path);
    if norm == b"/" || norm == b"." {
        return Ok(());
    }
    let mut stack: Vec<(&[u8], bool)> = vec![(norm, false)];
    while let Some((p, retried)) = stack.pop() {
        if p == b"/" || p == b"." {
            continue;
        }
        match mkdir_retry_eintr(p) {
            Ok(()) => continue,
            Err(errno) => {
                if errno == libc::ENOENT
                    && !retried
                    && let Some(parent) = create_dir_parent(p)
                {
                    stack.push((p, true));
                    stack.push((parent, false));
                    continue;
                }
                if stat_is_dir(p) {
                    continue;
                }
                return Err(IoErrKind::from_errno(errno));
            }
        }
    }
    Ok(())
}

/// `std.fs.create_dir_all(path: str) -> Result<None, io.IoError>` (RFC-0017 §4.8 #1).
///
/// # Safety
///
/// `path` must point at a well-formed `str` header.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_fs_create_dir_all(path: *const u8) -> *mut TyIoError {
    ty_rt_flush_stdout();
    // SAFETY: Caller guarantees `path` is a well-formed `str` value.
    let path_bytes = unsafe { str_bytes(path) };
    if !is_valid_fs_path(path_bytes) {
        return io_error_with_verb("create_dir", IoErrKind::NotFound, path_bytes);
    }
    match create_dir_all_unix(path_bytes) {
        Ok(()) => std::ptr::null_mut(),
        Err(kind) => io_error_with_verb("create_dir", kind, path_bytes),
    }
}

// ---------------------------------------------------------------------------
// std.fs.remove_file (RFC-0017 §4.8 #2)
// ---------------------------------------------------------------------------

#[cfg(unix)]
fn remove_file_unix(path: &[u8]) -> Result<(), IoErrKind> {
    let c_path = to_c_path(path);
    // SAFETY: `c_path` is NUL-terminated with no interior NULs (`is_valid_fs_path`).
    if unsafe { libc::unlink(c_path.as_ptr().cast()) } == 0 {
        return Ok(());
    }
    let errno = crate::errno::get();
    #[cfg(target_os = "macos")]
    if errno == libc::EPERM {
        // SAFETY: An all-zero bit pattern is a valid representation for `libc::stat`.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `c_path` is NUL-terminated and `st` is writable.
        if unsafe { libc::lstat(c_path.as_ptr().cast(), &mut st) } == 0
            && (st.st_mode & libc::S_IFMT) == libc::S_IFDIR
        {
            return Err(IoErrKind::IsADirectory);
        }
    }
    Err(IoErrKind::from_errno(errno))
}

/// `std.fs.remove_file(path: str) -> Result<None, io.IoError>` (RFC-0017 §4.8 #2).
///
/// # Safety
///
/// `path` must point at a well-formed `str` header.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_fs_remove_file(path: *const u8) -> *mut TyIoError {
    ty_rt_flush_stdout();
    // SAFETY: Caller guarantees `path` is a well-formed `str` value.
    let path_bytes = unsafe { str_bytes(path) };
    if !is_valid_fs_path(path_bytes) {
        return io_error_with_verb("remove", IoErrKind::NotFound, path_bytes);
    }
    match remove_file_unix(path_bytes) {
        Ok(()) => std::ptr::null_mut(),
        Err(kind) => io_error_with_verb("remove", kind, path_bytes),
    }
}

// ---------------------------------------------------------------------------
// std.fs.remove_dir_all (RFC-0017 §4.8 #3)
// ---------------------------------------------------------------------------

/// Normalized target parts validated by [`parse_remove_dir_target`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RemoveDirTarget<'a> {
    pub(crate) normalized: &'a [u8],
    pub(crate) parent: &'a [u8],
    pub(crate) base: &'a [u8],
}

/// Pure normalization and root/dot guard for `fs.remove_dir_all` (RFC-0017 §4.8 #3).
///
/// Strips all trailing `'/'` before any syscall and rejects empty/NUL paths
/// (`NotFound`) as well as root (`"/"`, `"///"`) and `"."`/`".."` final
/// components (`Other`).
pub(crate) fn parse_remove_dir_target(path: &[u8]) -> Result<RemoveDirTarget<'_>, IoErrKind> {
    if !is_valid_fs_path(path) {
        return Err(IoErrKind::NotFound);
    }
    let p = strip_all_trailing_slashes(path);
    if p.is_empty() {
        return Err(IoErrKind::Other);
    }
    let (parent, base) = match p.iter().rposition(|&b| b == b'/') {
        None => (b"." as &[u8], p),
        Some(0) => (b"/" as &[u8], &p[1..]),
        Some(idx) => (strip_trailing_slashes_keep_root(&p[..idx]), &p[idx + 1..]),
    };
    if base == b"." || base == b".." {
        return Err(IoErrKind::Other);
    }
    Ok(RemoveDirTarget {
        normalized: p,
        parent,
        base,
    })
}

#[cfg(unix)]
struct DirFrame {
    dirp: DirGuard,
    dirfd: libc::c_int,
    parent_fd: libc::c_int,
    name_in_parent: Vec<u8>,
    made_progress: bool,
}

#[cfg(unix)]
fn open_dir_fd_retry(c_path: &[u8], flags: libc::c_int) -> Result<RawFdGuard, libc::c_int> {
    loop {
        // SAFETY: `c_path` is NUL-terminated with no interior NULs.
        let fd = unsafe { libc::open(c_path.as_ptr().cast(), flags) };
        if fd >= 0 {
            return Ok(RawFdGuard(fd));
        }
        let errno = crate::errno::get();
        if errno != libc::EINTR {
            return Err(errno);
        }
    }
}

#[cfg(unix)]
fn open_parent_for_remove(
    target: RemoveDirTarget<'_>,
) -> Result<(Option<RawFdGuard>, libc::c_int, Vec<u8>), IoErrKind> {
    let c_parent = to_c_path(target.parent);
    #[cfg(target_os = "linux")]
    let flags = libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC;
    #[cfg(not(target_os = "linux"))]
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC;

    match open_dir_fd_retry(&c_parent, flags) {
        Ok(guard) => {
            let pfd = guard.0;
            Ok((Some(guard), pfd, to_c_path(target.base)))
        }
        // A `-wx` (write+search only) parent returns `EACCES` on `O_RDONLY`
        // (macOS); fall back to `AT_FDCWD` with the trailing-slash-stripped
        // path `target.normalized`.
        Err(errno) if errno == libc::EACCES => {
            Ok((None, libc::AT_FDCWD, to_c_path(target.normalized)))
        }
        Err(errno) => Err(IoErrKind::from_errno(errno)),
    }
}

#[cfg(unix)]
fn fstatat_nofollow(dirfd: libc::c_int, c_name: &[u8]) -> Result<libc::stat, libc::c_int> {
    // SAFETY: An all-zero bit pattern is a valid representation for `libc::stat`.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `dirfd` is `AT_FDCWD` or an open directory fd, `c_name` is
    // NUL-terminated, and `st` is writable.
    if unsafe {
        libc::fstatat(
            dirfd,
            c_name.as_ptr().cast(),
            &mut st,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } == 0
    {
        Ok(st)
    } else {
        Err(crate::errno::get())
    }
}

#[cfg(unix)]
fn unlinkat_raw(dirfd: libc::c_int, c_name: &[u8], flags: libc::c_int) -> Result<(), libc::c_int> {
    // SAFETY: `dirfd` is `AT_FDCWD` or an open directory fd and `c_name` is NUL-terminated.
    if unsafe { libc::unlinkat(dirfd, c_name.as_ptr().cast(), flags) } == 0 {
        Ok(())
    } else {
        Err(crate::errno::get())
    }
}

#[cfg(unix)]
fn open_dir_frame(
    parent_fd: libc::c_int,
    name_in_parent: Vec<u8>,
) -> Result<DirFrame, libc::c_int> {
    let fd = loop {
        // SAFETY: `parent_fd` is `AT_FDCWD` or an open directory fd, and
        // `name_in_parent` is NUL-terminated with no interior NULs.
        let fd = unsafe {
            libc::openat(
                parent_fd,
                name_in_parent.as_ptr().cast(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd >= 0 {
            break fd;
        }
        let errno = crate::errno::get();
        if errno != libc::EINTR {
            return Err(errno);
        }
    };
    let fd_guard = RawFdGuard(fd);
    // SAFETY: `fd` is an open directory fd; `fdopendir` takes ownership only on success.
    let dirp = unsafe { libc::fdopendir(fd) };
    if dirp.is_null() {
        let errno = crate::errno::get();
        drop(fd_guard);
        return Err(errno);
    }
    let _ = fd_guard.into_raw();
    let dir_guard = DirGuard(dirp);
    // SAFETY: `dir_guard.0` is an open `DIR*`.
    let dirfd = unsafe { libc::dirfd(dir_guard.0) };
    Ok(DirFrame {
        dirp: dir_guard,
        dirfd,
        parent_fd,
        name_in_parent,
        made_progress: false,
    })
}

#[cfg(unix)]
fn next_dir_entry(dirp: *mut libc::DIR) -> Result<Option<Vec<u8>>, IoErrKind> {
    loop {
        crate::errno::set(0);
        // SAFETY: `dirp` is a valid open `DIR*`.
        let entry = unsafe { libc::readdir(dirp) };
        if entry.is_null() {
            let errno = crate::errno::get();
            return if errno == 0 {
                Ok(None)
            } else {
                Err(IoErrKind::from_errno(errno))
            };
        }
        // SAFETY: `entry` is non-null and `d_name` is a NUL-terminated C string
        // valid until the next `readdir` or `closedir` call.
        let raw = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) }.to_bytes();
        if raw == b"." || raw == b".." {
            continue;
        }
        return Ok(Some(to_c_path(raw)));
    }
}

#[cfg(unix)]
fn map_child_open_errno(errno: libc::c_int) -> IoErrKind {
    // A child directory swapped to a non-directory or symlink mid-traversal
    // must not misreport top-level `NotFound` while leaving a partial tree.
    if errno == libc::ENOTDIR || errno == libc::ELOOP {
        IoErrKind::Other
    } else {
        IoErrKind::from_errno(errno)
    }
}

#[cfg(unix)]
fn remove_dir_tree_unix(pfd: libc::c_int, c_target: Vec<u8>) -> Result<(), IoErrKind> {
    let root = open_dir_frame(pfd, c_target).map_err(IoErrKind::from_errno)?;
    let mut stack = vec![root];
    while !stack.is_empty() {
        let is_child = stack.len() > 1;
        let Some(frame) = stack.last_mut() else {
            break;
        };
        if let Some(child_name) = next_dir_entry(frame.dirp.0)? {
            let dirfd = frame.dirfd;
            let st = match fstatat_nofollow(dirfd, &child_name) {
                Ok(st) => st,
                Err(libc::ENOENT) => continue,
                Err(errno) => return Err(IoErrKind::from_errno(errno)),
            };
            if (st.st_mode & libc::S_IFMT) == libc::S_IFDIR {
                match open_dir_frame(dirfd, child_name) {
                    Ok(child) => stack.push(child),
                    Err(libc::ENOENT) => {}
                    Err(errno) => return Err(map_child_open_errno(errno)),
                }
            } else {
                match unlinkat_raw(dirfd, &child_name, 0) {
                    Ok(()) => frame.made_progress = true,
                    Err(libc::ENOENT) => {}
                    Err(errno) => return Err(IoErrKind::from_errno(errno)),
                }
            }
            continue;
        }
        match unlinkat_raw(frame.parent_fd, &frame.name_in_parent, libc::AT_REMOVEDIR) {
            Ok(()) => {
                stack.pop();
                if let Some(parent) = stack.last_mut() {
                    parent.made_progress = true;
                }
            }
            Err(libc::ENOENT) if is_child => {
                stack.pop();
            }
            Err(errno)
                if (errno == libc::ENOTEMPTY || errno == libc::EEXIST) && frame.made_progress =>
            {
                frame.made_progress = false;
                // SAFETY: `frame.dirp.0` is an open `DIR*` kept alive until removal succeeds.
                unsafe { libc::rewinddir(frame.dirp.0) };
            }
            Err(errno) => return Err(IoErrKind::from_errno(errno)),
        }
    }
    Ok(())
}

#[cfg(unix)]
fn remove_dir_all_unix(path: &[u8]) -> Result<(), IoErrKind> {
    let target = parse_remove_dir_target(path)?;
    let (_pfd_guard, pfd, c_target) = open_parent_for_remove(target)?;
    let st = fstatat_nofollow(pfd, &c_target).map_err(IoErrKind::from_errno)?;
    match st.st_mode & libc::S_IFMT {
        libc::S_IFLNK => unlinkat_raw(pfd, &c_target, 0).map_err(IoErrKind::from_errno),
        libc::S_IFDIR => remove_dir_tree_unix(pfd, c_target),
        _ => Err(IoErrKind::Other),
    }
}

/// `std.fs.remove_dir_all(path: str) -> Result<None, io.IoError>` (RFC-0017 §4.8 #3).
///
/// # Safety
///
/// `path` must point at a well-formed `str` header.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_fs_remove_dir_all(path: *const u8) -> *mut TyIoError {
    ty_rt_flush_stdout();
    // SAFETY: Caller guarantees `path` is a well-formed `str` value.
    let path_bytes = unsafe { str_bytes(path) };
    match remove_dir_all_unix(path_bytes) {
        Ok(()) => std::ptr::null_mut(),
        Err(kind) => io_error_with_verb("remove_dir", kind, path_bytes),
    }
}

// ---------------------------------------------------------------------------
// std.fs.make_temp_dir (RFC-0017 §4.8 #4)
// ---------------------------------------------------------------------------

/// Validates a `make_temp_dir` prefix: may be empty, and must not contain `'/'`,
/// `'\0'`, or `".."`.
pub(crate) fn is_valid_temp_prefix(prefix: &[u8]) -> bool {
    !prefix.contains(&b'/') && !prefix.contains(&0) && !prefix.windows(2).any(|w| w == b"..")
}

/// Validates `prefix` and `raw_tmpdir` (before any syscall) and constructs
/// `(base_dir_bytes, nul_terminated_mkdtemp_template)`.
pub(crate) fn build_temp_dir_template(
    prefix: &[u8],
    raw_tmpdir: Option<&[u8]>,
) -> Result<(Vec<u8>, Vec<u8>), IoErrKind> {
    if !is_valid_temp_prefix(prefix) {
        return Err(IoErrKind::Other);
    }
    let base: &[u8] = match raw_tmpdir {
        None | Some(b"") => b"/tmp",
        Some(dir) => {
            if std::str::from_utf8(dir).is_err() {
                return Err(IoErrKind::InvalidUtf8);
            }
            strip_trailing_slashes_keep_root(dir)
        }
    };
    let mut template = Vec::with_capacity(base.len() + 1 + prefix.len() + 7);
    template.extend_from_slice(base);
    if base != b"/" {
        template.push(b'/');
    }
    template.extend_from_slice(prefix);
    template.extend_from_slice(b"XXXXXX\0");
    Ok((base.to_vec(), template))
}

/// `std.fs.make_temp_dir(prefix: str) -> Result<str, io.IoError>` (RFC-0017 §4.8 #4).
///
/// # Safety
///
/// `prefix` must point at a well-formed `str` header and `out` at a writable
/// pointer slot.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_fs_make_temp_dir(
    prefix: *const u8,
    out: *mut *mut u8,
) -> *mut TyIoError {
    ty_rt_flush_stdout();
    // SAFETY: Caller guarantees `prefix` is a well-formed `str` value.
    let prefix_bytes = unsafe { str_bytes(prefix) };
    // SAFETY: `"TMPDIR\0"` is a static NUL-terminated key; this runtime never
    // calls `setenv`/`putenv`, so the pointer stays valid until copied below.
    let raw_env = unsafe { libc::getenv(c"TMPDIR".as_ptr()) };
    let raw_tmpdir = if raw_env.is_null() {
        None
    } else {
        // SAFETY: `raw_env` is a non-null NUL-terminated C string from `getenv`.
        Some(unsafe { CStr::from_ptr(raw_env) }.to_bytes())
    };
    let (base, mut template) = match build_temp_dir_template(prefix_bytes, raw_tmpdir) {
        Ok(parts) => parts,
        Err(kind) => return io_error_with_verb("make_temp_dir", kind, prefix_bytes),
    };
    // SAFETY: `template` is a mutable NUL-terminated buffer ending in `XXXXXX\0`.
    let created = unsafe { libc::mkdtemp(template.as_mut_ptr().cast()) };
    if created.is_null() {
        let kind = IoErrKind::from_errno(crate::errno::get());
        return io_error_with_verb("make_temp_dir", kind, &base);
    }
    let path_len = template.len().saturating_sub(1);
    match str_from_utf8(&template[..path_len]) {
        // SAFETY: `out` is this function's own argument, a writable pointer slot.
        Some(s) => unsafe { succeed(out, s) },
        None => {
            // SAFETY: `template` is NUL-terminated and names the directory just
            // created by `mkdtemp`; remove it so no empty directory leaks on error.
            unsafe { libc::rmdir(template.as_ptr().cast()) };
            io_error_with_verb("make_temp_dir", IoErrKind::InvalidUtf8, &base)
        }
    }
}

// ---------------------------------------------------------------------------
// std.fs.canonicalize (RFC-0017 §4.8 #5)
// ---------------------------------------------------------------------------

/// `std.fs.canonicalize(path: str) -> Result<str, io.IoError>` (RFC-0017 §4.8 #5).
///
/// # Safety
///
/// `path` must point at a well-formed `str` header and `out` at a writable
/// pointer slot.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_fs_canonicalize(path: *const u8, out: *mut *mut u8) -> *mut TyIoError {
    ty_rt_flush_stdout();
    // SAFETY: Caller guarantees `path` is a well-formed `str` value.
    let path_bytes = unsafe { str_bytes(path) };
    if !is_valid_fs_path(path_bytes) {
        return io_error_with_verb("canonicalize", IoErrKind::NotFound, path_bytes);
    }
    let c_path = to_c_path(path_bytes);
    // SAFETY: `c_path` is NUL-terminated; passing null asks `realpath` to allocate
    // the resolved path buffer via `malloc`.
    let resolved = unsafe { libc::realpath(c_path.as_ptr().cast(), std::ptr::null_mut()) };
    if resolved.is_null() {
        let kind = IoErrKind::from_errno(crate::errno::get());
        return io_error_with_verb("canonicalize", kind, path_bytes);
    }
    // SAFETY: `resolved` is a non-null NUL-terminated buffer returned by `realpath`.
    let bytes = unsafe { CStr::from_ptr(resolved) }.to_bytes().to_vec();
    // SAFETY: `resolved` was allocated by `libc::realpath(..., NULL)`.
    unsafe { libc::free(resolved.cast()) };
    match str_from_utf8(&bytes) {
        // SAFETY: `out` is this function's own argument, a writable pointer slot.
        Some(s) => unsafe { succeed(out, s) },
        None => io_error_with_verb("canonicalize", IoErrKind::InvalidUtf8, path_bytes),
    }
}

// ---------------------------------------------------------------------------
// `typhoon fmt` drivers (same per-component `O_NOFOLLOW` policy; their own
// file keeps this one under its ratchet).
// ---------------------------------------------------------------------------

#[path = "fs_native_fmt.rs"]
mod fmt_prims;

#[cfg(test)]
#[path = "fs_native_tests.rs"]
mod tests;
