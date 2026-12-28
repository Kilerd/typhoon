//! Extended deterministic tests for the identity-locked atomic rewrite:
//! fault-injection coverage for the first post-create `fstat`, the
//! cleanup `fstatat`, pre-pin substitution and failure, plus a
//! `DuringReread` equal-length overwrite of the still-private staging
//! file.

use std::ffi::CString;
use std::io::Write;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;

use super::super::{
    FirstFstatInjection, HookPoint, first_fstat_attempts, set_hook, set_inject_cleanup_stat_errno,
    set_inject_first_fstat, set_inject_staging_acl,
};
use super::{Scratch, call_replace, locate_temp_file, read_snapshot, write_file};

fn assert_no_staging_leftovers(dir: &Path) {
    let rd = std::fs::read_dir(dir).expect("read_dir");
    for e in rd {
        let e = e.expect("dir entry");
        assert!(
            !e.file_name().to_string_lossy().starts_with(".ty-fmt-"),
            "unexpected staging leftover: {e:?}",
        );
    }
}

fn find_staging_leaf(dir: &Path) -> Option<String> {
    let rd = std::fs::read_dir(dir).expect("read_dir");
    for e in rd {
        let name = e
            .expect("dir entry")
            .file_name()
            .to_string_lossy()
            .into_owned();
        if name.starts_with(".ty-fmt-") {
            return Some(name);
        }
    }
    None
}

#[derive(Debug)]
struct StagingLeaf {
    path: std::path::PathBuf,
    dev: u64,
    ino: u64,
    bytes: Vec<u8>,
}

fn list_staging_leftovers(dir: &Path) -> Vec<StagingLeaf> {
    let mut out = Vec::new();
    let rd = std::fs::read_dir(dir).expect("read_dir");
    for e in rd {
        let e = e.expect("dir entry");
        let name = e.file_name().to_string_lossy().into_owned();
        if !name.starts_with(".ty-fmt-") {
            continue;
        }
        let path = e.path();
        let md = std::fs::metadata(&path).expect("stat staging leaf");
        assert!(
            md.file_type().is_file(),
            "retained staging entry must be a regular file: {path:?}",
        );
        let bytes = std::fs::read(&path).expect("read staging leaf");
        out.push(StagingLeaf {
            path,
            dev: md.dev(),
            ino: md.ino(),
            bytes,
        });
    }
    out
}

fn assert_single_leftover(dir: &Path, expected_bytes: &[u8]) -> StagingLeaf {
    let mut leftovers = list_staging_leftovers(dir);
    assert_eq!(
        leftovers.len(),
        1,
        "expected exactly one staging leftover, got {leftovers:?}",
    );
    let leaf = leftovers.remove(0);
    assert_ne!(leaf.dev, 0, "staging leaf dev must be non-zero");
    assert_ne!(leaf.ino, 0, "staging leaf ino must be non-zero");
    assert_eq!(
        leaf.bytes, expected_bytes,
        "staging leftover bytes mismatch at {:?}",
        leaf.path,
    );
    leaf
}

#[test]
fn first_fstat_eintr_retries_and_succeeds() {
    // The first post-create `fstat` returns `EINTR` once; the only
    // production retry loop calls `fstat_fd_once` again, which falls
    // through to the real syscall and succeeds. `attempts == 2` so
    // the test fails if the retry loop is dropped.
    let dir = Scratch::new("first-fstat-eintr");
    let p = dir.join("a.ty");
    write_file(&p, b"old\n");
    let (ident, content) = read_snapshot(&p);
    set_inject_first_fstat(FirstFstatInjection::EintrThenOk);
    let r = call_replace(&p, &ident, &content, "new\n");
    assert_eq!(r, "", "EINTR must retry transparently: got {r:?}");
    assert_eq!(
        first_fstat_attempts(),
        2,
        "want 1 EINTR + 1 real-syscall attempt",
    );
    assert_eq!(std::fs::read(&p).unwrap(), b"new\n");
    assert_no_staging_leftovers(dir.path());
}

