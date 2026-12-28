use std::ffi::{CStr, CString};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use super::super::typhoon_fmt_read_nofollow;
use super::{HookPoint, clear_hooks, set_hook, typhoon_fmt_replace_file};

/// A RAII per-test scratch directory under `/tmp`, canonicalised once and
/// cleaned up on drop. We use `std::fs::create_dir` (not `create_dir_all`)
/// so a surprise leftover with a matching name is a loud failure, not a
/// silent reuse. `Drop` also clears any hooks the test configured.
struct Scratch {
    path: PathBuf,
}

impl Scratch {
    fn new(label: &str) -> Self {
        // SAFETY: `getpid` is always safe.
        let pid = unsafe { libc::getpid() };
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        let base = std::env::temp_dir().join(format!("tyfmt-{label}-{pid}-{nanos}"));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir(&base).expect("create scratch");
        let canon = std::fs::canonicalize(&base).expect("canonicalize scratch");
        Self { path: canon }
    }

    fn join(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
        clear_hooks();
    }
}

fn write_file(path: &Path, bytes: &[u8]) {
    let mut f = std::fs::File::create(path).expect("create");
    f.write_all(bytes).expect("write");
}

fn read_snapshot(path: &Path) -> (String, String) {
    let cpath = CString::new(path.to_str().unwrap()).unwrap();
    // SAFETY: cpath is NUL-terminated.
    let reply = unsafe { typhoon_fmt_read_nofollow(cpath.as_ptr().cast()) };
    // SAFETY: reply is a GC NUL-terminated c_str.
    let text = unsafe { CStr::from_ptr(reply.cast()) }
        .to_str()
        .unwrap()
        .to_owned();
    assert!(text.starts_with("OK:"), "unexpected read reply: {text:?}");
    let nl = text.find('\n').unwrap();
    let ident = text[3..nl].to_owned();
    let content = text[nl + 1..].to_owned();
    (ident, content)
}

fn call_replace(path: &Path, identity: &str, expected_old: &str, new_text: &str) -> String {
    let cpath = CString::new(path.to_str().unwrap()).unwrap();
    let cident = CString::new(identity).unwrap();
    let cold = CString::new(expected_old).unwrap();
    let cnew = CString::new(new_text).unwrap();
    // SAFETY: all CStrings are NUL-terminated.
    let reply = unsafe {
        typhoon_fmt_replace_file(
            cpath.as_ptr().cast(),
            cident.as_ptr().cast(),
            cold.as_ptr().cast(),
            cnew.as_ptr().cast(),
        )
    };
    // SAFETY: reply is a GC NUL-terminated c_str.
    unsafe { CStr::from_ptr(reply.cast()) }
        .to_str()
        .unwrap()
        .to_owned()
}

// -------- Happy / baseline paths -------------------------------------------

#[test]
fn happy_path_rewrites_atomically() {
    let dir = Scratch::new("happy");
    let p = dir.join("a.ty");
    write_file(&p, b"old\n");
    let (ident, content) = read_snapshot(&p);
    let r = call_replace(&p, &ident, &content, "new\n");
    assert_eq!(r, "");
    assert_eq!(std::fs::read(&p).unwrap(), b"new\n");
}

#[test]
fn setgid_02775_parent_normalises_stage_mode() {
    let dir = Scratch::new("setgid");
    // SAFETY: both args valid.
    let rc = unsafe {
        libc::chmod(
            CString::new(dir.path().to_str().unwrap()).unwrap().as_ptr(),
            0o2775 as libc::mode_t,
        )
    };
    if rc != 0 {
        return;
    }
    // Confirm the setgid bit actually took (some tmpfs mounts refuse).
    let got = std::fs::metadata(dir.path()).unwrap().permissions().mode() & 0o7777;
    if got & 0o2000 == 0 {
        return;
    }
    assert_ne!(got & 0o2000, 0, "parent must carry setgid");
    let p = dir.join("a.ty");
    write_file(&p, b"old\n");
    let (ident, content) = read_snapshot(&p);
    let r = call_replace(&p, &ident, &content, "new\n");
    assert_eq!(r, "", "setgid parent must not block the atomic rewrite");
    assert_eq!(std::fs::read(&p).unwrap(), b"new\n");
}

// -------- Mid-flight source changes ----------------------------------------

