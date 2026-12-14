//! Unit tests for `std.signal` handler, setup/rollback, and `poll` `EINTR`
//! behavior (RFC-0010 §4.5, §4.20 #4, §7).
//!
//! Process-wide signal and mask tests run in a clean re-exec'd `--exact` child
//! process (`--test-threads=1`) rather than forking inside a multithreaded
//! test process.

use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

#[cfg(unix)]
use super::{
    SHUTDOWN_PIPE_READ, SHUTDOWN_PIPE_WRITE, SetupHooks, create_nonblocking_cloexec_pipe,
    setup_shutdown_with, shutdown_handler_core,
};

#[cfg(unix)]
#[test]
fn internal_pipe_has_cloexec_and_nonblock_flags() {
    let (read_fd, write_fd) = create_nonblocking_cloexec_pipe().expect("create internal pipe");
    for fd in [read_fd, write_fd] {
        // SAFETY: `fd` is an open pipe descriptor returned above.
        unsafe {
            let fd_flags = libc::fcntl(fd, libc::F_GETFD);
            assert!(fd_flags >= 0 && (fd_flags & libc::FD_CLOEXEC) != 0);
            let fl_flags = libc::fcntl(fd, libc::F_GETFL);
            assert!(fl_flags >= 0 && (fl_flags & libc::O_NONBLOCK) != 0);
        }
    }
    // SAFETY: Both descriptors came from `create_nonblocking_cloexec_pipe` above.
    unsafe {
        libc::close(read_fd);
        libc::close(write_fd);
    }
}

/// Installs a seccomp filter in the current isolated test child process that
/// returns `EPERM` for `fcntl(F_SETFD)` and `fcntl(F_SETFL)` while allowing
/// `F_GETFD`, `F_GETFL`, `pipe2`, and all other syscalls.
#[cfg(all(
    target_os = "linux",
    target_endian = "little",
    target_pointer_width = "64"
))]
fn install_deny_fcntl_set_seccomp() -> Result<(), libc::c_int> {
    const BPF_LD_W_ABS: u16 = 0x20;
    const BPF_JMP_JEQ_K: u16 = 0x15;
    const BPF_RET_K: u16 = 0x06;
    const SECCOMP_RET_ALLOW: u32 = 0x7fff_0000;
    const SECCOMP_RET_ERRNO: u32 = 0x0005_0000;
    // `struct seccomp_data`: `nr` (4) + `arch` (4) + `ip` (8) + `args[0]` (8) = 24.
    const OFF_NR: u32 = 0;
    const OFF_ARG1_LO: u32 = 24;

    let stmt = |code: u16, jt: u8, jf: u8, k: u32| libc::sock_filter { code, jt, jf, k };
    let mut filter = [
        stmt(BPF_LD_W_ABS, 0, 0, OFF_NR),
        stmt(BPF_JMP_JEQ_K, 0, 3, libc::SYS_fcntl as u32),
        stmt(BPF_LD_W_ABS, 0, 0, OFF_ARG1_LO),
        stmt(BPF_JMP_JEQ_K, 2, 0, libc::F_SETFD as u32),
        stmt(BPF_JMP_JEQ_K, 1, 0, libc::F_SETFL as u32),
        stmt(BPF_RET_K, 0, 0, SECCOMP_RET_ALLOW),
        stmt(BPF_RET_K, 0, 0, SECCOMP_RET_ERRNO | (libc::EPERM as u32)),
    ];
    let prog = libc::sock_fprog {
        len: filter.len() as u16,
        filter: filter.as_mut_ptr(),
    };
    // SAFETY: Isolated `--exact` child process; `prog` points to a valid
    // 7-instruction BPF program that only blocks `fcntl(F_SETFD | F_SETFL)`.
    unsafe {
        if libc::prctl(
            libc::PR_SET_NO_NEW_PRIVS,
            1 as libc::c_ulong,
            0 as libc::c_ulong,
            0 as libc::c_ulong,
            0 as libc::c_ulong,
        ) != 0
        {
            return Err(crate::errno::get());
        }
        if libc::prctl(
            libc::PR_SET_SECCOMP,
            libc::SECCOMP_MODE_FILTER as libc::c_ulong,
            (&prog as *const libc::sock_fprog) as libc::c_ulong,
            0 as libc::c_ulong,
            0 as libc::c_ulong,
        ) != 0
        {
            return Err(crate::errno::get());
        }
    }
    Ok(())
}

