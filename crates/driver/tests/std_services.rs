//! End-to-end standard library services tests (RFC-0010 §4.20 #2–#3):
//!
//! * closed pipes (native and Node.js) for `print`, `process.exit`, `io.flush`,
//!   `eprint`, and `fs.read_text`;
//! * PID 1 closed pipe on Linux (`unshare --pid --fork`);
//! * closed standard descriptors 0/1 reopened on `/dev/null` on Linux;
//! * `io.flush()` delivering bytes without any other flush point;
//! * full non-blocking stdout and stderr pipes (drain and reader-close);
//! * stdout redirected to a file flushed before `fs.read_text`;
//! * Node.js smoke tests (raw bytes, merged stdout/stderr, `env.get`,
//!   playground config, `stdoutBytes`/`stderrBytes` errors, `<stem>.js`
//!   `fs.writeSync` write-policy preload wrapper);
//! * playground `web/worker_stream.js` UTF-8 decoder and `exitNote`.

mod common;

use std::ffi::OsStr;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use typhoon_driver::{BuildOptions, compile_source, wasm};

use common::wasm::is_available as wasm_is_available;
use common::{Scratch, ensure_runtime_lib, repo_root, require_or_detect_node};

/// Compiles `src` to a native binary inside `dir`.
fn compile_native(name: &str, src: &str, dir: &Path) -> PathBuf {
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
fn compile_node_pkg(name: &str, src: &str, dir: &Path) -> PathBuf {
    let wasm_bytes = wasm::compile_to_wasm(&format!("{name}.ty"), src)
        .unwrap_or_else(|e| panic!("{name} failed to compile to wasm:\n{e}"));
    wasm::write_package(name, &wasm_bytes, dir)
        .expect("write wasm package")
        .loader
}

/// Maps `ExitStatus` to a shell-style status (`128 + signal` on Unix signal death).
#[cfg(unix)]
fn effective_status(status: ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    status
        .code()
        .or_else(|| status.signal().map(|sig| 128 + sig))
        .unwrap_or(-1)
}

#[cfg(unix)]
fn set_nonblocking(fd: &impl std::os::fd::AsRawFd) {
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

#[cfg(unix)]
fn fill_pipe(pipe: &mut impl Write) -> usize {
    let mut filled = 0;
    for chunk in [&[b'-'; 4096][..], b"-"] {
        loop {
            match pipe.write(chunk) {
                Ok(n) => filled += n,
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(err) => panic!("cannot fill the pipe: {err}"),
            }
        }
    }
    filled
}

/// Kills and reaps a spawned child process on drop so any assertion failure or
/// handshake timeout never leaves orphan processes behind (RFC-0010 §4.20 #2).
#[cfg(unix)]
struct KillOnDrop(std::process::Child);

#[cfg(unix)]
impl std::ops::Deref for KillOnDrop {
    type Target = std::process::Child;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

#[cfg(unix)]
impl std::ops::DerefMut for KillOnDrop {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

#[cfg(unix)]
impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

/// The five closed-pipe cases covered by PR A (RFC-0010 §4.20 #2).
#[cfg(unix)]
const CLOSED_PIPE_CASES: &[(&str, &str, bool)] = &[
    (
        "buffered_return",
        "fn main() {\n    print(\"hello\")\n}\n",
        false,
    ),
    (
        "process_exit",
        "import std.process\nfn main() {\n    print(\"hello\")\n    process.exit(0)\n}\n",
        false,
    ),
    (
        "flush_stops_before_eprint",
        "import std.io\nfn main() {\n    io.write(\"hello\")\n    io.flush()\n    eprint(\"must-not-appear\")\n}\n",
        false,
    ),
    (
        "eprint_closed_stderr",
        "fn main() {\n    eprint(\"oops\")\n}\n",
        true,
    ),
    (
        "fs_flushes_closed_stdout",
        "import std.fs\nimport std.io\nfn main() -> Result<None, io.IoError> {\n    print(\"hello\")\n    let _ = fs.read_text(\"f.txt\")?\n    return Ok(None)\n}\n",
        false,
    ),
    (
        "fs_write_flushes_closed_stdout",
        "import std.fs\nimport std.io\nfn main() -> Result<None, io.IoError> {\n    print(\"hello\")\n    fs.write_text(\"must_not_exist.txt\", \"x\")?\n    return Ok(None)\n}\n",
        false,
    ),
];

// -- closed pipes (RFC-0010 §4.2 #9, §4.4 #3–#7, §4.20 #2) -----------------

#[cfg(unix)]
fn run_with_closed_stream(
    program: &Path,
    args: &[&OsStr],
    cwd: &Path,
    close_stderr: bool,
) -> (ExitStatus, Vec<u8>, Vec<u8>) {
    let (r, w) = std::io::pipe().expect("pipe");
    drop(r);
    let mut cmd = Command::new(program);
    cmd.args(args).current_dir(cwd).stdin(Stdio::null());
    if close_stderr {
        cmd.stdout(Stdio::piped()).stderr(Stdio::from(w));
    } else {
        cmd.stdout(Stdio::from(w)).stderr(Stdio::piped());
    }
    let out = cmd
        .output()
        .unwrap_or_else(|e| panic!("spawn {}: {e}", program.display()));
    (out.status, out.stdout, out.stderr)
}

#[cfg(unix)]
#[test]
fn closed_pipe_ends_with_sigpipe_native_and_node() {
    use std::os::unix::process::ExitStatusExt;

    let scratch = Scratch::new("closed-pipes");
    std::fs::write(scratch.join("f.txt"), "hello\n").expect("write fixture");

    let check_node = wasm_is_available() && require_or_detect_node();
    for &(name, src, close_stderr) in CLOSED_PIPE_CASES {
        let bin = compile_native(name, src, scratch.path());
        let (status, out, err) = run_with_closed_stream(&bin, &[], scratch.path(), close_stderr);
        assert_eq!(
            status.signal(),
            Some(libc::SIGPIPE),
            "{name}: native should die by SIGPIPE, got {status:?} (stderr={:?})",
            String::from_utf8_lossy(&err)
        );
        assert_eq!(effective_status(status), 141, "{name}: native status");
        assert!(out.is_empty(), "{name}: native stdout should be empty");
        assert!(err.is_empty(), "{name}: native stderr should be empty");
        assert!(
            !scratch.join("must_not_exist.txt").exists(),
            "{name}: native must exit before fs.write_text creates file"
        );

        if check_node {
            let pkg_dir = scratch.join(&format!("pkg-{name}"));
            let loader = compile_node_pkg(name, src, &pkg_dir);
            let (nstatus, nout, nerr) = run_with_closed_stream(
                Path::new("node"),
                &[loader.as_os_str()],
                scratch.path(),
                close_stderr,
            );
            assert_eq!(
                effective_status(nstatus),
                141,
                "{name}: node should exit 141, got {nstatus:?} (stderr={:?})",
                String::from_utf8_lossy(&nerr)
            );
            assert!(nout.is_empty(), "{name}: node stdout should be empty");
            assert!(nerr.is_empty(), "{name}: node stderr should be empty");
            assert!(
                !scratch.join("must_not_exist.txt").exists(),
                "{name}: node must exit before fs.write_text creates file"
            );
        }
    }
}

/// Verifies that running `prog` with `args` followed by `sh -c 'echo $$'`
/// succeeds and prints `"1\n"`, proving the child genuinely runs as PID 1.
#[cfg(target_os = "linux")]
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
#[cfg(target_os = "linux")]
fn find_pid_unshare_cmd() -> Option<(&'static str, Vec<&'static str>)> {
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
            return Some((prog, args.to_vec()));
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
            return Some(("sudo", sudo_args));
        }
    }
    None
}

#[cfg(target_os = "linux")]
#[test]
fn pid_1_closed_pipe_exits_141_on_linux() {
    let required = std::env::var("TYPHOON_REQUIRE_PID_NS").ok().as_deref() == Some("1");
    let Some((unshare_prog, unshare_args)) = find_pid_unshare_cmd() else {
        assert!(
            !required,
            "TYPHOON_REQUIRE_PID_NS=1 is set, but neither `unshare --pid --fork` \
             nor `sudo -n unshare --pid --fork` is permitted"
        );
        return;
    };

    let scratch = Scratch::new("pid1-pipe");
    std::fs::write(scratch.join("f.txt"), "hello\n").expect("write fixture");
    for &(name, src, close_stderr) in CLOSED_PIPE_CASES {
        let bin = compile_native(&format!("pid1_{name}"), src, scratch.path());
        let mut args: Vec<&OsStr> = unshare_args.iter().map(OsStr::new).collect();
        args.push(bin.as_os_str());
        let (status, out, err) =
            run_with_closed_stream(Path::new(unshare_prog), &args, scratch.path(), close_stderr);
        assert_eq!(
            effective_status(status),
            141,
            "PID 1 closed pipe ({name}) via `{unshare_prog}` status={status:?}, stderr={:?}",
            String::from_utf8_lossy(&err)
        );
        assert!(out.is_empty(), "PID 1 ({name}): stdout should be empty");
        assert!(err.is_empty(), "PID 1 ({name}): stderr should be empty");
        assert!(
            !scratch.join("must_not_exist.txt").exists(),
            "PID 1 ({name}): must exit before fs.write_text creates file"
        );
    }
}

/// Parses the `SigIgn:` hex bitmask from `/proc/<pid>/status`.
#[cfg(target_os = "linux")]
fn proc_sig_ign_mask(pid: u32) -> u64 {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).expect("read proc status");
    let hex = status
        .lines()
        .find_map(|line| line.strip_prefix("SigIgn:"))
        .expect("SigIgn line present in /proc/<pid>/status")
        .trim();
    u64::from_str_radix(hex, 16).expect("parse SigIgn hex mask")
}

// -- closed standard descriptors (RFC-0010 §4.4 #1, §4.20 #2) --------------

#[cfg(target_os = "linux")]
#[test]
fn closed_standard_fds_reopened_on_dev_null() {
    use std::io::{BufRead, BufReader};
    use std::os::unix::process::CommandExt;

    let scratch = Scratch::new("closed-fds");
    std::fs::write(scratch.join("probe.txt"), "ok\n").expect("write probe");
    let src = r#"
import std.fs
import std.io
import std.time

fn main() -> Result<None, io.IoError> {
    let line = io.read_line()?
    print("dropped")
    io.flush()
    let text = fs.read_text("probe.txt")?
    eprint(f"ready:{line}:{text.strip()}")
    let t0 = time.monotonic_ns()
    while time.monotonic_ns() - t0 < 5000000000 {
        let _ = time.monotonic_ns()
    }
    return Ok(None)
}
"#;
    let bin = compile_native("closed_fds", src, scratch.path());
    let mut cmd = Command::new(&bin);
    cmd.current_dir(scratch.path()).stderr(Stdio::piped());
    // SAFETY: `pre_exec` calls only async-signal-safe `libc::close`.
    unsafe {
        cmd.pre_exec(|| {
            libc::close(0);
            libc::close(1);
            Ok(())
        });
    }
    let mut child = KillOnDrop(cmd.spawn().expect("spawn closed_fds"));
    let pid = child.id();
    let stderr = child.stderr.take().expect("piped stderr");

    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stderr);
        let mut line = String::new();
        let _ = reader.read_line(&mut line);
        let _ = tx.send(line);
    });

    let line = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("timed out waiting for ready on stderr");
    assert_eq!(line, "ready:None:ok\n");

    let fd0 = std::fs::read_link(format!("/proc/{pid}/fd/0")).expect("readlink fd 0");
    let fd1 = std::fs::read_link(format!("/proc/{pid}/fd/1")).expect("readlink fd 1");
    assert_eq!(fd0, Path::new("/dev/null"));
    assert_eq!(fd1, Path::new("/dev/null"));

    // Verify `ty_rt_init` set `SIGPIPE` (signal 13, bit 12) to `SIG_IGN`.
    let sig_ign = proc_sig_ign_mask(pid);
    let sigpipe_bit = 1u64 << (libc::SIGPIPE - 1);
    assert_ne!(
        sig_ign & sigpipe_bit,
        0,
        "expected SIGPIPE (bit {}) ignored in /proc/{pid}/status SigIgn={sig_ign:#x}",
        libc::SIGPIPE - 1
    );
}

