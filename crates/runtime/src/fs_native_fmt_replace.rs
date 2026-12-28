//! The identity-locked atomic rewrite path behind
//! [`typhoon_fmt_replace_file`]. The parent module's doc comment covers
//! the overall protocol; this file holds the bookkeeping that threads
//! a single `baseline_meta` snapshot of the source through the staging
//! directory, inherited ACL probes, and the final verification before
//! `renameat`.
//!
//! A `baseline_meta` is sampled from the very first `fstatat` on the
//! source and carried through every later check — `(dev, ino, uid,
//! gid, mode, nlink, size, mtime_ns, ctime_ns)`. A gid-only change
//! between snapshot and publish would otherwise write through a group
//! change silently; comparing the full tuple at each gate refuses the
//! rewrite instead.

// `libc::stat::st_mode`/`st_dev`/`st_ino`/`st_nlink` widen inconsistently
// across platforms; a single `as u64` / `as u32` covers both, at the cost
// of a no-op cast on Linux glibc.
#![allow(clippy::unnecessary_cast)]

use std::ffi::CStr;

use super::{
    RawFdGuard, alloc_c_str, err_reason, err_tag, err_with_cleanup, fstatat_nofollow,
    open_parent_and_base, read_all, write_all_chunked,
};
use crate::io::IoErrKind;
use crate::ty_rt_flush_stdout;

// Deterministic fault-injection: tests program a callback per
// `HookPoint`; release builds are no-ops.

