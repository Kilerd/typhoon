//! Child processes of the tests, and the pipes and sockets they are tested
//! with: every wait has a limit, and a child never outlives its test.

use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::TcpStream;
use std::os::fd::AsRawFd;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Maps `ExitStatus` to a shell-style status (`128 + signal` on Unix signal death).
pub(super) fn effective_status(status: ExitStatus) -> i32 {
    status
        .code()
        .or_else(|| status.signal().map(|sig| 128 + sig))
        .unwrap_or(-1)
}

fn send_sigkill(pid: u32, use_sudo: bool) {
    if use_sudo {
        let _ = Command::new("sudo")
            .args(["-n", "kill", "-KILL", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    } else {
        // SAFETY: `pid` is a process spawned by this test; `ESRCH` is harmless
        // if it has already exited.
        unsafe {
            let _ = libc::kill(pid as libc::pid_t, libc::SIGKILL);
        }
    }
}

fn kill_pgrp(pgid: u32, use_sudo: bool) {
    if use_sudo {
        let _ = Command::new("sudo")
            .args(["-n", "kill", "-KILL", "--", &format!("-{pgid}")])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    } else {
        let neg_pgid = -(pgid as libc::pid_t);
        // SAFETY: `neg_pgid` is the negative PID of the process group created
        // via `CommandExt::process_group(0)`. `ESRCH` is harmless if empty.
        unsafe {
            let _ = libc::kill(neg_pgid, libc::SIGKILL);
        }
    }
}

/// Kills and reaps a spawned child process (plus its process group and any
/// tracked PID-namespace descendants) on drop so assertion failures or
/// handshake timeouts never leave orphan processes behind (RFC-0010 §4.20 #2).
pub(super) struct KillOnDrop {
    pub(super) child: Child,
    use_sudo_kill: bool,
    kill_pgrp: bool,
    extra_pids: Vec<u32>,
}

impl KillOnDrop {
    pub(super) fn new(child: Child) -> Self {
        Self {
            child,
            use_sudo_kill: false,
            kill_pgrp: false,
            extra_pids: Vec::new(),
        }
    }

    /// Guard for a child spawned with `CommandExt::process_group(0)` (for
    /// example, a `timeout` / `sudo timeout` wrapper around `unshare`).
    pub(super) fn new_pgrp(child: Child, use_sudo_kill: bool) -> Self {
        Self {
            child,
            use_sudo_kill,
            kill_pgrp: true,
            extra_pids: Vec::new(),
        }
    }

    /// Records an outer descendant PID (such as PID 1 inside a child PID
    /// namespace) to be `SIGKILL`ed on drop if the child is still running.
    #[cfg(target_os = "linux")]
    pub(super) fn track_extra_pid(&mut self, pid: u32) {
        if !self.extra_pids.contains(&pid) {
            self.extra_pids.push(pid);
        }
    }

    pub(super) fn wait_within(&mut self, timeout: Duration) -> ExitStatus {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = self.child.try_wait().expect("try_wait") {
                return status;
            }
            if Instant::now() >= deadline {
                panic!("timed out waiting for child {} to exit", self.child.id());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// Spawns a background thread forwarding lines from `stream` over an mpsc channel.
pub(super) fn spawn_line_reader<R: Read + Send + 'static>(stream: R) -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stream);
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            }
        }
    });
    rx
}

/// Receives one line from `rx` within `timeout`, panicking with `label` on timeout.
pub(super) fn recv_line(rx: &mpsc::Receiver<String>, timeout: Duration, label: &str) -> String {
    rx.recv_timeout(timeout)
        .unwrap_or_else(|e| panic!("timed out waiting for `{label}`: {e}"))
}

/// Spawns `cmd` after resetting `SIGINT`/`SIGTERM` to `SIG_DFL` and optionally
/// lowering `RLIMIT_NOFILE`, returning a [`KillOnDrop`] guard.
pub(super) fn spawn_with_default_signals(
    cmd: &mut Command,
    nofile_limit: Option<u64>,
) -> KillOnDrop {
    // SAFETY: `pre_exec` calls only async-signal-safe `libc::signal`,
    // `libc::getrlimit`, and `libc::setrlimit`.
    unsafe {
        cmd.pre_exec(move || {
            libc::signal(libc::SIGINT, libc::SIG_DFL);
            libc::signal(libc::SIGTERM, libc::SIG_DFL);
            if let Some(limit) = nofile_limit {
                let mut rl = libc::rlimit {
                    rlim_cur: 0,
                    rlim_max: 0,
                };
                if libc::getrlimit(libc::RLIMIT_NOFILE, &mut rl) == 0 {
                    rl.rlim_cur = rl.rlim_cur.min(limit as libc::rlim_t);
                    let _ = libc::setrlimit(libc::RLIMIT_NOFILE, &rl);
                }
            }
            Ok(())
        });
    }
    KillOnDrop::new(cmd.spawn().expect("spawn test child"))
}

