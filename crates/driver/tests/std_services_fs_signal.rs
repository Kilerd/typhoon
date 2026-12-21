//! End-to-end tests for RFC-0010 part B (`std.signal`, `fs.write_*`,
//! `fs.list_dir`, `fs.exists` / `is_file` / `is_dir`, and their hosts,
//! RFC-0010 §4.20 #2–#3).

mod common;

use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use typhoon_driver::{BuildOptions, Target, compile_path, wasm};

#[cfg(unix)]
use common::proc::{KillOnDrop, effective_status};
use common::proc::{compile_native, compile_node_pkg};
#[cfg(target_os = "linux")]
use common::proc::{find_ns_pid_1_outer_pid, find_pid_unshare_cmd, send_sigterm_to_ns_pid_1};
use common::wasm::{WasmInput, is_available as wasm_is_available, run_wasm_with_io};
use common::{Scratch, require_or_detect_node};

/// Reads lines from `stream` on a helper thread so every handshake has a hard timeout.
#[cfg(unix)]
fn spawn_line_reader<R: Read + Send + 'static>(stream: R) -> mpsc::Receiver<String> {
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

#[cfg(unix)]
fn recv_line(rx: &mpsc::Receiver<String>, label: &str) -> String {
    rx.recv_timeout(Duration::from_secs(10))
        .unwrap_or_else(|e| panic!("timed out waiting for `{label}`: {e}"))
}

#[cfg(unix)]
fn spawn_with_blocked_shutdown(bin: &Path, block_signals: bool, stdin: Stdio) -> KillOnDrop {
    use std::os::unix::process::CommandExt;

    let mut cmd = Command::new(bin);
    cmd.stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if block_signals {
        // SAFETY: `pre_exec` calls only async-signal-safe POSIX signal functions.
        unsafe {
            cmd.pre_exec(|| {
                let mut set: libc::sigset_t = std::mem::zeroed();
                libc::sigemptyset(&mut set);
                libc::sigaddset(&mut set, libc::SIGTERM);
                libc::sigaddset(&mut set, libc::SIGINT);
                let rc = libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
                if rc != 0 {
                    return Err(std::io::Error::from_raw_os_error(rc));
                }
                Ok(())
            });
        }
    }
    KillOnDrop::new(cmd.spawn().expect("spawn shutdown test binary"))
}

const SHUTDOWN_ONCE_SRC: &str = r#"
import std.io;
import std.signal;

fn main() {
    signal.catch_shutdown();
    print("ready");
    io.flush();
    while not signal.shutdown_requested() {
    }
    print("stopping");
}
"#;

const SHUTDOWN_TWICE_SRC: &str = r#"
import std.io;
import std.signal;

fn main() {
    signal.catch_shutdown();
    print("ready");
    io.flush();
    while not signal.shutdown_requested() {
    }
    print("ack");
    io.flush();
    while True {
    }
}
"#;

#[cfg(unix)]
fn run_single_shutdown_case(bin: &Path, sig: libc::c_int, block_before_exec: bool) {
    let mut child = spawn_with_blocked_shutdown(bin, block_before_exec, Stdio::null());
    let rx = spawn_line_reader(child.child.stdout.take().expect("piped stdout"));
    assert_eq!(recv_line(&rx, "ready"), "ready\n");

    let pid = child.child.id() as libc::pid_t;
    // SAFETY: `pid` is the live child process spawned above.
    assert_eq!(unsafe { libc::kill(pid, sig) }, 0);

    assert_eq!(recv_line(&rx, "stopping"), "stopping\n");
    let status = child.wait_within(Duration::from_secs(10));
    assert_eq!(status.code(), Some(0));
}