#[cfg(test)]
use test_hooks::fire;
#[cfg(test)]
pub(super) use test_hooks::{HookPoint, clear_hooks, set_hook};
#[cfg(not(test))]
fn fire(_which: &'static str) {}

#[cfg(test)]
mod test_hooks {
    use std::cell::RefCell;

    pub(crate) type Hook = Box<dyn FnMut()>;

    #[derive(Clone, Copy)]
    #[allow(dead_code)] // unused variants document additional hook points.
    pub(crate) enum HookPoint {
        AfterStageDir,
        BeforeCreateOut,
        AfterWriteOut,
        DuringReread,
        BeforeRename,
        BeforePostPublishCleanup,
    }

    #[derive(Default)]
    pub(crate) struct Hooks {
        pub after_stage_dir: Option<Hook>,
        pub before_create_out: Option<Hook>,
        pub after_write_out: Option<Hook>,
        pub during_reread: Option<Hook>,
        pub before_rename: Option<Hook>,
        pub before_post_publish_cleanup: Option<Hook>,
    }

    thread_local! {
        static HOOKS: RefCell<Hooks> = RefCell::new(Hooks::default());
    }

    pub(crate) fn set_hook(point: HookPoint, hook: Hook) {
        HOOKS.with(|cell| {
            let mut h = cell.borrow_mut();
            match point {
                HookPoint::AfterStageDir => h.after_stage_dir = Some(hook),
                HookPoint::BeforeCreateOut => h.before_create_out = Some(hook),
                HookPoint::AfterWriteOut => h.after_write_out = Some(hook),
                HookPoint::DuringReread => h.during_reread = Some(hook),
                HookPoint::BeforeRename => h.before_rename = Some(hook),
                HookPoint::BeforePostPublishCleanup => h.before_post_publish_cleanup = Some(hook),
            }
        });
    }

    pub(crate) fn clear_hooks() {
        HOOKS.with(|cell| *cell.borrow_mut() = Hooks::default());
    }

    pub(crate) fn fire(which: &'static str) {
        HOOKS.with(|cell| {
            let mut h = cell.borrow_mut();
            let slot = match which {
                "after_stage_dir" => &mut h.after_stage_dir,
                "before_create_out" => &mut h.before_create_out,
                "after_write_out" => &mut h.after_write_out,
                "during_reread" => &mut h.during_reread,
                "before_rename" => &mut h.before_rename,
                "before_post_publish_cleanup" => &mut h.before_post_publish_cleanup,
                _ => return,
            };
            if let Some(f) = slot.as_mut() {
                f();
            }
        });
    }
}

// -------- Identity / metadata -----------------------------------------------

#[derive(Clone, Copy)]
struct Ident {
    dev: u64,
    ino: u64,
}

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

/// A live staging directory: its fd, the NUL-terminated name under the
/// source's parent, its identity, the fresh `out` entry's identity once
/// one exists, and `has_setgid` (true when a `02775`/setgid parent made
/// `mkdirat` store the new entry with the `0o2000` bit — we keep that
/// bit through `openat("out", O_CREAT)` so the new file inherits the
/// parent's group without a later unprivileged `fchown` back to a
/// non-supplementary gid, then strip it).
struct Stage {
    dir_fd: RawFdGuard,
    name: Vec<u8>,
    ident: Ident,
    created_out: bool,
    out_meta: Option<BaselineMeta>,
    has_setgid: bool,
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

/// Creates a private staging directory under `parent`, opens it with
/// `O_NOFOLLOW`, verifies its `(uid, mode)` identity, and refuses it
/// when the inspection finds an entry that is *not* the directory we
/// just mkdir'd — a `0o755` neighbour, a symlink substitution, an
/// unrelated owner. On such a mismatch the fd is **closed without
/// `unlinkat`**: the entry is not ours to delete, and `rmdir`-by-name
/// on a replaced directory is exactly the directory-replacement
/// footgun this code guards against. The caller receives the raw errno and no side
/// effects on the parent's entries.
///
/// A `02775` (setgid) parent makes `mkdirat` store the fresh entry
/// with the `0o2000` bit; the caller later strips it with
/// [`clear_stage_setgid`] after `out` has been created through the
/// still-setgid directory (so `out` inherits the parent's group with
/// no `fchown` round trip, avoiding the unprivileged-user `EPERM` that
/// would otherwise land when the parent's gid is not a supplementary
/// group of the caller). We never apply an `fchmod` here for unrelated
/// modes: a mismatch is rejected instead of silently narrowed.
fn create_stage_dir(parent: libc::c_int) -> Result<Stage, libc::c_int> {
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
            // The entry under `stage_name` is NOT our staging directory
            // (the open failed, so we have no fd to `fstat` against our
            // mkdir'd inode). Refuse to `unlinkat` by name: whatever
            // the entry is, it is not ours.
            return Err(e);
        }
        let guard = RawFdGuard(fd);
        // See above: no identity, so no `unlinkat` by name on failure.
        let st = fstat_fd(guard.0)?;
        // SAFETY: `geteuid` is always safe.
        let me = unsafe { libc::geteuid() };
        let mode = (st.st_mode & 0o7777) as u32;
        // Strict acceptance list: `0o700` or `0o2700` only. `0o077 != 0`
        // (any group/other bit set) means the parent widened the mode
        // in a way we are not prepared to normalise safely; refuse and
        // leave the neighbour alone.
        let accepted_mode = mode == 0o700 || mode == 0o2700;
        if (st.st_mode & libc::S_IFMT) != libc::S_IFDIR
            || st.st_uid != me
            || (mode & 0o077) != 0
            || !accepted_mode
        {
            // The entry under `stage_name` is somebody else's directory
            // or carries a mode we cannot normalise safely. Close the fd
            // (`guard` on drop) and leave the entry in place.
            return Err(libc::EPERM);
        }
        // From here on the directory is unambiguously ours (we just
        // `mkdirat`'d it, `st_uid == me`, mode is on the accept list).
        // A `has_extended_acl` miss comes from the parent's default
        // ACL stamping an entry onto our fresh dir — we must refuse
        // but it IS safe to `unlinkat` by name after confirming
        // `(dev, ino)` still matches.
        if has_extended_acl(guard.0) {
            let empty_stage = Stage {
                dir_fd: guard,
                name: stage_name,
                ident: Ident {
                    dev: st.st_dev as u64,
                    ino: st.st_ino as u64,
                },
                created_out: false,
                out_meta: None,
                has_setgid: false,
            };
            let _ = cleanup_stage(parent, &empty_stage);
            return Err(libc::EPERM);
        }
        let ident = Ident {
            dev: st.st_dev as u64,
            ino: st.st_ino as u64,
        };
        fire("after_stage_dir");
        return Ok(Stage {
            dir_fd: guard,
            name: stage_name,
            ident,
            created_out: false,
            out_meta: None,
            has_setgid: mode == 0o2700,
        });
    }
    Err(libc::EEXIST)
}