#[test]
fn mid_flight_source_mutation_before_rename_is_refused() {
    let dir = Scratch::new("mutate");
    let p = dir.join("a.ty");
    write_file(&p, b"before\n");
    let (ident, content) = read_snapshot(&p);
    // Simulate a racer that rewrites the bytes between snapshot and
    // replace: flip the content AFTER the snapshot and then call
    // replace with the *stale* content as `expected_old`. The
    // primitive must detect the mismatch (bytes or metadata) and refuse.
    write_file(&p, b"RACED!\n");
    let r = call_replace(&p, &ident, &content, "new\n");
    assert!(is_change_detected(&r), "want change detected, got {r:?}",);
    assert_eq!(std::fs::read(&p).unwrap(), b"RACED!\n");
}

fn is_change_detected(r: &str) -> bool {
    r.starts_with("E:")
        && (r.contains("file changed on disk") || r.contains("identity token does not match"))
}

#[test]
fn source_gid_only_change_mid_flight_is_refused() {
    // A gid-only mutation *during* replace must abort — the baseline
    // tuple compares uid/gid across the pre/post-read fstat pair.
    // Only exercised under root (changing group requires privilege or
    // supplementary membership). The hook fires after the write to
    // the staging `out` completes, so the source's baseline is already
    // locked and the pre-read fstat must see the gid change.
    // SAFETY: `geteuid` has no preconditions.
    if unsafe { libc::geteuid() } != 0 {
        return;
    }
    let dir = Scratch::new("gid-only");
    let p = dir.join("a.ty");
    write_file(&p, b"content\n");
    use std::os::unix::fs::MetadataExt;
    let orig = std::fs::metadata(&p).unwrap();
    let new_gid: libc::gid_t = if orig.gid() == 0 { 1 } else { 0 };
    let (ident, content) = read_snapshot(&p);
    let source = p.clone();
    set_hook(
        HookPoint::AfterWriteOut,
        Box::new(move || {
            let cp = CString::new(source.to_str().unwrap()).unwrap();
            // SAFETY: cp is NUL-terminated.
            unsafe { libc::chown(cp.as_ptr(), 0 as libc::uid_t, new_gid) };
        }),
    );
    let r = call_replace(&p, &ident, &content, "new\n");
    assert!(
        is_change_detected(&r),
        "gid-only change mid-flight must abort: got {r:?}",
    );
    assert_eq!(std::fs::read(&p).unwrap(), b"content\n");
}

#[test]
fn inode_swap_before_rename_is_refused() {
    let dir = Scratch::new("inode-swap");
    let p = dir.join("a.ty");
    write_file(&p, b"old\n");
    let (ident, content) = read_snapshot(&p);
    let alt = dir.join("alt.ty");
    write_file(&alt, content.as_bytes());
    std::fs::rename(&alt, &p).expect("swap");
    let r = call_replace(&p, &ident, &content, "new\n");
    assert!(is_change_detected(&r), "want change detected, got {r:?}",);
}

#[test]
fn unlink_before_rename_is_refused() {
    let dir = Scratch::new("unlink");
    let p = dir.join("a.ty");
    write_file(&p, b"content\n");
    let (ident, content) = read_snapshot(&p);
    std::fs::remove_file(&p).expect("unlink");
    let r = call_replace(&p, &ident, &content, "new\n");
    assert!(
        r.starts_with("E:"),
        "want E:... for a vanished source, got {r:?}",
    );
}

#[test]
fn extra_hardlink_before_rename_is_refused() {
    let dir = Scratch::new("hardlink");
    let p = dir.join("a.ty");
    write_file(&p, b"content\n");
    let (ident, content) = read_snapshot(&p);
    let b = dir.join("b.ty");
    std::fs::hard_link(&p, &b).expect("hardlink");
    let r = call_replace(&p, &ident, &content, "new\n");
    assert!(
        r.starts_with("E:"),
        "want E:... for an added hard link, got {r:?}",
    );
}