#[cfg(unix)]
fn run_second_shutdown_case(bin: &Path, sig: libc::c_int, block_before_exec: bool) {
    use std::os::unix::process::ExitStatusExt;

    let mut child = spawn_with_blocked_shutdown(bin, block_before_exec, Stdio::null());
    let rx = spawn_line_reader(child.child.stdout.take().expect("piped stdout"));
    assert_eq!(recv_line(&rx, "ready"), "ready\n");

    let pid = child.child.id() as libc::pid_t;
    // SAFETY: `pid` is the live child process spawned above.
    assert_eq!(unsafe { libc::kill(pid, sig) }, 0);
    assert_eq!(recv_line(&rx, "ack"), "ack\n");

    // SAFETY: `pid` acknowledged the first signal and is still running its loop.
    assert_eq!(unsafe { libc::kill(pid, sig) }, 0);
    let status = child.wait_within(Duration::from_secs(10));
    assert_eq!(status.signal(), Some(sig));
    assert_eq!(effective_status(status), 128 + sig);
}

// -- shutdown and inherited signal mask (RFC-0010 §4.5, §4.20 #2) ----------

#[cfg(unix)]
#[test]
fn shutdown_single_and_second_signal_native() {
    let scratch = Scratch::new("signal-shutdown");
    let once_bin = compile_native("shutdown_once", SHUTDOWN_ONCE_SRC, scratch.path());
    let twice_bin = compile_native("shutdown_twice", SHUTDOWN_TWICE_SRC, scratch.path());

    run_single_shutdown_case(&once_bin, libc::SIGTERM, false);
    run_single_shutdown_case(&once_bin, libc::SIGINT, false);
    run_second_shutdown_case(&twice_bin, libc::SIGTERM, false);
    run_second_shutdown_case(&twice_bin, libc::SIGINT, false);
}

#[cfg(unix)]
#[test]
fn shutdown_with_inherited_blocked_mask_and_pending_signal() {
    let scratch = Scratch::new("signal-inherited-mask");
    let once_bin = compile_native("mask_once", SHUTDOWN_ONCE_SRC, scratch.path());
    let twice_bin = compile_native("mask_twice", SHUTDOWN_TWICE_SRC, scratch.path());

    run_single_shutdown_case(&once_bin, libc::SIGTERM, true);
    run_second_shutdown_case(&twice_bin, libc::SIGTERM, true);

    // Third program: waits on stdin before `catch_shutdown()`, receives a
    // pending SIGTERM while blocked, then unblocks it in `catch_shutdown()`.
    let pending_src = r#"
import std.io;
import std.signal;

fn main() -> Result<None, io.IoError> {
    print("waiting");
    io.flush();
    let _ = io.read_line()?;
    signal.catch_shutdown();
    while not signal.shutdown_requested() {
    }
    print("stopping");
    return Ok(None);
}
"#;
    let pending_bin = compile_native("mask_pending", pending_src, scratch.path());
    let mut child = spawn_with_blocked_shutdown(&pending_bin, true, Stdio::piped());
    let mut stdin = child.child.stdin.take().expect("piped stdin");
    let rx = spawn_line_reader(child.child.stdout.take().expect("piped stdout"));

    assert_eq!(recv_line(&rx, "waiting"), "waiting\n");
    let pid = child.child.id() as libc::pid_t;
    // SAFETY: `pid` is the live child blocked in `read_line()` with SIGTERM masked.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
    std::thread::sleep(Duration::from_millis(50));
    assert!(
        child.child.try_wait().expect("try_wait").is_none(),
        "SIGTERM must remain pending while masked before catch_shutdown"
    );

    stdin.write_all(b"go\n").expect("feed line");
    drop(stdin);

    assert_eq!(recv_line(&rx, "stopping"), "stopping\n");
    let status = child.wait_within(Duration::from_secs(10));
    assert_eq!(status.code(), Some(0));
}

// -- PID 1 shutdown on Linux (RFC-0010 §4.4 #7, §4.5 #3, §4.20 #2) ---------

#[cfg(target_os = "linux")]
fn spawn_pid_1(unshare: &common::proc::PidUnshareCmd, bin: &Path) -> KillOnDrop {
    use std::os::unix::process::CommandExt;

    let mut cmd = Command::new(unshare.prog);
    cmd.args(&unshare.args)
        .arg(bin)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    KillOnDrop::new_pgrp(cmd.spawn().expect("spawn pid1 child"), unshare.use_sudo)
}

