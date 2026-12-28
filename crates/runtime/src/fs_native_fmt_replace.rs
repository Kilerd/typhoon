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
//! `mkdirat`/`openat` race window, so nothing can trick us into
//! chmoding or deleting an unrelated entry someone else dropped under
//! our name. `renameat` consumes the entry on publish, and on every
//! error path a single `cleanup_temp_file` compares the entry's
//! `(dev, ino)` against the one we captured at creation before
//! unlinking (a racer-substituted entry is left alone and surfaced as
//! a chained `cleanup skipped:` reason).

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
    HookPoint, clear_hooks, injected_close_error, set_candidate_name, set_hook,
    set_inject_close_error, take_candidate_name,
};
#[cfg(not(test))]
pub(super) fn fire(_which: &'static str) {}
#[cfg(not(test))]
fn take_candidate_name() -> Option<Vec<u8>> {
    None
}
#[cfg(not(test))]
fn injected_close_error() -> Option<libc::c_int> {
    None
}

#[cfg(test)]
mod test_hooks {
    use std::cell::RefCell;

    pub(crate) type Hook = Box<dyn FnMut()>;

    #[derive(Clone, Copy)]
    #[allow(dead_code)] // unused variants document additional hook points.
    pub(crate) enum HookPoint {
        BeforeCreateTemp,
        AfterCreateTemp,
        AfterWriteOut,
        DuringReread,
        AfterFirstReadChunk,
        BeforeRename,
    }

    #[derive(Default)]
    pub(crate) struct Hooks {
        pub before_create_temp: Option<Hook>,
        pub after_create_temp: Option<Hook>,
        pub after_write_out: Option<Hook>,
        pub during_reread: Option<Hook>,
        pub after_first_read_chunk: Option<Hook>,
        pub before_rename: Option<Hook>,
        pub candidate_name: Option<Vec<u8>>,
        pub inject_close_error: Option<libc::c_int>,
    }

    thread_local! {
        static HOOKS: RefCell<Hooks> = RefCell::new(Hooks::default());
    }

    pub(crate) fn set_hook(point: HookPoint, hook: Hook) {
        HOOKS.with(|cell| {
            let mut h = cell.borrow_mut();
            match point {
                HookPoint::BeforeCreateTemp => h.before_create_temp = Some(hook),
                HookPoint::AfterCreateTemp => h.after_create_temp = Some(hook),
                HookPoint::AfterWriteOut => h.after_write_out = Some(hook),
                HookPoint::DuringReread => h.during_reread = Some(hook),
                HookPoint::AfterFirstReadChunk => h.after_first_read_chunk = Some(hook),
                HookPoint::BeforeRename => h.before_rename = Some(hook),
            }
        });
    }

    /// Force the next `create_temp_file` to try this exact staging
    /// name once before falling back to random suffixes. Consumed on
    /// first lookup so successive opens use fresh random names.
    pub(crate) fn set_candidate_name(name: &[u8]) {
        let mut v = Vec::with_capacity(name.len() + 1);
        v.extend_from_slice(name);
        v.push(0);
        HOOKS.with(|cell| cell.borrow_mut().candidate_name = Some(v));
    }

    pub(crate) fn take_candidate_name() -> Option<Vec<u8>> {
        HOOKS.with(|cell| cell.borrow_mut().candidate_name.take())
    }

    /// Make the final explicit `close(tmp_fd)` return this errno
    /// without actually running the syscall. The RAII guard still
    /// closes the fd afterwards so no leak.
    pub(crate) fn set_inject_close_error(e: libc::c_int) {
        HOOKS.with(|cell| cell.borrow_mut().inject_close_error = Some(e));
    }

    pub(crate) fn injected_close_error() -> Option<libc::c_int> {
        HOOKS.with(|cell| cell.borrow().inject_close_error)
    }

    pub(crate) fn clear_hooks() {
        HOOKS.with(|cell| *cell.borrow_mut() = Hooks::default());
    }

    pub(crate) fn fire(which: &'static str) {
        HOOKS.with(|cell| {
            let mut h = cell.borrow_mut();
            let slot = match which {
                "before_create_temp" => &mut h.before_create_temp,
                "after_create_temp" => &mut h.after_create_temp,
                "after_write_out" => &mut h.after_write_out,
                "during_reread" => &mut h.during_reread,
                "after_first_read_chunk" => &mut h.after_first_read_chunk,
                "before_rename" => &mut h.before_rename,
                _ => return,
            };
            if let Some(f) = slot.as_mut() {
                f();
            }
        });
    }
}

// -------- Baseline / temp identity -----------------------------------------

/// The full metadata snapshot we lock on first inspection and compare
/// against at every later gate. A per-field miss (including a gid-only
/// change) aborts the rewrite so no file silently publishes under a
/// group the source no longer belongs to.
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

/// A live staging file: its fd, its NUL-terminated name under the
/// source's parent, and the full metadata tuple the kernel latest
/// recorded for the inode. `settled` is updated after every
/// metadata-mutating step (`fchown`, `fchmod`) so cleanup can
/// compare the pre-cleanup `fstatat` against the exact fingerprint
/// an inode-reuse racer would fail to reproduce.
struct TempFile {
    fd: RawFdGuard,
    name: Vec<u8>,
    settled: BaselineMeta,
}

/// Generates the next random 16-hex suffix for a staging-file name,
/// mixing `CLOCK_REALTIME`, the pid and a per-call counter so repeated
/// `EEXIST` retries diverge quickly.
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

/// Atomically creates a fresh staging file next to the source. A
/// single `openat(O_RDWR | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC,
/// 0o600)` is the whole creation path: the kernel allocates a new
/// inode and returns an fd that pins exactly that inode, so no race
/// window exists between creation and inspection. `EEXIST` loops with
/// a fresh random suffix and never touches the existing entry.
fn create_temp_file(parent: libc::c_int) -> Result<TempFile, libc::c_int> {
    let mut counter: u64 = 0;
    // On the very first attempt, honour a `#[cfg(test)]`-injected
    // candidate name (used by the `preexisting_name_collision...`
    // suite to force a predictable `EEXIST` retry path); any later
    // attempt falls back to fresh random suffixes.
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
            return Err(e);
        }
        let guard = RawFdGuard(fd);
        let st = fstat_fd(guard.0)?;
        fire("after_create_temp");
        return Ok(TempFile {
            fd: guard,
            name,
            settled: BaselineMeta::from_stat(&st),
        });
    }
    Err(libc::EEXIST)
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

