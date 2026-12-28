//! The identity-locked atomic rewrite path behind
//! [`typhoon_fmt_replace_file`]. The parent module's doc comment covers
//! the overall protocol; this file holds the bookkeeping that threads
//! `(dev, ino)` identity through staging-directory creation, inherited
//! ACL probes, and the final verification before `renameat`.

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

/// The `(dev, ino)` of a staging-directory entry we created ourselves.
/// Carried through so cleanup can `fstatat` and refuse to `unlinkat`
/// anything a race substituted for our entry on the same name.
#[derive(Clone, Copy)]
struct Ident {
    dev: u64,
    ino: u64,
}

/// A live staging directory: its fd, the NUL-terminated name under the
/// source's parent, its identity, and (once the `out` entry exists) its
/// identity too. `created_out == true` means the `out` entry was
/// successfully created by this call; cleanup only touches entries we
/// created.
struct Stage {
    dir_fd: RawFdGuard,
    name: Vec<u8>,
    ident: Ident,
    created_out: bool,
    out_ident: Option<Ident>,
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

/// Creates a private `0o700` staging directory under `parent`, opens it
/// with `O_NOFOLLOW`, fixes up a group-execute / setgid bit a `02775`
/// parent may have inherited to the new entry, records its `(dev, ino)`
/// so cleanup can verify ownership before unlinking, and returns the
/// handle. Refuses when the fresh directory already carries any
/// extended ACL (inherited through a parent's default ACE).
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
            // SAFETY: parent + stage_name remain valid.
            unsafe {
                libc::unlinkat(parent, stage_name.as_ptr().cast(), libc::AT_REMOVEDIR);
            }
            return Err(e);
        }
        let guard = RawFdGuard(fd);
        let st = match fstat_fd(guard.0) {
            Ok(s) => s,
            Err(e) => {
                // SAFETY: parent + stage_name remain valid.
                unsafe {
                    libc::unlinkat(parent, stage_name.as_ptr().cast(), libc::AT_REMOVEDIR);
                }
                return Err(e);
            }
        };
        // SAFETY: `geteuid` is always safe.
        let me = unsafe { libc::geteuid() };
        if (st.st_mode & libc::S_IFMT) != libc::S_IFDIR || st.st_uid != me {
            // SAFETY: parent + stage_name remain valid.
            unsafe {
                libc::unlinkat(parent, stage_name.as_ptr().cast(), libc::AT_REMOVEDIR);
            }
            return Err(libc::EPERM);
        }
        // A setgid parent (`02775` etc.) makes `mkdirat` store the new
        // entry with the `02000` (setgid) bit *and* widens the group bits
        // through the umask. Normalise to pure `0o700` so the staging
        // area is never accessible to the parent's group.
        let mode = (st.st_mode & 0o7777) as u32;
        if mode != 0o700 {
            // SAFETY: `guard.0` is open.
            if unsafe { libc::fchmod(guard.0, 0o700) } != 0 {
                let e = crate::errno::get();
                // SAFETY: parent + stage_name remain valid.
                unsafe {
                    libc::unlinkat(parent, stage_name.as_ptr().cast(), libc::AT_REMOVEDIR);
                }
                return Err(e);
            }
            let st2 = match fstat_fd(guard.0) {
                Ok(s) => s,
                Err(e) => {
                    // SAFETY: parent + stage_name remain valid.
                    unsafe {
                        libc::unlinkat(parent, stage_name.as_ptr().cast(), libc::AT_REMOVEDIR);
                    }
                    return Err(e);
                }
            };
            if (st2.st_mode & 0o7777) as u32 != 0o700 {
                // SAFETY: parent + stage_name remain valid.
                unsafe {
                    libc::unlinkat(parent, stage_name.as_ptr().cast(), libc::AT_REMOVEDIR);
                }
                return Err(libc::EPERM);
            }
        }
        if has_extended_acl(guard.0) {
            // SAFETY: parent + stage_name remain valid.
            unsafe {
                libc::unlinkat(parent, stage_name.as_ptr().cast(), libc::AT_REMOVEDIR);
            }
            return Err(libc::EPERM);
        }
        let ident = Ident {
            dev: st.st_dev as u64,
            ino: st.st_ino as u64,
        };
        return Ok(Stage {
            dir_fd: guard,
            name: stage_name,
            ident,
            created_out: false,
            out_ident: None,
        });
    }
    Err(libc::EEXIST)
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