#[test]
fn mode_change_before_rename_is_refused() {
    let dir = Scratch::new("mode");
    let p = dir.join("a.ty");
    // Pin the baseline mode explicitly before snapshotting so we are
    // not at the mercy of the process umask.
    write_file(&p, b"content\n");
    std::fs::set_permissions(&p, PermissionsExt::from_mode(0o644)).expect("chmod baseline");
    assert_eq!(
        std::fs::metadata(&p).unwrap().permissions().mode() & 0o7777,
        0o644,
        "baseline mode must be 0o644",
    );
    let (ident, content) = read_snapshot(&p);
    std::fs::set_permissions(&p, PermissionsExt::from_mode(0o600)).expect("chmod");
    let r = call_replace(&p, &ident, &content, "new\n");
    assert!(is_change_detected(&r), "want change detected, got {r:?}",);
}

// -------- Hook-driven deterministic scenarios ------------------------------

fn locate_stage_dir(parent: &Path) -> Option<PathBuf> {
    let rd = std::fs::read_dir(parent).ok()?;
    for e in rd.flatten() {
        let n = e.file_name();
        if n.to_string_lossy().starts_with(".ty-fmt-") {
            return Some(e.path());
        }
    }
    None
}

#[test]
fn pre_existing_out_is_not_deleted_on_excl_failure() {
    // After the staging dir is created but before we touch `out`, a
    // racer drops a stray `out` of its own into the stage dir. The
    // subsequent `openat(O_EXCL)` must fail, and cleanup must NOT
    // unlink the stray `out`: we never recorded its identity.
    let dir = Scratch::new("stale-out");
    let p = dir.join("a.ty");
    write_file(&p, b"old\n");
    let (ident, content) = read_snapshot(&p);
    let parent = dir.path().to_path_buf();
    let witness_name = ".tyfmt-witness";
    let witness = parent.join(witness_name);
    write_file(&witness, b"STRAY\n");
    set_hook(
        HookPoint::BeforeCreateOut,
        Box::new(move || {
            if let Some(staging) = locate_stage_dir(&parent) {
                let out = staging.join("out");
                let _ = std::fs::write(&out, b"STRAY\n");
            }
        }),
    );
    let r = call_replace(&p, &ident, &content, "new\n");
    assert!(r.starts_with("E:"), "want E:..., got {r:?}");
    // The witness in the parent dir must still exist — nothing in the
    // parent was ever ours to delete.
    assert!(witness.exists(), "pre-dropped neighbours must survive");
}

#[test]
fn published_then_cleanup_failure_returns_warning() {
    // Program a hook that races a deletion of the staging dir right
    // before our post-publish cleanup — the subsequent unlinkat sees
    // ENOENT and must surface a `W:` warning (not `E:`).
    let dir = Scratch::new("cleanup-fail");
    let p = dir.join("a.ty");
    write_file(&p, b"old\n");
    let (ident, content) = read_snapshot(&p);
    let parent = dir.path().to_path_buf();
    set_hook(
        HookPoint::BeforePostPublishCleanup,
        Box::new(move || {
            if let Some(staging) = locate_stage_dir(&parent) {
                let _ = std::fs::remove_dir_all(&staging);
            }
        }),
    );
    let r = call_replace(&p, &ident, &content, "new\n");
    // The rename did succeed before the hook fired.
    assert_eq!(std::fs::read(&p).unwrap(), b"new\n");
    assert!(
        r.starts_with("W:") && r.contains("published"),
        "want W:... published, got {r:?}",
    );
}

#[test]
fn stage_dir_replaced_before_rename_preserves_the_impostor() {
    // Program a hook that swaps the staging directory for an unrelated
    // `0o755` directory right before the rename. The replace may still
    // succeed via the pinned `stage_dir_fd` (the inode is unchanged
    // through the fd), but the on-disk directory under our stage name
    // is the 0o755 impostor; cleanup must NOT delete it.
    let dir = Scratch::new("stage-swap");
    let p = dir.join("a.ty");
    write_file(&p, b"old\n");
    let (ident, content) = read_snapshot(&p);
    let parent = dir.path().to_path_buf();
    set_hook(
        HookPoint::BeforeRename,
        Box::new(move || {
            if let Some(staging) = locate_stage_dir(&parent) {
                let alt = parent.join(".tyfmt-impostor");
                let _ = std::fs::create_dir(&alt);
                let _ = std::fs::set_permissions(&alt, PermissionsExt::from_mode(0o755));
                // Keep our stage dir's inode alive for the fd, but
                // replace the directory entry with the impostor.
                let orig_renamed = parent.join(".tyfmt-stage-moved");
                let _ = std::fs::rename(&staging, &orig_renamed);
                let _ = std::fs::rename(&alt, &staging);
                // Clean up the relocated real stage dir — it has no
                // directory entry we care about any more.
                let _ = std::fs::remove_dir_all(&orig_renamed);
            }
        }),
    );
    let _r = call_replace(&p, &ident, &content, "new\n");
    // Walk the parent: any `.ty-fmt-*` entry must still be the 0o755
    // impostor (not removed by cleanup).
    if let Ok(rd) = std::fs::read_dir(dir.path()) {
        for e in rd.flatten() {
            let n = e.file_name();
            if n.to_string_lossy().starts_with(".ty-fmt-") {
                let mode = e.metadata().unwrap().permissions().mode() & 0o7777;
                assert_eq!(
                    mode, 0o755,
                    "an unrelated 0o755 directory must survive: mode={mode:o}",
                );
            }
        }
    }
}

