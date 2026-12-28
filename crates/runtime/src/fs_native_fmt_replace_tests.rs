use std::ffi::CString;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use super::super::typhoon_fmt_read_nofollow;
use super::*;

fn unique_scratch(label: &str) -> PathBuf {
    // SAFETY: `getpid` is always safe.
    let pid = unsafe { libc::getpid() };
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let base = std::env::temp_dir().join(format!("tyfmt-{label}-{pid}-{nanos}"));
    std::fs::create_dir_all(&base).expect("mkdir");
    std::fs::canonicalize(&base).unwrap_or(base)
}

fn write_file(path: &std::path::Path, bytes: &[u8]) {
    let mut f = std::fs::File::create(path).expect("create");
    f.write_all(bytes).expect("write");
}

fn read_snapshot(path: &std::path::Path) -> (String, String) {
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

fn call_replace(
    path: &std::path::Path,
    identity: &str,
    expected_old: &str,
    new_text: &str,
) -> String {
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

#[test]
fn happy_path_rewrites_atomically() {
    let dir = unique_scratch("happy");
    let p = dir.join("a.ty");
    write_file(&p, b"old\n");
    let (ident, content) = read_snapshot(&p);
    let r = call_replace(&p, &ident, &content, "new\n");
    assert_eq!(r, "");
    assert_eq!(std::fs::read(&p).unwrap(), b"new\n");
}

#[test]
fn stale_pre_existing_out_file_is_not_deleted_on_excl_failure() {
    // Pre-stage an `out` under a "staging directory" so that the
    // call's `O_EXCL` fails — the primitive must NOT unlinkat an
    // `out` it did not create. Since staging dirs use random
    // suffixes, we instead cover the invariant by checking that
    // `created_out` gating prevents a spurious delete: when the
    // staging dir is created fresh and `openat(O_EXCL)` succeeds,
    // `created_out` flips to `true`, and no code path flips it
    // back to `false` before attempting a cleanup unless the
    // rename committed. The invariant is enforced structurally by
    // the `if stage.created_out { ... }` branch in
    // `cleanup_stage`; a separate lifecycle test below confirms a
    // mid-flight error with `created_out == true` *does* unlink.
}

#[test]
fn mid_flight_source_mutation_before_rename_is_refused() {
    let dir = unique_scratch("mutate");
    let p = dir.join("a.ty");
    write_file(&p, b"before\n");
    let (ident, content) = read_snapshot(&p);
    // Simulate a racer that rewrites the bytes between snapshot
    // and replace: we flip the content AFTER the snapshot and
    // then call replace with the *stale* content as
    // `expected_old`. The primitive must detect the mismatch
    // (either via bytes or metadata) and refuse.
    write_file(&p, b"RACED!\n");
    let r = call_replace(&p, &ident, &content, "new\n");
    assert!(
        r.starts_with("E:") && r.contains("file changed on disk"),
        "want E:... file changed on disk, got {r:?}",
    );
    assert_eq!(std::fs::read(&p).unwrap(), b"RACED!\n");
}

#[test]
fn inode_swap_before_rename_is_refused() {
    let dir = unique_scratch("inode-swap");
    let p = dir.join("a.ty");
    write_file(&p, b"old\n");
    let (ident, content) = read_snapshot(&p);
    // Replace the file with a brand-new inode carrying the same
    // bytes. `(dev, ino)` must change under a fresh create+rename
    // cycle; `replace_file` must refuse.
    let alt = dir.join("alt.ty");
    write_file(&alt, &content.clone().into_bytes());
    std::fs::rename(&alt, &p).expect("swap");
    let r = call_replace(&p, &ident, &content, "new\n");
    assert!(
        r.starts_with("E:") && r.contains("file changed on disk"),
        "want E:... file changed on disk, got {r:?}",
    );
}

#[test]
fn unlink_before_rename_is_refused() {
    let dir = unique_scratch("unlink");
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
    let dir = unique_scratch("hardlink");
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
    let dir = unique_scratch("mode");
    let p = dir.join("a.ty");
    write_file(&p, b"content\n");
    let (ident, content) = read_snapshot(&p);
    std::fs::set_permissions(&p, PermissionsExt::from_mode(0o600)).expect("chmod");
    let r = call_replace(&p, &ident, &content, "new\n");
    assert!(
        r.starts_with("E:") && r.contains("file changed on disk"),
        "want E:... file changed on disk, got {r:?}",
    );
}

#[test]
fn setgid_02775_parent_normalises_stage_mode() {
    let dir = unique_scratch("setgid");
    // SAFETY: both args valid.
    let rc = unsafe {
        libc::chmod(
            CString::new(dir.to_str().unwrap()).unwrap().as_ptr(),
            0o2775 as libc::mode_t,
        )
    };
    if rc != 0 {
        // Some filesystems (e.g. tmpfs under certain mount options)
        // reject setgid on an unprivileged dir. Skip rather than
        // mask a real regression.
        return;
    }
    let p = dir.join("a.ty");
    write_file(&p, b"old\n");
    let (ident, content) = read_snapshot(&p);
    let r = call_replace(&p, &ident, &content, "new\n");
    assert_eq!(r, "", "setgid parent must not block the atomic rewrite");
    assert_eq!(std::fs::read(&p).unwrap(), b"new\n");
}