/// Unlinks the staging artefact(s) from the parent directory, bubbling up
/// the first cleanup `errno` so the caller can report it. Before each
/// `unlinkat` we `fstatat` the entry under its directory and refuse to
/// delete anything whose `(dev, ino)` is no longer the identity we
/// recorded — a race, a symlink substitution, or a path confusion must
/// never remove somebody else's file.
fn cleanup_stage(parent: libc::c_int, stage: &Stage) -> Option<libc::c_int> {
    let mut first: Option<libc::c_int> = None;
    let out_name: &[u8] = b"out\0";
    if stage.created_out {
        let unlink_ok = match stage.out_ident {
            None => true,
            Some(want) => match fstatat_nofollow(stage.dir_fd.0, out_name) {
                Ok(s) => (s.st_dev as u64) == want.dev && (s.st_ino as u64) == want.ino,
                Err(libc::ENOENT) => false,
                Err(e) => {
                    if first.is_none() {
                        first = Some(e);
                    }
                    false
                }
            },
        };
        if unlink_ok {
            // SAFETY: args valid.
            if unsafe { libc::unlinkat(stage.dir_fd.0, out_name.as_ptr().cast(), 0) } != 0 {
                let e = crate::errno::get();
                if e != libc::ENOENT && first.is_none() {
                    first = Some(e);
                }
            }
        }
    }
    let rmdir_ok = match fstatat_nofollow(parent, &stage.name) {
        Ok(s) => (s.st_dev as u64) == stage.ident.dev && (s.st_ino as u64) == stage.ident.ino,
        Err(libc::ENOENT) => false,
        Err(e) => {
            if first.is_none() {
                first = Some(e);
            }
            false
        }
    };
    if rmdir_ok {
        // SAFETY: args valid.
        if unsafe { libc::unlinkat(parent, stage.name.as_ptr().cast(), libc::AT_REMOVEDIR) } != 0 {
            let e = crate::errno::get();
            if first.is_none() {
                first = Some(e);
            }
        }
    }
    first
}

/// Emits `"E:<errno>:<reason>"` (with a trailing `"; cleanup failed: ..."`
/// suffix when a staging-directory unlink itself failed).
fn abort_with(parent: libc::c_int, stage: &Stage, errno: libc::c_int) -> *const u8 {
    let reason = IoErrKind::from_errno(errno).reason();
    match cleanup_stage(parent, stage) {
        None => alloc_c_str(format!("E:{errno}:{reason}").as_bytes()),
        Some(c) => {
            let cr = IoErrKind::from_errno(c).reason();
            alloc_c_str(format!("E:{errno}:{reason}: cleanup failed: {cr}").as_bytes())
        }
    }
}