#[cfg(target_os = "linux")]
#[test]
fn pid_1_shutdown_single_and_second_signal_on_linux() {
    let required = std::env::var("TYPHOON_REQUIRE_PID_NS").ok().as_deref() == Some("1");
    let Some(unshare) = find_pid_unshare_cmd() else {
        assert!(
            !required,
            "TYPHOON_REQUIRE_PID_NS=1 is set, but PID namespace creation is unavailable"
        );
        return;
    };

    let scratch = Scratch::new("pid1-shutdown");
    let once_bin = compile_native("pid1_once", SHUTDOWN_ONCE_SRC, scratch.path());
    let twice_bin = compile_native("pid1_twice", SHUTDOWN_TWICE_SRC, scratch.path());

    // 1. Single SIGTERM to PID 1 -> graceful status 0.
    {
        let mut child = spawn_pid_1(&unshare, &once_bin);
        let rx = spawn_line_reader(child.child.stdout.take().expect("piped stdout"));
        assert_eq!(recv_line(&rx, "ready"), "ready\n");
        let ns_pid = find_ns_pid_1_outer_pid(child.id());
        child.track_extra_pid(ns_pid);
        send_sigterm_to_ns_pid_1(ns_pid, unshare.use_sudo);
        assert_eq!(recv_line(&rx, "stopping"), "stopping\n");
        let status = child.wait_within(Duration::from_secs(10));
        assert_eq!(effective_status(status), 0);
    }

    // 2. Second SIGTERM to PID 1 -> exits 143 via `_exit(128 + SIGTERM)` fallback.
    {
        let mut child = spawn_pid_1(&unshare, &twice_bin);
        let rx = spawn_line_reader(child.child.stdout.take().expect("piped stdout"));
        assert_eq!(recv_line(&rx, "ready"), "ready\n");
        let ns_pid = find_ns_pid_1_outer_pid(child.id());
        child.track_extra_pid(ns_pid);
        send_sigterm_to_ns_pid_1(ns_pid, unshare.use_sudo);
        assert_eq!(recv_line(&rx, "ack"), "ack\n");
        send_sigterm_to_ns_pid_1(ns_pid, unshare.use_sudo);
        let status = child.wait_within(Duration::from_secs(10));
        assert_eq!(effective_status(status), 128 + libc::SIGTERM);
    }
}

// -- standard descriptors and flush with catch_shutdown (RFC-0010 §4.20 #2) -

#[cfg(target_os = "linux")]
#[test]
fn closed_standard_fds_with_catch_shutdown_keep_internal_pipe_off_0_and_1() {
    use std::os::unix::process::CommandExt;

    let scratch = Scratch::new("closed-fds-signal");
    let src = r#"
import std.signal;

fn main() {
    signal.catch_shutdown();
    eprint("ready");
    while not signal.shutdown_requested() {
    }
}
"#;
    let bin = compile_native("closed_fds_sig", src, scratch.path());
    let mut cmd = Command::new(&bin);
    cmd.stderr(Stdio::piped());
    // SAFETY: `pre_exec` calls only async-signal-safe `libc::close`.
    unsafe {
        cmd.pre_exec(|| {
            libc::close(0);
            libc::close(1);
            Ok(())
        });
    }
    let mut child = KillOnDrop::new(cmd.spawn().expect("spawn closed_fds_sig"));
    let pid = child.child.id();
    let rx = spawn_line_reader(child.child.stderr.take().expect("piped stderr"));
    assert_eq!(recv_line(&rx, "ready"), "ready\n");

    let fd0 = std::fs::read_link(format!("/proc/{pid}/fd/0")).expect("readlink fd 0");
    let fd1 = std::fs::read_link(format!("/proc/{pid}/fd/1")).expect("readlink fd 1");
    assert_eq!(fd0, Path::new("/dev/null"));
    assert_eq!(fd1, Path::new("/dev/null"));

    // SAFETY: `pid` is the live child waiting for SIGTERM.
    assert_eq!(unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) }, 0);
    let status = child.wait_within(Duration::from_secs(10));
    assert_eq!(status.code(), Some(0));
}

