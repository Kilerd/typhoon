//! The identity-locked atomic rewrite path behind
//! [`typhoon_fmt_replace_file`]. The parent module's doc comment
//! covers the overall protocol; this file threads a single
//! `baseline_meta` snapshot of the source through a same-directory
//! `O_EXCL` staging file and the final verification before `renameat`.
//!
//! The staging file is created by a *single* `openat` with `O_RDWR |
//! O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC` under the source's
//! parent directory. The kernel atomically allocates a fresh inode
//! and returns an fd that pins exactly that inode: there is no
//! `mkdirat`/`openat` race window. A second read-only `pin_fd` is
//! opened immediately on the staging name and kept alive across the
//! whole write/verify/publish pipeline; the kernel refuses to free
//! or reuse the inode while *any* fd on it is open, so a racer
//! cannot slip a different object under the same `(dev, ino)` even
//! after we close the write fd. `renameat` consumes the entry on
//! publish, and on every error path a single `cleanup_temp_file`
//! compares the entry's `(dev, ino)` against the one we captured at
//! creation before unlinking.

// `libc::stat::st_mode`/`st_dev`/`st_ino`/`st_nlink` widen inconsistently
// across platforms; a single `as u64` / `as u32` covers both, at the cost
// of a no-op cast on Linux glibc.
#![allow(clippy::unnecessary_cast)]

use std::ffi::CStr;

use super::{
    RawFdGuard, alloc_c_str, err_reason, err_tag, fstatat_nofollow, open_parent_and_base,
    read_all_with_hook, write_all_chunked,
};
use crate::io::IoErrKind;
use crate::ty_rt_flush_stdout;

// Deterministic fault-injection: tests program a callback per
// `HookPoint`; release builds are no-ops.

