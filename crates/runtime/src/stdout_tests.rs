//! Unit tests for stdout pending-flush behavior before stderr writes and
//! `std.fs` operations (RFC-0010 §4.2 #4, #8, §4.20 #4).

use std::io::Write;
use std::sync::atomic::Ordering;

use super::{PENDING, out, ty_io_write, ty_io_write_err, ty_rt_flush_stdout};

#[test]
fn pending_flag_tracks_buffered_bytes_and_skips_flush_when_empty() {
    // Ensure a clean starting state.
    ty_rt_flush_stdout();
    assert!(!PENDING.load(Ordering::Relaxed));

    // When nothing is pending, `ty_rt_flush_stdout` leaves `PENDING` false.
    ty_rt_flush_stdout();
    assert!(!PENDING.load(Ordering::Relaxed));

    // Writing to a capture buffer must NOT mark stdout as pending.
    {
        let mut sink = out();
        sink.captures.push(Some(Vec::new()));
        let _ = sink.write_all(b"captured only");
        let captured = sink.captures.pop().flatten().unwrap_or_default();
        assert_eq!(captured, b"captured only");
    }
    assert!(!PENDING.load(Ordering::Relaxed));

    // Writing empty data to `ty_io_write` or `ty_io_write_err` has no effect.
    // SAFETY: zero length never dereferences the pointer.
    unsafe {
        ty_io_write(std::ptr::null(), 0);
        ty_io_write_err(std::ptr::null(), 0);
    }
    assert!(!PENDING.load(Ordering::Relaxed));
}

#[cfg(unix)]
#[test]
fn stderr_write_and_fs_read_flush_pending_stdout_in_order() {
    use std::io::Read;
    use std::os::fd::AsRawFd;

    let (mut reader, writer) = std::io::pipe().expect("pipe");

    // SAFETY: Forking to redirect fds 1 and 2 onto the shared pipe without
    // disturbing the test runner process's own stdout/stderr.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork failed");
    if pid == 0 {
        let wfd = writer.as_raw_fd();
        // SAFETY: `wfd` is a valid pipe write end; redirecting fds 1 and 2 to
        // the same pipe lets us observe merged stdout+stderr ordering.
        unsafe {
            libc::dup2(wfd, 1);
            libc::dup2(wfd, 2);
            drop(reader);
            drop(writer);
            // Buffer on stdout, then write to stderr: stdout must flush first.
            ty_io_write(b"out1|".as_ptr(), 5);
            ty_io_write_err(b"err1|".as_ptr(), 5);
            // Buffer on stdout, then call `ty_fs_read_text`: stdout must flush
            // before the fs operation even when the path does not exist.
            ty_io_write(b"out2".as_ptr(), 4);
            let missing = crate::str_new(b"/nonexistent_typhoon_test_path_xyz");
            let mut slot = std::ptr::null_mut();
            let _ = crate::ty_fs_read_text(missing, &mut slot);
            // Exit immediately via `_exit` without `atexit` flush: if `out2`
            // was not flushed by `ty_fs_read_text`, it would be lost here.
            libc::_exit(0);
        }
    }

    drop(writer);
    let mut merged = Vec::new();
    reader.read_to_end(&mut merged).expect("read merged pipe");

    let mut status: libc::c_int = 0;
    loop {
        // SAFETY: `pid` is our child and `status` is writable.
        let waited = unsafe { libc::waitpid(pid, &mut status, 0) };
        if waited < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        assert_eq!(waited, pid);
        break;
    }
    assert!(libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0);
    assert_eq!(merged, b"out1|err1|out2");
}