#[cfg(unix)]
#[test]
fn flush_before_catch_shutdown_wait_delivers_prompt() {
    let scratch = Scratch::new("flush-signal");
    let src = r#"
import std.io;
import std.signal;

fn main() {
    signal.catch_shutdown();
    io.write("prompt:");
    io.flush();
    while not signal.shutdown_requested() {
    }
}
"#;
    let bin = compile_native("flush_sig", src, scratch.path());
    let mut child = KillOnDrop::new(
        Command::new(&bin)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn flush_sig"),
    );
    let mut stdout = child.child.stdout.take().expect("piped stdout");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = [0u8; 7];
        let res = stdout.read_exact(&mut buf).map(|()| buf);
        let _ = tx.send(res);
    });
    let got = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("timed out waiting for prompt")
        .expect("read prompt");
    assert_eq!(&got, b"prompt:");

    let pid = child.child.id() as libc::pid_t;
    // SAFETY: `pid` is the live child waiting for SIGTERM.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
    let status = child.wait_within(Duration::from_secs(10));
    assert_eq!(status.code(), Some(0));
}

#[cfg(unix)]
#[test]
fn flush_before_list_dir_and_fs_kind_delivers_buffered_stdout() {
    let scratch = Scratch::new("flush-fs-ops");
    let cases = [
        (
            "flush_list_dir",
            r#"
import std.fs;
import std.io;
import std.signal;

fn main() {
    signal.catch_shutdown();
    io.write("ready!\n");
    let _ = fs.list_dir(".");
    while not signal.shutdown_requested() {
    }
}
"#,
        ),
        (
            "flush_fs_kind",
            r#"
import std.fs;
import std.io;
import std.signal;

fn main() {
    signal.catch_shutdown();
    io.write("ready!\n");
    let _ = fs.exists(".");
    while not signal.shutdown_requested() {
    }
}
"#,
        ),
    ];

    for (name, src) in cases {
        let bin = compile_native(name, src, scratch.path());
        let mut child = KillOnDrop::new(
            Command::new(&bin)
                .current_dir(scratch.path())
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("spawn flush-fs child"),
        );
        let rx = spawn_line_reader(child.child.stdout.take().expect("piped stdout"));
        assert_eq!(recv_line(&rx, name), "ready!\n");

        let pid = child.child.id() as libc::pid_t;
        // SAFETY: `pid` is the live child waiting for SIGTERM.
        assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
        let status = child.wait_within(Duration::from_secs(10));
        assert_eq!(status.code(), Some(0));
    }
}

// -- stdout redirected to a file, write half (RFC-0010 §4.2 #8, §4.14 #5) ---

#[cfg(unix)]
#[test]
fn stdout_redirected_to_file_flushed_before_write_text_native_and_node() {
    let scratch = Scratch::new("stdout-file-write");
    let src = r#"
import std.fs;
import std.io;

fn main() -> Result<None, io.IoError> {
    io.write("A");
    fs.write_text("out.txt", "B")?;
    return Ok(None);
}
"#;
    let bin = compile_native("stdout_write", src, scratch.path());
    let out_file = scratch.join("out.txt");
    let file = std::fs::File::create(&out_file).expect("create out.txt");
    let status = Command::new(&bin)
        .current_dir(scratch.path())
        .stdout(Stdio::from(file))
        .stderr(Stdio::piped())
        .status()
        .expect("run native");
    assert!(status.success());
    assert_eq!(
        std::fs::read(&out_file).expect("read out.txt"),
        b"B",
        "stdout must be flushed before fs.write_text truncates out.txt"
    );

    if wasm_is_available() && require_or_detect_node() {
        let node_dir = scratch.join("node-run");
        std::fs::create_dir(&node_dir).expect("create node-run");
        let loader = compile_node_pkg("stdout_write", src, &scratch.join("pkg"));
        let node_out = node_dir.join("out.txt");
        let file = std::fs::File::create(&node_out).expect("create node out.txt");
        let status = Command::new("node")
            .arg(&loader)
            .current_dir(&node_dir)
            .stdout(Stdio::from(file))
            .stderr(Stdio::piped())
            .status()
            .expect("run node");
        assert!(status.success());
        assert_eq!(std::fs::read(&node_out).expect("read node out.txt"), b"B");
    }
}