// -- io.flush without other flush points (RFC-0010 §4.2 #5, §4.20 #2) ------

#[cfg(unix)]
fn check_flush_without_other_flush_point(program: &Path, args: &[&OsStr]) {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("spawn {}: {e}", program.display()));
    let mut stdout = child.stdout.take().expect("piped stdout");

    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = [0u8; 7];
        let res = stdout.read_exact(&mut buf).map(|()| buf);
        let _ = tx.send(res);
    });

    let got = match rx.recv_timeout(Duration::from_secs(5)) {
        Ok(Ok(buf)) => buf,
        other => {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "{}: io.flush did not deliver prompt before exit ({other:?})",
                program.display()
            );
        }
    };
    let _ = child.kill();
    let _ = child.wait();
    assert_eq!(&got, b"prompt:");
}

#[cfg(unix)]
#[test]
fn io_flush_delivers_bytes_without_other_flush_point() {
    let scratch = Scratch::new("flush-only");
    let src = r#"
import std.io
import std.time

fn main() {
    io.write("prompt:")
    io.flush()
    let t0 = time.monotonic_ns()
    while time.monotonic_ns() - t0 < 10000000000 {
        let _ = time.monotonic_ns()
    }
}
"#;
    let bin = compile_native("flush_only", src, scratch.path());
    check_flush_without_other_flush_point(&bin, &[]);

    if wasm_is_available() && require_or_detect_node() {
        let loader = compile_node_pkg("flush_only", src, &scratch.join("pkg"));
        check_flush_without_other_flush_point(Path::new("node"), &[loader.as_os_str()]);
    }
}