fn abort_with_reason(parent: libc::c_int, stage: &Stage, reason: &str) -> *const u8 {
    match cleanup_stage(parent, stage) {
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

/// A frozen snapshot of the pre- and post-`read_all` metadata, so the
/// pre-rename verification can detect an in-place rewrite that keeps
/// the file size identical (e.g. the first 8 KiB silently reshuffled).
struct ProbeMeta {
    size: i64,
    uid: libc::uid_t,
    gid: libc::gid_t,
    mtime_sec: i64,
    mtime_nsec: i64,
    ctime_sec: i64,
    ctime_nsec: i64,
}

impl ProbeMeta {
    fn from_stat(st: &libc::stat) -> Self {
        Self {
            size: st.st_size as i64,
            uid: st.st_uid,
            gid: st.st_gid,
            mtime_sec: st.st_mtime as i64,
            mtime_nsec: mtime_nsec(st),
            ctime_sec: st.st_ctime as i64,
            ctime_nsec: ctime_nsec(st),
        }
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

/// Verifies that the probed identity `(exp_dev, exp_ino, exp_mode)` plus
/// the detailed metadata frozen on the first `fstat` still matches the
/// file described by `vst`.
#[allow(clippy::too_many_arguments)]
fn identity_matches(
    vst: &libc::stat,
    exp_dev: u64,
    exp_ino: u64,
    exp_mode: u32,
    orig_dev: libc::dev_t,
    orig_ino: libc::ino_t,
    nlink1: bool,
    pre: Option<&ProbeMeta>,
) -> bool {
    if (vst.st_dev as u64) != exp_dev
        || (vst.st_ino as u64) != exp_ino
        || ((vst.st_mode & 0o7777) as u32) != exp_mode
        || (vst.st_mode & libc::S_IFMT) != libc::S_IFREG
        || vst.st_dev != orig_dev
        || vst.st_ino != orig_ino
    {
        return false;
    }
    if nlink1 && vst.st_nlink != 1 {
        return false;
    }
    if let Some(p) = pre
        && (p.size != vst.st_size as i64
            || p.uid != vst.st_uid
            || p.gid != vst.st_gid
            || p.mtime_sec != vst.st_mtime as i64
            || p.mtime_nsec != mtime_nsec(vst)
            || p.ctime_sec != vst.st_ctime as i64
            || p.ctime_nsec != ctime_nsec(vst))
    {
        return false;
    }
    true
}

/// `typhoon_fmt_replace_file(path, expected_identity, expected_old, new_text) -> c_str`
///
/// `expected_identity` is `"<dev>:<ino>:<mode>"` as produced by the
/// matching `read_nofollow` snapshot. The call succeeds only when, at
/// the pre-rename verification, `base` still names the same regular
/// file with that identity, `st_nlink == 1`, no extended ACL beyond the
/// basic triple, and the on-disk bytes equal `expected_old`. On success
/// the empty c_str is returned; a soft failure (`"E:..."`) leaves the
/// source bytes intact; a `"W:published, but failed to clean staging
/// dir: ..."` reply means the rename succeeded but the empty staging
/// directory could not be unlinked (the file is still in canonical form).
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
    let orig_dev = st.st_dev;
    let orig_ino = st.st_ino;
    let orig_uid = st.st_uid;
    let orig_gid = st.st_gid;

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
    // Immediately confirm the open resolved to the same inode as our
    // `fstatat`: a swap between the two syscalls would leave us writing
    // to someone else's file through a legal-looking fd.
    let probe_st = match fstat_fd(vg.0) {
        Ok(s) => s,
        Err(e) => return err_tag(e),
    };
    if (probe_st.st_mode & libc::S_IFMT) != libc::S_IFREG
        || (probe_st.st_dev as u64) != exp_dev
        || (probe_st.st_ino as u64) != exp_ino
        || ((probe_st.st_mode & 0o7777) as u32) != exp_mode
        || probe_st.st_nlink != 1
    {
        return err_reason("file changed on disk during formatting");
    }
    // Refuse any file with an ACL beyond the basic owner/group/other
    // triple: `fchmod` would silently drop entries, leaving the
    // rewritten file more permissive or less restricted than the
    // original.
    if has_extended_acl(vg.0) {
        return err_reason("refusing to replace file with extended ACL");
    }

    // Create a 0o700 private staging directory next to the source so the
    // replacement content is never readable by other users on the
    // system, even transiently. `create_stage_dir` normalises a
    // setgid-inherited `02700` mode and refuses a directory that
    // carries an inherited extended ACL.
    let mut stage = match create_stage_dir(parent) {
        Ok(v) => v,
        Err(e) => return err_tag(e),
    };

    // Create the output file inside the staging directory as `out`. If
    // this fails nothing new has been added to the staging directory —
    // `created_out` stays `false` so cleanup never unlinks an `out`
    // entry we did not make (e.g. one a racer dropped there).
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

    // Record the fresh `out`'s identity so cleanup can later refuse to
    // unlink a different inode that may have replaced it.
    let out_st = match fstat_fd(tmp_guard.0) {
        Ok(s) => s,
        Err(e) => {
            drop(tmp_guard);
            return abort_with(parent, &stage, e);
        }
    };
    stage.out_ident = Some(Ident {
        dev: out_st.st_dev as u64,
        ino: out_st.st_ino as u64,
    });
    // An inherited default ACE on a POSIX filesystem would be stamped
    // onto this new file at creation time; refuse before any content is
    // written so no bytes ever land under an ACL we would then drop.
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
    // Propagate the original ownership — the staging file is created as
    // the effective uid/gid; if the source belongs to someone else we
    // `fchown` here (root only; unprivileged users would get `EPERM`).
    let mut tmp_st = match fstat_fd(tmp_guard.0) {
        Ok(s) => s,
        Err(e) => {
            drop(tmp_guard);
            return abort_with(parent, &stage, e);
        }
    };
    if tmp_st.st_uid != orig_uid || tmp_st.st_gid != orig_gid {
        // SAFETY: `tmp_guard.0` is open.
        if unsafe { libc::fchown(tmp_guard.0, orig_uid, orig_gid) } != 0 {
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
        if tmp_st.st_uid != orig_uid || tmp_st.st_gid != orig_gid {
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
    if unsafe { libc::fchmod(tmp_guard.0, (orig_mode & 0o777) as libc::mode_t) } != 0 {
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
    if (tmp_st.st_mode & 0o777) as u32 != (orig_mode & 0o777)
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
    // SAFETY: `into_raw` transfers ownership.
    if unsafe { libc::close(tmp_guard.into_raw()) } != 0 {
        let e = crate::errno::get();
        return abort_with(parent, &stage, e);
    }

    // Pre-rename verification against the pinned write fd, in two
    // halves: one `fstat` *before* `read_all`, then `read_all` against
    // the same fd, then a second `fstat` after. An in-place rewrite
    // that preserves the file size would otherwise sneak past a single
    // final check — the (mtime, ctime, size) triple bracketing the read
    // catches it. `fstatat(parent, base)` on top confirms the directory
    // entry currently resolves to the same inode — catching a
    // concurrent unlink/relink.
    //
    // This is still best-effort, not an atomic CAS: a racer may slip
    // between the second `fstat` and the `renameat` below. POSIX
    // offers no primitive to make that window zero.
    let pre_vst = match fstat_fd(vg.0) {
        Ok(s) => s,
        Err(e) => return abort_with(parent, &stage, e),
    };
    if !identity_matches(
        &pre_vst, exp_dev, exp_ino, exp_mode, orig_dev, orig_ino, true, None,
    ) {
        return abort_with_reason(parent, &stage, "file changed on disk during formatting");
    }
    let pre_meta = ProbeMeta::from_stat(&pre_vst);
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
    if !identity_matches(
        &post_vst,
        exp_dev,
        exp_ino,
        exp_mode,
        orig_dev,
        orig_ino,
        true,
        Some(&pre_meta),
    ) {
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
    if dir_st.st_dev != orig_dev
        || dir_st.st_ino != orig_ino
        || (dir_st.st_mode & 0o7777) as u32 != orig_mode
        || dir_st.st_nlink != 1
    {
        return abort_with_reason(parent, &stage, "file changed on disk during formatting");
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
    // The `out` entry no longer exists; take down the staging directory.
    // After a successful `renameat` the file is already in canonical
    // form on disk, so a failed `unlinkat` of the empty staging dir is
    // *not* a rewrite error — it's a janitorial warning that we surface
    // with a distinct `"W:"` tag so the Typhoon side can reach the
    // user without reverting the file.
    stage.created_out = false;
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