// -- conditions golden cannot express: perms, non-UTF-8 name, RLIMIT_FSIZE --

#[cfg(unix)]
#[test]
fn write_permission_denied_native_wasmtime_and_node() {
    use std::os::unix::fs::PermissionsExt;

    // Root bypasses DAC file mode bits on Unix.
    // SAFETY: `geteuid` has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }

    let scratch = Scratch::new("fs-perm-denied");
    let work = scratch.join("work");
    std::fs::create_dir(&work).expect("create work dir");
    let ro = work.join("ro.txt");
    std::fs::write(&ro, "keep").expect("write ro.txt");
    std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o444)).expect("chmod 444");

    let src = r#"
import std.fs;

fn main() {
    let r = fs.write_text("ro.txt", "overwrite");
    if r is Err {
        print(r.message());
    }
}
"#;
    let bin = compile_native("perm_denied", src, scratch.path());
    let nat = Command::new(&bin)
        .current_dir(&work)
        .output()
        .expect("run native");
    assert_eq!(nat.status.code(), Some(0));
    assert_eq!(nat.stdout, b"write ro.txt: permission denied\n");

    if wasm_is_available() {
        let wasm_bytes = wasm::compile_to_wasm("perm_denied.ty", src).expect("wasm compiles");
        let w = run_wasm_with_io(
            &wasm_bytes,
            WasmInput {
                root_dir: Some(work.clone()),
                ..WasmInput::default()
            },
        )
        .expect("wasmtime runs");
        assert_eq!(w.status, 0);
        assert_eq!(w.stdout, b"write ro.txt: permission denied\n");

        if require_or_detect_node() {
            let loader = compile_node_pkg("perm_denied", src, &scratch.join("pkg"));
            let n = Command::new("node")
                .arg(&loader)
                .current_dir(&work)
                .output()
                .expect("run node");
            assert_eq!(n.status.code(), Some(0));
            assert_eq!(n.stdout, b"write ro.txt: permission denied\n");
        }
    }

    let _ = std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o644));
}

#[cfg(target_os = "linux")]
#[test]
fn list_dir_non_utf8_filename_on_linux_native_wasmtime_and_node() {
    use std::os::unix::ffi::OsStrExt;

    let scratch = Scratch::new("fs-non-utf8-dir");
    let work = scratch.join("work");
    std::fs::create_dir(&work).expect("create work dir");
    std::fs::write(work.join("ok.txt"), "ok").expect("write ok.txt");
    std::fs::write(work.join(OsStr::from_bytes(b"bad_\xff_name")), "bad")
        .expect("create non-UTF-8 filename on Linux");

    let src = r#"
import std.fs;

fn main() {
    let r = fs.list_dir(".");
    if r is Err {
        print(r.message());
    }
}
"#;
    let bin = compile_native("bad_dir", src, scratch.path());
    let nat = Command::new(&bin)
        .current_dir(&work)
        .output()
        .expect("run native");
    assert_eq!(nat.status.code(), Some(0));
    assert_eq!(nat.stdout, b"list .: invalid UTF-8\n");

    if wasm_is_available() {
        let wasm_bytes = wasm::compile_to_wasm("bad_dir.ty", src).expect("wasm compiles");
        let w = run_wasm_with_io(
            &wasm_bytes,
            WasmInput {
                root_dir: Some(work.clone()),
                ..WasmInput::default()
            },
        )
        .expect("wasmtime runs");
        assert_eq!(w.status, 0);
        assert_eq!(w.stdout, b"list .: invalid UTF-8\n");

        if require_or_detect_node() {
            let loader = compile_node_pkg("bad_dir", src, &scratch.join("pkg"));
            let n = Command::new("node")
                .arg(&loader)
                .current_dir(&work)
                .output()
                .expect("run node");
            assert_eq!(n.status.code(), Some(0));
            assert_eq!(n.stdout, b"list .: invalid UTF-8\n");
        }
    }
}