#[test]
fn first_fstat_permanent_eio_retains_file_and_discloses_name() {
    // The first post-create `fstat` returns `EIO`. The primitive
    // surfaces `staging file retained: identity could not be verified`
    // with the staging name, leaves the source bytes and identity
    // alone, and keeps exactly one `.ty-fmt-*` entry on disk (we
    // refuse to blind-unlink an entry whose identity we never
    // confirmed).
    let dir = Scratch::new("first-fstat-eio");
    let p = dir.join("a.ty");
    write_file(&p, b"old\n");
    let (orig_dev, orig_ino) = {
        let md = std::fs::metadata(&p).expect("stat source");
        (md.dev(), md.ino())
    };
    let (ident, content) = read_snapshot(&p);
    set_inject_first_fstat(FirstFstatInjection::PermanentEio);
    let r = call_replace(&p, &ident, &content, "new\n");
    let eio_prefix = format!("E:{}:", libc::EIO);
    assert!(
        r.starts_with(&eio_prefix),
        "want exact E:{}: prefix, got {r:?}",
        libc::EIO,
    );
    assert!(
        r.contains("other error"),
        "EIO maps to IoErrKind::Other → 'other error', got {r:?}",
    );
    assert!(
        r.contains("staging file retained: identity could not be verified"),
        "want identity-retained reason, got {r:?}",
    );
    assert_eq!(std::fs::read(&p).unwrap(), b"old\n", "source bytes intact");
    let md_after = std::fs::metadata(&p).expect("stat source after");
    assert_eq!(md_after.dev(), orig_dev, "source dev unchanged");
    assert_eq!(md_after.ino(), orig_ino, "source ino unchanged");
    let name = find_staging_leaf(dir.path()).expect("exactly one staging file retained");
    // Only the retained .ty-fmt-* leaf (next to a.ty) must exist in
    // the directory — no other staging entries slipped in.
    let mut count = 0;
    for e in std::fs::read_dir(dir.path()).expect("read_dir") {
        let e = e.expect("dir entry");
        if e.file_name().to_string_lossy().starts_with(".ty-fmt-") {
            count += 1;
        }
    }
    assert_eq!(count, 1, "exactly one retained staging entry");
    assert!(
        r.contains(&name),
        "error must disclose the retained name {name:?}, got {r:?}",
    );
    // Hand-remove the retained entry so the Scratch cleanup succeeds.
    std::fs::remove_file(dir.path().join(&name)).expect("manual rm");
}

#[test]
fn cleanup_stat_injection_eacces_chains_failure_suffix() {
    // Deterministic cover for the `cleanup stat failed: ...` branch
    // that the DAC-based tests only reach as non-root on Linux. In
    // `DuringReread`, `chmod` the source to 0o600 to mint a baseline
    // mismatch (no clock dependency!). The injected `EACCES` on the
    // cleanup `fstatat` chains `cleanup stat failed: permission
    // denied` after the primary reason.
    let dir = Scratch::new("cleanup-stat-eacces");
    let p = dir.join("a.ty");
    write_file(&p, b"before\n");
    std::fs::set_permissions(&p, PermissionsExt::from_mode(0o644)).expect("chmod 0o644");
    let (ident, content) = read_snapshot(&p);
    let src_for_hook = p.clone();
    set_hook(
        HookPoint::DuringReread,
        Box::new(move || {
            std::fs::set_permissions(&src_for_hook, PermissionsExt::from_mode(0o600))
                .expect("chmod source 0o600");
        }),
    );
    set_inject_cleanup_stat_errno(libc::EACCES);
    let r = call_replace(&p, &ident, &content, "new\n");
    assert!(
        r.starts_with("E:") && r.contains("file changed on disk"),
        "want primary file-changed reason, got {r:?}",
    );
    assert!(
        r.contains("cleanup stat failed: permission denied"),
        "want 'cleanup stat failed: permission denied', got {r:?}",
    );
    let after = std::fs::metadata(&p).expect("stat source after");
    assert_eq!(after.mode() & 0o7777, 0o600, "source now 0o600");
    assert_eq!(std::fs::read(&p).unwrap(), b"before\n", "bytes intact");
    // The abort fires *after* staging write+readback, so the staging
    // file on disk carries the formatted "new\n" bytes. With cleanup
    // fstat swapped for EACCES, exactly one `.ty-fmt-*` must survive
    // with the written bytes — then remove it so the dir drop works.
    let leaf = assert_single_leftover(dir.path(), b"new\n");
    std::fs::remove_file(&leaf.path).expect("clean injected leftover");
}

