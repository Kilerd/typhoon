use std::ffi::{CStr, CString};
use std::io::Write;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use super::super::typhoon_fmt_read_nofollow;
use super::{HookPoint, clear_hooks, set_hook, typhoon_fmt_replace_file};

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
    // A pre-dropped unrelated file with its own name — not under the
    // staging pattern — must survive a successful run byte-for-byte
    // and keep the same `(dev, ino)`.
    let dir = Scratch::new("collide");
    let p = dir.join("a.ty");
    write_file(&p, b"old\n");
    let stranger = dir.join(".tyfmt-witness");
    write_file(&stranger, b"STRAY\n");
    let stranger_meta = std::fs::metadata(&stranger).unwrap();
    let orig_dev = stranger_meta.dev();
    let orig_ino = stranger_meta.ino();
    let (ident, content) = read_snapshot(&p);
    let r = call_replace(&p, &ident, &content, "new\n");
    assert_eq!(r, "", "happy rewrite must still succeed");
    let md = std::fs::metadata(&stranger).expect("stranger must survive");
    assert_eq!(md.dev(), orig_dev, "stranger dev must not change");
    assert_eq!(md.ino(), orig_ino, "stranger ino must not change");
    assert_eq!(
        std::fs::read(&stranger).unwrap(),
        b"STRAY\n",
        "stranger bytes must be intact",
    );
}

#[test]
fn substituted_temp_before_rename_is_refused_and_preserved() {
    // The hook fires BEFORE the final `fstatat(parent, temp.name)`.
    // We unlink our own staging entry and drop an impostor at the
    // same name. The primitive must refuse and leave the impostor
    // intact, byte-for-byte and `(dev, ino)`-stable.
    let dir = Scratch::new("temp-swap");
    let p = dir.join("a.ty");
    write_file(&p, b"before\n");
    let (ident, content) = read_snapshot(&p);
    let parent = dir.path().to_path_buf();
    set_hook(
        HookPoint::BeforeRename,
        Box::new(move || {
            if let Some((path, _, _, _)) = locate_temp_file(&parent) {
                let _ = std::fs::remove_file(&path);
                let _ = std::fs::write(&path, b"IMPOSTOR\n");
                let _ = std::fs::set_permissions(&path, PermissionsExt::from_mode(0o644));
            }
        }),
    );
    let r = call_replace(&p, &ident, &content, "new\n");
    assert!(
        r.starts_with("E:") && r.contains("staging file replaced before rename"),
        "want pre-rename gate reason, got {r:?}",
    );
    assert_eq!(std::fs::read(&p).unwrap(), b"before\n");
    let (path, _dev, _ino, bytes) = locate_temp_file(dir.path()).expect("impostor must survive");
    assert_eq!(bytes, b"IMPOSTOR\n", "impostor bytes must survive");
    let md = std::fs::metadata(&path).unwrap();
    assert_eq!(
        md.permissions().mode() & 0o777,
        0o644,
        "impostor mode must survive",
    );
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
        "truncated staging file must refuse, got {r:?}",
    );
    assert_eq!(std::fs::read(&p).unwrap(), b"before\n");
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
    assert_eq!(std::fs::read(&p).unwrap(), b"before\n");
}

#[test]
fn already_read_prefix_overwrite_is_refused() {
    // Source larger than one 4 KiB read chunk. In
    // `AfterFirstReadChunk`, overwrite offset 0 with equal-length
    // bytes. The content equality check does *not* catch it, but
    // `post_vst` sees the mtime/ctime nanoseconds flip.
    let dir = Scratch::new("prefix-race");
    let p = dir.join("a.ty");
    let mut body = Vec::new();
    body.resize(5120, b'.');
    body[0..8].copy_from_slice(b"PREFIX0\n");
    write_file(&p, &body);
    let (ident, content) = read_snapshot(&p);
    let source = p.clone();
    set_hook(
        HookPoint::AfterFirstReadChunk,
        Box::new(move || {
            use std::io::Seek;
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .open(&source)
                .unwrap();
            let _ = f.seek(std::io::SeekFrom::Start(0));
            let _ = f.write_all(b"PREFIX0\n");
        }),
    );
    let r = call_replace(&p, &ident, &content, "formatted\n");
    assert!(
        is_change_detected(&r),
        "already-read prefix overwrite must abort: got {r:?}",
    );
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
    // Non-root only: root bypasses DAC. Program a race that:
    //   1. flips the source mode (pre-rename baseline fails), and
    //   2. chmods the parent to non-searchable (cleanup `fstatat`
    //      sees `EACCES`).
    // The composed error must say `cleanup stat failed:` (not
    // `replaced`), keeping the primary reason intact.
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
            let _ = std::fs::set_permissions(&parent, PermissionsExt::from_mode(0o300));
        }),
    );
    let r = call_replace(&p, &ident, &content, "new\n");
    let _ = std::fs::set_permissions(dir.path(), PermissionsExt::from_mode(0o700));
    assert!(r.starts_with("E:"), "want E:... prefix, got {r:?}");
    assert!(
        r.contains("file changed on disk"),
        "want primary reason, got {r:?}",
    );
    assert!(
        r.contains("cleanup stat failed:") || r.contains("cleanup failed:"),
        "want chained cleanup error, got {r:?}",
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
    match out {
        Ok(o) if o.status.success() => {}
        _ => return,
    }
    let (ident, content) = read_snapshot(&p);
    let r = call_replace(&p, &ident, &content, "new\n");
    assert!(
        r.starts_with("E:") && r.contains("ACL"),
        "want ACL refusal, got {r:?}",
    );
    assert_eq!(std::fs::read(&p).unwrap(), b"content\n");
}