// -- full non-blocking stdout and stderr pipes (RFC-0010 §4.2 #9, §4.20 #2) -

#[cfg(unix)]
fn run_full_nonblocking_case(
    program: &Path,
    args: &[&OsStr],
    test_stderr: bool,
    close_while_waiting: bool,
) {
    let (mut tested_r, tested_w) = std::io::pipe().expect("pipe");
    set_nonblocking(&tested_w);
    let mut filler = tested_w.try_clone().expect("clone write end");

    let mut cmd = Command::new(program);
    cmd.args(args).stdin(Stdio::piped());
    if test_stderr {
        cmd.stdout(Stdio::piped()).stderr(Stdio::from(tested_w));
    } else {
        cmd.stdout(Stdio::from(tested_w)).stderr(Stdio::piped());
    }
    let mut child = KillOnDrop(
        cmd.spawn()
            .unwrap_or_else(|e| panic!("spawn {}: {e}", program.display())),
    );
    drop(cmd);
    let mut stdin = child.stdin.take().expect("piped stdin");
    let other_stream: Box<dyn Read + Send> = if test_stderr {
        Box::new(child.stdout.take().expect("piped stdout"))
    } else {
        Box::new(child.stderr.take().expect("piped stderr"))
    };

    // Wait for `ready\n` on the tested stream.
    let (ready_tx, ready_rx) = mpsc::channel();
    let (drain_tx, drain_rx) = mpsc::channel::<Option<usize>>();
    let (done_tx, done_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut line = [0u8; 6];
        let ok = tested_r.read_exact(&mut line).is_ok() && &line == b"ready\n";
        let _ = ready_tx.send(ok);
        if !ok {
            return;
        }
        match drain_rx.recv() {
            Ok(Some(filled)) => {
                let mut skip = vec![0u8; filled];
                let _ = tested_r.read_exact(&mut skip);
                let mut tail = Vec::new();
                let _ = tested_r.read_to_end(&mut tail);
                let _ = done_tx.send(tail);
            }
            Ok(None) | Err(_) => {
                drop(tested_r);
                let _ = done_tx.send(Vec::new());
            }
        }
    });

    assert_eq!(
        ready_rx.recv_timeout(Duration::from_secs(10)),
        Ok(true),
        "{}: did not receive ready",
        program.display()
    );

    let filled = fill_pipe(&mut filler);
    drop(filler);
    let _ = stdin.write_all(b"go\n");
    drop(stdin);

    // Give the child time to hit EAGAIN on the full pipe; it must still be running.
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        child.try_wait().expect("try_wait").is_none(),
        "{}: exited prematurely while pipe was full (stderr={test_stderr})",
        program.display()
    );

    if close_while_waiting {
        finish_nonblocking_close(program, &mut child, drain_tx, done_rx);
    } else {
        finish_nonblocking_drain(
            program,
            &mut child,
            test_stderr,
            filled,
            drain_tx,
            done_rx,
            other_stream,
        );
    }
}