#[test]
fn cleanup_stat_injection_enoent_has_no_cleanup_suffix() {
    // Same deterministic primary trigger, but inject `ENOENT` on the
    // cleanup `fstatat`: the `ENOENT` arm of the match must not emit
    // `cleanup stat failed:` since there is nothing left to clean up.
    let dir = Scratch::new("cleanup-stat-enoent");
    let p = dir.join("a.ty");
    write_file(&p, b"before\n");
    std::fs::set_permissions(&p, PermissionsExt::from_mode(0o644)).expect("chmod 0o644");
    let (ident, content) = read_snapshot(&p);
    let src_for_hook = p.clone();
    set_hook(
        HookPoint::DuringReread,
        Box::new(move || {
            std::fs::set_permissions(&src_for_hook, PermissionsExt::from_mode(0o600))
                .expect("chmod source 0o600");
        }),
    );
    set_inject_cleanup_stat_errno(libc::ENOENT);
    let r = call_replace(&p, &ident, &content, "new\n");
    // ENOENT on the cleanup `fstatat` means the staging entry is
    // already gone: `abort_with_reason` returns `err_reason(reason)`
    // verbatim, with no numeric errno field and no cleanup suffix.
    assert_eq!(
        r, "E:file changed on disk during formatting",
        "ENOENT cleanup must emit the primary reason alone, got {r:?}",
    );
    // Same window as the EACCES sibling: staging write+readback has
    // already landed "new\n", and the injected ENOENT means cleanup
    // never unlinks it. Exactly one leftover with those bytes.
    let leaf = assert_single_leftover(dir.path(), b"new\n");
    std::fs::remove_file(&leaf.path).expect("clean injected leftover");
}

#[test]
fn replaced_before_pin_preserves_impostor() {
    // Before `pin_fd` opens, a racer unlinks the staging file and
    // drops an impostor at the same name with a different inode. The
    // pre-pin identity check catches this, surfaces
    // "staging file replaced before pinning" with the substituted
    // cleanup-skipped suffix, and leaves the impostor byte-for-byte
    // at its `(dev, ino)` under the staging name.
    let dir = Scratch::new("replaced-before-pin");
    let p = dir.join("a.ty");
    write_file(&p, b"before\n");
    let (ident, content) = read_snapshot(&p);
    let parent = dir.path().to_path_buf();
    use std::sync::{Arc, Mutex};
    let impostor_id: Arc<Mutex<Option<(std::path::PathBuf, u64, u64)>>> =
        Arc::new(Mutex::new(None));
    let imp_hook = Arc::clone(&impostor_id);
    set_hook(
        HookPoint::BeforeOpenPin,
        Box::new(move || {
            if let Some((path, _, _, _)) = locate_temp_file(&parent) {
                let elsewhere = parent.join(".tyfmt-pin-impostor-src");
                std::fs::write(&elsewhere, b"PIN_IMPOSTOR\n").expect("write impostor");
                std::fs::set_permissions(&elsewhere, PermissionsExt::from_mode(0o600))
                    .expect("chmod impostor");
                std::fs::remove_file(&path).expect("remove staging");
                std::fs::rename(&elsewhere, &path).expect("rename impostor");
                let md = std::fs::metadata(&path).expect("stat impostor");
                *imp_hook.lock().unwrap() = Some((path, md.dev(), md.ino()));
            }
        }),
    );
    let r = call_replace(&p, &ident, &content, "new\n");
    assert!(r.starts_with("E:"), "want E:... prefix, got {r:?}");
    assert!(
        r.contains("staging file replaced before pinning"),
        "want pre-pin refusal reason, got {r:?}",
    );
    assert!(
        r.contains("cleanup skipped: staging entry replaced"),
        "want substitution cleanup-skipped suffix, got {r:?}",
    );
    assert_eq!(std::fs::read(&p).unwrap(), b"before\n", "source intact");
    let (path, dev, ino) = impostor_id.lock().unwrap().clone().expect("hook ran");
    let md = std::fs::metadata(&path).expect("impostor survives");
    assert_eq!(md.dev(), dev, "impostor dev stable");
    assert_eq!(md.ino(), ino, "impostor ino stable");
    assert_eq!(std::fs::read(&path).unwrap(), b"PIN_IMPOSTOR\n");
}

