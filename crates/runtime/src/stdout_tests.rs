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
const FLUSH_CHILD_ENV: &str = "TYPHOON_STDOUT_FLUSH_CHILD_OUT";

#[cfg(unix)]
fn run_flush_order_child(out_path: &std::ffi::OsStr) -> ! {
    use std::os::fd::IntoRawFd;

    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(out_path)
        .expect("open child capture file");
    let raw_fd = file.into_raw_fd();

    // SAFETY: `raw_fd` is a freshly opened writable file descriptor owned by
    // this child process; the child executes only this single `--exact` test
    // (`--test-threads=1`), so no other code accesses fds 1, 2, or `out()`
    // concurrently. Redirecting fds 1 and 2 to the same open file description
    // shares its write offset so stdout and stderr writes are captured in
    // exact emission order.
    unsafe {
        assert!(libc::dup2(raw_fd, 1) >= 0, "dup2(fd, 1) failed");
        assert!(libc::dup2(raw_fd, 2) >= 0, "dup2(fd, 2) failed");
        if raw_fd > 2 {
            libc::close(raw_fd);
        }
    }

    // SAFETY: Each byte literal slice has the exact length passed.
    unsafe {
        // Buffer on stdout, then write to stderr: stdout must flush first.
        ty_io_write(b"out1|".as_ptr(), 5);
        ty_io_write_err(b"err1|".as_ptr(), 5);
        // Buffer on stdout, then call `ty_fs_read_text`: stdout must flush
        // before the fs operation even when the path does not exist.
        ty_io_write(b"out2|".as_ptr(), 5);
    }
    let missing = crate::str_new(b"/nonexistent_typhoon_test_path_xyz");
    let mut slot = std::ptr::null_mut();
    // SAFETY: `missing` is a valid `TyStr` allocated by `str_new` and `slot`
    // is a valid writable out-pointer.
    let _ = unsafe { crate::ty_fs_read_text(missing, &mut slot) };
    assert!(!PENDING.load(Ordering::Relaxed));

    // Buffer on stdout, then call `ty_fs_list_dir`: stdout must flush first.
    // SAFETY: byte literal has length 5.
    unsafe { ty_io_write(b"list|".as_ptr(), 5) };
    assert!(PENDING.load(Ordering::Relaxed));
    // SAFETY: `missing` is a valid `TyStr` and `slot` is a writable pointer slot.
    let _ = unsafe { crate::ty_fs_list_dir(missing, &mut slot) };
    assert!(!PENDING.load(Ordering::Relaxed));

    // Buffer on stdout, then call `ty_fs_kind`: stdout must flush first.
    // SAFETY: byte literal has length 4.
    unsafe { ty_io_write(b"kind".as_ptr(), 4) };
    assert!(PENDING.load(Ordering::Relaxed));
    // SAFETY: `missing` is a valid `TyStr`.
    let _ = unsafe { crate::ty_fs_kind(missing) };
    assert!(!PENDING.load(Ordering::Relaxed));

    // Exit immediately without `atexit` flush: if any of the `ty_fs_*` calls
    // did not flush pending stdout, those bytes would remain buffered and be lost.
    // SAFETY: `libc::_exit` has no preconditions and terminates immediately.
    unsafe { libc::_exit(0) }
}

#[cfg(unix)]
#[test]
fn stderr_write_and_fs_ops_flush_pending_stdout_in_order() {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    if let Some(out_path) = std::env::var_os(FLUSH_CHILD_ENV) {
        run_flush_order_child(&out_path);
    }

    let out_path = std::env::temp_dir().join(format!(
        "typhoon-rt-stdout-order-{}.bin",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&out_path);

    let exe = std::env::current_exe().expect("locate current test executable");
    let mut child = Command::new(exe)
        .args([
            "--exact",
            "stdout::tests::stderr_write_and_fs_ops_flush_pending_stdout_in_order",
            "--test-threads=1",
        ])
        .env(FLUSH_CHILD_ENV, &out_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn flush-order child test");

    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll child status") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_file(&out_path);
            panic!("timed out waiting for flush-order child test");
        }
        std::thread::sleep(Duration::from_millis(10));
    };

    let merged = std::fs::read(&out_path).expect("read child capture file");
    let _ = std::fs::remove_file(&out_path);
    assert!(status.success(), "child exited with {status:?}");
    assert_eq!(merged, b"out1|err1|out2|list|kind");
}

/// The answer is that of the standard library, whatever the tests write to;
/// `native/diag_color.rs` of the native suite has it with a real terminal.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn stderr_is_tty_agrees_with_std() {
    use std::io::IsTerminal;

    let expected = i32::from(std::io::stderr().is_terminal());
    assert_eq!(super::typhoon_stderr_is_tty(), expected);
}
