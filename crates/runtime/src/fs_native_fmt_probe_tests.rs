//! What `typhoon_lsp_probe_write` says about a path, and that it changes nothing.

use std::ffi::{CStr, CString};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::Path;

use super::super::super::typhoon_lsp_probe_write;
use super::super::{HookPoint, set_hook};
use super::{Scratch, write_file};

fn c_path(path: &Path) -> CString {
    CString::new(path.to_str().expect("a UTF-8 path")).expect("no NUL")
}

fn probe(path: &Path) -> String {
    let path = c_path(path);
    // SAFETY: `path` is NUL-terminated.
    let reply = unsafe { typhoon_lsp_probe_write(path.as_ptr().cast()) };
    // SAFETY: the reply is a NUL-terminated c_str.
    let text = unsafe { CStr::from_ptr(reply.cast()) };
    text.to_str().expect("a UTF-8 reply").to_owned()
}

fn make_fifo(path: &Path) {
    let path = c_path(path);
    // SAFETY: `path` is NUL-terminated.
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
}

fn set_mode(path: &Path, mode: u32) {
    std::fs::set_permissions(path, PermissionsExt::from_mode(mode)).expect("a mode");
}

#[test]
fn a_file_that_can_be_written_stays_as_it_is() {
    let dir = Scratch::new("probe");
    let file = dir.join("a.ty");
    write_file(&file, b"text");
    let before = std::fs::metadata(&file).expect("the file");
    let identity = format!("W:{}:{}", before.dev(), before.ino());
    assert_eq!(probe(&file), identity);
    // Permission to read it makes no difference.
    set_mode(&file, 0o200);
    assert_eq!(probe(&file), identity);
    set_mode(&file, 0o600);
    std::fs::hard_link(&file, dir.join("b.ty")).expect("another name");
    assert_eq!(probe(&dir.join("b.ty")), identity);

    let after = std::fs::metadata(&file).expect("the file");
    assert_eq!(std::fs::read(&file).expect("its text"), b"text");
    let times = |m: &std::fs::Metadata| (m.mtime(), m.mtime_nsec());
    assert_eq!(times(&after), times(&before));
}

#[test]
fn what_is_no_file_to_write_is_told_apart() {
    let dir = Scratch::new("probe-kinds");
    write_file(&dir.join("a.ty"), b"");
    std::fs::create_dir(dir.join("b")).expect("a directory");
    write_file(&dir.join("b/in.ty"), b"");
    symlink("a.ty", dir.join("c.ty")).expect("a link to a file");
    symlink("b", dir.join("d")).expect("a link to a directory");
    symlink("nowhere", dir.join("e.ty")).expect("a link to nothing");
    make_fifo(&dir.join("f.ty"));
    for (name, reply) in [
        ("b", "E:not a regular file"),
        ("f.ty", "E:not a regular file"),
        ("c.ty", "L:"),
        ("d/in.ty", "L:"),
        ("e.ty", "L:"),
        ("g.ty", "N:"),
        ("g/in.ty", "N:"),
    ] {
        assert_eq!(probe(&dir.join(name)), reply, "{name}");
    }
    let through = probe(&dir.join("a.ty/in.ty"));
    let refused = format!("E:{}:", libc::ENOTDIR);
    assert!(through.starts_with(&refused), "{through}");
    let nothing = std::ptr::null();
    for path in [nothing, c"".as_ptr().cast()] {
        // SAFETY: `path` is null or a static NUL-terminated string.
        let reply = unsafe { typhoon_lsp_probe_write(path) };
        // SAFETY: the reply is a NUL-terminated c_str.
        let text = unsafe { CStr::from_ptr(reply.cast()) };
        assert_eq!(text, c"E:empty path");
    }
    assert!(!dir.join("g.ty").exists(), "nothing is made");
}

#[test]
fn a_file_without_permission_is_read_only() {
    let dir = Scratch::new("probe-modes");
    let file = dir.join("a.ty");
    write_file(&file, b"");
    std::fs::create_dir(dir.join("shut")).expect("a directory");
    write_file(&dir.join("shut/in.ty"), b"");
    // SAFETY: `geteuid` has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skipped: root may write to every file");
        return;
    }
    set_mode(&file, 0o400);
    assert_eq!(probe(&file), "R:");
    // A directory that cannot be searched has no answer for what is in it.
    set_mode(&dir.join("shut"), 0o600);
    assert_eq!(probe(&dir.join("shut/in.ty")), "R:");
    set_mode(&dir.join("shut"), 0o700);
    // The file is not made anew, so what its directory allows makes no difference.
    set_mode(&file, 0o600);
    set_mode(dir.path(), 0o500);
    assert!(probe(&file).starts_with("W:"));
    set_mode(dir.path(), 0o700);
}

/// The reply when `change` happens after the file has been looked at and before it is
/// opened.
fn raced(label: &str, change: fn(&Path, &Path)) -> String {
    let dir = Scratch::new(label);
    let (file, other) = (dir.join("a.ty"), dir.join("b.ty"));
    write_file(&file, b"one");
    write_file(&other, b"two");
    let place = file.clone();
    let mut is_done = false;
    set_hook(
        HookPoint::AfterStatProbe,
        Box::new(move || {
            // Once: the hook stays set.
            if !is_done {
                is_done = true;
                std::fs::remove_file(&place).expect("take the file away");
                change(&place, &other);
            }
        }),
    );
    probe(&file)
}

#[test]
fn a_file_that_is_replaced_meanwhile_is_not_the_one_asked_about() {
    let other = raced("probe-other", |place, other| {
        std::fs::rename(other, place).expect("another file");
    });
    assert_eq!(other, "E:the file has just been replaced");
    let pipe = raced("probe-pipe", |place, _| make_fifo(place));
    let nobody_reads = format!("E:{}:", libc::ENXIO);
    assert!(pipe.starts_with(&nobody_reads), "{pipe}");
    let link = raced("probe-link", |place, other| {
        symlink(other, place).expect("a link");
    });
    assert_eq!(link, "L:");
    assert_eq!(raced("probe-gone", |_, _| {}), "N:");
}