#[test]
fn pin_open_failure_chains_cleanup_error() {
    // Delete the staging file and drop a symlink at the same name
    // before `pin_fd` opens: the `openat(O_NOFOLLOW)` returns `ELOOP`,
    // and with an injected `EACCES` on the cleanup `fstatat` the
    // primary errno and the cleanup suffix both show up in the
    // chained error.
    let dir = Scratch::new("pin-open-fail");
    let p = dir.join("a.ty");
    write_file(&p, b"before\n");
    let (ident, content) = read_snapshot(&p);
    let parent = dir.path().to_path_buf();
    set_hook(
        HookPoint::BeforeOpenPin,
        Box::new(move || {
            if let Some((path, _, _, _)) = locate_temp_file(&parent) {
                let decoy = parent.join(".tyfmt-decoy-target");
                std::fs::write(&decoy, b"DECOY\n").expect("write decoy");
                std::fs::remove_file(&path).expect("remove staging");
                std::os::unix::fs::symlink(&decoy, &path).expect("symlink");
            }
        }),
    );
    set_inject_cleanup_stat_errno(libc::EACCES);
    let decoy_path = dir.path().join(".tyfmt-decoy-target");
    let r = call_replace(&p, &ident, &content, "new\n");
    let eloop_prefix = format!("E:{}:", libc::ELOOP);
    assert!(
        r.starts_with(&eloop_prefix),
        "want exact E:{}: prefix for ELOOP, got {r:?}",
        libc::ELOOP,
    );
    assert!(
        r.contains("cleanup stat failed: permission denied"),
        "want cleanup-stat-failed suffix, got {r:?}",
    );
    assert_eq!(std::fs::read(&p).unwrap(), b"before\n", "source intact");
    // The injected EACCES stopped cleanup before any unlink, so the
    // symlink the hook planted at the staging name must still be a
    // symlink pointing at the decoy — and the decoy's bytes must be
    // the ones the hook wrote.
    let name = find_staging_leaf(dir.path()).expect("staging symlink retained");
    let staging_path = dir.path().join(&name);
    let ft = std::fs::symlink_metadata(&staging_path)
        .expect("symlink_metadata on retained staging entry")
        .file_type();
    assert!(
        ft.is_symlink(),
        "retained staging entry must still be a symlink, got {ft:?}",
    );
    let target = std::fs::read_link(&staging_path).expect("read_link on retained staging entry");
    assert_eq!(
        target, decoy_path,
        "retained symlink must still point at the decoy",
    );
    assert_eq!(
        std::fs::read(&decoy_path).unwrap(),
        b"DECOY\n",
        "decoy bytes must survive the aborted rewrite",
    );
    let _ = std::fs::remove_file(&staging_path);
    let _ = std::fs::remove_file(&decoy_path);
}

#[test]
fn close_error_before_rename_aborts_and_cleans_strictly() {
    // The `EIO` injection into the explicit `close(write_fd)` makes
    // the abort chain report `E:<EIO>:other error` — the numeric
    // errno (whatever `libc::EIO` is on this platform) followed by
    // the `IoErrKind::Other` reason, since EIO maps to `Other` rather
    // than a named kind. The source bytes and `(dev, ino)` stay
    // unchanged, and cleanup leaves zero leftovers.
    use super::super::set_inject_close_error;
    let dir = Scratch::new("close-err-strict");
    let p = dir.join("a.ty");
    write_file(&p, b"before\n");
    let (orig_dev, orig_ino) = {
        let md = std::fs::metadata(&p).expect("stat source");
        (md.dev(), md.ino())
    };
    let (ident, content) = read_snapshot(&p);
    set_inject_close_error(libc::EIO);
    let r = call_replace(&p, &ident, &content, "new\n");
    // Full-string equality: cleanup is identity-matched and unlinks
    // the staging entry, so the abort chain is exactly the `abort_with`
    // output with no cleanup suffix. `IoErrKind::from_errno(EIO)` maps
    // to `IoErrKind::Other`, which reports `other error`.
    assert_eq!(
        r,
        format!("E:{}:other error", libc::EIO),
        "close-EIO abort must be exact, got {r:?}",
    );
    assert_eq!(std::fs::read(&p).unwrap(), b"before\n");
    let md_after = std::fs::metadata(&p).expect("stat source after");
    assert_eq!(md_after.dev(), orig_dev);
    assert_eq!(md_after.ino(), orig_ino);
    assert_no_staging_leftovers(dir.path());
}