#[test]
fn substituted_out_before_rename_is_refused_and_preserved() {
    // The hook fires BEFORE the primitive's final `fstatat(stage_dir_fd,
    // "out")` gate. We unlink our own `out` and drop a stranger in its
    // place. The primitive must refuse with the specific reason, must
    // not rename anything, and must NOT delete the impostor.
    let dir = Scratch::new("out-swap");
    let p = dir.join("a.ty");
    write_file(&p, b"before\n");
    let (ident, content) = read_snapshot(&p);
    let parent = dir.path().to_path_buf();
    set_hook(
        HookPoint::BeforeRename,
        Box::new(move || {
            if let Some(staging) = locate_stage_dir(&parent) {
                let out = staging.join("out");
                let _ = std::fs::remove_file(&out);
                // Drop a size-different stranger with distinct content.
                let _ = std::fs::write(&out, b"IMPOSTOR\n");
            }
        }),
    );
    let r = call_replace(&p, &ident, &content, "new\n");
    assert!(
        r.starts_with("E:") && r.contains("staging file replaced before rename"),
        "want the pre-rename gate reason, got {r:?}",
    );
    // The source stayed at its original bytes — no rename happened.
    assert_eq!(std::fs::read(&p).unwrap(), b"before\n");
    // And the impostor must still be sitting in the staging dir.
    let staging = locate_stage_dir(dir.path()).expect("stage dir");
    let impostor = staging.join("out");
    assert!(impostor.exists(), "impostor must be preserved");
    assert_eq!(std::fs::read(&impostor).unwrap(), b"IMPOSTOR\n");
}

#[test]
fn during_reread_equal_length_overwrite_is_refused() {
    // An attacker that rewrites the source with equal-length but
    // different bytes between the pre-read fstat and the post-read
    // fstat would otherwise slip past a size check. The full
    // `baseline_meta` comparison catches it via `mtime_nsec`/`ctime_nsec`.
    let dir = Scratch::new("reread");
    let p = dir.join("a.ty");
    write_file(&p, b"content\n");
    let (ident, content) = read_snapshot(&p);
    let source = p.clone();
    set_hook(
        HookPoint::DuringReread,
        Box::new(move || {
            // Equal-length overwrite: 8 bytes in, 8 bytes out.
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(&source)
                .expect("reopen");
            let _ = f.write_all(b"RACED!!\n");
        }),
    );
    let r = call_replace(&p, &ident, &content, "new\n");
    assert!(
        is_change_detected(&r),
        "equal-length mid-reread overwrite must abort: got {r:?}",
    );
}

