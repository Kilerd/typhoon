//! Unit tests for `std.process` runtime helpers (RFC-0017 §4.11 #2).

use std::ffi::CStr;
use std::os::fd::AsRawFd;

use super::posix::{
    EnvStorage, PollIoError, build_envp, checked_append, create_process_pipe, decode_code,
    decode_exit_code, decode_signal, decode_success, env_key, poll_io,
};
use super::{
    TyCommand, TyOutput, prepare_command, ptr_list_slice, ty_process_cmd_arg,
    ty_process_cmd_args_bytes, ty_process_cmd_output, ty_process_command, validate_and_prepare,
};
use crate::bytes::{bytes_from_slice, bytes_slice};
use crate::io::{IoErrKind, build_args_bytes_list, ty_io_error_message};
use crate::{TyList, str_bytes, str_new};

#[test]
fn decode_wait_status_exit_and_signal() {
    // POSIX encoding: normal exit `code << 8`, signal death `sig & 0x7f`.
    assert_eq!(decode_code(0), 0);
    assert_eq!(decode_signal(0), -1);
    assert_eq!(decode_success(0), 1);
    assert_eq!(decode_exit_code(0), 0);

    let exit_42 = 42 << 8;
    assert_eq!(decode_code(exit_42), 42);
    assert_eq!(decode_signal(exit_42), -1);
    assert_eq!(decode_success(exit_42), 0);
    assert_eq!(decode_exit_code(exit_42), 42);

    let exit_255 = 255 << 8;
    assert_eq!(decode_code(exit_255), 255);
    assert_eq!(decode_exit_code(exit_255), 255);

    let sigterm = libc::SIGTERM;
    assert_eq!(decode_code(sigterm), -1);
    assert_eq!(decode_signal(sigterm), libc::SIGTERM as i64);
    assert_eq!(decode_success(sigterm), 0);
    assert_eq!(decode_exit_code(sigterm), (128 + libc::SIGTERM) as i64);

    let sigint = libc::SIGINT;
    assert_eq!(decode_signal(sigint), libc::SIGINT as i64);
    assert_eq!(decode_exit_code(sigint), (128 + libc::SIGINT) as i64);
}

#[test]
fn validate_and_prepare_rejects_invalid_inputs() {
    assert_eq!(
        validate_and_prepare(b"", &[], &[], true).err(),
        Some(IoErrKind::NotFound)
    );
    assert_eq!(
        validate_and_prepare(b"echo\0bad", &[], &[], true).err(),
        Some(IoErrKind::NotFound)
    );
    assert_eq!(
        validate_and_prepare(b"echo", &[b"ok", b"bad\0arg"], &[], true).err(),
        Some(IoErrKind::Other)
    );
    assert_eq!(
        validate_and_prepare(b"echo", &[], &[(b"", b"v")], true).err(),
        Some(IoErrKind::Other)
    );
    assert_eq!(
        validate_and_prepare(b"echo", &[], &[(b"A=B", b"v")], true).err(),
        Some(IoErrKind::Other)
    );
    assert_eq!(
        validate_and_prepare(b"echo", &[], &[(b"A\0B", b"v")], true).err(),
        Some(IoErrKind::Other)
    );
    assert_eq!(
        validate_and_prepare(b"echo", &[], &[(b"A", b"v\0x")], true).err(),
        Some(IoErrKind::Other)
    );

    let ok = validate_and_prepare(b"/bin/echo", &[b"hi"], &[(b"K", b"V")], false)
        .expect("valid command");
    assert!(ok.has_slash);
    assert_eq!(ok.argv_storage.len(), 2);
    assert!(!ok.inherit_env);
}

