//! Shared subprocess, compilation, and Linux PID-namespace helpers for
//! `std_services` and `std_services_fs_signal` integration tests
//! (RFC-0010 §4.20 #2).

use std::io::{BufRead, BufReader, Read};
#[cfg(unix)]
use std::net::TcpStream;
#[cfg(unix)]
use std::os::fd::AsRawFd;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use typhoon_driver::{BuildOptions, compile_source, wasm};

use super::ensure_runtime_lib;

/// Compiles `src` to a native binary inside `dir`.
pub fn compile_native(name: &str, src: &str, dir: &Path) -> PathBuf {
    ensure_runtime_lib();
    let artifact = compile_source(
        &format!("{name}.ty"),
        src,
        &BuildOptions {
            output: Some(dir.join(name)),
            ..BuildOptions::default()
        },
    )
    .unwrap_or_else(|e| panic!("{name} failed to compile natively:\n{e}"));
    artifact.binary().to_path_buf()
}

/// Compiles `src` to a wasm package inside `dir` and returns `<stem>.js`.
pub fn compile_node_pkg(name: &str, src: &str, dir: &Path) -> PathBuf {
    let wasm_bytes = wasm::compile_to_wasm(&format!("{name}.ty"), src)
        .unwrap_or_else(|e| panic!("{name} failed to compile to wasm:\n{e}"));
    wasm::write_package(name, &wasm_bytes, dir)
        .expect("write wasm package")
        .loader
}

/// Maps `ExitStatus` to a shell-style status (`128 + signal` on Unix signal death).
#[cfg(unix)]
pub fn effective_status(status: ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    status
        .code()
        .or_else(|| status.signal().map(|sig| 128 + sig))
        .unwrap_or(-1)
}

#[cfg(unix)]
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

#[cfg(unix)]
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
#[cfg(unix)]
pub struct KillOnDrop {
    pub child: Child,
    use_sudo_kill: bool,
    kill_pgrp: bool,
    extra_pids: Vec<u32>,
}

#[cfg(unix)]
impl KillOnDrop {
    pub fn new(child: Child) -> Self {
        Self {
            child,
            use_sudo_kill: false,
            kill_pgrp: false,
            extra_pids: Vec::new(),
        }
    }

    /// Guard for a child spawned with `CommandExt::process_group(0)` (for
    /// example, a `timeout` / `sudo timeout` wrapper around `unshare`).
    pub fn new_pgrp(child: Child, use_sudo_kill: bool) -> Self {
        Self {
            child,
            use_sudo_kill,
            kill_pgrp: true,
            extra_pids: Vec::new(),
        }
    }

    /// Records an outer descendant PID (such as PID 1 inside a child PID
    /// namespace) to be `SIGKILL`ed on drop if the child is still running.
    pub fn track_extra_pid(&mut self, pid: u32) {
        if !self.extra_pids.contains(&pid) {
            self.extra_pids.push(pid);
        }
    }