#[test]
fn pre_publish_cleanup_failure_chains_in_error() {
    // The pre-rename baseline check fails (source's mode flipped
    // between snapshot and publish) AND the staging directory's
    // entry was replaced by an unrelated inode in the meantime.
    // `abort_with_reason` must report both the primary reason and
    // the composed cleanup-failed suffix.
    let dir = Scratch::new("chain");
    let p = dir.join("a.ty");
    write_file(&p, b"content\n");
    std::fs::set_permissions(&p, PermissionsExt::from_mode(0o644)).expect("chmod");
    let (ident, content) = read_snapshot(&p);
    let parent = dir.path().to_path_buf();
    // `DuringReread` fires *after* the pre-read fstat and *before*
    // the post-read fstat / dir_st check. Any field we mutate here
    // is caught at the post-read checks — `abort_with_reason`
    // enters cleanup. In the same hook we substitute the staging
    // directory for an unrelated inode so cleanup sees a mismatched
    // `(dev, ino)` and surfaces the composed "cleanup failed:
    // staging entry replaced mid-flight" suffix.
    set_hook(
        HookPoint::DuringReread,
        Box::new(move || {
            let source = parent.join("a.ty");
            // A mtime flip would already fail the full baseline: we
            // use a mode flip which is easier to assert.
            let _ = std::fs::set_permissions(&source, PermissionsExt::from_mode(0o600));
            if let Some(staging) = locate_stage_dir(&parent) {
                let alt = parent.join(".tyfmt-chain-alt");
                let _ = std::fs::create_dir(&alt);
                let _ = std::fs::set_permissions(&alt, PermissionsExt::from_mode(0o700));
                let moved = parent.join(".tyfmt-chain-moved");
                let _ = std::fs::rename(&staging, &moved);
                let _ = std::fs::rename(&alt, &staging);
                let _ = std::fs::remove_dir_all(&moved);
            }
        }),
    );
    let r = call_replace(&p, &ident, &content, "new\n");
    assert!(r.starts_with("E:"), "want E:... prefix, got {r:?}");
    assert!(
        r.contains("file changed on disk"),
        "want primary-reason text, got {r:?}",
    );
    assert!(
        r.contains("cleanup failed:"),
        "want chained cleanup suffix, got {r:?}",
    );
    assert_eq!(std::fs::read(&p).unwrap(), b"content\n");
}

#[test]
fn stage_dir_inheriting_default_acl_is_refused_and_cleaned_up() {
    // A parent default ACL would stamp an extended ACL onto any
    // directory we `mkdirat` under it. `create_stage_dir` must refuse
    // the inherited ACL *and* clean up the fresh stage dir it just
    // created (it is unambiguously ours).
    if !cfg!(target_os = "linux") {
        return;
    }
    // SAFETY: `geteuid` has no preconditions.
    if unsafe { libc::geteuid() } != 0 {
        return;
    }
    let dir = Scratch::new("default-acl");
    // Install a default ACL on the parent directory so any fresh
    // sub-directory inherits it.
    let out = std::process::Command::new("setfacl")
        .args(["-d", "-m", "u:nobody:rwx", dir.path().to_str().unwrap()])
        .output();
    match out {
        Ok(o) if o.status.success() => {}
        _ => return,
    }
    let p = dir.join("a.ty");
    write_file(&p, b"content\n");
    let (ident, content) = read_snapshot(&p);
    let r = call_replace(&p, &ident, &content, "new\n");
    assert!(
        r.starts_with("E:"),
        "default-ACL inherited stage dir must refuse, got {r:?}",
    );
    // The source bytes are untouched.
    assert_eq!(std::fs::read(&p).unwrap(), b"content\n");
    // Walk the parent: no `.ty-fmt-*` entry must be left over — our
    // cleanup fired because the stage dir was ours (we just mkdir'd it).
    let mut leaked = false;
    if let Ok(rd) = std::fs::read_dir(dir.path()) {
        for e in rd.flatten() {
            if e.file_name().to_string_lossy().starts_with(".ty-fmt-") {
                leaked = true;
            }
        }
    }
    assert!(
        !leaked,
        "fresh stage dir inheriting an ACL must be cleaned up"
    );
}

#[test]
fn posix_acl_on_source_is_refused() {
    // Linux-only: apply a POSIX ACL to the source and confirm the
    // replace refuses. On macOS and BSDs the ACL path differs; skip.
    if !cfg!(target_os = "linux") {
        return;
    }
    // SAFETY: `geteuid` has no preconditions.
    if unsafe { libc::geteuid() } != 0 {
        return;
    }
    let dir = Scratch::new("acl");
    let p = dir.join("a.ty");
    write_file(&p, b"content\n");
    let out = std::process::Command::new("setfacl")
        .args(["-m", "u:nobody:r--", p.to_str().unwrap()])
        .output();
    match out {
        Ok(o) if o.status.success() => {}
        _ => return,
    }
    let (ident, content) = read_snapshot(&p);
    let r = call_replace(&p, &ident, &content, "new\n");
    assert!(
        r.starts_with("E:") && r.contains("ACL"),
        "want E:... extended ACL, got {r:?}",
    );
    assert_eq!(std::fs::read(&p).unwrap(), b"content\n");
}