#[cfg(test)]
pub(super) use test_hooks::fire;
#[cfg(test)]
pub(super) use test_hooks::{
    FirstFstatInjection, HookPoint, clear_hooks, injected_cleanup_stat, injected_close_error,
    injected_first_fstat, set_candidate_name, set_hook, set_inject_cleanup_stat_errno,
    set_inject_close_error, set_inject_first_fstat, take_candidate_name,
};
#[cfg(not(test))]
pub(super) fn fire(_which: &'static str) {}
#[cfg(not(test))]
fn take_candidate_name() -> Option<Vec<u8>> {
    None
}

#[cfg(test)]
#[path = "fs_native_fmt_replace_hooks.rs"]
mod test_hooks;

// -------- Baseline / temp identity -----------------------------------------

/// The full metadata snapshot we lock on first inspection and compare
/// against at every later gate.
#[derive(Clone, Copy)]
struct BaselineMeta {
    dev: u64,
    ino: u64,
    uid: libc::uid_t,
    gid: libc::gid_t,
    mode: u32,
    nlink: u64,
    size: i64,
    mtime_sec: i64,
    mtime_nsec: i64,
    ctime_sec: i64,
    ctime_nsec: i64,
}

impl BaselineMeta {
    fn from_stat(st: &libc::stat) -> Self {
        Self {
            dev: st.st_dev as u64,
            ino: st.st_ino as u64,
            uid: st.st_uid,
            gid: st.st_gid,
            mode: (st.st_mode & 0o7777) as u32,
            nlink: st.st_nlink as u64,
            size: st.st_size as i64,
            mtime_sec: st.st_mtime as i64,
            mtime_nsec: mtime_nsec(st),
            ctime_sec: st.st_ctime as i64,
            ctime_nsec: ctime_nsec(st),
        }
    }

    fn matches(&self, st: &libc::stat) -> bool {
        self.dev == st.st_dev as u64
            && self.ino == st.st_ino as u64
            && self.uid == st.st_uid
            && self.gid == st.st_gid
            && self.mode == (st.st_mode & 0o7777) as u32
            && (st.st_mode & libc::S_IFMT) == libc::S_IFREG
            && self.nlink == st.st_nlink as u64
            && self.size == st.st_size as i64
            && self.mtime_sec == st.st_mtime as i64
            && self.mtime_nsec == mtime_nsec(st)
            && self.ctime_sec == st.st_ctime as i64
            && self.ctime_nsec == ctime_nsec(st)
    }
}

#[cfg(target_os = "linux")]
fn mtime_nsec(st: &libc::stat) -> i64 {
    st.st_mtime_nsec as i64
}
#[cfg(target_os = "linux")]
fn ctime_nsec(st: &libc::stat) -> i64 {
    st.st_ctime_nsec as i64
}
#[cfg(target_os = "macos")]
fn mtime_nsec(st: &libc::stat) -> i64 {
    st.st_mtime_nsec
}
#[cfg(target_os = "macos")]
fn ctime_nsec(st: &libc::stat) -> i64 {
    st.st_ctime_nsec
}
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn mtime_nsec(_st: &libc::stat) -> i64 {
    0
}
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn ctime_nsec(_st: &libc::stat) -> i64 {
    0
}

/// A live staging file. The write fd (`fd`) carries the contents and
/// is explicitly closed just before `renameat` so a delayed-write
/// error can refuse to publish. The read-only `pin_fd` anchors the
/// staging inode's reference count for the whole life of `TempFile`
/// so the kernel cannot free or reuse the inode out from under us —
/// including across the close of the write fd. `settled` holds the
/// latest fingerprint of the inode so cleanup can tell our own
/// staging entry apart from an impostor that slipped into the same
/// directory slot.
struct TempFile {
    fd: RawFdGuard,
    pin_fd: RawFdGuard,
    name: Vec<u8>,
    settled: BaselineMeta,
}

/// Generates the next random 16-hex suffix for a staging-file name.
fn next_temp_suffix(counter: &mut u64) -> Vec<u8> {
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

/// Outcome of `create_temp_file`: either the live `TempFile`, or a
/// classified error. `AfterCreateNoIdent` fires when the `openat`
/// succeeded but the very first `fstat` on the fresh fd failed hard
/// enough that we never built a `(dev, ino)` fingerprint — the caller
/// must surface the staging name verbatim and the reason, and must
/// NEVER blindly `unlinkat` an entry whose identity it could not
/// confirm.
enum CreateFailure {
    BeforeCreate(libc::c_int),
    AfterCreateNoIdent { errno: libc::c_int, name: Vec<u8> },
}

/// Atomically creates a fresh staging file next to the source. A
/// single `openat(O_RDWR | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC,
/// 0o600)` is the whole creation path.
fn create_temp_file(parent: libc::c_int) -> Result<TempFile, CreateFailure> {
    let mut counter: u64 = 0;
    let mut forced: Option<Vec<u8>> = take_candidate_name();
    for _ in 0..64 {
        let name = forced
            .take()
            .unwrap_or_else(|| next_temp_suffix(&mut counter));
        fire("before_create_temp");
        // SAFETY: `parent` is an open dir fd; `name` is NUL-terminated.
        let fd = unsafe {
            libc::openat(
                parent,
                name.as_ptr().cast(),
                libc::O_RDWR | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600 as libc::c_uint,
            )
        };
        if fd < 0 {
            let e = crate::errno::get();
            if e == libc::EEXIST {
                continue;
            }
            return Err(CreateFailure::BeforeCreate(e));
        }
        let guard = RawFdGuard(fd);
        let st = match fstat_fd_first(guard.0) {
            Ok(s) => s,
            Err(e) => {
                // We created an entry but could not confirm its
                // identity: drop the fd via the guard and surface the
                // name so the caller does not blind-unlink it.
                return Err(CreateFailure::AfterCreateNoIdent { errno: e, name });
            }
        };
        // Pin the inode with a second read-only fd. The staging
        // inode's reference count is now ≥ 1 for as long as `pin_fd`
        // lives — a close of the write fd (or a racer that unlinked
        // our name and relinked a different inode) cannot free the
        // kernel inode we captured.
        let pin_raw = unsafe {
            libc::openat(
                parent,
                name.as_ptr().cast(),
                libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if pin_raw < 0 {
            let e = crate::errno::get();
            // The entry is ours; roll back by unlinking before
            // returning — otherwise a stale `.ty-fmt-*` is left on
            // disk under our name.
            unsafe { libc::unlinkat(parent, name.as_ptr().cast(), 0) };
            return Err(CreateFailure::BeforeCreate(e));
        }
        let pin_guard = RawFdGuard(pin_raw);
        let pin_st = match fstat_fd(pin_guard.0) {
            Ok(s) => s,
            Err(e) => {
                unsafe { libc::unlinkat(parent, name.as_ptr().cast(), 0) };
                return Err(CreateFailure::BeforeCreate(e));
            }
        };
        if (pin_st.st_mode & libc::S_IFMT) != libc::S_IFREG
            || pin_st.st_dev as u64 != st.st_dev as u64
            || pin_st.st_ino as u64 != st.st_ino as u64
        {
            unsafe { libc::unlinkat(parent, name.as_ptr().cast(), 0) };
            return Err(CreateFailure::BeforeCreate(libc::EIO));
        }
        fire("after_create_temp");
        return Ok(TempFile {
            fd: guard,
            pin_fd: pin_guard,
            name,
            settled: BaselineMeta::from_stat(&st),
        });
    }
    Err(CreateFailure::BeforeCreate(libc::EEXIST))
}

/// `fstat` that returns a fresh stat buffer or the raw errno,
/// retrying on `EINTR`.
fn fstat_fd(fd: libc::c_int) -> Result<libc::stat, libc::c_int> {
    loop {
        // SAFETY: zero-init stat buffer is valid.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `fd` is an open fd; `st` is writable.
        if unsafe { libc::fstat(fd, &mut st) } != 0 {
            let e = crate::errno::get();
            if e == libc::EINTR {
                continue;
            }
            return Err(e);
        }
        return Ok(st);
    }
}

/// `fstat_fd` wrapper for the *first* post-create stat, honouring the
/// `InjectFirstFstat` test hook so the first-fstat unit tests can drive both the
/// `EINTR` retry path and the permanent `EIO` failure path.
#[cfg(test)]
fn fstat_fd_first(fd: libc::c_int) -> Result<libc::stat, libc::c_int> {
    loop {
        if let Some(e) = injected_first_fstat() {
            if e == libc::EINTR {
                continue;
            }
            return Err(e);
        }
        break;
    }
    fstat_fd(fd)
}
#[cfg(not(test))]
fn fstat_fd_first(fd: libc::c_int) -> Result<libc::stat, libc::c_int> {
    fstat_fd(fd)
}

/// Explicit close of the write fd. The real `close(2)` always runs
/// (via `into_raw` taking ownership away from the guard) so no fd
/// leaks even when the test hook is engaged; under `#[cfg(test)]` an
/// injected errno overrides a successful close so tests can drive
/// the delayed-write error path.
fn close_write_fd(guard: RawFdGuard) -> Result<(), libc::c_int> {
    let raw = guard.into_raw();
    // SAFETY: `raw` was the live fd we just took ownership of.
    let rc = unsafe { libc::close(raw) };
    if rc != 0 {
        return Err(crate::errno::get());
    }
    #[cfg(test)]
    if let Some(e) = injected_close_error() {
        return Err(e);
    }
    Ok(())
}

// -------- ACL probe ---------------------------------------------------------

#[cfg(target_os = "linux")]
pub(super) fn has_extended_acl(fd: libc::c_int) -> bool {
    // SAFETY: `fd` is an open fd; a null buffer / zero size queries the attribute's size alone.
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
    !matches!(e, libc::ENODATA | libc::ENOTSUP)
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn acl_get_fd_np(fd: libc::c_int, ty: libc::c_int) -> *mut libc::c_void;
    fn acl_free(obj: *mut libc::c_void) -> libc::c_int;
}

#[cfg(target_os = "macos")]
const ACL_TYPE_EXTENDED: libc::c_int = 0x0000_0100;

#[cfg(target_os = "macos")]
pub(super) fn has_extended_acl(fd: libc::c_int) -> bool {
    // SAFETY: `fd` is an open fd; a NULL return is the documented "no ACL" result.
    let acl = unsafe { acl_get_fd_np(fd, ACL_TYPE_EXTENDED) };
    if !acl.is_null() {
        // SAFETY: `acl` was returned non-null by `acl_get_fd_np`.
        unsafe { acl_free(acl) };
        return true;
    }
    let e = crate::errno::get();
    !matches!(e, libc::ENOENT | libc::ENOTSUP | libc::EOPNOTSUPP)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(super) fn has_extended_acl(_fd: libc::c_int) -> bool {
    true
}

// -------- Cleanup -----------------------------------------------------------

/// One-shot cleanup for the staging entry. A single `fstatat`
/// resolves one of four outcomes:
///
/// * `Ok(st)` with `(st_dev, st_ino) == temp.(dev, ino)` → unlink.
/// * `Ok(_)` with a different identity → leave alone, record
///   `cleanup skipped: staging entry replaced`.
/// * `Err(ENOENT)` → nothing to clean up.
/// * `Err(e)` → `cleanup stat failed:` with the errno's reason.
///
/// A `pin_fd` on `TempFile` prevents the kernel from reusing this
/// `(dev, ino)` as long as `TempFile` is alive, so an inode-reuse
/// attack cannot pass itself off as our staging file here.
fn cleanup_temp_file(parent: libc::c_int, temp: &TempFile) -> Option<CleanupFailure> {
    #[cfg(test)]
    if let Some(e) = injected_cleanup_stat() {
        return Some(CleanupFailure::StatFailed(e));
    }
    match fstatat_nofollow(parent, &temp.name) {
        Ok(st) => {
            if (st.st_dev as u64) == temp.settled.dev && (st.st_ino as u64) == temp.settled.ino {
                // SAFETY: both args valid.
                if unsafe { libc::unlinkat(parent, temp.name.as_ptr().cast(), 0) } != 0 {
                    let e = crate::errno::get();
                    if e != libc::ENOENT {
                        return Some(CleanupFailure::Errno(e));
                    }
                }
                None
            } else {
                Some(CleanupFailure::Substituted)
            }
        }
        Err(libc::ENOENT) => None,
        Err(e) => Some(CleanupFailure::StatFailed(e)),
    }
}

#[derive(Clone, Copy)]
enum CleanupFailure {
    Errno(libc::c_int),
    StatFailed(libc::c_int),
    Substituted,
}

impl CleanupFailure {
    fn reason(&self) -> String {
        match self {
            CleanupFailure::Errno(e) => {
                format!("cleanup failed: {}", IoErrKind::from_errno(*e).reason())
            }
            CleanupFailure::StatFailed(e) => {
                format!(
                    "cleanup stat failed: {}",
                    IoErrKind::from_errno(*e).reason()
                )
            }
            CleanupFailure::Substituted => "cleanup skipped: staging entry replaced".to_string(),
        }
    }
}

fn abort_with(parent: libc::c_int, temp: &TempFile, errno: libc::c_int) -> *const u8 {
    let reason = IoErrKind::from_errno(errno).reason();
    match cleanup_temp_file(parent, temp) {
        None => alloc_c_str(format!("E:{errno}:{reason}").as_bytes()),
        Some(c) => alloc_c_str(format!("E:{errno}:{reason}: {}", c.reason()).as_bytes()),
    }
}

fn abort_with_reason(parent: libc::c_int, temp: &TempFile, reason: &str) -> *const u8 {
    match cleanup_temp_file(parent, temp) {
        None => err_reason(reason),
        Some(c) => alloc_c_str(format!("E:{reason}: {}", c.reason()).as_bytes()),
    }
}

/// Surfaces a post-create `fstat` failure without touching an entry
/// whose identity we never confirmed.
fn abort_create_no_ident(name: &[u8], errno: libc::c_int) -> *const u8 {
    let display = name.split_last().map(|(_, rest)| rest).unwrap_or(name);
    let display = String::from_utf8_lossy(display);
    let reason = IoErrKind::from_errno(errno).reason();
    alloc_c_str(
        format!(
            "E:{errno}:{reason}: staging file retained: identity could not be verified ({display})"
        )
        .as_bytes(),
    )
}

fn parse_identity(s: &[u8]) -> Option<(u64, u64, u32)> {
    let text = std::str::from_utf8(s).ok()?;
    let mut parts = text.splitn(3, ':');
    let dev: u64 = parts.next()?.parse().ok()?;
    let ino: u64 = parts.next()?.parse().ok()?;
    let mode: u32 = parts.next()?.parse().ok()?;
    Some((dev, ino, mode))
}

// -------- The primitive -----------------------------------------------------

/// `typhoon_fmt_replace_file(path, expected_identity, expected_old, new_text) -> c_str`
///
/// `expected_identity` is `"<dev>:<ino>:<mode>"` as produced by the
/// matching `read_nofollow` snapshot. The call succeeds only when, at
/// the pre-rename verification, `base` still names the same regular
/// file with the full baseline identity (incl. uid, gid, size,
/// nanosecond timestamps), `st_nlink == 1`, no extended ACL, and the
/// on-disk bytes equal `expected_old`. Returns the empty c_str on
/// success; a soft failure (`"E:..."`) leaves the source bytes intact.
///
/// `fstatat`+`renameat` is a best-effort detection, not an atomic
/// CAS: the last window between the final verification and the rename
/// is irreducible under POSIX.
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
    let orig_mode = (st.st_mode & 0o7777) as u32;
    if orig_mode & 0o222 == 0 {
        return err_reason("read-only file");
    }
    if (st.st_mode & 0o7000) != 0 {
        return err_reason("refusing to replace setuid/setgid/sticky file");
    }
    let baseline = BaselineMeta::from_stat(&st);
    if baseline.dev != exp_dev || baseline.ino != exp_ino || baseline.mode != exp_mode {
        return err_reason("identity token does not match the file on disk");
    }

    // Writability probe. The fd stays alive and pins the source
    // inode across the whole pipeline.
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
    let probe_st = match fstat_fd(vg.0) {
        Ok(s) => s,
        Err(e) => return err_tag(e),
    };
    if !baseline.matches(&probe_st) {
        return err_reason("file changed on disk during formatting");
    }
    if has_extended_acl(vg.0) {
        return err_reason("refusing to replace file with extended ACL");
    }

    // Step 1: atomically create the staging file + its pin fd next to
    // the source.
    let mut temp = match create_temp_file(parent) {
        Ok(t) => t,
        Err(CreateFailure::BeforeCreate(e)) => return err_tag(e),
        Err(CreateFailure::AfterCreateNoIdent { errno, name }) => {
            return abort_create_no_ident(&name, errno);
        }
    };
    // A mode-widening umask would have handed us a fresher-than-0o600
    // staging file; defensively tighten and recheck.
    let created_mode = (temp.settled.mode) & 0o7777;
    if created_mode != 0o600 {
        // SAFETY: `temp.fd.0` is open.
        if unsafe { libc::fchmod(temp.fd.0, 0o600 as libc::mode_t) } != 0 {
            let e = crate::errno::get();
            return abort_with(parent, &temp, e);
        }
        let tight = match fstat_fd(temp.fd.0) {
            Ok(s) => s,
            Err(e) => return abort_with(parent, &temp, e),
        };
        if (tight.st_mode & 0o7777) as u32 != 0o600 {
            return abort_with_reason(parent, &temp, "staging file lost its metadata");
        }
        temp.settled = BaselineMeta::from_stat(&tight);
    }
    if has_extended_acl(temp.fd.0) {
        return abort_with_reason(
            parent,
            &temp,
            "staging file inherited extended ACL from parent",
        );
    }

    // Step 2: write + readback while the staging file is still 0o600.
    if let Err(e) = write_all_chunked(temp.fd.0, new_b) {
        return abort_with(parent, &temp, e);
    }
    fire("after_write_out");
    let pre_out = match fstat_fd(temp.fd.0) {
        Ok(s) => s,
        Err(e) => return abort_with(parent, &temp, e),
    };
    if (pre_out.st_mode & libc::S_IFMT) != libc::S_IFREG
        || pre_out.st_dev as u64 != temp.settled.dev
        || pre_out.st_ino as u64 != temp.settled.ino
        || pre_out.st_nlink != 1
        || (pre_out.st_mode & 0o7777) as u32 != 0o600
        || pre_out.st_size as i64 != new_b.len() as i64
        || has_extended_acl(temp.fd.0)
    {
        return abort_with_reason(parent, &temp, "staging file lost its metadata");
    }
    temp.settled = BaselineMeta::from_stat(&pre_out);
    let private_meta = BaselineMeta::from_stat(&pre_out);
    // SAFETY: `temp.fd.0` is open.
    if unsafe { libc::lseek(temp.fd.0, 0, libc::SEEK_SET) } < 0 {
        let e = crate::errno::get();
        return abort_with(parent, &temp, e);
    }
    let staged_bytes = match read_all_with_hook(temp.fd.0, "") {
        Ok(b) => b,
        Err(e) => return abort_with(parent, &temp, e),
    };
    if staged_bytes != new_b {
        return abort_with_reason(parent, &temp, "staging file bytes changed before rename");
    }
    let post_out_private = match fstat_fd(temp.fd.0) {
        Ok(s) => s,
        Err(e) => return abort_with(parent, &temp, e),
    };
    if !private_meta.matches(&post_out_private) || has_extended_acl(temp.fd.0) {
        return abort_with_reason(parent, &temp, "staging file lost its metadata");
    }

    // Step 3: source re-read and baseline reverification against the
    // pinned verify fd.
    let pre_vst = match fstat_fd(vg.0) {
        Ok(s) => s,
        Err(e) => return abort_with(parent, &temp, e),
    };
    if !baseline.matches(&pre_vst) {
        return abort_with_reason(parent, &temp, "file changed on disk during formatting");
    }
    fire("during_reread");
    let cur_bytes = match read_all_with_hook(vg.0, "after_first_read_chunk") {
        Ok(b) => b,
        Err(e) => return abort_with(parent, &temp, e),
    };
    if cur_bytes != expected_b {
        return abort_with_reason(parent, &temp, "file changed on disk during formatting");
    }
    let post_vst = match fstat_fd(vg.0) {
        Ok(s) => s,
        Err(e) => return abort_with(parent, &temp, e),
    };
    if !baseline.matches(&post_vst) {
        return abort_with_reason(parent, &temp, "file changed on disk during formatting");
    }
    if has_extended_acl(vg.0) {
        return abort_with_reason(parent, &temp, "refusing to replace file with extended ACL");
    }
    let dir_st = match fstatat_nofollow(parent, &base) {
        Ok(s) => s,
        Err(e) => return abort_with(parent, &temp, e),
    };
    if !baseline.matches(&dir_st) {
        return abort_with_reason(parent, &temp, "file changed on disk during formatting");
    }
    // Private staging reverify: the `DuringReread` / `AfterFirstReadChunk`
    // window must not have mutated the 0o600 staging file. Compare both
    // the pinned fd and the directory entry against `private_meta`
    // before we widen with `fchown`/`fchmod`.
    let private_tmp = match fstat_fd(temp.fd.0) {
        Ok(s) => s,
        Err(e) => return abort_with(parent, &temp, e),
    };
    if !private_meta.matches(&private_tmp) {
        return abort_with_reason(parent, &temp, "staging file changed before rename");
    }
    let private_dir = match fstatat_nofollow(parent, &temp.name) {
        Ok(s) => s,
        Err(e) => return abort_with(parent, &temp, e),
    };
    if !private_meta.matches(&private_dir) {
        return abort_with_reason(parent, &temp, "staging file changed before rename");
    }

    // Step 4: restore the source's (uid, gid, mode) onto the staging
    // file now that we are sure the source is intact. Right after the
    // mode widen, cross-check `private_meta`'s immutable fields
    // (`dev`/`ino`/`size`/`mtime_sec`/`mtime_nsec`) — none of those
    // should move across an `fchown`/`fchmod`.
    let mut tmp_st = match fstat_fd(temp.fd.0) {
        Ok(s) => s,
        Err(e) => return abort_with(parent, &temp, e),
    };
    if tmp_st.st_uid != baseline.uid || tmp_st.st_gid != baseline.gid {
        // SAFETY: `temp.fd.0` is open.
        if unsafe { libc::fchown(temp.fd.0, baseline.uid, baseline.gid) } != 0 {
            let e = crate::errno::get();
            return abort_with(parent, &temp, e);
        }
        tmp_st = match fstat_fd(temp.fd.0) {
            Ok(s) => s,
            Err(e) => return abort_with(parent, &temp, e),
        };
        if tmp_st.st_uid != baseline.uid || tmp_st.st_gid != baseline.gid {
            return abort_with_reason(parent, &temp, "could not restore owner/group");
        }
        if has_extended_acl(temp.fd.0) {
            return abort_with_reason(
                parent,
                &temp,
                "staging file inherited extended ACL after fchown",
            );
        }
    }
    // SAFETY: `temp.fd.0` is open.
    if unsafe { libc::fchmod(temp.fd.0, (baseline.mode & 0o777) as libc::mode_t) } != 0 {
        let e = crate::errno::get();
        return abort_with(parent, &temp, e);
    }
    let final_tmp_st = match fstat_fd(temp.fd.0) {
        Ok(s) => s,
        Err(e) => return abort_with(parent, &temp, e),
    };
    if (final_tmp_st.st_mode & libc::S_IFMT) != libc::S_IFREG
        || final_tmp_st.st_dev as u64 != private_meta.dev
        || final_tmp_st.st_ino as u64 != private_meta.ino
        || final_tmp_st.st_nlink != 1
        || final_tmp_st.st_uid != baseline.uid
        || final_tmp_st.st_gid != baseline.gid
        || (final_tmp_st.st_mode & 0o7777) as u32 != (baseline.mode & 0o777)
        || final_tmp_st.st_size as i64 != private_meta.size
        || final_tmp_st.st_mtime as i64 != private_meta.mtime_sec
        || mtime_nsec(&final_tmp_st) != private_meta.mtime_nsec
        || has_extended_acl(temp.fd.0)
    {
        return abort_with_reason(parent, &temp, "staging file lost its metadata");
    }
    let out_meta = BaselineMeta::from_stat(&final_tmp_st);
    temp.settled = out_meta;
    // Explicit close of the write fd via `close_write_fd`. The real
    // `close(2)` always runs so no fd leaks; a test hook can override
    // a successful close with an injected errno. `pin_fd` keeps the
    // staging inode's reference count ≥ 1 so the inode cannot be
    // reused between here and `renameat`.
    let fd_guard = std::mem::replace(&mut temp.fd, RawFdGuard(-1));
    if let Err(e) = close_write_fd(fd_guard) {
        return abort_with(parent, &temp, e);
    }

    // Step 5: final gates on both source and staging file.
    fire("before_rename");
    let final_vst = match fstat_fd(vg.0) {
        Ok(s) => s,
        Err(e) => return abort_with(parent, &temp, e),
    };
    if !baseline.matches(&final_vst) {
        return abort_with_reason(parent, &temp, "file changed on disk during formatting");
    }
    let final_dir = match fstatat_nofollow(parent, &base) {
        Ok(s) => s,
        Err(e) => return abort_with(parent, &temp, e),
    };
    if !baseline.matches(&final_dir) {
        return abort_with_reason(parent, &temp, "file changed on disk during formatting");
    }
    let out_check = match fstatat_nofollow(parent, &temp.name) {
        Ok(s) => s,
        Err(e) => return abort_with(parent, &temp, e),
    };
    if !out_meta.matches(&out_check) {
        return abort_with_reason(parent, &temp, "staging file changed before rename");
    }
    // Also check the pinned fd: an equal-length overwrite on the
    // staging file still hits the pinned inode, so its `mtime_nsec`
    // moves and the `out_meta` match fails.
    let out_pin = match fstat_fd(temp.pin_fd.0) {
        Ok(s) => s,
        Err(e) => return abort_with(parent, &temp, e),
    };
    if !out_meta.matches(&out_pin) {
        return abort_with_reason(parent, &temp, "staging file changed before rename");
    }

    // Step 6: publish.
    // SAFETY: all four arguments are valid.
    if unsafe {
        libc::renameat(
            parent,
            temp.name.as_ptr().cast(),
            parent,
            base.as_ptr().cast(),
        )
    } != 0
    {
        let e = crate::errno::get();
        return abort_with(parent, &temp, e);
    }
    drop(vg);
    alloc_c_str(b"")
}

#[cfg(test)]
#[path = "fs_native_fmt_replace_tests.rs"]
mod tests;