#[test]
fn staging_file_equal_length_overwrite_during_source_reread_is_refused() {
    // Between the end of the staging write/readback and the start of
    // the source re-read the staging file is still 0o600. The
    // `DuringReread` hook races into the staging directory and
    // equal-length-overwrites its bytes, then pushes `mtime` forward
    // with `utimensat` so coarse-grained filesystems still see the
    // flip. The pre-fchmod private-period re-stat on the pin fd must
    // catch this, refuse with "staging file changed before rename",
    // leave the source byte-for-byte, and clean up the staging file.
    let dir = Scratch::new("staging-reread-overwrite");
    let p = dir.join("a.ty");
    write_file(&p, b"before\n");
    let (ident, content) = read_snapshot(&p);
    let parent = dir.path().to_path_buf();
    set_hook(
        HookPoint::DuringReread,
        Box::new(move || {
            if let Some((path, _, _, _)) = locate_temp_file(&parent) {
                let mut f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
                f.write_all(b"RACED!\n").expect("overwrite staging");
                let cp = CString::new(path.to_str().unwrap()).unwrap();
                let now = std::time::SystemTime::now() + std::time::Duration::from_secs(1);
                let dur = now.duration_since(std::time::UNIX_EPOCH).unwrap();
                let ts = libc::timespec {
                    tv_sec: dur.as_secs() as libc::time_t,
                    tv_nsec: dur.subsec_nanos() as _,
                };
                let times: [libc::timespec; 2] = [ts, ts];
                // SAFETY: `cp` is NUL-terminated; `times` is a 2-elem array.
                let rc = unsafe { libc::utimensat(libc::AT_FDCWD, cp.as_ptr(), times.as_ptr(), 0) };
                assert_eq!(rc, 0, "utimensat on staging must succeed");
                let md = std::fs::metadata(&path).unwrap();
                assert_eq!(
                    md.permissions().mode() & 0o7777,
                    0o600,
                    "staging must still be 0o600 during the reread window",
                );
            }
        }),
    );
    let r = call_replace(&p, &ident, &content, "later!\n");
    assert!(r.starts_with("E:"), "want E:... prefix, got {r:?}");
    assert!(
        r.contains("staging file changed before rename")
            || r.contains("staging file lost its metadata"),
        "want staging-reread refusal reason, got {r:?}",
    );
    assert_eq!(std::fs::read(&p).unwrap(), b"before\n");
    let _ = std::fs::set_permissions(dir.path(), PermissionsExt::from_mode(0o700));
    assert_no_staging_leftovers(dir.path());
}

#[test]
fn inject_staging_acl_cleans_through_identity_path() {
    // Simulate "fresh staging file inherited an extended ACL" via the
    // test injection so the post-create ACL check surfaces its own
    // reason and the identity-matched `cleanup_temp_file` unlinks the
    // staging entry (we no longer route this through
    // `AfterCreateNoIdent` — the first fstat already captured
    // `(dev, ino)`).
    let dir = Scratch::new("acl-clean");
    let p = dir.join("a.ty");
    write_file(&p, b"before\n");
    let (ident, content) = read_snapshot(&p);
    set_inject_staging_acl();
    let r = call_replace(&p, &ident, &content, "new\n");
    assert!(r.starts_with("E:"), "want E:... prefix, got {r:?}");
    assert!(
        r.contains("staging file inherited extended ACL"),
        "want the ACL-specific reason, got {r:?}",
    );
    assert!(
        !r.contains("cleanup"),
        "identity-matched cleanup must leave no suffix, got {r:?}",
    );
    assert_eq!(std::fs::read(&p).unwrap(), b"before\n", "source intact");
    assert_no_staging_leftovers(dir.path());
}

