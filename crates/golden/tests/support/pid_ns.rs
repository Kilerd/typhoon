//! Programs as PID 1 of a PID namespace of their own, on Linux.

use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use super::proc::collect_descendant_pids;

/// Command prefix that runs a binary as PID 1 of a fresh Linux PID namespace
/// under `timeout -s KILL 15s` (RFC-0010 §4.20 #2).
pub(super) struct PidUnshareCmd {
    pub(super) prog: &'static str,
    pub(super) args: Vec<&'static str>,
    pub(super) use_sudo: bool,
}

/// Verifies that running `prog` with `args` followed by `sh -c 'echo $$'`
/// succeeds and prints `"1\n"`, proving the child genuinely runs as PID 1.
fn probe_pid_1(prog: &str, args: &[&str]) -> bool {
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
fn find_pid_unshare_cmd() -> Option<PidUnshareCmd> {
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

/// [`find_pid_unshare_cmd`], asked once.
fn pid_unshare_cmd() -> Option<&'static PidUnshareCmd> {
    static FOUND: OnceLock<Option<PidUnshareCmd>> = OnceLock::new();
    FOUND.get_or_init(find_pid_unshare_cmd).as_ref()
}

/// Whether to run `test`, which needs a PID namespace. Where the host allows
/// none, the test is left out with a note, so that it does not count as passed;
/// with `TYPHOON_REQUIRE_PID_NS=1` it runs, and fails.
pub(super) fn wanted(test: &str) -> bool {
    let required = std::env::var_os("TYPHOON_REQUIRE_PID_NS").is_some_and(|value| value == "1");
    if required || pid_unshare_cmd().is_some() {
        return true;
    }
    eprintln!("note: left out {test}: this host allows no `unshare --pid --fork`");
    false
}

/// How this host runs a program as PID 1.
pub(super) fn require() -> &'static PidUnshareCmd {
    pid_unshare_cmd().expect(
        "TYPHOON_REQUIRE_PID_NS=1 is set, but neither `unshare --pid --fork` nor \
         `sudo -n unshare --pid --fork` is permitted",
    )
}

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
pub(super) fn find_ns_pid_1_outer_pid(root_pid: u32) -> u32 {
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
pub(super) fn send_sigterm_to_ns_pid_1(outer_pid: u32, use_sudo: bool) {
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
