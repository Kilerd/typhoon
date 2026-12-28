use std::ffi::{CStr, CString};
use std::io::Write;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use super::super::{typhoon_fmt_list_dir_nofollow, typhoon_fmt_read_nofollow};
use super::{
    FirstFstatInjection, HookPoint, clear_hooks, set_candidate_name, set_hook,
    set_inject_cleanup_stat_errno, set_inject_close_error, set_inject_first_fstat,
    typhoon_fmt_replace_file,
};

static SCRATCH_COUNTER: AtomicU64 = AtomicU64::new(0);

/// A RAII per-test scratch directory under `/tmp`. The constructor
/// only *creates* a directory — it never deletes anything beforehand,
/// and retries on `AlreadyExists` with a fresh counter+PID+nanosecond
/// suffix so a surprise collision cannot clobber an unrelated path.
struct Scratch {
    path: PathBuf,
}

impl Scratch {
    fn new(label: &str) -> Self {
        // SAFETY: `getpid` is always safe.
        let pid = unsafe { libc::getpid() };
        for _ in 0..64 {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0);
            let seq = SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed);
            let base = std::env::temp_dir().join(format!("tyfmt-{label}-{pid}-{nanos}-{seq}"));
            match std::fs::create_dir(&base) {
                Ok(_) => {
                    let canon = std::fs::canonicalize(&base).expect("canonicalize scratch");
                    return Self { path: canon };
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("create scratch {base:?}: {e}"),
            }
        }
        panic!("could not find a free scratch directory after 64 tries");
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
        // Best-effort restore of parent permissions so the recursive
        // delete can traverse.
        let _ = std::fs::set_permissions(&self.path, PermissionsExt::from_mode(0o700));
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

fn locate_temp_file(parent: &Path) -> Option<(PathBuf, u64, u64, Vec<u8>)> {
    let rd = std::fs::read_dir(parent).ok()?;
    for e in rd.flatten() {
        let n = e.file_name();
        if n.to_string_lossy().starts_with(".ty-fmt-") {
            let p = e.path();
            let md = std::fs::metadata(&p).ok()?;
            let bytes = std::fs::read(&p).unwrap_or_default();
            return Some((p, md.dev(), md.ino(), bytes));
        }
    }
    None
}

fn is_change_detected(r: &str) -> bool {
    r.starts_with("E:")
        && (r.contains("file changed on disk") || r.contains("identity token does not match"))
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
    for entry in std::fs::read_dir(dir.path()).unwrap().flatten() {
        assert!(
            !entry.file_name().to_string_lossy().starts_with(".ty-fmt-"),
            "no staging leftovers: {entry:?}",
        );
    }
}

// -------- Mid-flight source changes ----------------------------------------

#[test]
fn mid_flight_source_mutation_before_rename_is_refused() {
    let dir = Scratch::new("mutate");
    let p = dir.join("a.ty");
    write_file(&p, b"before\n");
    let (ident, content) = read_snapshot(&p);
    write_file(&p, b"RACED!\n");
    let r = call_replace(&p, &ident, &content, "new\n");
    assert!(is_change_detected(&r), "want change detected, got {r:?}");
    assert_eq!(std::fs::read(&p).unwrap(), b"RACED!\n");
}

#[test]
fn source_gid_only_change_mid_flight_is_refused() {
    // SAFETY: `geteuid` has no preconditions.
    if unsafe { libc::geteuid() } != 0 {
        return;
    }
    let dir = Scratch::new("gid-only");
    let p = dir.join("a.ty");
    write_file(&p, b"content\n");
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
    assert!(is_change_detected(&r), "want change detected, got {r:?}");
}

#[test]
fn unlink_before_rename_is_refused() {
    let dir = Scratch::new("unlink");
    let p = dir.join("a.ty");
    write_file(&p, b"content\n");
    let (ident, content) = read_snapshot(&p);
    std::fs::remove_file(&p).expect("unlink");
    let r = call_replace(&p, &ident, &content, "new\n");
    assert!(r.starts_with("E:"), "want E:..., got {r:?}");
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
    assert!(r.starts_with("E:"), "want E:..., got {r:?}");
}

#[test]
fn mode_change_before_rename_is_refused() {
    let dir = Scratch::new("mode");
    let p = dir.join("a.ty");
    write_file(&p, b"content\n");
    std::fs::set_permissions(&p, PermissionsExt::from_mode(0o644)).expect("baseline mode");
    assert_eq!(
        std::fs::metadata(&p).unwrap().permissions().mode() & 0o7777,
        0o644,
    );
    let (ident, content) = read_snapshot(&p);
    std::fs::set_permissions(&p, PermissionsExt::from_mode(0o600)).expect("chmod");
    let r = call_replace(&p, &ident, &content, "new\n");
    assert!(is_change_detected(&r), "want change detected, got {r:?}");
}

// -------- Staging file lifecycle -------------------------------------------

#[test]
fn preexisting_name_collision_preserves_the_stranger() {
    // Force `create_temp_file` to try one exact name first that we
    // have pre-dropped with `"STRAY"`. The `O_EXCL` arm must refuse
    // to reuse that entry, retry under a fresh random suffix, and
    // leave the stranger byte-for-byte at the same `(dev, ino)`.
    let dir = Scratch::new("collide");
    let p = dir.join("a.ty");
    write_file(&p, b"old\n");
    let collision = dir.join(".ty-fmt-fixedcollision");
    write_file(&collision, b"STRAY\n");
    let md = std::fs::metadata(&collision).unwrap();
    let orig_dev = md.dev();
    let orig_ino = md.ino();
    set_candidate_name(b".ty-fmt-fixedcollision");
    let (ident, content) = read_snapshot(&p);
    let r = call_replace(&p, &ident, &content, "new\n");
    assert_eq!(r, "", "replace must still succeed after EEXIST retry");
    assert_eq!(std::fs::read(&p).unwrap(), b"new\n");
    let md_after = std::fs::metadata(&collision).expect("collision entry must survive");
    assert_eq!(md_after.dev(), orig_dev, "collision dev must not change");
    assert_eq!(md_after.ino(), orig_ino, "collision ino must not change");
    assert_eq!(
        std::fs::read(&collision).unwrap(),
        b"STRAY\n",
        "collision bytes must be intact",
    );
}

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
fn substituted_temp_before_rename_is_refused_and_preserved() {
    // Fire BEFORE the final `fstatat(parent, temp.name)` so we can
    // unlink our own staging entry and drop an impostor at the same
    // name. The primitive refuses with the specific reason, chains
    // the substitution cleanup-skipped suffix, and leaves the
    // impostor intact byte-for-byte and `(dev, ino)`-stable.
    let dir = Scratch::new("temp-swap");
    let p = dir.join("a.ty");
    write_file(&p, b"before\n");
    let (ident, content) = read_snapshot(&p);
    let parent = dir.path().to_path_buf();
    use std::sync::{Arc, Mutex};
    let impostor_id: Arc<Mutex<Option<(PathBuf, u64, u64)>>> = Arc::new(Mutex::new(None));
    let impostor_id_hook = Arc::clone(&impostor_id);
    set_hook(
        HookPoint::BeforeRename,
        Box::new(move || {
            if let Some((path, _, _, _)) = locate_temp_file(&parent) {
                // Guarantee the impostor has a DIFFERENT inode:
                // write it somewhere else first, then atomically
                // rename it into our staging name. The rename
                // moves the inode without any chance of reuse.
                let elsewhere = parent.join(".tyfmt-impostor-src");
                let _ = std::fs::write(&elsewhere, b"IMPOSTOR\n");
                let _ = std::fs::set_permissions(&elsewhere, PermissionsExt::from_mode(0o644));
                let _ = std::fs::remove_file(&path);
                let _ = std::fs::rename(&elsewhere, &path);
                let md = std::fs::metadata(&path).unwrap();
                *impostor_id_hook.lock().unwrap() = Some((path, md.dev(), md.ino()));
            }
        }),
    );
    let r = call_replace(&p, &ident, &content, "new\n");
    assert!(r.starts_with("E:"), "want E:... prefix, got {r:?}");
    assert!(
        r.contains("staging file changed before rename"),
        "want pre-rename gate reason, got {r:?}",
    );
    assert!(
        r.contains("cleanup skipped: staging entry replaced"),
        "want substitution cleanup-skipped suffix, got {r:?}",
    );
    assert_eq!(std::fs::read(&p).unwrap(), b"before\n");
    let (path, dev, ino) = impostor_id.lock().unwrap().clone().expect("hook ran");
    let md_after = std::fs::metadata(&path).expect("impostor path must survive");
    assert_eq!(md_after.dev(), dev, "impostor dev must survive");
    assert_eq!(md_after.ino(), ino, "impostor ino must survive");
    assert_eq!(std::fs::read(&path).unwrap(), b"IMPOSTOR\n");
    assert_eq!(md_after.permissions().mode() & 0o777, 0o644);
}

#[test]
fn before_rename_truncate_is_refused_and_cleaned() {
    // The staging file is truncated to 0 bytes in `BeforeRename`.
    // The fd-level and fstatat-level size checks catch it; cleanup
    // removes our own staging file (identity still matches since
    // the inode is the same).
    let dir = Scratch::new("trunc");
    let p = dir.join("a.ty");
    write_file(&p, b"before\n");
    let (ident, content) = read_snapshot(&p);
    let parent = dir.path().to_path_buf();
    set_hook(
        HookPoint::BeforeRename,
        Box::new(move || {
            if let Some((path, _, _, _)) = locate_temp_file(&parent) {
                let _ = std::fs::OpenOptions::new()
                    .write(true)
                    .truncate(true)
                    .open(&path);
            }
        }),
    );
    let r = call_replace(&p, &ident, &content, "formatted-bytes\n");
    assert!(r.starts_with("E:"), "want E:..., got {r:?}");
    assert!(
        r.contains("staging file changed before rename"),
        "want the pre-rename gate reason, got {r:?}",
    );
    assert_eq!(std::fs::read(&p).unwrap(), b"before\n");
    assert_no_staging_leftovers(dir.path());
}

#[test]
fn before_rename_equal_length_overwrite_is_refused_and_cleaned() {
    // Equal-length overwrite of the staging file in `BeforeRename`:
    // the size matches but `(mtime_sec/nsec, ctime_sec/nsec)` on
    // the `fstatat` differ from the locked `out_meta`, so the
    // metadata-check path refuses and cleans up.
    let dir = Scratch::new("overwrite");
    let p = dir.join("a.ty");
    write_file(&p, b"before\n");
    let (ident, content) = read_snapshot(&p);
    let parent = dir.path().to_path_buf();
    set_hook(
        HookPoint::BeforeRename,
        Box::new(move || {
            if let Some((path, _, _, _)) = locate_temp_file(&parent) {
                let mut f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
                f.write_all(b"RACED!\n").expect("overwrite staging");
                // Push the staging file's mtime forward by 1s so the
                // `out_meta.matches` comparison catches the equal-
                // length overwrite on coarse-grained filesystems too.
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
                assert_eq!(rc, 0, "utimensat must succeed");
            }
        }),
    );
    let r = call_replace(&p, &ident, &content, "later!\n");
    assert!(r.starts_with("E:"), "want E:..., got {r:?}");
    assert!(
        r.contains("staging file changed before rename"),
        "want the pre-rename gate reason, got {r:?}",
    );
    assert_eq!(std::fs::read(&p).unwrap(), b"before\n");
    assert_no_staging_leftovers(dir.path());
}

#[test]
fn close_error_before_rename_aborts_and_cleans() {
    // Inject an `EIO` into the explicit `close(tmp_fd)` just before
    // the final rename. The primitive must refuse to publish — the
    // file bytes may not be on disk — and cleanup the staging file.
    let dir = Scratch::new("close-err");
    let p = dir.join("a.ty");
    write_file(&p, b"before\n");
    let (ident, content) = read_snapshot(&p);
    set_inject_close_error(libc::EIO);
    let r = call_replace(&p, &ident, &content, "new\n");
    assert!(r.starts_with("E:"), "want E:..., got {r:?}");
    assert_eq!(std::fs::read(&p).unwrap(), b"before\n");
    assert_no_staging_leftovers(dir.path());
}

#[test]
fn source_tightened_to_0600_never_exposes_0644_staging_file() {
    // A racer tightens the source from 0o644 to 0o600 inside the
    // `DuringReread` window — right after the staging write finished
    // and the source is being re-read, but *before* the mode-restore
    // `fchmod` could widen the staging file. The hook observes the
    // staging mode is still 0o600 at that instant, then chmods the
    // source and asserts the chmod took. The primitive must refuse
    // (the source baseline moved) and leave no staging leftovers.
    let dir = Scratch::new("no-widen");
    let p = dir.join("a.ty");
    write_file(&p, b"content\n");
    std::fs::set_permissions(&p, PermissionsExt::from_mode(0o644)).expect("chmod");
    let (ident, content) = read_snapshot(&p);
    let parent = dir.path().to_path_buf();
    let source = p.clone();
    use std::sync::{Arc, Mutex};
    let staging_mode: Arc<Mutex<Option<u32>>> = Arc::new(Mutex::new(None));
    let staging_mode_hook = Arc::clone(&staging_mode);
    set_hook(
        HookPoint::DuringReread,
        Box::new(move || {
            if let Some((path, _, _, _)) = locate_temp_file(&parent) {
                let md = std::fs::metadata(&path).unwrap();
                *staging_mode_hook.lock().unwrap() =
                    Some((md.permissions().mode() & 0o7777) as u32);
            }
            std::fs::set_permissions(&source, PermissionsExt::from_mode(0o600))
                .expect("chmod source to 0o600");
            let got = std::fs::metadata(&source).unwrap().permissions().mode() & 0o7777;
            assert_eq!(got, 0o600, "source chmod to 0o600 must take");
        }),
    );
    let r = call_replace(&p, &ident, &content, "new\n");
    let got = staging_mode.lock().unwrap();
    assert_eq!(
        *got,
        Some(0o600),
        "staging file must still be 0o600 at DuringReread, got {got:?}",
    );
    assert!(r.starts_with("E:"), "want E:... refusal, got {r:?}");
    assert!(
        r.contains("file changed on disk"),
        "want source-change reason, got {r:?}",
    );
    assert_eq!(std::fs::read(&p).unwrap(), b"content\n");
    let md = std::fs::metadata(&p).unwrap();
    assert_eq!(
        md.permissions().mode() & 0o7777,
        0o600,
        "source must be left at the tightened 0o600 — not reverted or widened",
    );
    assert_no_staging_leftovers(dir.path());
}

#[test]
fn staging_file_truncated_before_rename_is_refused() {
    let dir = Scratch::new("temp-trunc");
    let p = dir.join("a.ty");
    write_file(&p, b"before\n");
    let (ident, content) = read_snapshot(&p);
    let parent = dir.path().to_path_buf();
    set_hook(
        HookPoint::AfterWriteOut,
        Box::new(move || {
            if let Some((path, _, _, _)) = locate_temp_file(&parent) {
                let _ = std::fs::OpenOptions::new()
                    .write(true)
                    .truncate(true)
                    .open(&path);
            }
        }),
    );
    let r = call_replace(&p, &ident, &content, "longer-bytes-than-before\n");
    assert!(
        r.starts_with("E:"),
        "truncated staging file must refuse, got {r:?}"
    );
    assert!(
        r.contains("staging file lost its metadata")
            || r.contains("staging file bytes changed before rename"),
        "want the specific staging-metadata reason, got {r:?}",
    );
    assert_eq!(std::fs::read(&p).unwrap(), b"before\n");
    assert_no_staging_leftovers(dir.path());
}

#[test]
fn staging_file_equal_length_overwrite_is_refused() {
    let dir = Scratch::new("temp-equal");
    let p = dir.join("a.ty");
    write_file(&p, b"before\n");
    let (ident, content) = read_snapshot(&p);
    let parent = dir.path().to_path_buf();
    set_hook(
        HookPoint::AfterWriteOut,
        Box::new(move || {
            if let Some((path, _, _, _)) = locate_temp_file(&parent) {
                let mut f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
                let _ = f.write_all(b"RACED!\n");
            }
        }),
    );
    let r = call_replace(&p, &ident, &content, "later!\n");
    assert!(
        r.starts_with("E:"),
        "equal-length staging overwrite must refuse, got {r:?}",
    );
    assert!(
        r.contains("staging file bytes changed before rename")
            || r.contains("staging file lost its metadata"),
        "want the specific staging-readback reason, got {r:?}",
    );
    assert_eq!(std::fs::read(&p).unwrap(), b"before\n");
    assert_no_staging_leftovers(dir.path());
}

#[test]
fn already_read_prefix_overwrite_is_refused() {
    // Build a source larger than one 4 KiB read chunk and rewind
    // its `mtime` so even a coarse-grained filesystem sees a
    // measurable timestamp flip when the hook writes the new
    // (different!) prefix bytes at offset 0.
    let dir = Scratch::new("prefix-race");
    let p = dir.join("a.ty");
    let mut body = Vec::new();
    body.resize(5120, b'.');
    body[0..8].copy_from_slice(b"PREFIX0\n");
    write_file(&p, &body);
    // Rewind mtime by 2s so the later write flips it unambiguously.
    let cp = CString::new(p.to_str().unwrap()).unwrap();
    let past = std::time::SystemTime::now() - std::time::Duration::from_secs(2);
    let dur = past.duration_since(std::time::UNIX_EPOCH).unwrap();
    let times: [libc::timespec; 2] = [
        libc::timespec {
            tv_sec: dur.as_secs() as libc::time_t,
            tv_nsec: dur.subsec_nanos() as _,
        },
        libc::timespec {
            tv_sec: dur.as_secs() as libc::time_t,
            tv_nsec: dur.subsec_nanos() as _,
        },
    ];
    // SAFETY: path is NUL-terminated, times is a valid 2-element array.
    let rc = unsafe { libc::utimensat(libc::AT_FDCWD, cp.as_ptr(), times.as_ptr(), 0) };
    assert_eq!(rc, 0, "utimensat must succeed");
    let (ident, content) = read_snapshot(&p);
    let source = p.clone();
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
    let fired = Arc::new(AtomicBool::new(false));
    let fired_hook = Arc::clone(&fired);
    set_hook(
        HookPoint::AfterFirstReadChunk,
        Box::new(move || {
            use std::io::Seek;
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .open(&source)
                .expect("reopen for overwrite");
            f.seek(std::io::SeekFrom::Start(0)).expect("seek to prefix");
            // Different bytes — not `PREFIX0`. The content-equality
            // path does not fire, so the test exercises the
            // post-read `fstat` baseline comparison.
            f.write_all(b"PREFIX1\n").expect("write prefix");
            fired_hook.store(true, AtomicOrdering::Relaxed);
        }),
    );
    let r = call_replace(&p, &ident, &content, "formatted\n");
    assert!(
        fired.load(AtomicOrdering::Relaxed),
        "hook must have fired at least once",
    );
    assert!(
        is_change_detected(&r),
        "already-read prefix overwrite must abort: got {r:?}",
    );
    let on_disk = std::fs::read(&p).unwrap();
    assert_eq!(&on_disk[0..8], b"PREFIX1\n", "hook overwrite must stick");
    assert_eq!(&on_disk[8..], &body[8..], "suffix must be unchanged");
    assert_no_staging_leftovers(dir.path());
}

// -------- Cleanup paths ----------------------------------------------------

#[test]
fn source_default_acl_refusal_also_cleans_staging_file() {
    // Install a default ACL on the parent so the fresh staging file
    // inherits an extended ACL at creation time. The source itself
    // must not have an extended ACL. The primitive refuses on the
    // staging-side ACL, and cleanup leaves no `.ty-fmt-*` entry.
    if !cfg!(target_os = "linux") {
        return;
    }
    // SAFETY: `geteuid` has no preconditions.
    if unsafe { libc::geteuid() } != 0 {
        return;
    }
    let dir = Scratch::new("default-acl");
    let p = dir.join("a.ty");
    write_file(&p, b"content\n");
    // Stamp the default ACL AFTER creating the source, so the source
    // itself has no extended ACL (the source-side refusal would
    // fire first and mask the staging-side one).
    let out = std::process::Command::new("setfacl")
        .args(["-d", "-m", "u:nobody:rwx", dir.path().to_str().unwrap()])
        .output();
    let out = match out {
        Ok(o) => o,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        Err(e) => panic!("setfacl: {e}"),
    };
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        if stderr.contains("Operation not supported") || stderr.contains("not supported") {
            return;
        }
        panic!("setfacl failed: {stderr}");
    }
    let (ident, content) = read_snapshot(&p);
    let r = call_replace(&p, &ident, &content, "new\n");
    assert!(
        r.starts_with("E:") && r.contains("staging file inherited extended ACL"),
        "want staging-ACL refusal, got {r:?}",
    );
    assert_eq!(std::fs::read(&p).unwrap(), b"content\n");
    for entry in std::fs::read_dir(dir.path()).unwrap().flatten() {
        assert!(
            !entry.file_name().to_string_lossy().starts_with(".ty-fmt-"),
            "cleanup must not leave a staging entry: {entry:?}",
        );
    }
}