#[test]
fn create_process_pipe_sets_cloexec_both_and_nonblock_parent_only() {
    for parent_is_write in [false, true] {
        let (parent, child) = create_process_pipe(parent_is_write).expect("create pipe");
        // SAFETY: Both descriptors are valid open pipe ends owned here.
        unsafe {
            let p_fd_flags = libc::fcntl(parent.as_raw_fd(), libc::F_GETFD);
            let c_fd_flags = libc::fcntl(child.as_raw_fd(), libc::F_GETFD);
            let p_fl_flags = libc::fcntl(parent.as_raw_fd(), libc::F_GETFL);
            let c_fl_flags = libc::fcntl(child.as_raw_fd(), libc::F_GETFL);
            assert_ne!(
                p_fd_flags & libc::FD_CLOEXEC,
                0,
                "parent missing FD_CLOEXEC"
            );
            assert_ne!(c_fd_flags & libc::FD_CLOEXEC, 0, "child missing FD_CLOEXEC");
            assert_ne!(
                p_fl_flags & libc::O_NONBLOCK,
                0,
                "parent missing O_NONBLOCK"
            );
            assert_eq!(
                c_fl_flags & libc::O_NONBLOCK,
                0,
                "child must remain blocking"
            );
        }
    }
}

#[test]
fn build_envp_clear_and_override_last_write_wins() {
    let storage = build_envp(
        false,
        &[
            (b"A".to_vec(), b"1".to_vec()),
            (b"B".to_vec(), b"2".to_vec()),
            (b"A".to_vec(), b"3".to_vec()),
        ],
    );
    let EnvStorage::Built { ptrs, .. } = &storage else {
        panic!("expected Built envp");
    };
    let mut rendered = Vec::new();
    for &p in ptrs {
        if p.is_null() {
            break;
        }
        // SAFETY: Each non-null pointer in `ptrs` points to a NUL-terminated entry in `storage`.
        let s = unsafe { CStr::from_ptr(p) }.to_str().expect("utf8");
        rendered.push(s.to_string());
    }
    assert_eq!(rendered, vec!["B=2", "A=3"]);
    assert_eq!(env_key(b"FOO=bar\0"), b"FOO");
    assert_eq!(env_key(b"BARE_KEY\0"), b"BARE_KEY");
}

#[test]
fn poll_io_drains_trailing_bytes_after_writer_closes_pollhup() {
    let (parent_stdout, child_stdout) = create_process_pipe(false).expect("pipe");
    let payload = b"trailing bytes before close\n";
    // SAFETY: `child_stdout` is an open pipe write end and `payload` is readable.
    let wrote = unsafe {
        libc::write(
            child_stdout.as_raw_fd(),
            payload.as_ptr().cast(),
            payload.len(),
        )
    };
    assert_eq!(wrote as usize, payload.len());
    // Close write end BEFORE polling so `poll(2)` observes `POLLHUP` with unread bytes.
    drop(child_stdout);

    let (stdout, stderr) = poll_io(None, &[], Some(parent_stdout), None)
        .ok()
        .expect("poll_io should succeed");
    assert_eq!(stdout, payload);
    assert!(stderr.is_empty());
}

#[test]
fn poll_io_ignores_epipe_when_reader_closes_stdin_early() {
    let (parent_stdin, child_stdin) = create_process_pipe(true).expect("pipe");
    // Close read end BEFORE polling so writing stdin hits `EPIPE`.
    drop(child_stdin);
    let (stdout, stderr) = poll_io(Some(parent_stdin), b"unconsumed stdin", None, None)
        .ok()
        .expect("EPIPE on stdin must not error");
    assert!(stdout.is_empty());
    assert!(stderr.is_empty());
}

#[test]
fn checked_append_appends_bytes() {
    let mut dst = Vec::new();
    assert!(checked_append(&mut dst, b"hello ").is_ok());
    assert!(checked_append(&mut dst, b"world").is_ok());
    assert_eq!(dst, b"hello world");
    // Confirm Oom variant is constructible for error-path coverage.
    let _: PollIoError = PollIoError::Oom;
}

/// A `Command` that runs `program`.
fn command(program: &str) -> *mut TyCommand {
    // SAFETY: `str_new` returns a well-formed `str`.
    unsafe { ty_process_command(str_new(program.as_bytes())) }
}

/// The arguments `cmd` would start its program with, the name left out.
fn arguments(cmd: *const TyCommand) -> Vec<Vec<u8>> {
    // SAFETY: Every caller passes a command made by `command`.
    let Ok(prepared) = (unsafe { prepare_command(cmd) }) else {
        panic!("the command is refused");
    };
    let args = prepared.argv_storage.iter().skip(1);
    args.map(|arg| arg.as_bytes().to_vec()).collect()
}

