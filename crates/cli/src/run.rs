//! Process execution for `typhoon run` (RFC-0010 §4.3 #5, §4.5 #8).
//!
//! Leaves `SIGINT` (Ctrl-C) to the compiled program by catching it with a
//! no-op handler while the child runs (unless `typhoon run` inherited
//! `SIGINT` ignored), clears the child's signal mask in `pre_exec`, retries
//! `wait` on `EINTR`, restores the previous disposition afterwards, and maps a
//! signal death `n` to exit status `128 + n`.

use std::ffi::OsString;
use std::io;
use std::path::Path;
use std::process::{Command, ExitCode, ExitStatus};

/// Exit code fallback for a non-representable status.
const EXIT_ERROR: u8 = 1;

/// Spawns `binary` with `args` inheriting stdio and returns the exit code to
/// propagate from `typhoon run` (RFC-0010 §4.3 #5, §4.5 #8).
pub(crate) fn exec_compiled(binary: &Path, args: &[OsString]) -> io::Result<ExitCode> {
    #[cfg(unix)]
    let _sigint_guard = SigintGuard::install()?;

    let mut cmd = Command::new(binary);
    cmd.args(args);

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: `sigemptyset` and `pthread_sigmask` are async-signal-safe
        // POSIX calls; no allocations or locks run between `fork` and `exec`.
        unsafe {
            cmd.pre_exec(|| {
                let mut empty: libc::sigset_t = std::mem::zeroed();
                if libc::sigemptyset(&mut empty) != 0 {
                    return Err(io::Error::last_os_error());
                }
                let rc = libc::pthread_sigmask(libc::SIG_SETMASK, &empty, std::ptr::null_mut());
                if rc != 0 {
                    return Err(io::Error::from_raw_os_error(rc));
                }
                Ok(())
            });
        }
    }

    let mut child = cmd.spawn()?;
    let status = loop {
        match child.wait() {
            Ok(status) => break status,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    };
    Ok(status_to_exit_code(status))
}

/// Maps `status` to a shell-style exit code: normal exit code, or `128 + n`
/// when killed by signal `n` (RFC-0010 §4.3 #5).
fn status_to_exit_code(status: ExitStatus) -> ExitCode {
    if let Some(code) = status.code() {
        return ExitCode::from(u8::try_from(code).unwrap_or(EXIT_ERROR));
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            let code = 128i32.saturating_add(sig);
            return ExitCode::from(u8::try_from(code).unwrap_or(EXIT_ERROR));
        }
    }
    ExitCode::from(EXIT_ERROR)
}

#[cfg(unix)]
extern "C" fn noop_sigint(_: libc::c_int) {}

/// Restores `typhoon run`'s previous `SIGINT` disposition on drop, including
/// when spawning or waiting fails (RFC-0010 §4.5 #8).
#[cfg(unix)]
struct SigintGuard {
    prev: Option<libc::sigaction>,
}

#[cfg(unix)]
impl SigintGuard {
    fn install() -> io::Result<Self> {
        // SAFETY: Querying and installing a no-op `SIGINT` handler with
        // initialized `sigaction` structs.
        unsafe {
            let mut prev: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(libc::SIGINT, std::ptr::null(), &mut prev) != 0 {
                return Err(io::Error::last_os_error());
            }
            // If `typhoon run` inherited `SIGINT` ignored, install nothing so
            // the child inherits the ignored disposition too (§4.5 #8).
            if prev.sa_sigaction == libc::SIG_IGN {
                return Ok(Self { prev: None });
            }
            let mut next: libc::sigaction = std::mem::zeroed();
            next.sa_sigaction = noop_sigint as *const () as usize;
            libc::sigemptyset(&mut next.sa_mask);
            next.sa_flags = 0;
            if libc::sigaction(libc::SIGINT, &next, std::ptr::null_mut()) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self { prev: Some(prev) })
        }
    }
}

#[cfg(unix)]
impl Drop for SigintGuard {
    fn drop(&mut self) {
        if let Some(prev) = self.prev {
            // SAFETY: `prev` is the exact `sigaction` saved before `install`.
            unsafe {
                let _ = libc::sigaction(libc::SIGINT, &prev, std::ptr::null_mut());
            }
        }
    }
}