/// Proves that Linux `create_nonblocking_cloexec_pipe` sets `FD_CLOEXEC` and
/// `O_NONBLOCK` atomically via `pipe2` without any post-hoc `fcntl(F_SETFD)` or
/// `fcntl(F_SETFL)` calls.
#[cfg(all(
    target_os = "linux",
    target_endian = "little",
    target_pointer_width = "64"
))]
#[test]
fn linux_internal_pipe_uses_atomic_pipe2_without_fcntl_setters() {
    const GUARD: &str = "TYPHOON_TEST_SIGNAL_PIPE2_SECCOMP";
    if std::env::var_os(GUARD).is_none() {
        let out = run_in_child(
            "signal::tests::linux_internal_pipe_uses_atomic_pipe2_without_fcntl_setters",
            GUARD,
        );
        assert!(
            out.status.success(),
            "child failed: status={:?}\nstdout={}\nstderr={}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }

    if let Err(errno) = install_deny_fcntl_set_seccomp() {
        let required = std::env::vars_os().any(|(k, v)| {
            k.to_str()
                .is_some_and(|name| name.starts_with("TYPHOON_REQUIRE_"))
                && v == "1"
        });
        if (errno == libc::EINVAL || errno == libc::ENOSYS) && !required {
            return;
        }
        panic!("seccomp setup failed with errno={errno} (required={required})");
    }
    // Confirm the filter blocks post-hoc `fcntl(F_SETFD)` with `EPERM`.
    // SAFETY: `fcntl(0, F_SETFD, 0)` is intercepted by the seccomp filter above.
    unsafe {
        assert_eq!(libc::fcntl(0, libc::F_SETFD, 0), -1);
        assert_eq!(crate::errno::get(), libc::EPERM);
    }

    let (read_fd, write_fd) =
        create_nonblocking_cloexec_pipe().expect("pipe2 must not need fcntl(F_SETFD/F_SETFL)");
    for fd in [read_fd, write_fd] {
        // SAFETY: `fd` is an open pipe descriptor returned above; `F_GETFD`/`F_GETFL` are allowed.
        unsafe {
            let fd_flags = libc::fcntl(fd, libc::F_GETFD);
            assert!(fd_flags >= 0 && (fd_flags & libc::FD_CLOEXEC) != 0);
            let fl_flags = libc::fcntl(fd, libc::F_GETFL);
            assert!(fl_flags >= 0 && (fl_flags & libc::O_NONBLOCK) != 0);
        }
    }
    // SAFETY: Both descriptors were created above and are closed once here.
    unsafe {
        libc::close(read_fd);
        libc::close(write_fd);
    }
}

#[cfg(unix)]
#[test]
fn handler_preserves_errno_and_distinguishes_first_from_second_delivery() {
    let mut fds = [-1 as libc::c_int; 2];
    // SAFETY: `fds` is a writable 2-element array for `libc::pipe`.
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
    // SAFETY: `fds[1]` is an open pipe descriptor.
    let flags = unsafe { libc::fcntl(fds[1], libc::F_GETFL) };
    // SAFETY: `fds[1]` is open and `flags` came from `F_GETFL`.
    assert!(unsafe { libc::fcntl(fds[1], libc::F_SETFL, flags | libc::O_NONBLOCK) } >= 0);

    let requested = AtomicBool::new(false);
    let pipe_write = AtomicI32::new(fds[1]);
    let mut second_sig = None;

    // Set a known `errno` before invoking the first delivery.
    crate::errno::set(libc::EINVAL);
    shutdown_handler_core(libc::SIGTERM, &requested, &pipe_write, |sig| {
        second_sig = Some(sig);
    });
    assert_eq!(crate::errno::get(), libc::EINVAL);
    assert!(requested.load(Ordering::Acquire));
    assert_eq!(second_sig, None);

    // One byte must have been written to the pipe.
    let mut byte = 0u8;
    // SAFETY: `fds[0]` is open and `byte` is 1 writable byte.
    let n = unsafe { libc::read(fds[0], (&raw mut byte).cast(), 1) };
    assert_eq!(n, 1);
    assert_eq!(byte, 1);

    // Second delivery must invoke `on_second` with the signal number.
    shutdown_handler_core(libc::SIGINT, &requested, &pipe_write, |sig| {
        second_sig = Some(sig);
    });
    assert_eq!(second_sig, Some(libc::SIGINT));

    // SAFETY: Both pipe fds were created by this test and are no longer used.
    unsafe {
        libc::close(fds[0]);
        libc::close(fds[1]);
    }
}

/// Runs `test_name` in a fresh child process with `--exact --test-threads=1`
/// and `env_key=1`, verifying that the child succeeded and actually ran `1 passed`
/// test (so a misspelled test name cannot pass silently with `0 passed`).
#[cfg(unix)]
fn run_in_child(test_name: &str, env_key: &str) -> std::process::Output {
    let exe = std::env::current_exe().expect("current test binary");
    let out = std::process::Command::new(exe)
        .args(["--exact", test_name, "--test-threads=1", "--nocapture"])
        .env(env_key, "1")
        .output()
        .expect("spawn signal child test");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "child test `{test_name}` did not run and pass: status={:?}\nstdout={stdout}\nstderr={}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

#[cfg(unix)]
#[test]
fn setup_unblocks_previously_blocked_shutdown_signals() {
    const GUARD: &str = "TYPHOON_TEST_SIGNAL_UNBLOCK";
    if std::env::var_os(GUARD).is_none() {
        let out = run_in_child(
            "signal::tests::setup_unblocks_previously_blocked_shutdown_signals",
            GUARD,
        );
        assert!(
            out.status.success(),
            "child failed: status={:?}\nstdout={}\nstderr={}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }

    // Block SIGTERM and SIGINT before calling `ty_signal_catch_shutdown`.
    // SAFETY: This child runs only this single `--exact` test; `set` is a
    // stack-local `sigset_t`.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        assert_eq!(libc::sigemptyset(&mut set), 0);
        assert_eq!(libc::sigaddset(&mut set, libc::SIGTERM), 0);
        assert_eq!(libc::sigaddset(&mut set, libc::SIGINT), 0);
        assert_eq!(
            libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut()),
            0
        );
    }

    super::ty_signal_catch_shutdown();
    // Second call is a no-op.
    super::ty_signal_catch_shutdown();

    // SAFETY: `cur` is a stack-local `sigset_t` read by `pthread_sigmask`.
    unsafe {
        let mut cur: libc::sigset_t = std::mem::zeroed();
        assert_eq!(
            libc::pthread_sigmask(libc::SIG_SETMASK, std::ptr::null(), &mut cur),
            0
        );
        assert_eq!(libc::sigismember(&cur, libc::SIGTERM), 0);
        assert_eq!(libc::sigismember(&cur, libc::SIGINT), 0);
    }

    // Verify internal pipe flags (`O_NONBLOCK` and `FD_CLOEXEC`) and installed
    // `sigaction` flags (`SA_RESTART`) and `sa_mask` (both signals masked).
    let read_fd = SHUTDOWN_PIPE_READ.load(Ordering::Acquire);
    let write_fd = SHUTDOWN_PIPE_WRITE.load(Ordering::Acquire);
    assert!(read_fd >= 0 && write_fd >= 0);
    for fd in [read_fd, write_fd] {
        // SAFETY: `fd` is an open internal pipe descriptor set by `catch_shutdown`.
        unsafe {
            let fd_flags = libc::fcntl(fd, libc::F_GETFD);
            assert!(fd_flags >= 0 && (fd_flags & libc::FD_CLOEXEC) != 0);
            let fl_flags = libc::fcntl(fd, libc::F_GETFL);
            assert!(fl_flags >= 0 && (fl_flags & libc::O_NONBLOCK) != 0);
        }
    }
    for sig in [libc::SIGTERM, libc::SIGINT] {
        // SAFETY: `cur_sa` is a stack-local `sigaction` struct queried for `sig`.
        unsafe {
            let mut cur_sa: libc::sigaction = std::mem::zeroed();
            assert_eq!(libc::sigaction(sig, std::ptr::null(), &mut cur_sa), 0);
            assert_ne!(cur_sa.sa_flags & libc::SA_RESTART, 0);
            assert_eq!(libc::sigismember(&cur_sa.sa_mask, libc::SIGTERM), 1);
            assert_eq!(libc::sigismember(&cur_sa.sa_mask, libc::SIGINT), 1);
        }
    }
    assert_eq!(super::ty_signal_shutdown_requested(), 0);
}

#[cfg(unix)]
fn open_fds_snapshot() -> Vec<libc::c_int> {
    (0..64)
        .filter(|&fd| {
            // SAFETY: `fcntl(F_GETFD)` safely queries whether `fd` is open.
            unsafe { libc::fcntl(fd, libc::F_GETFD) >= 0 }
        })
        .collect()
}

#[cfg(unix)]
#[test]
fn setup_failure_on_first_sigaction_closes_pipe_and_restores_mask() {
    const GUARD: &str = "TYPHOON_TEST_SIGNAL_FAIL_FIRST";
    if std::env::var_os(GUARD).is_none() {
        let out = run_in_child(
            "signal::tests::setup_failure_on_first_sigaction_closes_pipe_and_restores_mask",
            GUARD,
        );
        assert!(
            out.status.success(),
            "child failed: status={:?}\nstdout={}\nstderr={}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }

    // SAFETY: This child runs only this single `--exact` test; `set` is stack-local.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        assert_eq!(libc::sigemptyset(&mut set), 0);
        assert_eq!(libc::sigaddset(&mut set, libc::SIGTERM), 0);
        assert_eq!(
            libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut()),
            0
        );
    }

    let before_fds = open_fds_snapshot();
    let hooks = SetupHooks {
        install_term: fail_install,
        install_int: fail_install,
    };
    assert_eq!(setup_shutdown_with(&hooks), Err(()));

    assert_eq!(SHUTDOWN_PIPE_READ.load(Ordering::Acquire), -1);
    assert_eq!(SHUTDOWN_PIPE_WRITE.load(Ordering::Acquire), -1);
    assert_eq!(
        open_fds_snapshot(),
        before_fds,
        "pipe fds must be closed when install_term fails"
    );

    // SAFETY: `cur_mask` is a stack-local `sigset_t` read by `pthread_sigmask`.
    unsafe {
        let mut cur_mask: libc::sigset_t = std::mem::zeroed();
        assert_eq!(
            libc::pthread_sigmask(libc::SIG_SETMASK, std::ptr::null(), &mut cur_mask),
            0
        );
        assert_eq!(libc::sigismember(&cur_mask, libc::SIGTERM), 1);
    }
}

#[cfg(unix)]
fn fail_install(_new: &libc::sigaction, _old: &mut libc::sigaction) -> libc::c_int {
    -1
}

#[cfg(unix)]
fn ok_install_term(new: &libc::sigaction, old: &mut libc::sigaction) -> libc::c_int {
    // SAFETY: `new` and `old` are valid `sigaction` pointers and `SIGTERM` is valid.
    unsafe { libc::sigaction(libc::SIGTERM, new, old) }
}

#[cfg(unix)]
#[test]
fn setup_failure_after_first_sigaction_restores_disposition_mask_and_keeps_pipe_open() {
    const GUARD: &str = "TYPHOON_TEST_SIGNAL_ROLLBACK";
    if std::env::var_os(GUARD).is_none() {
        let out = run_in_child(
            "signal::tests::setup_failure_after_first_sigaction_restores_disposition_mask_and_keeps_pipe_open",
            GUARD,
        );
        assert!(
            out.status.success(),
            "child failed: status={:?}\nstdout={}\nstderr={}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }

    // Set SIGTERM to SIG_IGN and block SIGTERM beforehand so we can verify
    // both the previous disposition and previous mask are restored on failure.
    // SAFETY: This child runs only this single `--exact` test; `sa` and `set`
    // are stack-local initialized C structs.
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = libc::SIG_IGN;
        assert_eq!(libc::sigemptyset(&mut sa.sa_mask), 0);
        assert_eq!(libc::sigaction(libc::SIGTERM, &sa, std::ptr::null_mut()), 0);

        let mut set: libc::sigset_t = std::mem::zeroed();
        assert_eq!(libc::sigemptyset(&mut set), 0);
        assert_eq!(libc::sigaddset(&mut set, libc::SIGTERM), 0);
        assert_eq!(
            libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut()),
            0
        );
    }

    let hooks = SetupHooks {
        install_term: ok_install_term,
        install_int: fail_install,
    };
    assert_eq!(setup_shutdown_with(&hooks), Err(()));

    // Verify SIGTERM disposition is restored to SIG_IGN.
    // SAFETY: `cur_sa` is a stack-local `sigaction` struct.
    unsafe {
        let mut cur_sa: libc::sigaction = std::mem::zeroed();
        assert_eq!(
            libc::sigaction(libc::SIGTERM, std::ptr::null(), &mut cur_sa),
            0
        );
        assert_eq!(cur_sa.sa_sigaction, libc::SIG_IGN);
    }

    // Verify saved mask (SIGTERM blocked) is restored.
    // SAFETY: `cur_mask` is a stack-local `sigset_t`.
    unsafe {
        let mut cur_mask: libc::sigset_t = std::mem::zeroed();
        assert_eq!(
            libc::pthread_sigmask(libc::SIG_SETMASK, std::ptr::null(), &mut cur_mask),
            0
        );
        assert_eq!(libc::sigismember(&cur_mask, libc::SIGTERM), 1);
    }

    // Verify the internal pipe stayed open because the SIGTERM handler had
    // already been installed (RFC-0010 §4.5 #1).
    let read_fd = SHUTDOWN_PIPE_READ.load(Ordering::Acquire);
    let write_fd = SHUTDOWN_PIPE_WRITE.load(Ordering::Acquire);
    assert!(read_fd >= 0 && write_fd >= 0);
    // SAFETY: `fcntl(F_GETFD)` queries open state of the pipe descriptors.
    unsafe {
        assert!(libc::fcntl(read_fd, libc::F_GETFD) >= 0);
        assert!(libc::fcntl(write_fd, libc::F_GETFD) >= 0);
    }
}

#[cfg(unix)]
fn send_sigterm_until_poll_returns(main_tid: usize, poll_done: &AtomicBool) {
    let pipe_read = SHUTDOWN_PIPE_READ.load(Ordering::Acquire);
    assert!(pipe_read >= 0);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(6);
    loop {
        // SAFETY: `main_tid` remains alive until the main thread joins this thread.
        unsafe { libc::pthread_kill(main_tid as libc::pthread_t, libc::SIGTERM) };
        // Wait until the wake byte is actually read before ever resetting
        // `SHUTDOWN_REQUESTED` or sending another signal, so a delayed delivery
        // can never collide with a new signal and trigger second-signal exit.
        let mut drained = false;
        while !drained && std::time::Instant::now() < deadline {
            let mut wake_fd = libc::pollfd {
                fd: pipe_read,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: `wake_fd` references the open internal pipe read end.
            if unsafe { libc::poll(&mut wake_fd, 1, 50) } > 0 {
                let mut byte = 0u8;
                // SAFETY: `pipe_read` is open and `byte` is 1 writable byte.
                if unsafe { libc::read(pipe_read, (&raw mut byte).cast(), 1) } == 1 {
                    drained = true;
                }
            }
        }
        if !drained {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
        if poll_done.load(Ordering::Acquire) || std::time::Instant::now() >= deadline {
            break;
        }
        // The previous signal was delivered (wake byte drained) before `poll`
        // entered the kernel; clear the flag before sending the next `SIGTERM`.
        super::SHUTDOWN_REQUESTED.store(false, Ordering::Release);
    }
}

/// Verifies RFC-0010 §4.5 #5 & §7: `poll` returns `EINTR` on Linux and macOS
/// even when the interrupting handler is installed with `SA_RESTART`.
#[cfg(unix)]
#[test]
fn poll_returns_eintr_under_sa_restart_handler() {
    const GUARD: &str = "TYPHOON_TEST_POLL_EINTR";
    if std::env::var_os(GUARD).is_none() {
        let out = run_in_child(
            "signal::tests::poll_returns_eintr_under_sa_restart_handler",
            GUARD,
        );
        assert!(
            out.status.success(),
            "child failed: status={:?}\nstdout={}\nstderr={}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }

    super::ty_signal_catch_shutdown();

    let mut fds = [-1 as libc::c_int; 2];
    // SAFETY: `fds` is a writable 2-element array for `libc::pipe`.
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);

    // Loop sending `SIGTERM` to this thread until `poll` has returned so the
    // test never flakes if the first signal lands before `poll` enters the kernel.
    // SAFETY: `pthread_self` has no preconditions and returns this thread's handle.
    let main_tid = unsafe { libc::pthread_self() } as usize;
    let poll_done = std::sync::Arc::new(AtomicBool::new(false));
    let done_for_sender = std::sync::Arc::clone(&poll_done);
    let sender = std::thread::spawn(move || {
        send_sigterm_until_poll_returns(main_tid, &done_for_sender);
    });

    let mut pfd = libc::pollfd {
        fd: fds[0],
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: `pfd` is a valid 1-element `pollfd` array with an open fd.
    let rc = unsafe { libc::poll(&mut pfd, 1, 5_000) };
    let errno = std::io::Error::last_os_error().raw_os_error();
    poll_done.store(true, Ordering::Release);
    let _ = sender.join();

    // SAFETY: Pipe descriptors belong to this test.
    unsafe {
        libc::close(fds[0]);
        libc::close(fds[1]);
    }

    assert_eq!(rc, -1, "poll must be interrupted by SA_RESTART handler");
    assert_eq!(errno, Some(libc::EINTR));
    assert_eq!(super::ty_signal_shutdown_requested(), 1);
}
