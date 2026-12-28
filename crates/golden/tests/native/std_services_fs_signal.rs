//! Tests of RFC-0010 part B (`std.signal`, `fs.write_*`, `fs.list_dir`,
//! `fs.exists` / `is_file` / `is_dir`, RFC-0010 §4.20 #2–#3).

#[cfg(target_os = "linux")]
use std::ffi::OsStr;
use std::io::{Read, Write};
#[cfg(target_os = "linux")]
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use crate::compiler::Compiler;
#[cfg(target_os = "linux")]
use crate::pid_ns::{self, find_ns_pid_1_outer_pid, send_sigterm_to_ns_pid_1};
use crate::proc::{
    KillOnDrop, RawRun, effective_status, finish, give_away, run_raw, send_signal, unprivileged,
};
#[cfg(target_os = "linux")]
use crate::proc::{assert_stdin_and_stdout_on_dev_null, close_stdin_and_stdout};
use crate::run::{Test, tests};
use crate::scratch::Scratch;
use crate::streams::{Lines, recv_line as recv_line_within, spawn_line_reader};

/// How long a program may take to its next step.
const LIMIT: Duration = Duration::from_secs(10);

/// The tests of this file.
pub(super) fn tests() -> Vec<Test> {
    #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
    let mut found = tests![
        shutdown_single_and_second_signal,
        shutdown_with_inherited_blocked_mask_and_pending_signal,
        #[cfg(target_os = "linux")]
        closed_standard_fds_with_catch_shutdown_keep_internal_pipe_off_0_and_1,
        flush_before_catch_shutdown_wait_delivers_prompt,
        flush_before_list_dir_and_fs_kind_delivers_buffered_stdout,
        stdout_redirected_to_file_flushed_before_write_text,
        write_permission_denied,
        #[cfg(target_os = "linux")]
        list_dir_non_utf8_filename_on_linux,
        rlimit_fsize_with_sigxfsz_default_and_ignored,
        fs_write_list_and_kinds_end_to_end,
    ];
    #[cfg(target_os = "linux")]
    if pid_ns::wanted("std_services_fs_signal/pid_1_shutdown_single_and_second_signal_on_linux") {
        found.extend(tests![pid_1_shutdown_single_and_second_signal_on_linux]);
    }
    found
}

fn recv_line(rx: &Lines, label: &str) -> String {
    recv_line_within(rx, LIMIT, label)
}