    pub fn wait_within(&mut self, timeout: Duration) -> ExitStatus {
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
pub fn spawn_line_reader<R: Read + Send + 'static>(stream: R) -> mpsc::Receiver<String> {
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
pub fn recv_line(rx: &mpsc::Receiver<String>, timeout: Duration, label: &str) -> String {
    rx.recv_timeout(timeout)
        .unwrap_or_else(|e| panic!("timed out waiting for `{label}`: {e}"))
}

/// Spawns `cmd` after resetting `SIGINT`/`SIGTERM` to `SIG_DFL` and optionally
/// lowering `RLIMIT_NOFILE`, returning a [`KillOnDrop`] guard.
#[cfg(unix)]
pub fn spawn_with_default_signals(cmd: &mut Command, nofile_limit: Option<u64>) -> KillOnDrop {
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

/// Sets `SO_RCVBUF` on an open TCP socket to control loopback backpressure in tests.
#[cfg(unix)]
pub fn set_rcvbuf(stream: &TcpStream, size: libc::c_int) {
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

#[cfg(unix)]
impl std::ops::Deref for KillOnDrop {
    type Target = Child;

    fn deref(&self) -> &Self::Target {
        &self.child
    }
}

#[cfg(unix)]
impl std::ops::DerefMut for KillOnDrop {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.child
    }
}

#[cfg(unix)]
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

/// Command prefix that runs a binary as PID 1 of a fresh Linux PID namespace
/// under `timeout -s KILL 15s` (RFC-0010 §4.20 #2).
#[cfg(target_os = "linux")]
pub struct PidUnshareCmd {
    pub prog: &'static str,
    pub args: Vec<&'static str>,
    pub use_sudo: bool,
}

/// Verifies that running `prog` with `args` followed by `sh -c 'echo $$'`
/// succeeds and prints `"1\n"`, proving the child genuinely runs as PID 1.
#[cfg(target_os = "linux")]
pub fn probe_pid_1(prog: &str, args: &[&str]) -> bool {
    Command::new(prog)
        .args(args)
        .args(["sh", "-c", "echo $$"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .is_ok_and(|out| out.status.success() && out.stdout == b"1\n")
}

/// Probes how `unshare` can create a PID namespace on this host (with a per-run
/// `timeout -s KILL` wrapper so a broken PID 1 fallback cannot ignore SIGTERM
/// and hang CI), falling back to passwordless `sudo -n` where the runner
/// forbids unprivileged user namespaces (RFC-0010 §4.20 #2).
#[cfg(target_os = "linux")]
pub fn find_pid_unshare_cmd() -> Option<PidUnshareCmd> {
    let candidates: &[(&str, &[&str])] = &[
        (
            "timeout",
            &["-s", "KILL", "15s", "unshare", "--pid", "--fork", "--"],
        ),
        (
            "timeout",
            &[
                "-s",
                "KILL",
                "15s",
                "unshare",
                "--user",
                "--map-root-user",
                "--pid",
                "--fork",
                "--",
            ],
        ),
    ];
    for &(prog, args) in candidates {
        if probe_pid_1(prog, args) {
            return Some(PidUnshareCmd {
                prog,
                args: args.to_vec(),
                use_sudo: false,
            });
        }
    }
    if Command::new("sudo")
        .args(["-n", "true"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
    {
        let sudo_args = vec![
            "-n", "timeout", "-s", "KILL", "15s", "unshare", "--pid", "--fork", "--",
        ];
        if probe_pid_1("sudo", &sudo_args) {
            return Some(PidUnshareCmd {
                prog: "sudo",
                args: sudo_args,
                use_sudo: true,
            });
        }
    }
    None
}

/// Collects all descendant PIDs of `root_pid` in BFS order via `/proc`.
#[cfg(target_os = "linux")]
fn collect_descendant_pids(root_pid: u32) -> Vec<u32> {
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

#[cfg(target_os = "linux")]
fn is_child_ns_pid_1(pid: u32) -> bool {
    let Ok(status) = std::fs::read_to_string(format!("/proc/{pid}/status")) else {
        return false;
    };
    let Some(nspid) = status.lines().find_map(|l| l.strip_prefix("NSpid:")) else {
        return false;
    };
    let cols: Vec<&str> = nspid.split_whitespace().collect();
    cols.len() >= 2 && cols.last() == Some(&"1")
}

/// Walks `/proc/<pid>/task/*/children` from `root_pid` to find the descendant
/// whose `/proc/<child>/status` reports `NSpid: <outer>\t1` (PID 1 inside the
/// child PID namespace).
#[cfg(target_os = "linux")]
pub fn find_ns_pid_1_outer_pid(root_pid: u32) -> u32 {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        for pid in collect_descendant_pids(root_pid) {
            if is_child_ns_pid_1(pid) {
                return pid;
            }
        }
        assert!(
            Instant::now() < deadline,
            "could not locate PID 1 descendant under {root_pid}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Sends `SIGTERM` to `outer_pid`, using `sudo -n kill -TERM` when the PID
/// namespace was started via `sudo`.
#[cfg(target_os = "linux")]
pub fn send_sigterm_to_ns_pid_1(outer_pid: u32, use_sudo: bool) {
    if use_sudo {
        let status = Command::new("sudo")
            .args(["-n", "kill", "-TERM", &outer_pid.to_string()])
            .status()
            .expect("run sudo kill");
        assert!(status.success(), "sudo kill -TERM {outer_pid} failed");
    } else {
        // SAFETY: `outer_pid` is the descendant PID 1 process located in `/proc`.
        assert_eq!(
            unsafe { libc::kill(outer_pid as libc::pid_t, libc::SIGTERM) },
            0
        );
    }
}