/// `Command.arg_bytes(arg)`, which the compiler lowers to `ty_process_cmd_arg`.
fn arg_bytes(cmd: *mut TyCommand, arg: &[u8]) {
    // SAFETY: `cmd` is a valid command, and `arg` readable for its length.
    let same = unsafe { ty_process_cmd_arg(cmd, arg.as_ptr(), arg.len() as i64) };
    assert_eq!(same, cmd);
}

/// `Command.args_bytes(items)`.
fn args_bytes(cmd: *mut TyCommand, items: *const TyList) {
    // SAFETY: `cmd` is a valid command, and `items` a valid `list<bytes>`.
    let same = unsafe { ty_process_cmd_args_bytes(cmd, items) };
    assert_eq!(same, cmd);
}

#[test]
fn raw_arguments_keep_every_byte_and_their_order() {
    let every_byte: Vec<u8> = (1..=255).collect();
    let cmd = command("/bin/echo");
    arg_bytes(cmd, b"caf\xE9");
    args_bytes(cmd, build_args_bytes_list(&[b"", b"\xFF\xFE", b""]));
    args_bytes(cmd, build_args_bytes_list(&[]));
    arg_bytes(cmd, b"");
    arg_bytes(cmd, &every_byte);
    let expected: [&[u8]; 6] = [b"caf\xE9", b"", b"\xFF\xFE", b"", b"", &every_byte];
    assert_eq!(arguments(cmd), expected);
}

#[test]
fn raw_arguments_are_copied_when_they_are_added() {
    let items = build_args_bytes_list(&[b"one", b"two"]);
    let cmd = command("/bin/echo");
    args_bytes(cmd, items);
    // SAFETY: `items` is a list of two `bytes` of three bytes each.
    unsafe {
        let first = ptr_list_slice(items)[0] as *mut TyList;
        (*first).data.write(b'X');
        assert_eq!(bytes_slice(first), b"Xne");
        (*items).len = 0;
    }
    assert_eq!(arguments(cmd), [b"one", b"two"]);
    // The same list may be added again, as it is by then.
    args_bytes(cmd, items);
    assert_eq!(arguments(cmd), [b"one", b"two"]);
}

/// Not cut off at the NUL, and no panic: `output` returns the error that a NUL
/// in the argument of `Command.arg` has always given.
#[test]
fn raw_arguments_with_a_nul_are_refused_before_anything_runs() {
    let marker = std::env::temp_dir().join(format!("ty-nul-args-{}", std::process::id()));
    let script = format!("touch '{}'", marker.display());
    let last: [&[u8]; 4] = [b"\0", b"a\0b", b"\0a", b"caf\xE9\0"];
    for with_nul in last {
        for one_by_one in [true, false] {
            let cmd = command("/bin/sh");
            for arg in [b"-c", script.as_bytes(), b"sh"] {
                arg_bytes(cmd, arg);
            }
            if one_by_one {
                arg_bytes(cmd, b"fine");
                arg_bytes(cmd, with_nul);
            } else {
                args_bytes(cmd, build_args_bytes_list(&[b"fine", with_nul]));
            }
            let mut out: *mut TyOutput = std::ptr::null_mut();
            // SAFETY: `cmd` is a valid command and `out` a writable slot; the
            // error is a valid record with a `str` in it.
            let message = unsafe {
                let error = ty_process_cmd_output(cmd, &mut out);
                assert!(!error.is_null(), "{with_nul:?} was accepted");
                str_bytes(ty_io_error_message(error))
            };
            assert_eq!(message, b"run /bin/sh: other error");
            assert!(out.is_null() && !marker.exists(), "the program was started");
        }
    }
    // The list itself holds the bytes: only a process cannot.
    // SAFETY: `bytes_from_slice` returns a valid `bytes`.
    assert_eq!(unsafe { bytes_slice(bytes_from_slice(b"a\0b")) }, b"a\0b");
}