/// Clears the `0o2000` setgid bit from the staging directory once
/// `out` has been created through it. Keeps the full `0o700` triple on
/// the directory so cleanup rules out group/other access.
fn clear_stage_setgid(stage: &Stage) -> Result<(), libc::c_int> {
    if !stage.has_setgid {
        return Ok(());
    }
    // SAFETY: `stage.dir_fd.0` is open.
    if unsafe { libc::fchmod(stage.dir_fd.0, 0o700) } != 0 {
        return Err(crate::errno::get());
    }
    let st = fstat_fd(stage.dir_fd.0)?;
    if (st.st_mode & 0o7777) as u32 != 0o700 {
        return Err(libc::EPERM);
    }
    Ok(())
}

/// `fstat` that returns a fresh stat buffer or the raw errno.
fn fstat_fd(fd: libc::c_int) -> Result<libc::stat, libc::c_int> {
    // SAFETY: zero-init stat buffer is valid.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `fd` is an open fd; `st` is writable.
    if unsafe { libc::fstat(fd, &mut st) } != 0 {
        return Err(crate::errno::get());
    }
    Ok(st)
}

// -------- ACL probe ---------------------------------------------------------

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
    // `ENOENT` — no extended ACL attached. `ENOTSUP` / `EOPNOTSUPP` —
    // filesystem has no ACL support. Anything else (including
    // `EINVAL`, which Darwin uses for several unexpected cases) is
    // refused conservatively so an ACL we cannot verify is never
    // silently replaced.
    !matches!(e, libc::ENOENT | libc::ENOTSUP | libc::EOPNOTSUPP)
}

// No `wasm32` build path — `fs_native` is already `#[cfg(not(wasm32))]`.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn has_extended_acl(_fd: libc::c_int) -> bool {
    // On BSDs / unknown hosts, be strict: without a verified probe we
    // cannot promise the rewrite preserves ACLs, so refuse.
    true
}

// -------- Cleanup -----------------------------------------------------------

/// Unlinks the staging artefact(s) from the parent directory, bubbling up
/// the first cleanup `errno` so the caller can report it. Before each
/// `unlinkat` we `fstatat` the entry under its directory and refuse to
/// delete anything whose `(dev, ino)` is no longer the identity we
/// recorded. If we never recorded an identity for `out` — because its
/// `openat` failed — we do **not** try to `unlinkat` it by name:
/// whatever is sitting there is not ours.
fn cleanup_stage(parent: libc::c_int, stage: &Stage) -> Option<CleanupFailure> {
    let mut first: Option<CleanupFailure> = None;
    let out_name: &[u8] = b"out\0";
    if stage.created_out
        && let Some(want) = stage.out_meta
    {
        let unlink_ok = match fstatat_nofollow(stage.dir_fd.0, out_name) {
            Ok(s) => (s.st_dev as u64) == want.dev && (s.st_ino as u64) == want.ino,
            Err(libc::ENOENT) => false,
            Err(e) => {
                first.get_or_insert(CleanupFailure::Errno(e));
                false
            }
        };
        if unlink_ok {
            // SAFETY: args valid.
            if unsafe { libc::unlinkat(stage.dir_fd.0, out_name.as_ptr().cast(), 0) } != 0 {
                let e = crate::errno::get();
                if e != libc::ENOENT {
                    first.get_or_insert(CleanupFailure::Errno(e));
                }
            }
        }
    }
    let rmdir_ok = match fstatat_nofollow(parent, &stage.name) {
        Ok(s) => (s.st_dev as u64) == stage.ident.dev && (s.st_ino as u64) == stage.ident.ino,
        Err(libc::ENOENT) => false,
        Err(e) => {
            first.get_or_insert(CleanupFailure::Errno(e));
            false
        }
    };
    if rmdir_ok {
        // SAFETY: args valid.
        if unsafe { libc::unlinkat(parent, stage.name.as_ptr().cast(), libc::AT_REMOVEDIR) } != 0 {
            let e = crate::errno::get();
            first.get_or_insert(CleanupFailure::Errno(e));
        }
    } else if first.is_none()
        && fstatat_nofollow(parent, &stage.name).ok().is_some_and(|s| {
            (s.st_dev as u64, s.st_ino as u64) != (stage.ident.dev, stage.ident.ino)
        })
    {
        // The name still exists but points elsewhere — surface the
        // identity shift so the caller can mention it in the error.
        first = Some(CleanupFailure::Substituted);
    }
    first
}