#[cfg(unix)]
fn finish_nonblocking_close(
    program: &Path,
    child: &mut std::process::Child,
    drain_tx: mpsc::Sender<Option<usize>>,
    done_rx: mpsc::Receiver<Vec<u8>>,
) {
    let _ = drain_tx.send(None);
    let _ = done_rx.recv_timeout(Duration::from_secs(5));
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(st) = child.try_wait().expect("try_wait") {
            break st;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{}: hung after read end closed", program.display());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(
        effective_status(status),
        141,
        "{}: expected 141 after read end closed",
        program.display()
    );
}

#[cfg(unix)]
fn finish_nonblocking_drain(
    program: &Path,
    child: &mut std::process::Child,
    test_stderr: bool,
    filled: usize,
    drain_tx: mpsc::Sender<Option<usize>>,
    done_rx: mpsc::Receiver<Vec<u8>>,
    mut other_stream: Box<dyn Read + Send>,
) {
    let _ = drain_tx.send(Some(filled));
    let tail = done_rx
        .recv_timeout(Duration::from_secs(10))
        .unwrap_or_else(|e| {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "{}: timed out draining tested pipe (stderr={test_stderr}, filled={filled}): {e}",
                program.display()
            );
        });
    let mut other = Vec::new();
    let _ = other_stream.read_to_end(&mut other);
    let status = child.wait().expect("wait child");
    assert_eq!(
        effective_status(status),
        0,
        "{}: expected exit 0",
        program.display()
    );
    assert_eq!(
        tail,
        b"x",
        "{}: tested stream lost bytes",
        program.display()
    );
    assert_eq!(
        other,
        b"done\n",
        "{}: other stream mismatch",
        program.display()
    );
}