fn spawn_with_blocked_shutdown(bin: &Path, block_signals: bool, stdin: Stdio) -> KillOnDrop {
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

fn run_single_shutdown_case(bin: &Path, sig: libc::c_int, block_before_exec: bool) {
    let mut child = spawn_with_blocked_shutdown(bin, block_before_exec, Stdio::null());
    let rx = spawn_line_reader(child.stdout.take().expect("piped stdout"));
    assert_eq!(recv_line(&rx, "ready"), "ready\n");

    send_signal(&child, sig);

    assert_eq!(recv_line(&rx, "stopping"), "stopping\n");
    let status = child.wait_within(LIMIT);
    assert_eq!(status.code(), Some(0));
    rx.assert_end(LIMIT);
}

fn run_second_shutdown_case(bin: &Path, sig: libc::c_int, block_before_exec: bool) {
    let mut child = spawn_with_blocked_shutdown(bin, block_before_exec, Stdio::null());
    let rx = spawn_line_reader(child.stdout.take().expect("piped stdout"));
    assert_eq!(recv_line(&rx, "ready"), "ready\n");

    send_signal(&child, sig);
    assert_eq!(recv_line(&rx, "ack"), "ack\n");

    send_signal(&child, sig);
    let status = child.wait_within(LIMIT);
    assert_eq!(status.signal(), Some(sig));
    assert_eq!(effective_status(status), 128 + sig);
}

// -- shutdown and inherited signal mask (RFC-0010 §4.5, §4.20 #2) ----------

fn shutdown_single_and_second_signal(cc: &Compiler) {
    let scratch = Scratch::new("signal-shutdown");
    let once_bin = cc.build_source("shutdown_once", SHUTDOWN_ONCE_SRC, scratch.path());
    let twice_bin = cc.build_source("shutdown_twice", SHUTDOWN_TWICE_SRC, scratch.path());

    run_single_shutdown_case(&once_bin, libc::SIGTERM, false);
    run_single_shutdown_case(&once_bin, libc::SIGINT, false);
    run_second_shutdown_case(&twice_bin, libc::SIGTERM, false);
    run_second_shutdown_case(&twice_bin, libc::SIGINT, false);
}

fn shutdown_with_inherited_blocked_mask_and_pending_signal(cc: &Compiler) {
    let scratch = Scratch::new("signal-inherited-mask");
    let once_bin = cc.build_source("mask_once", SHUTDOWN_ONCE_SRC, scratch.path());
    let twice_bin = cc.build_source("mask_twice", SHUTDOWN_TWICE_SRC, scratch.path());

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
    let pending_bin = cc.build_source("mask_pending", pending_src, scratch.path());
    let mut child = spawn_with_blocked_shutdown(&pending_bin, true, Stdio::piped());
    let mut stdin = child.stdin.take().expect("piped stdin");
    let rx = spawn_line_reader(child.stdout.take().expect("piped stdout"));

    assert_eq!(recv_line(&rx, "waiting"), "waiting\n");
    send_signal(&child, libc::SIGTERM);
    std::thread::sleep(Duration::from_millis(50));
    assert!(
        child.try_wait().expect("try_wait").is_none(),
        "SIGTERM must remain pending while masked before catch_shutdown"
    );

    stdin.write_all(b"go\n").expect("feed line");
    drop(stdin);

    assert_eq!(recv_line(&rx, "stopping"), "stopping\n");
    let status = child.wait_within(LIMIT);
    assert_eq!(status.code(), Some(0));
    rx.assert_end(LIMIT);
}

// -- PID 1 shutdown on Linux (RFC-0010 §4.4 #7, §4.5 #3, §4.20 #2) ---------

#[cfg(target_os = "linux")]
fn spawn_pid_1(unshare: &pid_ns::PidUnshareCmd, bin: &Path) -> KillOnDrop {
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
fn pid_1_shutdown_single_and_second_signal_on_linux(cc: &Compiler) {
    let unshare = pid_ns::require();
    let scratch = Scratch::new("pid1-shutdown");
    let once_bin = cc.build_source("pid1_once", SHUTDOWN_ONCE_SRC, scratch.path());
    let twice_bin = cc.build_source("pid1_twice", SHUTDOWN_TWICE_SRC, scratch.path());

    // 1. Single SIGTERM to PID 1 -> graceful status 0.
    {
        let mut child = spawn_pid_1(unshare, &once_bin);
        let rx = spawn_line_reader(child.stdout.take().expect("piped stdout"));
        assert_eq!(recv_line(&rx, "ready"), "ready\n");
        let ns_pid = find_ns_pid_1_outer_pid(child.id());
        child.track_extra_pid(ns_pid);
        send_sigterm_to_ns_pid_1(ns_pid, unshare.use_sudo);
        assert_eq!(recv_line(&rx, "stopping"), "stopping\n");
        let status = child.wait_within(LIMIT);
        assert_eq!(effective_status(status), 0);
        rx.assert_end(LIMIT);
    }

    // 2. Second SIGTERM to PID 1 -> exits 143 via `_exit(128 + SIGTERM)` fallback.
    {
        let mut child = spawn_pid_1(unshare, &twice_bin);
        let rx = spawn_line_reader(child.stdout.take().expect("piped stdout"));
        assert_eq!(recv_line(&rx, "ready"), "ready\n");
        let ns_pid = find_ns_pid_1_outer_pid(child.id());
        child.track_extra_pid(ns_pid);
        send_sigterm_to_ns_pid_1(ns_pid, unshare.use_sudo);
        assert_eq!(recv_line(&rx, "ack"), "ack\n");
        send_sigterm_to_ns_pid_1(ns_pid, unshare.use_sudo);
        let status = child.wait_within(LIMIT);
        assert_eq!(effective_status(status), 128 + libc::SIGTERM);
        rx.assert_end(LIMIT);
    }
}

// -- standard descriptors and flush with catch_shutdown (RFC-0010 §4.20 #2) -

#[cfg(target_os = "linux")]
fn closed_standard_fds_with_catch_shutdown_keep_internal_pipe_off_0_and_1(cc: &Compiler) {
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
    let bin = cc.build_source("closed_fds_sig", src, scratch.path());
    let mut cmd = Command::new(&bin);
    cmd.stderr(Stdio::piped());
    close_stdin_and_stdout(&mut cmd);
    let mut child = KillOnDrop::new(cmd.spawn().expect("spawn closed_fds_sig"));
    let rx = spawn_line_reader(child.stderr.take().expect("piped stderr"));
    assert_eq!(recv_line(&rx, "ready"), "ready\n");

    assert_stdin_and_stdout_on_dev_null(child.id());

    send_signal(&child, libc::SIGTERM);
    let status = child.wait_within(LIMIT);
    assert_eq!(status.code(), Some(0));
    rx.assert_end(LIMIT);
}

fn flush_before_catch_shutdown_wait_delivers_prompt(cc: &Compiler) {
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
    let bin = cc.build_source("flush_sig", src, scratch.path());
    let mut child = KillOnDrop::new(
        Command::new(&bin)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn flush_sig"),
    );
    let mut stdout = child.stdout.take().expect("piped stdout");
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

    send_signal(&child, libc::SIGTERM);
    let status = child.wait_within(LIMIT);
    assert_eq!(status.code(), Some(0));
}

fn flush_before_list_dir_and_fs_kind_delivers_buffered_stdout(cc: &Compiler) {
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
        let bin = cc.build_source(name, src, scratch.path());
        let mut child = KillOnDrop::new(
            Command::new(&bin)
                .current_dir(scratch.path())
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("spawn flush-fs child"),
        );
        let rx = spawn_line_reader(child.stdout.take().expect("piped stdout"));
        assert_eq!(recv_line(&rx, name), "ready!\n");

        send_signal(&child, libc::SIGTERM);
        let status = child.wait_within(LIMIT);
        assert_eq!(status.code(), Some(0));
        rx.assert_end(LIMIT);
    }
}

// -- stdout redirected to a file, write half (RFC-0010 §4.2 #8, §4.14 #5) ---

fn stdout_redirected_to_file_flushed_before_write_text(cc: &Compiler) {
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
    let bin = cc.build_source("stdout_write", src, scratch.path());
    let out_file = scratch.join("out.txt");
    let file = std::fs::File::create(&out_file).expect("create out.txt");
    let mut cmd = Command::new(&bin);
    cmd.current_dir(scratch.path())
        .stdout(file)
        .stderr(Stdio::piped());
    let child = KillOnDrop::new(cmd.spawn().expect("spawn stdout_write"));
    finish(child, LIMIT).assert_is(0, b"", b"");
    assert_eq!(
        std::fs::read(&out_file).expect("read out.txt"),
        b"B",
        "stdout must be flushed before fs.write_text truncates out.txt"
    );
}

// -- conditions golden cannot express: perms, non-UTF-8 name, RLIMIT_FSIZE --

fn write_permission_denied(cc: &Compiler) {
    let scratch = Scratch::new("fs-perm-denied");
    let work = scratch.join("work");
    std::fs::create_dir(&work).expect("create work dir");
    let ro = work.join("ro.txt");
    std::fs::write(&ro, "keep").expect("write ro.txt");
    give_away(&ro);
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
    let bin = cc.build_source("perm_denied", src, scratch.path());
    let mut cmd = Command::new(&bin);
    run_raw(unprivileged(cmd.current_dir(&work)), b"", LIMIT).assert_is(
        0,
        b"write ro.txt: permission denied\n",
        b"",
    );
    assert_eq!(std::fs::read(&ro).expect("read ro.txt"), b"keep");
}

#[cfg(target_os = "linux")]
fn list_dir_non_utf8_filename_on_linux(cc: &Compiler) {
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
    let bin = cc.build_source("bad_dir", src, scratch.path());
    run_raw(Command::new(&bin).current_dir(&work), b"", LIMIT).assert_is(
        0,
        b"list .: invalid UTF-8\n",
        b"",
    );
}

/// Runs `bin` in `cwd`, where it can write files of 64 bytes at most.
fn run_with_small_fsize(bin: &Path, cwd: &Path, ignore_sigxfsz: bool) -> RawRun {
    let mut cmd = Command::new(bin);
    cmd.current_dir(cwd);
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
    run_raw(&mut cmd, b"", LIMIT)
}

fn rlimit_fsize_with_sigxfsz_default_and_ignored(cc: &Compiler) {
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
    let bin = cc.build_source("fsize", src, scratch.path());

    // 1. Default SIGXFSZ -> native binary dies by SIGXFSZ (RFC-0010 §4.8 #7).
    let d1 = scratch.join("default");
    std::fs::create_dir(&d1).expect("dir");
    let out_dfl = run_with_small_fsize(&bin, &d1, false);
    assert_eq!(out_dfl.status.signal(), Some(libc::SIGXFSZ));

    // 2. Ignored SIGXFSZ -> native binary receives EFBIG -> `other error`.
    let d2 = scratch.join("ignored");
    std::fs::create_dir(&d2).expect("dir");
    let out_ign = run_with_small_fsize(&bin, &d2, true);
    out_ign.assert_is(0, b"write big.txt: other error\n", b"");
}

// -- every operation of `std.fs` in one program (RFC-0010 §4.20 #3) --------

fn fs_write_list_and_kinds_end_to_end(cc: &Compiler) {
    let scratch = Scratch::new("fs-e2e");
    let work = scratch.join("work");
    std::fs::create_dir(&work).expect("create work dir");
    let src = r#"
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
    let bin = cc.build_source("fs_e2e", src, scratch.path());
    run_raw(Command::new(&bin).current_dir(&work), b"", LIMIT).assert_is(
        3,
        b"[\"a.txt\", \"b.bin\"]\nTrue True False\nTrue False True\nFalse False False\n",
        b"",
    );
    assert_eq!(
        std::fs::read(work.join("a.txt")).expect("a.txt"),
        b"hello\n"
    );
    assert_eq!(
        std::fs::read(work.join("b.bin")).expect("b.bin"),
        b"\x00\xff"
    );
}