#[test]
fn cleanup_stat_failure_chains_in_error() {
    // Non-root only: root bypasses DAC. Flip the source mode in
    // `DuringReread` (so pre-rename baseline fails) AND strip the
    // execute/search bit off the parent (`0o600`, not `0o300`:
    // `0o300` leaves owner-write which lets `fstatat` scan the
    // entry on some filesystems). The cleanup `fstatat` then hits
    // `EACCES`, chaining `cleanup stat failed:` onto the primary
    // reason.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let dir = Scratch::new("cleanup-stat");
    let p = dir.join("a.ty");
    write_file(&p, b"content\n");
    std::fs::set_permissions(&p, PermissionsExt::from_mode(0o644)).expect("chmod");
    let (ident, content) = read_snapshot(&p);
    let parent = dir.path().to_path_buf();
    set_hook(
        HookPoint::DuringReread,
        Box::new(move || {
            let _ = std::fs::set_permissions(parent.join("a.ty"), PermissionsExt::from_mode(0o600));
            let _ = std::fs::set_permissions(&parent, PermissionsExt::from_mode(0o600));
            let got = std::fs::metadata(&parent).unwrap().permissions().mode() & 0o7777;
            assert_eq!(got, 0o600, "parent chmod must take effect");
        }),
    );
    let r = call_replace(&p, &ident, &content, "new\n");
    let _ = std::fs::set_permissions(dir.path(), PermissionsExt::from_mode(0o700));
    assert_eq!(
        std::fs::metadata(dir.path()).unwrap().permissions().mode() & 0o7777,
        0o700,
    );
    assert!(r.starts_with("E:"), "want E:... prefix, got {r:?}");
    assert!(
        r.contains("file changed on disk"),
        "want primary reason, got {r:?}",
    );
    assert!(
        r.contains("cleanup stat failed:"),
        "want cleanup stat failed suffix, got {r:?}",
    );
}

