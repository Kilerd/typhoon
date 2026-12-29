//! What `typhoon_fmt_list_dir_nofollow` says about the entries of a directory.

use std::ffi::{CStr, CString};
use std::os::unix::fs::symlink;
use std::path::Path;

use super::super::super::typhoon_fmt_list_dir_nofollow;
use super::super::{HookPoint, set_hook};
use super::{Scratch, write_file};

fn c_path(path: &Path) -> CString {
    CString::new(path.to_str().expect("a UTF-8 path")).expect("no NUL")
}

/// The reply without `dev` and `ino`: `"<kind> <name>"` for every entry.
fn kinds(path: &Path) -> Vec<String> {
    let path = c_path(path);
    // SAFETY: `path` is NUL-terminated.
    let reply = unsafe { typhoon_fmt_list_dir_nofollow(path.as_ptr().cast()) };
    // SAFETY: the reply is a NUL-terminated c_str.
    let text = unsafe { CStr::from_ptr(reply.cast()) }
        .to_str()
        .expect("a UTF-8 reply");
    let mut lines = text.lines();
    let header = lines.next().expect("a header");
    assert!(header.starts_with("OK D "), "{text:?}");
    lines
        .map(|line| {
            let kind = line.split(' ').next().expect("a kind");
            let name = line.split_once(':').expect("a name").1;
            format!("{kind} {name}")
        })
        .collect()
}

#[test]
fn every_kind_of_entry_is_told_apart() {
    let dir = Scratch::new("kinds");
    write_file(&dir.join("a.ty"), b"");
    std::fs::create_dir(dir.join("b")).expect("a directory");
    symlink("a.ty", dir.join("c.ty")).expect("a link to a file");
    symlink("b", dir.join("d")).expect("a link to a directory");
    symlink("nowhere", dir.join("e.ty")).expect("a link to nothing");
    let fifo = c_path(&dir.join("f.ty"));
    // SAFETY: `fifo` is NUL-terminated.
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    assert_eq!(
        kinds(dir.path()),
        ["F a.ty", "D b", "L c.ty", "L d", "L e.ty", "O f.ty"]
    );
}

#[test]
fn a_directory_replaced_after_it_is_opened_is_still_the_one_listed() {
    let dir = Scratch::new("replaced");
    let inside = dir.join("inside");
    let outside = dir.join("outside");
    let moved = dir.join("moved");
    std::fs::create_dir(&inside).expect("a directory");
    write_file(&inside.join("mine.ty"), b"");
    symlink("mine.ty", inside.join("link.ty")).expect("a link");
    std::fs::create_dir(&outside).expect("a directory");
    write_file(&outside.join("secret.ty"), b"");

    let (from, to, target) = (inside.clone(), moved.clone(), outside.clone());
    set_hook(
        HookPoint::AfterOpenListDir,
        Box::new(move || {
            // Once: the hook stays set, and the second time there is a link.
            if std::fs::symlink_metadata(&to).is_err() {
                std::fs::rename(&from, &to).expect("move the directory away");
                symlink(&target, &from).expect("put a link in its place");
            }
        }),
    );
    assert_eq!(kinds(&inside), ["L link.ty", "F mine.ty"]);
    assert!(moved.join("mine.ty").exists(), "the hook ran");
    let link = std::fs::symlink_metadata(&inside).expect("the link");
    assert!(link.file_type().is_symlink());

    // Asked again, the path is a link, which is not followed.
    let path = c_path(&inside);
    // SAFETY: `path` is NUL-terminated.
    let reply = unsafe { typhoon_fmt_list_dir_nofollow(path.as_ptr().cast()) };
    // SAFETY: the reply is a NUL-terminated c_str.
    let text = unsafe { CStr::from_ptr(reply.cast()) };
    assert_eq!(text.to_bytes(), b"L:");
}
