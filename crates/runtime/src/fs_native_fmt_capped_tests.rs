//! What `typhoon_lsp_read_at_most` replies, and that it reads no more than it has to.

use std::cell::Cell;
use std::ffi::{CStr, CString};
use std::fs::File;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::rc::Rc;

use super::super::super::{read_capped, typhoon_fmt_read_nofollow, typhoon_lsp_read_at_most};
use super::super::{HookPoint, clear_hooks, set_hook};
use super::{Scratch, write_file};

const MIB: usize = 1024 * 1024;

fn c_path(path: &Path) -> CString {
    CString::new(path.to_str().expect("a UTF-8 path")).expect("no NUL")
}

fn text_of(reply: *const u8) -> String {
    // SAFETY: the reply is a NUL-terminated c_str.
    let text = unsafe { CStr::from_ptr(reply.cast()) };
    text.to_str().expect("a UTF-8 reply").to_owned()
}

fn read(path: &Path, limit: libc::c_int) -> String {
    let path = c_path(path);
    // SAFETY: `path` is NUL-terminated.
    text_of(unsafe { typhoon_lsp_read_at_most(path.as_ptr().cast(), limit) })
}

/// What `typhoon_fmt_read_nofollow` replies, which knows no limit.
fn read_all_of(path: &Path) -> String {
    let path = c_path(path);
    // SAFETY: `path` is NUL-terminated.
    text_of(unsafe { typhoon_fmt_read_nofollow(path.as_ptr().cast()) })
}

/// How many bytes `read_capped` returns of `path`, and where it leaves the file.
fn read_and_offset(path: &Path, most: usize) -> (usize, usize) {
    let file = File::open(path).expect("the file");
    let fd = file.as_raw_fd();
    let got = read_capped(fd, most).expect("its bytes").len();
    // SAFETY: `fd` is open.
    let offset = unsafe { libc::lseek(fd, 0, libc::SEEK_CUR) };
    (got, usize::try_from(offset).expect("an offset"))
}

#[test]
fn a_file_is_read_up_to_the_limit() {
    let dir = Scratch::new("capped");
    let file = dir.join("a.ty");
    for limit in [0usize, 4095, 4096, 4097] {
        let mut lengths = vec![limit, limit + 1, limit + MIB];
        if limit > 0 {
            lengths.push(limit - 1);
        }
        for length in lengths {
            write_file(&file, &vec![b'a'; length]);
            let reply = read(&file, libc::c_int::try_from(limit).expect("small"));
            if length <= limit {
                assert_eq!(reply, read_all_of(&file), "{length} of {limit}");
                assert_eq!(
                    reply.len() - reply.find('\n').expect("a header") - 1,
                    length
                );
            } else {
                assert_eq!(reply, "B:", "{length} of {limit}");
            }
            let read = length.min(limit + 1);
            assert_eq!(
                read_and_offset(&file, limit + 1),
                (read, read),
                "{length} of {limit}"
            );
        }
    }
    assert_eq!(read_and_offset(&file, 0), (0, 0));
}

/// Lets `path` grow by `step` bytes after each of the first `times` chunks that are read, and
/// returns how many chunks there were.
fn grow_while_read(path: &Path, step: usize, times: usize) -> Rc<Cell<usize>> {
    let (path, chunks) = (path.to_owned(), Rc::new(Cell::new(0)));
    let count = Rc::clone(&chunks);
    let grow = move || {
        count.set(count.get() + 1);
        if count.get() <= times {
            let mut file = File::options().append(true).open(&path).expect("the file");
            file.write_all(&vec![b'b'; step]).expect("some more");
        }
    };
    set_hook(HookPoint::AfterCappedChunk, Box::new(grow));
    chunks
}

