//! Extended deterministic tests for the identity-locked atomic rewrite:
//! fault-injection coverage for the first post-create `fstat`, the
//! cleanup `fstatat`, and a `DuringReread` equal-length overwrite of the
//! still-private staging file.

use std::ffi::CString;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use super::super::{
    FirstFstatInjection, HookPoint, set_hook, set_inject_cleanup_stat_errno, set_inject_first_fstat,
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

#[test]
fn first_fstat_eintr_retries_and_succeeds() {
    // The very first post-create `fstat` returns `EINTR` once; the
    // second call falls through to the real syscall and succeeds, so
    // the whole rewrite publishes normally.
    let dir = Scratch::new("first-fstat-eintr");
    let p = dir.join("a.ty");
    write_file(&p, b"old\n");
    let (ident, content) = read_snapshot(&p);
    set_inject_first_fstat(FirstFstatInjection::EintrThenOk);
    let r = call_replace(&p, &ident, &content, "new\n");
    assert_eq!(r, "", "EINTR must retry transparently: got {r:?}");
    assert_eq!(std::fs::read(&p).unwrap(), b"new\n");
    assert_no_staging_leftovers(dir.path());
}

#[test]
fn first_fstat_permanent_eio_retains_file_and_discloses_name() {
    // The first post-create `fstat` keeps returning `EIO`. The
    // primitive must surface the specific "identity could not be
    // verified" reason and leave the staging entry on disk under its
    // visible name (we refuse to blind-unlink an entry whose identity
    // we never confirmed).
    let dir = Scratch::new("first-fstat-eio");
    let p = dir.join("a.ty");
    write_file(&p, b"old\n");
    let (ident, content) = read_snapshot(&p);
    set_inject_first_fstat(FirstFstatInjection::PermanentEio);
    let r = call_replace(&p, &ident, &content, "new\n");
    assert!(r.starts_with("E:"), "want E:... prefix, got {r:?}");
    assert!(
        r.contains("staging file retained: identity could not be verified"),
        "want identity-retained reason, got {r:?}",
    );
    assert_eq!(std::fs::read(&p).unwrap(), b"old\n");
    let mut leftover: Option<String> = None;
    for entry in std::fs::read_dir(dir.path()).unwrap().flatten() {
        let n = entry.file_name().to_string_lossy().into_owned();
        if n.starts_with(".ty-fmt-") {
            leftover = Some(n);
        }
    }
    let name = leftover.expect("staging file must be retained");
    assert!(
        r.contains(&name),
        "error must disclose the retained name {name:?}, got {r:?}",
    );
    // Clean up manually so Scratch::drop can remove the dir.
    let _ = std::fs::remove_file(dir.path().join(&name));
}

#[test]
fn cleanup_stat_injection_chains_on_any_platform() {
    // Deterministic cover for the `cleanup stat failed:` branch that
    // the DAC-based tests can only reach as non-root on Linux. A
    // mid-flight source mutation refuses, and the injected `EACCES`
    // from the cleanup `fstatat` chains into the primary reason.
    let dir = Scratch::new("cleanup-stat-inject");
    let p = dir.join("a.ty");
    write_file(&p, b"before\n");
    let (ident, content) = read_snapshot(&p);
    let source = p.clone();
    set_hook(
        HookPoint::AfterFirstReadChunk,
        Box::new(move || {
            let _ = std::fs::write(&source, b"RACED!\n");
        }),
    );
    // Program the cleanup_stat errno outside the hook so no re-entrant
    // `HOOKS.borrow_mut()` fires while `fire()` holds the cell.
    set_inject_cleanup_stat_errno(libc::EACCES);
    let r = call_replace(&p, &ident, &content, "new\n");
    assert!(r.starts_with("E:"), "want E:... prefix, got {r:?}");
    assert!(
        r.contains("cleanup stat failed:"),
        "want cleanup stat failed suffix, got {r:?}",
    );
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
                // Also make sure the staging file was still 0o600 at
                // this exact point — the fchmod to baseline's mode
                // only runs *after* the source reverification.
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