#[test]
fn inject_staging_acl_chains_cleanup_stat_failed_suffix() {
    // Same primary reason as above, plus an injected `EACCES` on the
    // cleanup `fstatat`: the unified abort path surfaces the ACL
    // reason followed by the chained `cleanup stat failed:` suffix.
    let dir = Scratch::new("acl-clean-eacces");
    let p = dir.join("a.ty");
    write_file(&p, b"before\n");
    let (ident, content) = read_snapshot(&p);
    set_inject_staging_acl();
    set_inject_cleanup_stat_errno(libc::EACCES);
    let r = call_replace(&p, &ident, &content, "new\n");
    assert!(r.starts_with("E:"), "want E:... prefix, got {r:?}");
    assert!(
        r.contains("staging file inherited extended ACL"),
        "want the ACL-specific reason, got {r:?}",
    );
    assert!(
        r.contains("cleanup stat failed: permission denied"),
        "want cleanup-stat-failed suffix after ACL abort, got {r:?}",
    );
    assert_eq!(std::fs::read(&p).unwrap(), b"before\n", "source intact");
    // ACL abort fires *before* `write_all_chunked`, so the single
    // retained `.ty-fmt-*` staging entry carries zero bytes. Clean
    // up manually since the injected EACCES skipped the unlink.
    let leaf = assert_single_leftover(dir.path(), b"");
    std::fs::remove_file(&leaf.path).expect("clean injected leftover");
}

#[test]
fn mode_widened_before_pin_writes_zero_bytes() {
    // In `BeforeOpenPin`, a racer `chmod`s the staging file from the
    // kernel-authoritative 0o600 up to 0o644 and holds a read-only
    // handle on it. `pin_fd` opens on the same inode, so the dev/ino
    // identity still matches — but the full private-period recheck
    // through the pin sees the 0o644 widening and refuses with
    // "staging file changed before write" before any `write_all`
    // runs. The read-only handle must then read zero bytes.
    let dir = Scratch::new("pre-pin-widen");
    let p = dir.join("a.ty");
    write_file(&p, b"before\n");
    let (ident, content) = read_snapshot(&p);
    let parent = dir.path().to_path_buf();
    use std::sync::{Arc, Mutex};
    let reader_fd: Arc<Mutex<Option<std::fs::File>>> = Arc::new(Mutex::new(None));
    let reader_slot = Arc::clone(&reader_fd);
    set_hook(
        HookPoint::BeforeOpenPin,
        Box::new(move || {
            if let Some((path, _, _, _)) = locate_temp_file(&parent) {
                std::fs::set_permissions(&path, PermissionsExt::from_mode(0o644))
                    .expect("widen staging to 0o644");
                let f = std::fs::File::open(&path).expect("open read-only handle on staging");
                *reader_slot.lock().unwrap() = Some(f);
            }
        }),
    );
    let r = call_replace(&p, &ident, &content, "new\n");
    assert!(r.starts_with("E:"), "want E:... prefix, got {r:?}");
    assert!(
        r.contains("staging file changed before write"),
        "want pre-write refusal reason, got {r:?}",
    );
    assert_eq!(std::fs::read(&p).unwrap(), b"before\n", "source intact");
    // The handle the hook held open must report zero bytes — a
    // `write_all` would have landed before the pre-write gate caught
    // the widening.
    let mut f = reader_fd.lock().unwrap().take().expect("hook ran");
    let mut buf: Vec<u8> = Vec::new();
    use std::io::Read;
    f.read_to_end(&mut buf).expect("read staging handle");
    assert_eq!(
        buf.len(),
        0,
        "pre-write refusal must leave the staging bytes empty, got {buf:?}",
    );
    assert_no_staging_leftovers(dir.path());
}
