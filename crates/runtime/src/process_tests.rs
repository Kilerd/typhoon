//! Unit tests for process exit validation, `end_by_signal`, `SIGPIPE`, and
//! standard descriptor sanitization (RFC-0010 §4.3–§4.4, §4.20 #4).

use super::exit_code_in_range;

#[test]
fn exit_code_range_checks_boundaries() {
    assert_eq!(exit_code_in_range(0), Some(0));
    assert_eq!(exit_code_in_range(1), Some(1));
    assert_eq!(exit_code_in_range(101), Some(101));
    assert_eq!(exit_code_in_range(255), Some(255));
    assert_eq!(exit_code_in_range(-1), None);
    assert_eq!(exit_code_in_range(256), None);
    assert_eq!(exit_code_in_range(i64::MIN), None);
    assert_eq!(exit_code_in_range(i64::MAX), None);
}

#[cfg(unix)]
#[test]
fn end_by_signal_unblocks_and_terminates_child() {
    use super::end_by_signal;

    // SAFETY: `fork` in a child-immediate-exit test; the child executes only
    // async-signal-safe calls (`sigemptyset`, `sigaddset`, `pthread_sigmask`,
    // `sigaction`, `raise`, `_exit`).
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork failed");
    if pid == 0 {
        // Block SIGPIPE and ignore it before calling `end_by_signal`, proving
        // that `end_by_signal` both resets the disposition and unblocks it.
        // SAFETY: async-signal-safe POSIX signal calls on stack-local structs.
        unsafe {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            libc::sigaddset(&mut set, libc::SIGPIPE);
            libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());

            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = libc::SIG_IGN;
            libc::sigemptyset(&mut sa.sa_mask);
            libc::sigaction(libc::SIGPIPE, &sa, std::ptr::null_mut());
        }
        end_by_signal(libc::SIGPIPE);
    }

    let mut status: libc::c_int = 0;
    loop {
        // SAFETY: `pid` is our child and `status` is a valid writable `c_int`.
        let waited = unsafe { libc::waitpid(pid, &mut status, 0) };
        if waited < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        assert_eq!(waited, pid, "waitpid failed");
        break;
    }
    assert!(
        libc::WIFSIGNALED(status),
        "expected child to die by signal, got status {status:#x}"
    );
    assert_eq!(libc::WTERMSIG(status), libc::SIGPIPE);
}

#[cfg(unix)]
#[test]
fn ensure_standard_fds_reopens_closed_descriptors_on_dev_null() {
    use super::ensure_standard_fds;

    // SAFETY: `fork` in a child that performs only POSIX fd operations and `_exit`.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork failed");
    if pid == 0 {
        // SAFETY: Closing fds 0 and 1 in the child, running `ensure_standard_fds`,
        // and comparing `fstat` results with `/dev/null`.
        unsafe {
            libc::close(0);
            libc::close(1);
            ensure_standard_fds();

            let mut null_stat: libc::stat = std::mem::zeroed();
            if libc::stat(c"/dev/null".as_ptr(), &mut null_stat) != 0 {
                libc::_exit(10);
            }
            for fd in [0, 1] {
                let mut st: libc::stat = std::mem::zeroed();
                if libc::fstat(fd, &mut st) != 0 {
                    libc::_exit(20 + fd);
                }
                if st.st_dev != null_stat.st_dev || st.st_ino != null_stat.st_ino {
                    libc::_exit(30 + fd);
                }
            }
            libc::_exit(0);
        }
    }

    let mut status: libc::c_int = 0;
    loop {
        // SAFETY: `pid` is our child and `status` is a valid writable `c_int`.
        let waited = unsafe { libc::waitpid(pid, &mut status, 0) };
        if waited < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        assert_eq!(waited, pid, "waitpid failed");
        break;
    }
    assert!(
        libc::WIFEXITED(status),
        "child did not exit normally: {status:#x}"
    );
    assert_eq!(libc::WEXITSTATUS(status), 0);
}
