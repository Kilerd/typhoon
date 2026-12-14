//! Unit tests for `std.fs` write error order, directory sorting/UTF-8 checks,
//! path validation, and message verbs (RFC-0010 §4.8–§4.9, §4.11, §4.20 #4).

use std::cell::Cell;

#[cfg(unix)]
use super::write_all_with_limit;
use super::{
    build_sorted_dir_list, is_valid_fs_path, split_nul_terminated_names, wasm_unsigned_len,
    write_file_ops,
};
use crate::io::{IoErrKind, io_error_with_verb};
use crate::str_bytes;

#[test]
fn fs_path_validation_rejects_empty_and_nul() {
    assert!(!is_valid_fs_path(b""));
    assert!(!is_valid_fs_path(b"\0"));
    assert!(!is_valid_fs_path(b"a\0b"));
    assert!(is_valid_fs_path(b"."));
    assert!(is_valid_fs_path(b"notes.txt"));
}

#[test]
fn write_file_ops_reports_first_error_across_open_write_close() {
    // 1. Open fails -> write and close are never called.
    let wrote = Cell::new(false);
    let closed = Cell::new(false);
    let res = write_file_ops(
        b"abc",
        || Err::<(), _>(IoErrKind::PermissionDenied),
        |_, _| {
            wrote.set(true);
            Ok(())
        },
        |_| {
            closed.set(true);
            Ok(())
        },
    );
    assert_eq!(res, Err(IoErrKind::PermissionDenied));
    assert!(!wrote.get());
    assert!(!closed.get());

    // 2. Write fails -> close still runs, close error is ignored, write error wins.
    let closed = Cell::new(false);
    let res = write_file_ops(
        b"abc",
        || Ok(42),
        |_, _| Err(IoErrKind::Other),
        |fd| {
            assert_eq!(fd, 42);
            closed.set(true);
            Err(IoErrKind::PermissionDenied)
        },
    );
    assert_eq!(res, Err(IoErrKind::Other));
    assert!(closed.get());

    // 3. Open and write succeed, close fails -> close error is reported.
    let res = write_file_ops(
        b"abc",
        || Ok(7),
        |fd, data| {
            assert_eq!(*fd, 7);
            assert_eq!(data, b"abc");
            Ok(())
        },
        |_| Err(IoErrKind::Other),
    );
    assert_eq!(res, Err(IoErrKind::Other));

    // 4. All three succeed -> Ok(()).
    let res = write_file_ops(b"abc", || Ok(9), |_, _| Ok(()), |_| Ok(()));
    assert_eq!(res, Ok(()));
}

#[test]
fn build_sorted_dir_list_sorts_by_utf8_bytes_and_rejects_invalid_utf8() {
    let list = build_sorted_dir_list(vec![
        b"z.txt".to_vec(),
        b".hidden".to_vec(),
        b"a.txt".to_vec(),
        "é.txt".as_bytes().to_vec(),
        b"B.txt".to_vec(),
    ])
    .expect("valid UTF-8 names succeed");

    // SAFETY: `build_sorted_dir_list` returned a valid `TyList` of `*mut u8` `str`s.
    let got: Vec<String> = unsafe {
        let len = (*list).len as usize;
        let slots = (*list).data as *const *const u8;
        (0..len)
            .map(|i| {
                let bytes = str_bytes(*slots.add(i));
                std::str::from_utf8(bytes)
                    .expect("dir name is UTF-8")
                    .to_string()
            })
            .collect()
    };
    assert_eq!(got, vec![".hidden", "B.txt", "a.txt", "z.txt", "é.txt"]);

    let err = build_sorted_dir_list(vec![b"ok.txt".to_vec(), b"bad_\xff".to_vec()]);
    assert_eq!(err, Err(IoErrKind::InvalidUtf8));
}

#[test]
fn split_nul_terminated_names_handles_empty_and_multiple_entries() {
    assert!(split_nul_terminated_names(b"").is_empty());
    assert_eq!(
        split_nul_terminated_names(b"a.txt\0.hidden\0bad_\xff\0"),
        vec![b"a.txt".to_vec(), b".hidden".to_vec(), b"bad_\xff".to_vec(),]
    );
}

#[test]
fn io_error_verbs_format_write_and_list_messages() {
    for (verb, kind, subject, expected) in [
        (
            "write",
            IoErrKind::NotFound,
            &b"no/such/x.txt"[..],
            "write no/such/x.txt: not found",
        ),
        (
            "write",
            IoErrKind::IsADirectory,
            &b"sub"[..],
            "write sub: is a directory",
        ),
        (
            "write",
            IoErrKind::PermissionDenied,
            &b"ro.txt"[..],
            "write ro.txt: permission denied",
        ),
        (
            "list",
            IoErrKind::NotFound,
            &b"missing"[..],
            "list missing: not found",
        ),
        (
            "list",
            IoErrKind::InvalidUtf8,
            &b"."[..],
            "list .: invalid UTF-8",
        ),
    ] {
        let err = io_error_with_verb(verb, kind, subject);
        // SAFETY: `io_error_with_verb` returns a valid `TyIoError` with a valid `str`.
        let msg = unsafe { std::str::from_utf8(str_bytes((*err).message)).expect("utf8") };
        assert_eq!(msg, expected);
    }
}

#[cfg(unix)]
#[test]
fn write_all_with_limit_caps_each_write_chunk_and_retries_eintr() {
    let mut chunks = Vec::new();
    let mut step = 0usize;
    let res = write_all_with_limit(b"0123456789", 3, |chunk| {
        assert!(chunk.len() <= 3, "chunk exceeded limit: {}", chunk.len());
        step += 1;
        if step == 2 {
            return Err(libc::EINTR);
        }
        let take = if step == 3 { 2 } else { chunk.len() };
        chunks.push(chunk[..take].to_vec());
        Ok(take)
    });
    assert_eq!(res, Ok(()));
    assert_eq!(
        chunks,
        vec![
            b"012".to_vec(),
            b"34".to_vec(),
            b"567".to_vec(),
            b"89".to_vec()
        ]
    );
}

#[test]
fn wasm_unsigned_len_passes_lengths_at_and_above_2_gib() {
    assert_eq!(wasm_unsigned_len(0), Ok(0));
    assert_eq!(wasm_unsigned_len(i32::MAX as usize), Ok(i32::MAX));
    assert_eq!(wasm_unsigned_len(0x8000_0000), Ok(i32::MIN));
    assert_eq!(wasm_unsigned_len(u32::MAX as usize), Ok(-1));
}

#[cfg(unix)]
#[test]
fn errno_mapping_matches_std_io_error_table() {
    let cases = [
        (libc::ENOENT, IoErrKind::NotFound),
        (libc::ENOTDIR, IoErrKind::NotFound),
        (libc::EACCES, IoErrKind::PermissionDenied),
        (libc::EPERM, IoErrKind::PermissionDenied),
        (libc::EISDIR, IoErrKind::IsADirectory),
        (libc::EFBIG, IoErrKind::Other),
        (libc::EINVAL, IoErrKind::Other),
        (libc::EIO, IoErrKind::Other),
    ];
    for (errno, expected) in cases {
        assert_eq!(IoErrKind::from_errno(errno), expected, "errno={errno}");
        assert_eq!(
            IoErrKind::from_errno(errno),
            IoErrKind::from_io_error(&std::io::Error::from_raw_os_error(errno)),
            "errno={errno}"
        );
    }
}