#[test]
fn cleanup_unlink_failure_chains_in_error() {
    // Non-root only. Parent at `0o500` lets `fstatat` scan but not
    // `unlinkat`, so cleanup surfaces `cleanup failed:` with a
    // `permission denied` body.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let dir = Scratch::new("cleanup-unlink");
    let p = dir.join("a.ty");
    write_file(&p, b"content\n");
    std::fs::set_permissions(&p, PermissionsExt::from_mode(0o644)).expect("chmod");
    let (ident, content) = read_snapshot(&p);
    let parent = dir.path().to_path_buf();
    set_hook(
        HookPoint::DuringReread,
        Box::new(move || {
            let _ = std::fs::set_permissions(parent.join("a.ty"), PermissionsExt::from_mode(0o600));
            let _ = std::fs::set_permissions(&parent, PermissionsExt::from_mode(0o500));
            let got = std::fs::metadata(&parent).unwrap().permissions().mode() & 0o7777;
            assert_eq!(got, 0o500, "parent chmod must take effect");
        }),
    );
    let r = call_replace(&p, &ident, &content, "new\n");
    let _ = std::fs::set_permissions(dir.path(), PermissionsExt::from_mode(0o700));
    assert_eq!(
        std::fs::metadata(dir.path()).unwrap().permissions().mode() & 0o7777,
        0o700,
    );
    assert!(r.starts_with("E:"), "want E:... prefix, got {r:?}");
    assert!(
        r.contains("file changed on disk"),
        "want primary reason, got {r:?}",
    );
    assert!(
        r.contains("cleanup failed:"),
        "want cleanup failed suffix, got {r:?}",
    );
}