#[cfg(unix)]
#[test]
fn full_nonblocking_pipe_stdout_and_stderr_native_and_node() {
    let scratch = Scratch::new("full-nb-streams");
    let stdout_src = r#"
import std.io

fn main() -> Result<None, io.IoError> {
    io.write("ready\n")
    io.flush()
    let _ = io.read_line()?
    io.write("x")
    io.flush()
    io.write_err("done\n")
    return Ok(None)
}
"#;
    let stderr_src = r#"
import std.io

fn main() -> Result<None, io.IoError> {
    io.write_err("ready\n")
    let _ = io.read_line()?
    io.write_err("x")
    io.write("done\n")
    io.flush()
    return Ok(None)
}
"#;
    let out_bin = compile_native("nb_out", stdout_src, scratch.path());
    let err_bin = compile_native("nb_err", stderr_src, scratch.path());

    for close in [false, true] {
        run_full_nonblocking_case(&out_bin, &[], false, close);
        run_full_nonblocking_case(&err_bin, &[], true, close);
    }

    if wasm_is_available() && require_or_detect_node() {
        let out_js = compile_node_pkg("nb_out", stdout_src, &scratch.join("pkg-out"));
        let err_js = compile_node_pkg("nb_err", stderr_src, &scratch.join("pkg-err"));
        for close in [false, true] {
            run_full_nonblocking_case(Path::new("node"), &[out_js.as_os_str()], false, close);
            run_full_nonblocking_case(Path::new("node"), &[err_js.as_os_str()], true, close);
        }
    }
}

// -- stdout redirected to file flushed before std.fs (RFC-0010 §4.14 #5) ---

#[cfg(unix)]
#[test]
fn stdout_redirected_to_file_flushes_before_fs_read() {
    let scratch = Scratch::new("stdout-file-fs");
    let src = r#"
import std.fs
import std.io

fn main() -> Result<None, io.IoError> {
    print("A")
    let seen = fs.read_text("out.txt")?
    eprint(f"seen={repr(seen)}")
    return Ok(None)
}
"#;
    let bin = compile_native("file_flush", src, scratch.path());
    let run_once = |prog: &Path, args: &[&OsStr]| {
        let out_file = std::fs::File::create(scratch.join("out.txt")).expect("create out.txt");
        let out = Command::new(prog)
            .args(args)
            .current_dir(scratch.path())
            .stdout(Stdio::from(out_file))
            .stderr(Stdio::piped())
            .output()
            .expect("run file_flush");
        assert_eq!(effective_status(out.status), 0);
        assert_eq!(out.stderr, b"seen=\"A\\n\"\n");
    };

    run_once(&bin, &[]);
    if wasm_is_available() && require_or_detect_node() {
        let loader = compile_node_pkg("file_flush", src, &scratch.join("pkg"));
        run_once(Path::new("node"), &[loader.as_os_str()]);
    }
}

// -- Node.js smoke, merged stream, env, playground, preload (RFC-0010 §4.20 #3)