// -------- ACL probe ---------------------------------------------------------

/// Whether the file described by `fd` carries a non-trivial extended
/// ACL — a POSIX `system.posix_acl_access` on Linux or an
/// `ACL_TYPE_EXTENDED` list on Darwin — so the rewrite never silently
/// drops the ACL. The probe is deliberately narrow: generic user
/// xattrs (`user.*`), SELinux labels, and macOS metadata attributes
/// are *not* ACLs and must not refuse an otherwise-ordinary file.
#[cfg(target_os = "linux")]
pub(super) fn has_extended_acl(fd: libc::c_int) -> bool {
    // SAFETY: `fd` is an open fd; the probe passes a null buffer /
    // zero size — the documented way to query the attribute size alone.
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
    // SAFETY: `fd` is an open fd; a NULL return is the documented
    // "no ACL" result, so we must check before dereferencing.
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
/// * `Ok(st)` with `(st_dev, st_ino) == temp.(dev, ino)` → the entry
///   is still ours, so `unlinkat`; `ENOENT` is tolerated (a racer
///   got it first), anything else becomes `cleanup failed:`.
/// * `Ok(_)` with a different identity → the entry was replaced;
///   never unlink it, record `cleanup skipped: staging entry replaced`.
/// * `Err(ENOENT)` → nothing to clean up.
/// * `Err(e)` (`EACCES`, `EIO`, …) → cannot even stat; record
///   `cleanup stat failed: <reason>` rather than invent a reason.
fn cleanup_temp_file(parent: libc::c_int, temp: &TempFile) -> Option<CleanupFailure> {
    match fstatat_nofollow(parent, &temp.name) {
        Ok(st) => {
            // A truncate or equal-length overwrite leaves the file
            // at the same inode; cleanup must still unlink it. A
            // racer that unlinked the entry and relinked a
            // different inode will fail this check. (An inode-
            // reuse attack where the racer manages to allocate the
            // just-freed inode number is theoretically possible on
            // some filesystems; we accept that risk, since the
            // practical alternative — leaking staging files on
            // self-truncate — is worse.)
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

/// Emits `"E:<errno>:<reason>"`, chaining in the cleanup suffix when
/// cleanup itself failed.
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

/// Parses `expected_identity` of the shape `"<dev>:<ino>:<mode>"`
/// from Typhoon (where the snapshot stored those exact three decimal
/// tokens).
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
/// on-disk bytes equal `expected_old`. The empty c_str is returned on
/// success; a soft failure (`"E:..."`) leaves the source bytes intact.
///
/// `fstatat`+`renameat` is a best-effort detection, not an atomic
/// CAS: a racer may slip between the final verification and the
/// rename, which this guard cannot prevent. POSIX offers no primitive
/// to make that window zero.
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
    // Lock the full baseline the moment we are sure we are looking at
    // a regular file: every later gate compares the whole tuple so a
    // group-only change between now and publish aborts the rewrite.
    let baseline = BaselineMeta::from_stat(&st);
    if baseline.dev != exp_dev || baseline.ino != exp_ino || baseline.mode != exp_mode {
        return err_reason("identity token does not match the file on disk");
    }

    // Writability probe. `O_RDWR | O_NOFOLLOW` rejects `0o444` for
    // non-root; `geteuid() == 0` plus the earlier mode check covers
    // root. The fd is the handle we re-use for the pre-rename
    // verification: it pins the inode (not the directory-entry name),
    // so a concurrent `rename` or `unlink/relink` of `base` is caught
    // by the final `fstatat(parent, base)` check.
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

    // Atomically create the staging file next to the source. The
    // single-syscall `O_RDWR | O_CREAT | O_EXCL | O_NOFOLLOW |
    // O_CLOEXEC` allocates a fresh inode and hands back an fd bound
    // to that inode — there is no window between creation and the
    // `(dev, ino)` we record for cleanup.
    let mut temp = match create_temp_file(parent) {
        Ok(t) => t,
        Err(e) => return err_tag(e),
    };
    // A parent whose default ACL would stamp an entry onto the fresh
    // file is refused up-front, so no bytes ever land under an ACL
    // we would then drop at `fchmod` time.
    if has_extended_acl(temp.fd.0) {
        return abort_with_reason(
            parent,
            &temp,
            "staging file inherited extended ACL from parent",
        );
    }

    // Step 2: write the formatted bytes to the still-private 0o600
    // staging file and read them back through the write fd. The
    // staging file stays at 0o600 (its creation mode) *until* step 4
    // below — so even if the source is mid-flight tightened from
    // 0o644 to 0o600, we never expose a 0o644 staging file to the
    // world between write and rename.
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
    // Lock the post-write state so cleanup can tell our own inode
    // apart from a same-`(dev, ino)` impostor created via inode reuse.
    temp.settled = BaselineMeta::from_stat(&pre_out);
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
    let private_meta = BaselineMeta::from_stat(&pre_out);
    if !private_meta.matches(&post_out_private) || has_extended_acl(temp.fd.0) {
        return abort_with_reason(parent, &temp, "staging file lost its metadata");
    }

    // Step 3: source re-read and baseline reverification against the
    // pinned verify fd. If the source has been tightened or otherwise
    // mutated between snapshot and here, the full baseline tuple
    // catches it and we abort while the staging file is still 0o600.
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

    // Step 4: only now do we restore the source's `(uid, gid, mode)`
    // onto the staging file — we have confirmed the source is still
    // what we snapshotted. A setgid parent already auto-inherits its
    // gid onto the fresh file at creation time, so an unprivileged
    // caller in a non-supplementary group skips the `fchown` round-
    // trip entirely.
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
        || final_tmp_st.st_dev as u64 != temp.settled.dev
        || final_tmp_st.st_ino as u64 != temp.settled.ino
        || final_tmp_st.st_nlink != 1
        || final_tmp_st.st_uid != baseline.uid
        || final_tmp_st.st_gid != baseline.gid
        || (final_tmp_st.st_mode & 0o7777) as u32 != (baseline.mode & 0o777)
        || final_tmp_st.st_size as i64 != new_b.len() as i64
        || has_extended_acl(temp.fd.0)
    {
        return abort_with_reason(parent, &temp, "staging file lost its metadata");
    }
    let out_meta = BaselineMeta::from_stat(&final_tmp_st);
    temp.settled = out_meta;
    // Explicit close of the write fd: a delayed write error can
    // surface here (e.g. on NFS) and we must refuse to publish a file
    // whose bytes may not be on disk. The RAII guard still closes the
    // raw fd afterwards so there is no leak on an injected error.
    if let Some(e) = injected_close_error() {
        return abort_with(parent, &temp, e);
    }
    let fd_guard = std::mem::replace(&mut temp.fd, RawFdGuard(-1));
    let raw_fd = fd_guard.into_raw();
    // SAFETY: `raw_fd` was the live fd we just transferred out of
    // the guard; the guard is now holding `-1` so no double-close.
    if unsafe { libc::close(raw_fd) } != 0 {
        let e = crate::errno::get();
        return abort_with(parent, &temp, e);
    }

    // Step 5: final gates on *both* source and staging file —
    // everything must still match its locked baseline / out_meta.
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
