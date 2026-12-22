//! Unit tests for `std.process` runtime helpers (RFC-0017 §4.11 #2).

use std::ffi::CStr;
use std::os::fd::AsRawFd;

use super::posix::{
    EnvStorage, PollIoError, build_envp, checked_append, create_process_pipe, decode_code,
    decode_exit_code, decode_signal, decode_success, env_key, poll_io,
};
use super::validate_and_prepare;
use crate::io::IoErrKind;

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