#[cfg(unix)]
#[test]
fn node_std_services_smoke_merged_streams_and_env() {
    use std::os::unix::ffi::OsStrExt;

    if !wasm_is_available() || !require_or_detect_node() {
        return;
    }
    let scratch = Scratch::new("node-services");

    // 1. Interleaved raw bytes and text: separate pipes AND merged single pipe.
    let interleave_src = r#"
import std.io

fn main() {
    io.write(b"a\x00\xff")
    print("B")
    eprint("E1")
    io.write("C")
    io.write_err(b"\xfeE2\n")
    print("D")
}
"#;
    let bin = compile_native("interleave", interleave_src, scratch.path());
    let js = compile_node_pkg("interleave", interleave_src, &scratch.join("pkg-int"));

    let nat_sep = Command::new(&bin).output().expect("native sep");
    let node_sep = Command::new("node").arg(&js).output().expect("node sep");
    assert_eq!(nat_sep.status.code(), Some(0));
    assert_eq!(node_sep.status.code(), Some(0));
    assert_eq!(nat_sep.stdout, node_sep.stdout);
    assert_eq!(nat_sep.stderr, node_sep.stderr);

    let run_merged = |prog: &Path, args: &[&OsStr]| -> Vec<u8> {
        let (mut r, w) = std::io::pipe().expect("pipe");
        let w2 = w.try_clone().expect("clone pipe");
        let mut child = Command::new(prog)
            .args(args)
            .stdout(Stdio::from(w))
            .stderr(Stdio::from(w2))
            .spawn()
            .expect("spawn merged");
        let mut merged = Vec::new();
        r.read_to_end(&mut merged).expect("read merged");
        assert!(child.wait().expect("wait").success());
        merged
    };
    let nat_merged = run_merged(&bin, &[]);
    let node_merged = run_merged(Path::new("node"), &[js.as_os_str()]);
    assert_eq!(nat_merged, b"a\x00\xffB\nE1\nC\xfeE2\nD\n");
    assert_eq!(node_merged, nat_merged);

    // 2. env.get: empty, BOM, prototype key (`toString`), and every kind of
    // malformed UTF-8 sequence (lone continuation, overlong, truncated,
    // surrogate, >U+10FFFF, invalid lead byte) per RFC-0010 §4.6 #3 & §7.
    let env_src = r#"
import std.env

fn main() {
    print(repr(env.get("EMPTY")))
    print(repr(env.get("BOM")))
    print(env.get("toString"))
    print(repr(env.get("BAD_LEAD")))
    print(repr(env.get("BAD_CONT")))
    print(repr(env.get("BAD_OVERLONG")))
    print(repr(env.get("BAD_TRUNC")))
    print(repr(env.get("BAD_SURR")))
    print(repr(env.get("BAD_HIGH")))
}
"#;
    let env_bin = compile_native("env_smoke", env_src, scratch.path());
    let env_js = compile_node_pkg("env_smoke", env_src, &scratch.join("pkg-env"));
    let run_env = |prog: &Path, args: &[&OsStr]| {
        Command::new(prog)
            .args(args)
            .env_remove("toString")
            .env("EMPTY", "")
            .env("BOM", OsStr::from_bytes(b"\xef\xbb\xbfhi"))
            .env("BAD_LEAD", OsStr::from_bytes(b"a\xffb"))
            .env("BAD_CONT", OsStr::from_bytes(b"a\x80b"))
            .env("BAD_OVERLONG", OsStr::from_bytes(b"a\xc0\xafb"))
            .env("BAD_TRUNC", OsStr::from_bytes(b"a\xe2\x82b"))
            .env("BAD_SURR", OsStr::from_bytes(b"a\xed\xa0\x80b"))
            .env("BAD_HIGH", OsStr::from_bytes(b"a\xf4\x90\x80\x80b"))
            .output()
            .expect("run env")
    };
    let nat_env = run_env(&env_bin, &[]);
    let node_env = run_env(Path::new("node"), &[env_js.as_os_str()]);
    assert_eq!(nat_env.status.code(), Some(0));
    assert_eq!(node_env.status.code(), Some(0));
    assert_eq!(
        nat_env.stdout,
        node_env.stdout,
        "native:\n{}\nnode:\n{}",
        String::from_utf8_lossy(&nat_env.stdout),
        String::from_utf8_lossy(&node_env.stdout),
    );
    assert_eq!(
        String::from_utf8_lossy(&nat_env.stdout),
        "\"\"\n\"\u{FEFF}hi\"\nNone\n\"a\u{FFFD}b\"\n\"a\u{FFFD}b\"\n\"a\u{FFFD}\u{FFFD}b\"\n\"a\u{FFFD}b\"\n\"a\u{FFFD}\u{FFFD}\u{FFFD}b\"\n\"a\u{FFFD}\u{FFFD}\u{FFFD}\u{FFFD}b\"\n"
    );

    // 3. process.exit(3) under Node.js.
    let exit_src = "import std.process\nfn main() {\n    print(\"x\")\n    process.exit(3)\n}\n";
    let exit_js = compile_node_pkg("exit3", exit_src, &scratch.join("pkg-exit3"));
    let out = Command::new("node")
        .arg(&exit_js)
        .output()
        .expect("node exit3");
    assert_eq!(out.status.code(), Some(3));
    assert_eq!(out.stdout, b"x\n");
}