#[cfg(unix)]
fn run_with_small_fsize(
    prog: &Path,
    args: &[&OsStr],
    cwd: &Path,
    ignore_sigxfsz: bool,
) -> std::process::Output {
    use std::os::unix::process::CommandExt;

    let mut cmd = Command::new(prog);
    cmd.args(args).current_dir(cwd);
    // SAFETY: `pre_exec` calls only async-signal-safe `setrlimit` and `sigaction`.
    unsafe {
        cmd.pre_exec(move || {
            let lim = libc::rlimit {
                rlim_cur: 64,
                rlim_max: 64,
            };
            if libc::setrlimit(libc::RLIMIT_FSIZE, &lim) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = if ignore_sigxfsz {
                libc::SIG_IGN
            } else {
                libc::SIG_DFL
            };
            libc::sigemptyset(&mut sa.sa_mask);
            if libc::sigaction(libc::SIGXFSZ, &sa, std::ptr::null_mut()) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    cmd.output().expect("run under RLIMIT_FSIZE")
}

#[cfg(unix)]
#[test]
fn rlimit_fsize_sigxfsz_default_ignored_and_node() {
    use std::os::unix::process::ExitStatusExt;

    let scratch = Scratch::new("fs-rlimit-fsize");
    let src = r#"
import std.fs;

fn main() {
    let mut chunk = "0123456789abcdef";
    let mut big = "";
    for _ in range(256) {
        big = big + chunk;
    }
    let r = fs.write_text("big.txt", big);
    if r is Err {
        print(r.message());
    }
}
"#;
    let bin = compile_native("fsize", src, scratch.path());

    // 1. Default SIGXFSZ -> native binary dies by SIGXFSZ (RFC-0010 §4.8 #7).
    let d1 = scratch.join("default");
    std::fs::create_dir(&d1).expect("dir");
    let out_dfl = run_with_small_fsize(&bin, &[], &d1, false);
    assert_eq!(out_dfl.status.signal(), Some(libc::SIGXFSZ));

    // 2. Ignored SIGXFSZ -> native binary receives EFBIG -> `other error`.
    let d2 = scratch.join("ignored");
    std::fs::create_dir(&d2).expect("dir");
    let out_ign = run_with_small_fsize(&bin, &[], &d2, true);
    assert_eq!(out_ign.status.code(), Some(0));
    assert_eq!(out_ign.stdout, b"write big.txt: other error\n");

    // 3. Node.js ignores SIGXFSZ internally, so it reports EFBIG -> `other error` (§7).
    if wasm_is_available() && require_or_detect_node() {
        let loader = compile_node_pkg("fsize", src, &scratch.join("pkg"));
        let d3 = scratch.join("node");
        std::fs::create_dir(&d3).expect("dir");
        let out_node = run_with_small_fsize(Path::new("node"), &[loader.as_os_str()], &d3, false);
        assert_eq!(out_node.status.code(), Some(0));
        assert_eq!(out_node.stdout, b"write big.txt: other error\n");
    }
}

// -- Node.js fs & loader writeFile / listDir / stat (RFC-0010 §4.20 #3) ----

const NODE_FS_E2E_SRC: &str = r#"
import std.fs;
import std.io;
import std.process;

fn main() -> Result<None, io.IoError> {
    fs.write_text("a.txt", "hello\n")?;
    fs.write_bytes("b.bin", b"\x00\xff")?;
    print(fs.list_dir(".")?);
    print(fs.exists("a.txt"), fs.is_file("a.txt"), fs.is_dir("a.txt"));
    print(fs.exists("."), fs.is_file("."), fs.is_dir("."));
    print(fs.exists("nope"), fs.is_file("nope"), fs.is_dir("nope"));
    process.exit(3);
}
"#;

const NODE_LOADER_FS_SRC: &str = r#"
import std.env;
import std.fs;
import std.io;

fn err_msg<T>(r: Result<T, io.IoError>) -> str {
    if r is Err {
        return r.message();
    }
    return "ok";
}

fn err_unit(r: Result<None, io.IoError>) -> str {
    if r is Err {
        return r.message();
    }
    return "ok";
}

fn main() {
    print(env.get("HOME"));
    print(err_unit(fs.write_text("x.txt", "hi")));
    print(err_unit(fs.write_text("", "hi")));
    print(err_msg(fs.list_dir(".")));
    print(fs.exists("x.txt"), fs.is_file("x.txt"), fs.is_dir("x.txt"), fs.exists(""));
}
"#;

const NODE_LOADER_FS_DRIVER: &str = r#"
import { readFileSync } from "node:fs";
import assert from "node:assert/strict";
import { runTyphoon } from "./loader.mjs";

const runtime = readFileSync("./runtime.wasm");
const program = readFileSync("./pg_fs.wasm");

// Playground configuration: no env, no fs callbacks. Empty path must still be
// rejected before asking the host (`not found`, not `not supported on this host`).
const pgOut = [];
const pgRes = await runTyphoon({
  runtime,
  program,
  stdout: (t) => pgOut.push(t),
});
assert.equal(pgRes.exitCode, 0);
assert.equal(
  pgOut.join(""),
  "None\nwrite x.txt: not supported on this host\nwrite : not found\nlist .: not supported on this host\nFalse False False False\n",
);

// Custom writeFile / listDir / stat callbacks (rejecting any empty path reaching the host).
const written = new Map();
const customOut = [];
const customRes = await runTyphoon({
  runtime,
  program,
  env: { HOME: "/home/u" },
  stdout: (t) => customOut.push(t),
  writeFile: (path, bytes) => {
    assert.notEqual(path, "", "empty path must never reach host writeFile");
    written.set(path, bytes);
  },
  listDir: (path) => {
    assert.notEqual(path, "", "empty path must never reach host listDir");
    return [new Uint8Array([0x62, 0xff])];
  },
  stat: (path) => {
    assert.notEqual(path, "", "empty path must never reach host stat");
    return path === "x.txt" ? "file" : "other";
  },
});
assert.equal(customRes.exitCode, 0);
assert.deepEqual(Array.from(written.get("x.txt")), [104, 105]);
assert.equal(
  customOut.join(""),
  "/home/u\nok\nwrite : not found\nlist .: invalid UTF-8\nTrue True False False\n",
);
"#;

#[test]
fn node_fs_write_list_stat_end_to_end() {
    if !wasm_is_available() || !require_or_detect_node() {
        return;
    }
    let scratch = Scratch::new("node-fs-e2e");
    let work = scratch.join("e2e-work");
    std::fs::create_dir(&work).expect("dir");
    let loader = compile_node_pkg("fs_e2e", NODE_FS_E2E_SRC, &scratch.join("pkg-e2e"));
    let out = Command::new("node")
        .arg(&loader)
        .current_dir(&work)
        .output()
        .expect("run node e2e");
    assert_eq!(out.status.code(), Some(3));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "[\"a.txt\", \"b.bin\"]\nTrue True False\nTrue False True\nFalse False False\n"
    );
    assert_eq!(
        std::fs::read(work.join("b.bin")).expect("b.bin"),
        b"\x00\xff"
    );
}

#[test]
fn node_loader_fs_playground_and_custom_callbacks() {
    if !wasm_is_available() || !require_or_detect_node() {
        return;
    }
    let scratch = Scratch::new("node-fs-loader");
    let pg_wasm = wasm::compile_to_wasm("pg_fs.ty", NODE_LOADER_FS_SRC).expect("wasm compiles");
    std::fs::write(scratch.join("loader.mjs"), wasm::LOADER_JS).expect("write loader");
    std::fs::write(
        scratch.join("runtime.wasm"),
        wasm::runtime_module().expect("rt"),
    )
    .expect("write runtime");
    std::fs::write(scratch.join("pg_fs.wasm"), &pg_wasm).expect("write pg_fs");
    std::fs::write(scratch.join("loader_test.mjs"), NODE_LOADER_FS_DRIVER).expect("write test");

    let res = Command::new("node")
        .arg("loader_test.mjs")
        .current_dir(scratch.path())
        .output()
        .expect("run node");
    assert!(
        res.status.success(),
        "loader test failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&res.stdout),
        String::from_utf8_lossy(&res.stderr)
    );
}

// -- wasm compile-time rejection for std.signal (RFC-0010 §4.5 #6) ----------

#[test]
fn wasm_rejection_for_std_signal_single_and_multi_module() {
    let scratch = Scratch::new("signal-wasm-reject");

    // 1. Single file: 1 import + 2 calls = 2 more places, signal-specific help.
    let index_ty = scratch.join("index.ty");
    std::fs::write(
        &index_ty,
        "import std.signal;\n\nfn main() {\n    signal.catch_shutdown();\n    print(signal.shutdown_requested());\n}\n",
    )
    .expect("write index.ty");
    let out_dir = scratch.join("wasm_out");
    let err = compile_path(
        &index_ty,
        &BuildOptions {
            target: Target::Wasm,
            output: Some(out_dir.clone()),
            ..BuildOptions::default()
        },
    )
    .expect_err("std.signal must fail on wasm");
    let rendered = err.to_string();
    assert!(
        rendered.contains("`std.signal` is only available on the native target"),
        "got:\n{rendered}"
    );
    assert!(
        rendered.contains("native-only standard library module"),
        "got:\n{rendered}"
    );
    assert!(
        rendered.contains("the program uses native-only items at 2 more places"),
        "got:\n{rendered}"
    );
    let expected_help = format!(
        "signals cannot be delivered to a WebAssembly program; build a native binary with `typhoon build {}`",
        index_ty.display()
    );
    assert!(rendered.contains(&expected_help), "got:\n{rendered}");
    assert!(!out_dir.exists(), "failed wasm build must write no files");

    // 2. Multi-module: helper imports std.signal in an unreachable function.
    let multi_dir = scratch.join("multi");
    std::fs::create_dir(&multi_dir).expect("dir");
    std::fs::write(
        multi_dir.join("helper.ty"),
        "import std.signal;\n\npub fn unused() {\n    signal.catch_shutdown();\n}\n",
    )
    .expect("write helper");
    let main_ty = multi_dir.join("main.ty");
    std::fs::write(
        &main_ty,
        "import helper;\n\nfn main() {\n    print(\"ok\");\n}\n",
    )
    .expect("write main");
    let err = compile_path(
        &main_ty,
        &BuildOptions {
            target: Target::Wasm,
            ..BuildOptions::default()
        },
    )
    .expect_err("cross-module std.signal must fail on wasm");
    let rendered = err.to_string();
    assert!(
        rendered.contains("`std.signal` is only available on the native target"),
        "got:\n{rendered}"
    );
    assert!(
        rendered.contains("reached through this import"),
        "got:\n{rendered}"
    );
    assert!(
        rendered.contains("the program uses native-only items at 1 more place"),
        "got:\n{rendered}"
    );
}

#[test]
fn wasm_rejection_for_std_signal_item_import_and_alias() {
    let scratch = Scratch::new("signal-wasm-forms");
    let cases = [
        (
            "mod_alias.ty",
            "import std.signal as sig;\n\nfn main() {\n    sig.catch_shutdown();\n}\n",
            "`std.signal` is only available on the native target",
            "native-only standard library module",
        ),
        (
            "item_plain.ty",
            "import std.signal.catch_shutdown;\n\nfn main() {\n    catch_shutdown();\n}\n",
            "`std.signal.catch_shutdown` is only available on the native target",
            "native-only standard library item",
        ),
        (
            "item_alias.ty",
            "import std.signal.catch_shutdown as cs;\n\nfn main() {\n    cs();\n}\n",
            "`std.signal.catch_shutdown` is only available on the native target",
            "native-only standard library item",
        ),
    ];

    for (file, src, expected_primary, expected_label) in cases {
        let path = scratch.join(file);
        std::fs::write(&path, src).expect("write source");
        let err = compile_path(
            &path,
            &BuildOptions {
                target: Target::Wasm,
                ..BuildOptions::default()
            },
        )
        .expect_err("std.signal must fail on wasm");
        let rendered = err.to_string();
        assert!(rendered.contains(expected_primary), "{file}:\n{rendered}");
        assert!(rendered.contains(expected_label), "{file}:\n{rendered}");
        assert!(
            rendered.contains("the program uses native-only items at 1 more place"),
            "{file}:\n{rendered}"
        );
        assert!(
            rendered.contains("signals cannot be delivered to a WebAssembly program"),
            "{file}:\n{rendered}"
        );
    }
}