/// How a program ended, and everything it wrote.
#[derive(Debug)]
pub(super) struct RawRun {
    pub(super) status: ExitStatus,
    pub(super) stdout: Vec<u8>,
    pub(super) stderr: Vec<u8>,
}

impl RawRun {
    /// The program ended with `code`, and wrote exactly `stdout` and `stderr`.
    pub(super) fn assert_is(&self, code: i32, stdout: &[u8], stderr: &[u8]) {
        let text = String::from_utf8_lossy;
        assert_eq!(
            (
                effective_status(self.status),
                text(&self.stdout),
                text(&self.stderr)
            ),
            (code, text(stdout), text(stderr))
        );
        // The same text can still come from different malformed bytes.
        assert_eq!((&*self.stdout, &*self.stderr), (stdout, stderr));
    }
}

/// Runs `cmd` like [`spawn_with_default_signals`], with `input` on stdin. It
/// has `timeout` to finish.
pub(super) fn run_raw(cmd: &mut Command, input: &[u8], timeout: Duration) -> RawRun {
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = spawn_with_default_signals(cmd, None);
    let mut stdin = child.stdin.take().expect("piped stdin");
    std::thread::scope(|scope| {
        // The program may end, or close its stdin, before it has read all.
        scope.spawn(move || stdin.write_all(input));
        finish(child, timeout)
    })
}

/// Waits until `child` ends, for `timeout` at most, and reads what it writes to
/// those of its stdout and stderr that are pipes.
pub(super) fn finish(mut child: KillOnDrop, timeout: Duration) -> RawRun {
    let stdout = child.stdout.take().map(read_to_end);
    let stderr = child.stderr.take().map(read_to_end);
    let status = child.wait_within(timeout);
    let read = |stream: Option<mpsc::Receiver<Vec<u8>>>| {
        stream.map_or_else(Vec::new, |rx| {
            rx.recv_timeout(timeout).expect("read all output")
        })
    };
    RawRun {
        status,
        stdout: read(stdout),
        stderr: read(stderr),
    }
}

/// Reads `stream` to its end on a thread of its own.
pub(super) fn read_to_end(mut stream: impl Read + Send + 'static) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stream.read_to_end(&mut bytes);
        let _ = tx.send(bytes);
    });
    rx
}

/// [`run_raw`] without input; the status, stdout and stderr as text.
pub(super) fn run_text(cmd: &mut Command, timeout: Duration) -> (i32, String, String) {
    let out = run_raw(cmd, b"", timeout);
    let text = |bytes| String::from_utf8(bytes).expect("UTF-8 output");
    (
        effective_status(out.status),
        text(out.stdout),
        text(out.stderr),
    )
}

/// Sets `SO_RCVBUF` on an open TCP socket to control loopback backpressure in tests.
pub(super) fn set_rcvbuf(stream: &TcpStream, size: libc::c_int) {
    let fd = stream.as_raw_fd();
    // SAFETY: `fd` is a valid open socket descriptor and `&size` points to `c_int`.
    let rc = unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_RCVBUF,
            (&raw const size).cast::<libc::c_void>(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    assert_eq!(rc, 0, "setsockopt SO_RCVBUF failed");
}

/// Puts `fd` in non-blocking mode, as a parent process that shares its own
/// descriptor may leave the standard streams of a program.
pub(super) fn set_nonblocking(fd: &impl AsRawFd) {
    let fd = fd.as_raw_fd();
    // SAFETY: `fd` is an open descriptor owned by the caller; `F_GETFL` takes no
    // extra argument and `F_SETFL` takes one `c_int`.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        assert!(flags >= 0, "fcntl(F_GETFL) failed");
        assert!(
            libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) >= 0,
            "fcntl(F_SETFL) failed"
        );
    }
}