#[test]
fn list_dir_nofollow_reports_dir_identity_and_entry_types() {
    // Native-side cover for the walker identity contract: the
    // runtime's `OK D <dev> <ino>\n` header must match a straight
    // `stat` on the directory, and each entry's `(dev, ino)` must
    // match a `stat` on the actual child.
    let dir = Scratch::new("listdir");
    let a = dir.join("a.ty");
    write_file(&a, b"A\n");
    let b = dir.join("b.ty");
    write_file(&b, b"B\n");
    let cpath = CString::new(dir.path().to_str().unwrap()).unwrap();
    // SAFETY: cpath is NUL-terminated.
    let reply = unsafe { typhoon_fmt_list_dir_nofollow(cpath.as_ptr().cast()) };
    // SAFETY: reply is a GC c_str.
    let text = unsafe { CStr::from_ptr(reply.cast()) }
        .to_str()
        .unwrap()
        .to_owned();
    let dir_md = std::fs::metadata(dir.path()).unwrap();
    let want_header = format!("OK D {} {}\n", dir_md.dev(), dir_md.ino());
    assert!(
        text.starts_with(&want_header),
        "want dir-identity header {want_header:?}, got {text:?}",
    );
    let a_md = std::fs::metadata(&a).unwrap();
    let a_token = format!("F {} {} 4:a.ty\n", a_md.dev(), a_md.ino());
    let b_md = std::fs::metadata(&b).unwrap();
    let b_token = format!("F {} {} 4:b.ty\n", b_md.dev(), b_md.ino());
    assert!(
        text.contains(&a_token),
        "want a.ty entry {a_token:?}, got {text:?}",
    );
    assert!(
        text.contains(&b_token),
        "want b.ty entry {b_token:?}, got {text:?}",
    );
}

#[test]
fn posix_acl_on_source_is_refused() {
    if !cfg!(target_os = "linux") {
        return;
    }
    // SAFETY: `geteuid` has no preconditions.
    if unsafe { libc::geteuid() } != 0 {
        return;
    }
    let dir = Scratch::new("acl-src");
    let p = dir.join("a.ty");
    write_file(&p, b"content\n");
    let out = std::process::Command::new("setfacl")
        .args(["-m", "u:nobody:r--", p.to_str().unwrap()])
        .output();
    let out = match out {
        Ok(o) => o,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        Err(e) => panic!("setfacl: {e}"),
    };
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        if stderr.contains("Operation not supported") || stderr.contains("not supported") {
            return;
        }
        panic!("setfacl failed: {stderr}");
    }
    let (ident, content) = read_snapshot(&p);
    let r = call_replace(&p, &ident, &content, "new\n");
    assert!(
        r.starts_with("E:") && r.contains("ACL"),
        "want ACL refusal, got {r:?}",
    );
    assert_eq!(std::fs::read(&p).unwrap(), b"content\n");
}

// -------- First-fstat and cleanup fault injection ---------------------------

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