#[derive(Clone, Copy)]
enum CleanupFailure {
    Errno(libc::c_int),
    Substituted,
}

impl CleanupFailure {
    fn reason(&self) -> String {
        match self {
            CleanupFailure::Errno(e) => IoErrKind::from_errno(*e).reason().to_string(),
            CleanupFailure::Substituted => "staging entry replaced mid-flight".to_string(),
        }
    }
}

/// Emits `"E:<errno>:<reason>"` (with a trailing `"; cleanup failed: ..."`
/// suffix when a staging-directory unlink itself failed).
fn abort_with(parent: libc::c_int, stage: &Stage, errno: libc::c_int) -> *const u8 {
    let reason = IoErrKind::from_errno(errno).reason();
    match cleanup_stage(parent, stage) {
        None => alloc_c_str(format!("E:{errno}:{reason}").as_bytes()),
        Some(c) => {
            let cr = c.reason();
            alloc_c_str(format!("E:{errno}:{reason}: cleanup failed: {cr}").as_bytes())
        }
    }
}

fn abort_with_reason(parent: libc::c_int, stage: &Stage, reason: &str) -> *const u8 {
    match cleanup_stage(parent, stage) {
        None => err_reason(reason),
        Some(c) => {
            let cr = c.reason();
            err_with_cleanup_dyn(reason, &cr)
        }
    }
}

fn err_with_cleanup_dyn(reason: &str, cleanup_reason: &str) -> *const u8 {
    // Prefer the shared `err_with_cleanup` for errno cases; the
    // identity-substitution reason is a dynamic string so compose it here.
    alloc_c_str(format!("E:{reason}: cleanup failed: {cleanup_reason}").as_bytes())
}