/// Writes filler into the pipe end `pipe`, which is in non-blocking mode,
/// until the pipe is full, and returns how many bytes that took.
pub(super) fn fill_pipe(pipe: &mut impl Write) -> usize {
    let mut filled = 0;
    for chunk in [&[b'-'; 4096][..], b"-"] {
        loop {
            match pipe.write(chunk) {
                Ok(n) => filled += n,
                Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                Err(err) => panic!("cannot fill the pipe: {err}"),
            }
        }
    }
    filled
}

/// The user `nobody`, and a group without members.
const NOBODY: u32 = 65534;

/// Whether the tests run as root, whom no permission of a file stops.
pub(super) fn is_root() -> bool {
    // SAFETY: `geteuid` has no preconditions.
    unsafe { libc::geteuid() == 0 }
}

/// Makes `cmd` run as a user whom the permissions of files stop: the one the
/// tests run as, or `nobody` when that is root.
pub(super) fn unprivileged(cmd: &mut Command) -> &mut Command {
    if is_root() {
        cmd.uid(NOBODY).gid(NOBODY);
    }
    cmd
}

/// Gives `path` to the user that [`unprivileged`] commands run as.
pub(super) fn give_away(path: &Path) {
    if is_root() {
        std::os::unix::fs::chown(path, Some(NOBODY), Some(NOBODY)).expect("chown to nobody");
    }
}

/// Makes `cmd` start with its stdin and stdout closed.
#[cfg(target_os = "linux")]
pub(super) fn close_stdin_and_stdout(cmd: &mut Command) {
    // SAFETY: `pre_exec` calls only async-signal-safe `libc::close`.
    unsafe {
        cmd.pre_exec(|| {
            libc::close(0);
            libc::close(1);
            Ok(())
        });
    }
}

/// `pid`, started with [`close_stdin_and_stdout`], has them on `/dev/null`.
#[cfg(target_os = "linux")]
pub(super) fn assert_stdin_and_stdout_on_dev_null(pid: u32) {
    for fd in [0, 1] {
        let target = std::fs::read_link(format!("/proc/{pid}/fd/{fd}")).expect("readlink");
        assert_eq!(target, Path::new("/dev/null"), "fd {fd}");
    }
}

/// Sends `signal` to `child`, which has not been waited for.
pub(super) fn send_signal(child: &Child, signal: libc::c_int) {
    // SAFETY: the child has not been reaped, so its PID is still its own.
    let rc = unsafe { libc::kill(child.id() as libc::pid_t, signal) };
    assert_eq!(rc, 0, "kill({}, {signal}) failed", child.id());
}

impl std::ops::Deref for KillOnDrop {
    type Target = Child;

    fn deref(&self) -> &Self::Target {
        &self.child
    }
}

impl std::ops::DerefMut for KillOnDrop {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.child
    }
}

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let alive = self.child.try_wait().ok().flatten().is_none();
        if alive {
            for &pid in &self.extra_pids {
                send_sigkill(pid, self.use_sudo_kill);
            }
            #[cfg(target_os = "linux")]
            if self.kill_pgrp {
                // Kill any surviving descendants (such as PID 1 if a timeout
                // fired before `track_extra_pid` ran), deepest first.
                for pid in collect_descendant_pids(self.child.id()).into_iter().rev() {
                    send_sigkill(pid, self.use_sudo_kill);
                }
            }
        }
        if self.kill_pgrp && (alive || !self.use_sudo_kill) {
            kill_pgrp(self.child.id(), self.use_sudo_kill);
        }
        if alive {
            send_sigkill(self.child.id(), self.use_sudo_kill);
            let _ = self.child.wait();
        }
    }
}

/// Collects all descendant PIDs of `root_pid` in BFS order via `/proc`.
#[cfg(target_os = "linux")]
pub(super) fn collect_descendant_pids(root_pid: u32) -> Vec<u32> {
    let mut out = Vec::new();
    let mut queue = std::collections::VecDeque::from([root_pid]);
    while let Some(pid) = queue.pop_front() {
        let Ok(tasks) = std::fs::read_dir(format!("/proc/{pid}/task")) else {
            continue;
        };
        for task in tasks.flatten() {
            let Ok(text) = std::fs::read_to_string(task.path().join("children")) else {
                continue;
            };
            for tok in text.split_whitespace() {
                if let Ok(child) = tok.parse::<u32>()
                    && !out.contains(&child)
                {
                    out.push(child);
                    queue.push_back(child);
                }
            }
        }
    }
    out
}