#[test]
fn a_file_that_grows_while_it_is_read_is_no_reason_to_read_more() {
    let dir = Scratch::new("capped-growing");
    let file = dir.join("a.ty");
    // It ends within the limit, so there is all of it, whatever its size was at first.
    write_file(&file, &[b'a'; 100]);
    let chunks = grow_while_read(&file, 50, 3);
    let reply = read(&file, 1000);
    let text = "a".repeat(100) + &"b".repeat(150);
    assert!(
        reply.starts_with("OK:") && reply.ends_with(&("\n".to_owned() + &text)),
        "{reply}"
    );
    assert_eq!(chunks.get(), 4);
    // It has just as many bytes as it may in the end, or one more.
    for (step, reply) in [(900, "OK:"), (901, "B:")] {
        write_file(&file, &[b'a'; 100]);
        grow_while_read(&file, step, 1);
        assert!(read(&file, 1000).starts_with(reply), "{step}");
    }
    // It grows faster than anybody can read.
    for limit in [0usize, 4095, 4096, 10_000] {
        write_file(&file, &[b'a'; 4096]);
        let chunks = grow_while_read(&file, MIB, usize::MAX);
        let limit_given = libc::c_int::try_from(limit).expect("small");
        assert_eq!(read(&file, limit_given), "B:", "{limit}");
        assert_eq!(chunks.get(), limit / 4096 + 1, "{limit}");
        write_file(&file, &[b'a'; 4096]);
        assert_eq!(read_and_offset(&file, limit + 1), (limit + 1, limit + 1));
    }
    clear_hooks();
}

#[test]
fn a_file_that_is_too_long_need_not_be_text() {
    let dir = Scratch::new("capped-text");
    let file = dir.join("a.ty");
    for (bytes, whole) in [
        (&b"aaa\0"[..], "E:contains NUL"),
        (&b"aaa\xFF"[..], "E:invalid UTF-8"),
        // The limit is in the middle of a character.
        ("aa中".as_bytes(), ""),
    ] {
        write_file(&file, bytes);
        assert_eq!(read(&file, 3), "B:");
        let limit = libc::c_int::try_from(bytes.len()).expect("small");
        let reply = read(&file, limit);
        if whole.is_empty() {
            assert!(
                reply.starts_with("OK:") && reply.ends_with("\naa中"),
                "{reply}"
            );
        } else {
            assert_eq!(reply, whole);
        }
    }
    // Within the limit it has to be.
    write_file(&file, b"\0aaaa");
    assert_eq!(read(&file, 5), "E:contains NUL");
    assert_eq!(read(&file, 4), "B:");
}

#[test]
fn a_limit_that_makes_no_sense_is_refused_first() {
    let dir = Scratch::new("capped-limit");
    // Nothing is there, which the reply does not say: nobody has looked.
    for limit in [-1, libc::c_int::MIN] {
        assert_eq!(
            read(&dir.join("gone.ty"), limit),
            "E:the limit is out of range"
        );
    }
    let missing = format!("E:{}:", libc::ENOENT);
    assert!(read(&dir.join("gone.ty"), 0).starts_with(&missing));
    write_file(&dir.join("a.ty"), b"a");
    assert!(read(&dir.join("a.ty"), libc::c_int::MAX).ends_with("\na"));
}

#[test]
fn what_is_no_file_to_read_is_refused_as_without_a_limit() {
    let dir = Scratch::new("capped-kinds");
    write_file(&dir.join("a.ty"), b"a");
    std::fs::create_dir(dir.join("b")).expect("a directory");
    write_file(&dir.join("b/in.ty"), b"");
    symlink("a.ty", dir.join("c.ty")).expect("a link to a file");
    symlink("b", dir.join("d")).expect("a link to a directory");
    let pipe = c_path(&dir.join("f.ty"));
    // SAFETY: `pipe` is NUL-terminated.
    assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
    for (name, reply) in [
        ("b", "E:not a regular file"),
        ("f.ty", "E:not a regular file"),
        ("c.ty", "E:symlink"),
        ("d/in.ty", "E:symlink"),
    ] {
        assert_eq!(read(&dir.join(name), 100), reply, "{name}");
        assert_eq!(read_all_of(&dir.join(name)), reply, "{name}");
    }
    for path in [std::ptr::null(), c"".as_ptr().cast()] {
        // SAFETY: `path` is null or a static NUL-terminated string.
        assert_eq!(
            text_of(unsafe { typhoon_lsp_read_at_most(path, 1) }),
            "E:empty path"
        );
    }
}