// Kept to satisfy `use super::err_with_cleanup`: `abort_with_reason` now
// routes identity-substitution reasons through its own formatter.
#[allow(dead_code)]
fn _keep_err_with_cleanup_in_scope(e: libc::c_int) -> *const u8 {
    err_with_cleanup("", e)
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

// -------- The primitive -----------------------------------------------------

/// `typhoon_fmt_replace_file(path, expected_identity, expected_old, new_text) -> c_str`
///
/// `expected_identity` is `"<dev>:<ino>:<mode>"` as produced by the
/// matching `read_nofollow` snapshot. The call succeeds only when, at
/// the pre-rename verification, `base` still names the same regular
/// file with the full `baseline_meta` identity (incl. uid, gid, size,
/// nanosecond timestamps), `st_nlink == 1`, no extended ACL beyond the
/// basic triple, and the on-disk bytes equal `expected_old`. On
/// success the empty c_str is returned; a soft failure (`"E:..."`)
/// leaves the source bytes intact; a `"W:published, but failed to
/// clean staging dir: ..."` reply means the rename succeeded but the
/// empty staging directory could not be unlinked (the file is still
/// in canonical form).
///
/// `fstatat`+`renameat` is a best-effort detection, not an atomic CAS:
/// a racer may slip between the final verification and the rename,
/// which this guard cannot prevent. POSIX offers no primitive to make
/// that window zero.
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
    // Lock the full baseline the moment we are sure we are looking at a
    // regular file: every later gate compares the whole tuple so a
    // group-only change between now and publish aborts the rewrite.
    let baseline = BaselineMeta::from_stat(&st);
    // Sanity-check the caller's compact identity against the baseline;
    // a mismatch here is a protocol error on the Typhoon side.
    if baseline.dev != exp_dev || baseline.ino != exp_ino || baseline.mode != exp_mode {
        return err_reason("identity token does not match the file on disk");
    }

    // Writability probe. `O_RDWR | O_NOFOLLOW` rejects `0o444` for
    // non-root; `geteuid() == 0` plus the earlier mode check covers
    // root. The fd doubles as the handle we re-use for the pre-rename
    // verification, so nothing can swap `base` out from under us after
    // this point.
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
    // Immediately confirm the open resolved to the same inode — AND
    // the same full baseline — as our `fstatat`: a swap between the
    // two syscalls would otherwise leave us writing to someone else's
    // file through a legal-looking fd.
    let probe_st = match fstat_fd(vg.0) {
        Ok(s) => s,
        Err(e) => return err_tag(e),
    };
    if !baseline.matches(&probe_st) {
        return err_reason("file changed on disk during formatting");
    }
    // Refuse any file with an ACL beyond the basic owner/group/other
    // triple: `fchmod` would silently drop entries, leaving the
    // rewritten file more permissive or less restricted than the
    // original.
    if has_extended_acl(vg.0) {
        return err_reason("refusing to replace file with extended ACL");
    }

    // Create a 0o700 (or 0o2700 under a setgid parent) private staging
    // directory next to the source so the replacement content is
    // never readable by other users on the system, even transiently.
    let mut stage = match create_stage_dir(parent) {
        Ok(v) => v,
        Err(e) => return err_tag(e),
    };

    fire("before_create_out");

    // Create the output file inside the staging directory as `out`.
    // If this fails, nothing new has been added to the staging
    // directory — `created_out` stays `false` so cleanup never tries
    // to `unlinkat` an `out` entry we did not make (a racer may have
    // dropped one there).
    let out_name: &[u8] = b"out\0";
    // SAFETY: `stage.dir_fd.0` is a valid dir fd; `out_name` is NUL-terminated.
    let tmp_fd = unsafe {
        libc::openat(
            stage.dir_fd.0,
            out_name.as_ptr().cast(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600 as libc::c_uint,
        )
    };
    if tmp_fd < 0 {
        let e = crate::errno::get();
        return abort_with(parent, &stage, e);
    }
    let tmp_guard = RawFdGuard(tmp_fd);
    stage.created_out = true;

    // Now that `out` exists, strip the setgid bit from the staging
    // directory (if a setgid parent made us inherit it) so cleanup
    // rules out group access to the empty dir.
    if let Err(e) = clear_stage_setgid(&stage) {
        drop(tmp_guard);
        return abort_with(parent, &stage, e);
    }
    stage.has_setgid = false;

    // Record the fresh `out`'s identity (not yet the full baseline —
    // we are about to `fchown`/`fchmod`, which updates times).
    let out_st_initial = match fstat_fd(tmp_guard.0) {
        Ok(s) => s,
        Err(e) => {
            drop(tmp_guard);
            return abort_with(parent, &stage, e);
        }
    };
    stage.out_meta = Some(BaselineMeta::from_stat(&out_st_initial));
    // An inherited default ACE on a POSIX filesystem would be stamped
    // onto this new file at creation time; refuse before any content
    // is written so no bytes ever land under an ACL we would then drop.
    if has_extended_acl(tmp_guard.0) {
        drop(tmp_guard);
        return abort_with_reason(
            parent,
            &stage,
            "staging file inherited extended ACL from parent",
        );
    }

    if let Err(e) = write_all_chunked(tmp_guard.0, new_b) {
        drop(tmp_guard);
        return abort_with(parent, &stage, e);
    }
    fire("after_write_out");

    // Propagate the original ownership — the staging file was created
    // under the staging directory (possibly setgid → auto-inheriting
    // the parent's gid). If anything differs, `fchown` now.
    let mut tmp_st = match fstat_fd(tmp_guard.0) {
        Ok(s) => s,
        Err(e) => {
            drop(tmp_guard);
            return abort_with(parent, &stage, e);
        }
    };
    if tmp_st.st_uid != baseline.uid || tmp_st.st_gid != baseline.gid {
        // SAFETY: `tmp_guard.0` is open.
        if unsafe { libc::fchown(tmp_guard.0, baseline.uid, baseline.gid) } != 0 {
            let e = crate::errno::get();
            drop(tmp_guard);
            return abort_with(parent, &stage, e);
        }
        tmp_st = match fstat_fd(tmp_guard.0) {
            Ok(s) => s,
            Err(e) => {
                drop(tmp_guard);
                return abort_with(parent, &stage, e);
            }
        };
        if tmp_st.st_uid != baseline.uid || tmp_st.st_gid != baseline.gid {
            drop(tmp_guard);
            return abort_with_reason(parent, &stage, "could not restore owner/group");
        }
        if has_extended_acl(tmp_guard.0) {
            drop(tmp_guard);
            return abort_with_reason(
                parent,
                &stage,
                "staging file inherited extended ACL after fchown",
            );
        }
    }
    // SAFETY: `tmp_guard.0` is open.
    if unsafe { libc::fchmod(tmp_guard.0, (baseline.mode & 0o777) as libc::mode_t) } != 0 {
        let e = crate::errno::get();
        drop(tmp_guard);
        return abort_with(parent, &stage, e);
    }
    tmp_st = match fstat_fd(tmp_guard.0) {
        Ok(s) => s,
        Err(e) => {
            drop(tmp_guard);
            return abort_with(parent, &stage, e);
        }
    };
    if (tmp_st.st_mode & 0o777) as u32 != (baseline.mode & 0o777)
        || (tmp_st.st_mode & libc::S_IFMT) != libc::S_IFREG
        || tmp_st.st_nlink != 1
    {
        drop(tmp_guard);
        return abort_with_reason(parent, &stage, "staging file lost its mode");
    }
    if has_extended_acl(tmp_guard.0) {
        drop(tmp_guard);
        return abort_with_reason(
            parent,
            &stage,
            "staging file inherited extended ACL after fchmod",
        );
    }
    // Lock in the full baseline for the final-rename `fstatat`: the
    // file is now in its exact publish shape.
    stage.out_meta = Some(BaselineMeta::from_stat(&tmp_st));
    // SAFETY: `into_raw` transfers ownership.
    if unsafe { libc::close(tmp_guard.into_raw()) } != 0 {
        let e = crate::errno::get();
        return abort_with(parent, &stage, e);
    }

    // Pre-rename verification against the pinned write fd, in two
    // halves: one `fstat` *before* `read_all`, then `read_all` against
    // the same fd, then a second `fstat` after. An in-place rewrite
    // that preserves the file size would otherwise sneak past a single
    // final check — the `BaselineMeta.matches` tuple catches it. The
    // final `fstatat(parent, base)` on the directory entry confirms
    // the entry currently resolves to the same inode — catching a
    // concurrent unlink/relink. `baseline.matches` compares *every*
    // field including uid/gid, so a gid-only change aborts.
    let pre_vst = match fstat_fd(vg.0) {
        Ok(s) => s,
        Err(e) => return abort_with(parent, &stage, e),
    };
    if !baseline.matches(&pre_vst) {
        return abort_with_reason(parent, &stage, "file changed on disk during formatting");
    }
    fire("during_reread");
    let cur_bytes = match read_all(vg.0) {
        Ok(b) => b,
        Err(e) => return abort_with(parent, &stage, e),
    };
    if cur_bytes != expected_b {
        return abort_with_reason(parent, &stage, "file changed on disk during formatting");
    }
    let post_vst = match fstat_fd(vg.0) {
        Ok(s) => s,
        Err(e) => return abort_with(parent, &stage, e),
    };
    if !baseline.matches(&post_vst) {
        return abort_with_reason(parent, &stage, "file changed on disk during formatting");
    }
    if has_extended_acl(vg.0) {
        return abort_with_reason(parent, &stage, "refusing to replace file with extended ACL");
    }
    // Directory-entry re-check: the fd pins the inode, but the entry
    // itself could have been unlinked or pointed at a different inode.
    let dir_st = match fstatat_nofollow(parent, &base) {
        Ok(s) => s,
        Err(e) => return abort_with(parent, &stage, e),
    };
    if !baseline.matches(&dir_st) {
        return abort_with_reason(parent, &stage, "file changed on disk during formatting");
    }
    // Final gate on `out` itself — `fstatat(stage_dir_fd, "out", ...)`
    // immediately before `renameat`. A racer that replaced our `out`
    // entry (via `renameat2` from another process or a FUSE mount
    // that swapped the inode) must be refused with the staging dir
    // left alone (do not delete the substitute).
    //
    // The hook fires *before* this check so a test can swap `out` out
    // from under the primitive and observe that the check refuses the
    // rewrite and leaves the impostor in place.
    fire("before_rename");
    let out_meta = stage.out_meta.expect("out_meta was recorded after fchmod");
    let out_check = match fstatat_nofollow(stage.dir_fd.0, out_name) {
        Ok(s) => s,
        Err(e) => return abort_with(parent, &stage, e),
    };
    if !out_meta.matches(&out_check) {
        // Substituted `out` — refuse to publish AND do not delete
        // whatever the racer dropped there. The staging dir leaks on
        // purpose; a fresh run will not touch it either (its name is
        // random hex).
        return err_reason("staging file replaced before rename");
    }

    // Publish by renaming `<stage_dir>/out -> <parent>/<base>`.
    // SAFETY: all four arguments are valid.
    if unsafe {
        libc::renameat(
            stage.dir_fd.0,
            out_name.as_ptr().cast(),
            parent,
            base.as_ptr().cast(),
        )
    } != 0
    {
        let e = crate::errno::get();
        return abort_with(parent, &stage, e);
    }
    // The `out` entry no longer exists; take down the staging
    // directory. After a successful `renameat` the file is already in
    // canonical form on disk, so a failed `unlinkat` of the empty
    // staging dir is *not* a rewrite error — it is a janitorial
    // warning that we surface with a distinct `"W:"` tag so the
    // Typhoon side can reach the user without reverting the file.
    stage.created_out = false;
    stage.out_meta = None;
    fire("before_post_publish_cleanup");
    // Verify (dev, ino) against our recorded identity before deleting.
    let name_ident = fstatat_nofollow(parent, &stage.name).ok();
    let stage_still_ours = match name_ident {
        Some(s) => (s.st_dev as u64) == stage.ident.dev && (s.st_ino as u64) == stage.ident.ino,
        None => false,
    };
    if !stage_still_ours {
        // The staging directory name has been replaced by something
        // else (or has been removed). We refuse to `unlinkat` by
        // name — the entry is no longer ours — and surface a `W:`
        // warning so the Typhoon side can disclose it.
        return alloc_c_str(
            b"W:published, but failed to clean staging dir: staging entry replaced mid-flight",
        );
    }
    // SAFETY: parent + stage_name valid.
    if unsafe { libc::unlinkat(parent, stage.name.as_ptr().cast(), libc::AT_REMOVEDIR) } != 0 {
        let e = crate::errno::get();
        let cr = IoErrKind::from_errno(e).reason();
        return alloc_c_str(
            format!("W:published, but failed to clean staging dir: {cr}").as_bytes(),
        );
    }
    drop(vg);
    drop(stage.dir_fd);
    alloc_c_str(b"")
}

#[cfg(test)]
#[path = "fs_native_fmt_replace_tests.rs"]
mod tests;
