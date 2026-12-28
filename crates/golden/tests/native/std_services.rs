//! Tests of the services of the standard library (RFC-0010 §4.20 #2–#3):
//!
//! * closed pipes for `print`, `process.exit`, `io.flush`, `eprint`,
//!   `fs.read_text` and `fs.write_text`, also as PID 1 on Linux;
//! * closed standard descriptors 0/1 reopened on `/dev/null` on Linux;
//! * `io.flush()` delivering bytes without any other flush point;
//! * full non-blocking stdout and stderr pipes (drain and reader-close);
//! * stdout redirected to a file flushed before `fs.read_text`;
//! * stdout and stderr on one pipe in the order of the writes, and `env.get` of
//!   values that are not UTF-8.

use std::ffi::OsStr;
use std::io::{ErrorKind, PipeReader, PipeWriter, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::compiler::Compiler;
#[cfg(target_os = "linux")]
use crate::pid_ns;
use crate::proc::{
    KillOnDrop, RawRun, effective_status, fill_pipe, finish, run_raw, set_nonblocking,
};
#[cfg(target_os = "linux")]
use crate::proc::{assert_stdin_and_stdout_on_dev_null, close_stdin_and_stdout};
use crate::run::{Test, tests};
use crate::scratch::Scratch;
use crate::streams::read_to_end;
#[cfg(target_os = "linux")]
use crate::streams::{recv_line, spawn_line_reader};

/// How long a program may take to its next step.
const LIMIT: Duration = Duration::from_secs(10);

/// The tests of this file.
pub(super) fn tests() -> Vec<Test> {
    #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
    let mut found = tests![
        closed_pipe_ends_with_sigpipe,
        #[cfg(target_os = "linux")]
        closed_standard_fds_reopened_on_dev_null,
        io_flush_delivers_bytes_without_other_flush_point,
        full_nonblocking_pipe_stdout_and_stderr,
        stdout_redirected_to_file_flushes_before_fs_read,
        stdout_and_stderr_keep_the_order_of_the_writes,
        env_get_replaces_malformed_utf8,
    ];
    #[cfg(target_os = "linux")]
    if pid_ns::wanted("std_services/pid_1_closed_pipe_exits_141_on_linux") {
        found.extend(tests![pid_1_closed_pipe_exits_141_on_linux]);
    }
    found
}

/// The six closed-pipe cases (RFC-0010 §4.20 #2).
const CLOSED_PIPE_CASES: &[(&str, &str, bool)] = &[
    (
        "buffered_return",
        "fn main() {\n    print(\"hello\");\n}\n",
        false,
    ),
    (
        "process_exit",
        "import std.process;\nfn main() {\n    print(\"hello\");\n    process.exit(0);\n}\n",
        false,
    ),
    (
        "flush_stops_before_eprint",
        "import std.io;\nfn main() {\n    io.write(\"hello\");\n    io.flush();\n    eprint(\"must-not-appear\");\n}\n",
        false,
    ),
    (
        "eprint_closed_stderr",
        "fn main() {\n    eprint(\"oops\");\n}\n",
        true,
    ),
    (
        "fs_flushes_closed_stdout",
        "import std.fs;\nimport std.io;\nfn main() -> Result<None, io.IoError> {\n    print(\"hello\");\n    let _ = fs.read_text(\"f.txt\")?;\n    return Ok(None);\n}\n",
        false,
    ),
    (
        "fs_write_flushes_closed_stdout",
        "import std.fs;\nimport std.io;\nfn main() -> Result<None, io.IoError> {\n    print(\"hello\");\n    fs.write_text(\"must_not_exist.txt\", \"x\")?;\n    return Ok(None);\n}\n",
        false,
    ),
];

// -- closed pipes (RFC-0010 §4.2 #9, §4.4 #3–#7, §4.20 #2) -----------------

/// The write end of a pipe that nothing reads.
fn pipe_without_reader() -> PipeWriter {
    let (reader, mut writer) = std::io::pipe().expect("pipe");
    drop(reader);
    // A child that another test is starting right now holds a copy of the read
    // end until it runs its program, so wait for the last one to close.
    let deadline = Instant::now() + LIMIT;
    loop {
        if let Err(err) = writer.write(b"-") {
            assert_eq!(err.kind(), ErrorKind::BrokenPipe, "{err}");
            return writer;
        }
        assert!(Instant::now() < deadline, "the read end is still open");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Runs each of [`CLOSED_PIPE_CASES`], started by `command`, with its stdout or
/// stderr on a pipe that nothing reads. `check` gets the name and the output.
fn check_closed_pipes(
    cc: &Compiler,
    scratch: &Scratch,
    command: impl Fn(&Path) -> Command,
    check: impl Fn(&str, &RawRun),
) {
    std::fs::write(scratch.join("f.txt"), "hello\n").expect("write fixture");
    for &(name, src, close_stderr) in CLOSED_PIPE_CASES {
        let mut cmd = command(&cc.build_source(name, src, scratch.path()));
        cmd.current_dir(scratch.path()).stdin(Stdio::null());
        let closed = Stdio::from(pipe_without_reader());
        if close_stderr {
            cmd.stdout(Stdio::piped()).stderr(closed);
        } else {
            cmd.stdout(closed).stderr(Stdio::piped());
        }
        let child = KillOnDrop::new(cmd.spawn().expect("spawn the program"));
        let out = finish(child, 2 * LIMIT);
        check(name, &out);
        assert!(out.stdout.is_empty(), "{name}: {out:?}");
        assert!(out.stderr.is_empty(), "{name}: {out:?}");
        assert!(
            !scratch.join("must_not_exist.txt").exists(),
            "{name}: must exit before fs.write_text creates the file"
        );
    }
}

fn closed_pipe_ends_with_sigpipe(cc: &Compiler) {
    let scratch = Scratch::new("closed-pipes");
    check_closed_pipes(
        cc,
        &scratch,
        |bin| Command::new(bin),
        |name, out| {
            assert_eq!(
                out.status.signal(),
                Some(libc::SIGPIPE),
                "{name}: must die by SIGPIPE: {out:?}"
            );
        },
    );
}

/// PID 1 of a namespace does not die by a signal it sends itself, so there the
/// runtime exits with the status that the signal would have given.
#[cfg(target_os = "linux")]
fn pid_1_closed_pipe_exits_141_on_linux(cc: &Compiler) {
    let unshare = pid_ns::require();
    let scratch = Scratch::new("pid1-pipe");
    let as_pid_1 = |bin: &Path| {
        let mut cmd = Command::new(unshare.prog);
        cmd.args(&unshare.args).arg(bin);
        cmd
    };
    check_closed_pipes(cc, &scratch, as_pid_1, |name, out| {
        assert_eq!(
            effective_status(out.status),
            141,
            "{name} as PID 1 via `{}`: {out:?}",
            unshare.prog
        );
    });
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
fn closed_standard_fds_reopened_on_dev_null(cc: &Compiler) {
    let scratch = Scratch::new("closed-fds");
    std::fs::write(scratch.join("probe.txt"), "ok\n").expect("write probe");
    let src = r#"
import std.fs;
import std.io;
import std.time;

fn main() -> Result<None, io.IoError> {
    let line = io.read_line()?;
    print("dropped");
    io.flush();
    let text = fs.read_text("probe.txt")?;
    eprint(f"ready:{line}:{text.strip()}");
    let t0 = time.monotonic_ns();
    while time.monotonic_ns() - t0 < 5000000000 {
        let _ = time.monotonic_ns();
    }
    return Ok(None);
}
"#;
    let bin = cc.build_source("closed_fds", src, scratch.path());
    let mut cmd = Command::new(&bin);
    cmd.current_dir(scratch.path()).stderr(Stdio::piped());
    close_stdin_and_stdout(&mut cmd);
    let mut child = KillOnDrop::new(cmd.spawn().expect("spawn closed_fds"));
    let pid = child.id();
    let lines = spawn_line_reader(child.stderr.take().expect("piped stderr"));
    assert_eq!(recv_line(&lines, LIMIT, "ready"), "ready:None:ok\n");
    assert_stdin_and_stdout_on_dev_null(pid);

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

/// The program writes `prompt:`, and flushes, but then runs on for 10 s.
fn io_flush_delivers_bytes_without_other_flush_point(cc: &Compiler) {
    let scratch = Scratch::new("flush-only");
    let src = r#"
import std.io;
import std.time;

fn main() {
    io.write("prompt:");
    io.flush();
    let t0 = time.monotonic_ns();
    while time.monotonic_ns() - t0 < 10000000000 {
        let _ = time.monotonic_ns();
    }
}
"#;
    let bin = cc.build_source("flush_only", src, scratch.path());
    let mut child = KillOnDrop::new(
        Command::new(&bin)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .expect("spawn flush_only"),
    );
    let mut stdout = child.stdout.take().expect("piped stdout");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = [0u8; 7];
        let _ = tx.send(stdout.read_exact(&mut buf).map(|()| buf));
    });
    let got = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("io.flush did not deliver the prompt in time")
        .expect("read the prompt");
    assert_eq!(&got, b"prompt:");
}

// -- full non-blocking stdout and stderr pipes (RFC-0010 §4.2 #9, §4.20 #2) -

/// A program that has printed `ready` to its stdout or stderr, a pipe in
/// non-blocking mode that is full since then, and that has got the line after
/// which it writes `x` to that pipe and `done` to the other stream.
struct FullPipe {
    child: KillOnDrop,
    /// The read end of the full pipe, and how much is in it.
    reader: PipeReader,
    filled: usize,
}

impl FullPipe {
    fn start(program: &Path, test_stderr: bool) -> Self {
        let (mut reader, writer) = std::io::pipe().expect("pipe");
        set_nonblocking(&writer);
        let mut filler = writer.try_clone().expect("clone write end");

        let mut cmd = Command::new(program);
        cmd.stdin(Stdio::piped());
        if test_stderr {
            cmd.stdout(Stdio::piped()).stderr(writer);
        } else {
            cmd.stdout(writer).stderr(Stdio::piped());
        }
        let mut child = KillOnDrop::new(cmd.spawn().expect("spawn the program"));
        drop(cmd);
        let mut stdin = child.stdin.take().expect("piped stdin");

        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut line = [0u8; 6];
            let read = reader.read_exact(&mut line).map(|()| line);
            let _ = tx.send((reader, read));
        });
        let (reader, line) = rx.recv_timeout(LIMIT).expect("did not receive `ready`");
        assert_eq!(&line.expect("read `ready`"), b"ready\n");

        let filled = fill_pipe(&mut filler);
        drop(filler);
        stdin.write_all(b"go\n").expect("write the line");
        drop(stdin);

        // Give the child time to hit EAGAIN on the full pipe; it must still be running.
        std::thread::sleep(Duration::from_millis(200));
        assert!(
            child.try_wait().expect("try_wait").is_none(),
            "exited prematurely while the pipe was full"
        );
        Self {
            child,
            reader,
            filled,
        }
    }
}

/// Makes `program` write to a [`FullPipe`], which is then drained, or loses its
/// reader.
fn run_full_nonblocking_case(program: &Path, test_stderr: bool, close_while_waiting: bool) {
    let label = format!("stderr={test_stderr}, close={close_while_waiting}");
    let pipe = FullPipe::start(program, test_stderr);
    if close_while_waiting {
        drop(pipe.reader);
        let out = finish(pipe.child, LIMIT);
        assert_eq!(effective_status(out.status), 141, "{label}: {out:?}");
        return;
    }
    let drained = read_to_end(pipe.reader);
    let out = finish(pipe.child, LIMIT);
    let bytes = drained.recv_timeout(LIMIT).expect("drain the full pipe");
    let bytes = bytes.expect("read the full pipe");
    assert_eq!(effective_status(out.status), 0, "{label}: {out:?}");
    let written = bytes.get(pipe.filled..);
    assert_eq!(written, Some(&b"x"[..]), "{label}: lost bytes");
    let other = if test_stderr { out.stdout } else { out.stderr };
    assert_eq!(other, b"done\n", "{label}: the other stream");
}

fn full_nonblocking_pipe_stdout_and_stderr(cc: &Compiler) {
    let scratch = Scratch::new("full-nb-streams");
    let stdout_src = r#"
import std.io;

fn main() -> Result<None, io.IoError> {
    io.write("ready\n");
    io.flush();
    let _ = io.read_line()?;
    io.write("x");
    io.flush();
    io.write_err("done\n");
    return Ok(None);
}
"#;
    let stderr_src = r#"
import std.io;

fn main() -> Result<None, io.IoError> {
    io.write_err("ready\n");
    let _ = io.read_line()?;
    io.write_err("x");
    io.write("done\n");
    io.flush();
    return Ok(None);
}
"#;
    let out_bin = cc.build_source("nb_out", stdout_src, scratch.path());
    let err_bin = cc.build_source("nb_err", stderr_src, scratch.path());
    for close in [false, true] {
        run_full_nonblocking_case(&out_bin, false, close);
        run_full_nonblocking_case(&err_bin, true, close);
    }
}

// -- stdout redirected to file flushed before std.fs (RFC-0010 §4.14 #5) ---

fn stdout_redirected_to_file_flushes_before_fs_read(cc: &Compiler) {
    let scratch = Scratch::new("stdout-file-fs");
    let src = r#"
import std.fs;
import std.io;

fn main() -> Result<None, io.IoError> {
    print("A");
    let seen = fs.read_text("out.txt")?;
    eprint(f"seen={repr(seen)}");
    return Ok(None);
}
"#;
    let bin = cc.build_source("file_flush", src, scratch.path());
    let out_file = std::fs::File::create(scratch.join("out.txt")).expect("create out.txt");
    let mut cmd = Command::new(&bin);
    cmd.current_dir(scratch.path())
        .stdout(out_file)
        .stderr(Stdio::piped());
    let child = KillOnDrop::new(cmd.spawn().expect("spawn file_flush"));
    finish(child, LIMIT).assert_is(0, b"", b"seen=\"A\\n\"\n");
}

// -- raw bytes, merged stream, env (RFC-0010 §4.2 #8, §4.6 #3, §7) ---------

/// Text and bytes on both streams, each on a pipe of its own, and both on one.
fn stdout_and_stderr_keep_the_order_of_the_writes(cc: &Compiler) {
    let scratch = Scratch::new("merged-streams");
    let src = r#"
import std.io;

fn main() {
    io.write(b"a\x00\xff");
    print("B");
    eprint("E1");
    io.write("C");
    io.write_err(b"\xfeE2\n");
    print("D");
}
"#;
    let bin = cc.build_source("interleave", src, scratch.path());
    run_raw(&mut Command::new(&bin), b"", LIMIT).assert_is(0, b"a\x00\xffB\nCD\n", b"E1\n\xfeE2\n");

    let (mut reader, writer) = std::io::pipe().expect("pipe");
    let mut cmd = Command::new(&bin);
    cmd.stdout(writer.try_clone().expect("clone the write end"))
        .stderr(writer);
    let mut child = KillOnDrop::new(cmd.spawn().expect("spawn interleave"));
    drop(cmd);
    let status = child.wait_within(LIMIT);
    assert!(status.success(), "{status}");
    let mut merged = Vec::new();
    reader.read_to_end(&mut merged).expect("read merged");
    assert_eq!(merged, b"a\x00\xffB\nE1\nC\xfeE2\nD\n");
}

/// `env.get` of an empty value, a BOM, no variable, and every kind of malformed
/// UTF-8 sequence: lone continuation, overlong, truncated, surrogate,
/// >U+10FFFF, invalid lead byte.
fn env_get_replaces_malformed_utf8(cc: &Compiler) {
    let scratch = Scratch::new("env-get");
    let src = r#"
import std.env;

fn main() {
    print(repr(env.get("EMPTY")));
    print(repr(env.get("BOM")));
    print(env.get("UNSET"));
    print(repr(env.get("BAD_LEAD")));
    print(repr(env.get("BAD_CONT")));
    print(repr(env.get("BAD_OVERLONG")));
    print(repr(env.get("BAD_TRUNC")));
    print(repr(env.get("BAD_SURR")));
    print(repr(env.get("BAD_HIGH")));
}
"#;
    let bin = cc.build_source("env_get", src, scratch.path());
    let mut cmd = Command::new(&bin);
    cmd.env_remove("UNSET")
        .env("EMPTY", "")
        .env("BOM", OsStr::from_bytes(b"\xef\xbb\xbfhi"))
        .env("BAD_LEAD", OsStr::from_bytes(b"a\xffb"))
        .env("BAD_CONT", OsStr::from_bytes(b"a\x80b"))
        .env("BAD_OVERLONG", OsStr::from_bytes(b"a\xc0\xafb"))
        .env("BAD_TRUNC", OsStr::from_bytes(b"a\xe2\x82b"))
        .env("BAD_SURR", OsStr::from_bytes(b"a\xed\xa0\x80b"))
        .env("BAD_HIGH", OsStr::from_bytes(b"a\xf4\x90\x80\x80b"));
    let expected = "\"\"\n\"\u{FEFF}hi\"\nNone\n\"a\u{FFFD}b\"\n\"a\u{FFFD}b\"\n\"a\u{FFFD}\u{FFFD}b\"\n\"a\u{FFFD}b\"\n\"a\u{FFFD}\u{FFFD}\u{FFFD}b\"\n\"a\u{FFFD}\u{FFFD}\u{FFFD}\u{FFFD}b\"\n";
    run_raw(&mut cmd, b"", LIMIT).assert_is(0, expected.as_bytes(), b"");
}