#[test]
fn node_loader_playground_config_and_write_errors() {
    if !wasm_is_available() || !require_or_detect_node() {
        return;
    }
    let scratch = Scratch::new("node-loader-opts");
    let pg_src = r#"
import std.env
import std.fs
import std.io

fn main() {
    print(env.get("PATH"))
    let r = fs.read_text("x.txt")
    if r is Err {
        print(r.message())
    }
}
"#;
    let write_src = r#"
import std.io

fn main() {
    io.write("first")
    io.flush()
    eprint("after-out")
    io.write_err("err-second")
    print("after-err")
}
"#;
    let pg_wasm = wasm::compile_to_wasm("pg.ty", pg_src).expect("wasm compiles");
    let wr_wasm = wasm::compile_to_wasm("wr.ty", write_src).expect("wasm compiles");
    std::fs::write(scratch.join("loader.mjs"), wasm::LOADER_JS).expect("write loader");
    std::fs::write(
        scratch.join("runtime.wasm"),
        wasm::runtime_module().expect("rt"),
    )
    .expect("write runtime");
    std::fs::write(scratch.join("pg.wasm"), &pg_wasm).expect("write pg");
    std::fs::write(scratch.join("wr.wasm"), &wr_wasm).expect("write wr");

    let driver = r#"
import { readFileSync } from "node:fs";
import assert from "node:assert/strict";
import { runTyphoon } from "./loader.mjs";

const runtime = readFileSync("./runtime.wasm");
const pg = readFileSync("./pg.wasm");
const wr = readFileSync("./wr.wasm");

// 1. Playground config: no env, no readFile.
const pgOut = [];
const pgRes = await runTyphoon({
  runtime,
  program: pg,
  stdout: (t) => pgOut.push(t),
});
assert.equal(pgRes.exitCode, 0);
assert.equal(pgRes.exitReason, "return");
assert.equal(pgOut.join(""), "None\nread x.txt: not supported on this host\n");

// 2. Non-EPIPE error in stdoutBytes and stderrBytes is ignored; program finishes.
const nonEpipe = await runTyphoon({
  runtime,
  program: wr,
  stdoutBytes: () => { throw new Error("boom"); },
  stderrBytes: () => { throw new Error("boom-err"); },
});
assert.equal(nonEpipe.exitCode, 0);
assert.equal(nonEpipe.exitReason, "return");
assert.equal(nonEpipe.trapped, false);

// 3. EPIPE in stdoutBytes stops immediately with 141 / "pipe" and suppresses subsequent stderr.
let sawErrAfterOutEpipe = false;
const outEpipe = await runTyphoon({
  runtime,
  program: wr,
  stdoutBytes: () => { throw Object.assign(new Error("epipe"), { code: "EPIPE" }); },
  stderrBytes: () => { sawErrAfterOutEpipe = true; },
});
assert.equal(outEpipe.exitCode, 141);
assert.equal(outEpipe.exitReason, "pipe");
assert.equal(outEpipe.trapped, false);
assert.equal(sawErrAfterOutEpipe, false);

// 4. EPIPE in stderrBytes stops immediately with 141 / "pipe".
const errEpipe = await runTyphoon({
  runtime,
  program: wr,
  stdoutBytes: () => {},
  stderrBytes: () => { throw Object.assign(new Error("epipe"), { code: "EPIPE" }); },
});
assert.equal(errEpipe.exitCode, 141);
assert.equal(errEpipe.exitReason, "pipe");
assert.equal(errEpipe.trapped, false);
"#;
    std::fs::write(scratch.join("test.mjs"), driver).expect("write test.mjs");
    let out = Command::new("node")
        .arg("test.mjs")
        .current_dir(scratch.path())
        .output()
        .expect("run node");
    assert!(
        out.status.success(),
        "node test failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[cfg(unix)]
#[test]
fn node_program_tail_write_policy_with_preload() {
    if !wasm_is_available() || !require_or_detect_node() {
        return;
    }
    let scratch = Scratch::new("node-preload");
    let src = r#"
import std.io

fn main() {
    io.write("hello!")
    io.flush()
    io.write_err("err!")
}
"#;
    let loader = compile_node_pkg("policy", src, &scratch.join("pkg"));
    let preload = r#"
const fs = require("node:fs");
const mod = require("node:module");
const orig = fs.writeSync.bind(fs);
const mode = process.env.TYPHOON_TEST_MODE;
let step = 0;

fs.writeSync = function wrapped(fd, buf, offset, length, position) {
  if (fd !== 1 && fd !== 2) {
    return orig(fd, buf, offset, length, position);
  }
  if (mode === "short_eagain_eintr") {
    const k = step++;
    if (k % 3 === 0) {
      throw Object.assign(new Error("again"), { code: "EAGAIN" });
    }
    if (k % 3 === 1) {
      throw Object.assign(new Error("intr"), { code: "EINTR" });
    }
    const len = typeof length === "number" ? Math.min(1, length) : 1;
    return orig(fd, buf, offset || 0, len, position);
  }
  if (mode === "zero_return") {
    if (step++ === 0) {
      return 0;
    }
    return orig(fd, buf, offset, length, position);
  }
  if (mode === "eio") {
    if (step++ === 0) {
      throw Object.assign(new Error("eio"), { code: "EIO" });
    }
    return orig(fd, buf, offset, length, position);
  }
  if (mode === "epipe") {
    throw Object.assign(new Error("epipe"), { code: "EPIPE" });
  }
  return orig(fd, buf, offset, length, position);
};
mod.syncBuiltinESMExports();
"#;
    let preload_path = scratch.join("preload.cjs");
    std::fs::write(&preload_path, preload).expect("write preload");

    let run_mode = |mode: &str| {
        Command::new("node")
            .arg("--require")
            .arg(&preload_path)
            .arg(&loader)
            .env("TYPHOON_TEST_MODE", mode)
            .output()
            .expect("run node with preload")
    };

    let short = run_mode("short_eagain_eintr");
    assert_eq!(short.status.code(), Some(0));
    assert_eq!(short.stdout, b"hello!");
    assert_eq!(short.stderr, b"err!");

    let zero = run_mode("zero_return");
    assert_eq!(zero.status.code(), Some(0));
    assert!(zero.stdout.is_empty());
    assert_eq!(zero.stderr, b"err!");

    let eio = run_mode("eio");
    assert_eq!(eio.status.code(), Some(0));
    assert!(eio.stdout.is_empty());
    assert_eq!(eio.stderr, b"err!");

    let epipe = run_mode("epipe");
    assert_eq!(epipe.status.code(), Some(141));
    assert!(epipe.stderr.is_empty());
}

const WORKER_STREAM_TEST_JS: &str = r#"
import { readFileSync } from "node:fs";
import { pathToFileURL } from "node:url";
import assert from "node:assert/strict";
import { runTyphoon } from "./loader.mjs";

const { createStreamDecoder, exitNote } = await import(
  pathToFileURL(process.argv[2]).href
);

// 1. stdout c3 / stderr 21 0a / stdout a9 -> U+FFFD, "!\n", U+FFFD
{
  const chunks = [];
  const dec = createStreamDecoder((stream, text) => chunks.push([stream, text]));
  dec.write("stdout", new Uint8Array([0xc3]));
  dec.write("stderr", new Uint8Array([0x21, 0x0a]));
  dec.write("stdout", new Uint8Array([0xa9]));
  dec.finish();
  assert.deepEqual(chunks, [
    ["stdout", "\uFFFD"],
    ["stderr", "!\n"],
    ["stdout", "\uFFFD"],
  ]);
}

// 2. stdout c3 / stderr a9 -> U+FFFD, U+FFFD (stream switch flushes)
{
  const chunks = [];
  const dec = createStreamDecoder((stream, text) => chunks.push([stream, text]));
  dec.write("stdout", new Uint8Array([0xc3]));
  dec.write("stderr", new Uint8Array([0xa9]));
  dec.finish();
  assert.deepEqual(chunks, [
    ["stdout", "\uFFFD"],
    ["stderr", "\uFFFD"],
  ]);
}

// 3. Split UTF-8 character across two consecutive writes on the same stream
{
  const chunks = [];
  const dec = createStreamDecoder((stream, text) => chunks.push([stream, text]));
  dec.write("stdout", new Uint8Array([0xe5, 0x8f]));
  dec.write("stdout", new Uint8Array([0xb0]));
  dec.finish();
  assert.deepEqual(chunks, [["stdout", "台"]]);
}

// 4. Ending with incomplete UTF-8 byte on stdout -> flushed as U+FFFD
{
  const chunks = [];
  const dec = createStreamDecoder((stream, text) => chunks.push([stream, text]));
  dec.write("stdout", new Uint8Array([0x61, 0xc3]));
  dec.finish();
  assert.equal(chunks.map((c) => c[1]).join(""), "a\uFFFD");
}

// 5. exitNote uses exitReason, not stderr text
const runtime = readFileSync("./runtime.wasm");
const fakeRes = await runTyphoon({
  runtime,
  program: readFileSync("./fake_panic.wasm"),
  stdoutBytes: () => {},
  stderrBytes: () => {},
});
assert.equal(fakeRes.exitCode, 101);
assert.equal(fakeRes.exitReason, "exit");
assert.equal(exitNote(fakeRes), undefined);

const realRes = await runTyphoon({
  runtime,
  program: readFileSync("./real_panic.wasm"),
  stdoutBytes: () => {},
  stderrBytes: () => {},
});
assert.equal(realRes.exitCode, 101);
assert.equal(realRes.exitReason, "panic");
assert.equal(exitNote(realRes), "panic");

const errRes = await runTyphoon({
  runtime,
  program: readFileSync("./main_err.wasm"),
  stdoutBytes: () => {},
  stderrBytes: () => {},
});
assert.equal(errRes.exitCode, 1);
assert.equal(errRes.exitReason, "error");
assert.equal(exitNote(errRes), "error");

assert.equal(exitNote({ exitCode: 134, exitReason: "trap", trapped: true }), "trap");
"#;

#[test]
fn playground_worker_stream_and_exit_note() {
    if !wasm_is_available() || !require_or_detect_node() {
        return;
    }
    let scratch = Scratch::new("worker-stream");
    std::fs::write(scratch.join("loader.mjs"), wasm::LOADER_JS).expect("write loader");
    std::fs::write(
        scratch.join("runtime.wasm"),
        wasm::runtime_module().expect("rt"),
    )
    .expect("write runtime");

    let fake_panic = wasm::compile_to_wasm(
        "fake_panic.ty",
        "import std.process\nfn main() {\n    eprint(\"panic: fake\")\n    process.exit(101)\n}\n",
    )
    .expect("compile fake_panic");
    let real_panic =
        wasm::compile_to_wasm("real_panic.ty", "fn main() {\n    panic(\"real\")\n}\n")
            .expect("compile real_panic");
    let main_err = wasm::compile_to_wasm(
        "main_err.ty",
        "fn main() -> Result<None, str> {\n    return Err(\"nope\")\n}\n",
    )
    .expect("compile main_err");
    std::fs::write(scratch.join("fake_panic.wasm"), &fake_panic).expect("write");
    std::fs::write(scratch.join("real_panic.wasm"), &real_panic).expect("write");
    std::fs::write(scratch.join("main_err.wasm"), &main_err).expect("write");

    let worker_stream_path = repo_root().join("web/worker_stream.js");
    std::fs::write(scratch.join("worker_test.mjs"), WORKER_STREAM_TEST_JS)
        .expect("write worker_test.mjs");
    let out = Command::new("node")
        .arg("worker_test.mjs")
        .arg(&worker_stream_path)
        .current_dir(scratch.path())
        .output()
        .expect("run node");
    assert!(
        out.status.success(),
        "worker_stream test failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
