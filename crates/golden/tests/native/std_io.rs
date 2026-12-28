//! Tests of standard input, output and files that need more than a case of the
//! corpus (RFC-0006 §4.12 #6–#7, §4.17):
//!
//! * raw bytes of arguments, piped stdin and files (a leading BOM, bytes that
//!   are not UTF-8), a line longer than 8 KiB, and the lines of I/O errors;
//! * a prompt that arrives before the program reads the reply (§4.3 #7);
//! * standard input on a pipe in non-blocking mode, which waits for input
//!   instead of failing with `EAGAIN` (§4.3 #2, #6), and standard output on a
//!   full one, which waits to drain instead of dropping output or the prompt
//!   (§4.3 #7, §4.11);
//! * `permission denied` for a file of mode 000, and `other error` for a link
//!   that loops;
//! * command-line arguments that are not UTF-8, with U+FFFD (§4.2 #3).

use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use crate::compiler::Compiler;
use crate::proc::{
    KillOnDrop, RawRun, fill_pipe, give_away, recv_line, run_raw, set_nonblocking,
    spawn_line_reader, unprivileged,
};
use crate::run::{Test, tests};
use crate::scratch::Scratch;

/// How long a program may take to its next step.
const LIMIT: Duration = Duration::from_secs(10);

/// The tests of this file.
pub(super) fn tests() -> Vec<Test> {
    tests![
        args_stdin_and_files_keep_their_bytes,
        long_line_keeps_the_character_across_8_kib,
        read_bytes_keeps_every_byte,
        prompt_flushes_before_read_line_on_pipe,
        nonblocking_stdin_waits_for_input,
        full_nonblocking_stdout_waits,
        missing_file_and_directory_are_error_lines,
        permission_denied_is_an_error_line,
        link_loop_is_other_error,
        non_utf8_arguments_are_replaced_with_fffd,
    ]
}

/// Runs `program` in `cwd` with `args` and `input` on stdin.
fn run_in(cwd: &Path, program: &Path, args: &[&OsStr], input: &[u8]) -> RawRun {
    run_raw(
        Command::new(program).args(args).current_dir(cwd),
        input,
        LIMIT,
    )
}

/// A leading BOM is kept, and arguments, piped stdin and files are printed as
/// they are.
fn args_stdin_and_files_keep_their_bytes(cc: &Compiler) {
    let scratch = Scratch::new("io-raw-bytes");
    std::fs::write(scratch.join("bom.txt"), b"\xef\xbb\xbfhello bom\n").expect("write bom.txt");
    std::fs::write(scratch.join("note.txt"), "台风 note\n").expect("write note.txt");
    let src = "\
import std.env;
import std.fs;
import std.io;

fn main() -> Result<None, io.IoError> {
    let bom = fs.read_text(\"bom.txt\")?;
    print(bom);
    print(env.args());
    let line = io.read_line()?;
    print(line);
    print(fs.read_text(\"note.txt\")?);
    return Ok(None);
}
";
    let program = cc.build_source("bom_io", src, scratch.path());
    let args = ["first arg", "", "台风"].map(OsStr::new);
    let out = run_in(scratch.path(), &program, &args, b"piped line\r\n");
    out.assert_is(
        0,
        "\u{feff}hello bom\n\n[\"first arg\", \"\", \"台风\"]\npiped line\n台风 note\n\n"
            .as_bytes(),
        b"",
    );
}

/// `print` writes one line of more than 8 KiB whole, with a character of three
/// bytes across byte 8192.
fn long_line_keeps_the_character_across_8_kib(cc: &Compiler) {
    let src = "\
fn main() {
    let mut pad = \"x\";
    for _ in range(13) {
        pad = pad + pad;
    }
    # 8192 bytes; slice to 8190 so the 3-byte char `台` spans byte 8192.
    let s = pad[:8190] + \"台风café\";
    print(s);
}
";
    let scratch = Scratch::new("io-long-line");
    let program = cc.build_source("utf8_8k", src, scratch.path());
    let out = run_in(scratch.path(), &program, &[], b"");
    out.assert_is(0, format!("{}台风café\n", "x".repeat(8190)).as_bytes(), b"");
}

/// `read_bytes` keeps bytes that are not UTF-8.
fn read_bytes_keeps_every_byte(cc: &Compiler) {
    let scratch = Scratch::new("io-read-bytes");
    // Contains 0x00, 0xFF, and an incomplete 3-byte UTF-8 sequence (\xe2\x82).
    let raw = b"\x00AB\xff\xe2\x82\x00\xfe";
    std::fs::write(scratch.join("bin.dat"), raw).expect("write bin.dat");
    let src = "\
import std.fs;
import std.io;

fn main() -> Result<None, io.IoError> {
    let b = fs.read_bytes(\"bin.dat\")?;
    print(len(b));
    print(b);
    for v in b {
        print(v);
    }
    return Ok(None);
}
";
    let program = cc.build_source("read_bytes", src, scratch.path());
    let out = run_in(scratch.path(), &program, &[], b"");
    out.assert_is(
        0,
        b"8\nb\"\\x00AB\\xff\\xe2\\x82\\x00\\xfe\"\n0\n65\n66\n255\n226\n130\n0\n254\n",
        b"",
    );
}

/// Drives a prompt-and-reply child over pipes: the parent waits to read the
/// prompt line BEFORE writing the answer, with a timeout so a missing flush
/// fails instead of deadlocking (RFC-0006 §4.3 #7, §4.17).
fn prompt_flushes_before_read_line_on_pipe(cc: &Compiler) {
    let src = "\
import std.io;

fn main() -> Result<None, io.IoError> {
    print(\"prompt?\");
    let line = io.read_line()?;
    if line is not None {
        print(f\"got: {line}\");
    }
    return Ok(None);
}
";
    let scratch = Scratch::new("prompt-flush");
    let program = cc.build_source("prompt", src, scratch.path());
    let mut child = KillOnDrop::new(
        Command::new(&program)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("spawn prompt"),
    );
    let mut stdin = child.stdin.take().expect("piped stdin");
    let lines = spawn_line_reader(child.stdout.take().expect("piped stdout"));
    assert_eq!(recv_line(&lines, LIMIT, "the prompt"), "prompt?\n");

    stdin.write_all(b"answer42\n").expect("write the reply");
    drop(stdin);
    assert_eq!(recv_line(&lines, LIMIT, "the answer"), "got: answer42\n");
    let status = child.wait_within(LIMIT);
    assert!(status.success(), "child exited with {status}");
    assert_eq!(lines.iter().count(), 0, "more output than expected");
}

/// Runs `program` with standard input on a pipe in non-blocking mode that
/// stays empty until the program has printed its first line, so its first
/// read finds no data (`EAGAIN`). Fails instead of hanging after 10 s.
fn run_on_nonblocking_pipe(program: &Path) -> RawRun {
    let (input, mut writer) = std::io::pipe().expect("pipe");
    set_nonblocking(&input);
    let mut child = KillOnDrop::new(
        Command::new(program)
            .stdin(Stdio::from(input))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|e| panic!("spawn {}: {e}", program.display())),
    );
    let stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");

    let (started_tx, started_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut out = Vec::new();
        let _ = reader.read_until(b'\n', &mut out);
        let _ = started_tx.send(());
        let _ = reader.read_to_end(&mut out);
        let mut err = Vec::new();
        let _ = stderr.read_to_end(&mut err);
        let _ = done_tx.send((out, err));
    });
    started_rx
        .recv_timeout(LIMIT)
        .expect("timed out waiting for the first line");
    // The program now reads from the empty pipe; a write error means it has
    // already given up, which the output assertions report.
    std::thread::sleep(Duration::from_millis(200));
    let _ = writer.write_all(b"first\n");
    std::thread::sleep(Duration::from_millis(100));
    let _ = writer.write_all(b"second\nthird");
    drop(writer);
    let (stdout, stderr) = done_rx
        .recv_timeout(LIMIT)
        .expect("timed out waiting for the program to finish");
    RawRun {
        status: child.wait_within(LIMIT),
        stdout,
        stderr,
    }
}

/// A standard input in non-blocking mode with no data yet makes `read_line`
/// wait for input, not fail (RFC-0006 §4.3 #2, #6, §4.11).
fn nonblocking_stdin_waits_for_input(cc: &Compiler) {
    let src = "\
import std.io;

fn main() -> Result<None, io.IoError> {
    print(\"ready\");
    let first = io.read_line()?;
    print(f\"line: {first}\");
    let rest = io.read_stdin()?;
    print(f\"rest: {repr(rest)}\");
    return Ok(None);
}
";
    let scratch = Scratch::new("nonblocking-stdin");
    let program = cc.build_source("wait", src, scratch.path());
    let out = run_on_nonblocking_pipe(&program);
    out.assert_is(0, b"ready\nline: first\nrest: \"second\\nthird\"\n", b"");
}

/// Runs `program` with standard output on a pipe in non-blocking mode and
/// makes its writes meet a full pipe (`EAGAIN`) without depending on how
/// fast it starts: the program prints `ready` and waits for a line, and only
/// then does the test fill the pipe and send the line, so the long line the
/// program writes next finds the pipe full. The test then reads past its
/// filler to the long line and the prompt, which must arrive whole before
/// any reply, answers `yes` and reads the rest. Returns the output without
/// the filler; fails instead of hanging after 10 s.
fn prompt_on_full_nonblocking_stdout(program: &Path) -> RawRun {
    let (reader, output) = std::io::pipe().expect("pipe");
    set_nonblocking(&output);
    let mut filler = output.try_clone().expect("a second write end");
    let mut child = KillOnDrop::new(
        Command::new(program)
            .stdin(Stdio::piped())
            .stdout(Stdio::from(output))
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|e| panic!("spawn {}: {e}", program.display())),
    );
    let mut input = child.stdin.take().expect("piped stdin");
    let mut stderr = child.stderr.take().expect("piped stderr");

    let (ready_tx, ready_rx) = mpsc::channel();
    let (drain_tx, drain_rx) = mpsc::channel::<usize>();
    let (prompt_tx, prompt_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(reader);
        let mut out = Vec::new();
        let _ = reader.read_until(b'\n', &mut out);
        let _ = ready_tx.send(out.clone());
        let Ok(filled) = drain_rx.recv() else {
            return;
        };
        let _ = reader.read_exact(&mut vec![0; filled]);
        let _ = reader.read_until(b'\n', &mut out);
        let _ = reader.read_until(b'\n', &mut out);
        let _ = prompt_tx.send(out.ends_with(b"prompt?\n"));
        let _ = reader.read_to_end(&mut out);
        let mut err = Vec::new();
        let _ = stderr.read_to_end(&mut err);
        let _ = done_tx.send((out, err));
    });
    let ready = ready_rx
        .recv_timeout(LIMIT)
        .expect("timed out waiting for `ready`");
    assert_eq!(ready, b"ready\n");
    // The program waits for its line: fill the pipe, then let it write.
    let filled = fill_pipe(&mut filler);
    drop(filler);
    let _ = input.write_all(b"go\n");
    std::thread::sleep(Duration::from_millis(200));
    let _ = drain_tx.send(filled);
    let prompted = prompt_rx
        .recv_timeout(LIMIT)
        .expect("timed out waiting for the prompt");
    assert!(prompted, "the prompt line did not follow the long line");
    // A write error means the program has already given up, which the output
    // assertions report.
    let _ = input.write_all(b"yes\n");
    drop(input);
    let (stdout, stderr) = done_rx
        .recv_timeout(LIMIT)
        .expect("timed out waiting for the program to finish");
    RawRun {
        status: child.wait_within(LIMIT),
        stdout,
        stderr,
    }
}

/// Standard output on a full pipe in non-blocking mode loses nothing and
/// still delivers the prompt before the read: writes and flushes wait for
/// the pipe to drain (RFC-0006 §4.3 #7, §4.11).
fn full_nonblocking_stdout_waits(cc: &Compiler) {
    let src = "\
import std.io;

fn main() -> Result<None, io.IoError> {
    let mut line = \"x\";
    for _ in range(18) {
        line = line + line;
    }
    print(\"ready\");
    if io.read_line()? is None {
        return Ok(None);
    }
    print(line);
    print(\"prompt?\");
    let answer = io.read_line()?;
    print(f\"got: {answer}\");
    return Ok(None);
}
";
    let mut expected = b"ready\n".to_vec();
    expected.extend_from_slice(&[b'x'; 1 << 18]);
    expected.extend_from_slice(b"\nprompt?\ngot: yes\n");
    let scratch = Scratch::new("nonblocking-stdout");
    let program = cc.build_source("full", src, scratch.path());
    let mut out = prompt_on_full_nonblocking_stdout(&program);
    let written = std::mem::take(&mut out.stdout);
    out.assert_is(0, b"", b"");
    assert!(
        written == expected,
        "stdout has {} bytes, expected {}",
        written.len(),
        expected.len()
    );
}

/// Runs a program in `dir` that ends `main` with the error of reading `path`
/// there, and checks that it writes exactly `stderr`.
fn assert_read_fails(cc: &Compiler, dir: &Scratch, path: &str, stderr: &str) {
    let src = format!(
        "\
import std.fs;
import std.io;

fn main() -> Result<None, io.IoError> {{
    let _ = fs.read_text(\"{path}\")?;
    return Ok(None);
}}
"
    );
    let bin = Scratch::new("io-read-fails");
    let program = cc.build_source("read_fails", &src, bin.path());
    let mut cmd = Command::new(&program);
    let out = run_raw(unprivileged(cmd.current_dir(dir.path())), b"", LIMIT);
    out.assert_is(1, b"", stderr.as_bytes());
}

fn missing_file_and_directory_are_error_lines(cc: &Compiler) {
    let scratch = Scratch::new("io-not-a-file");
    for (path, why) in [("does_not_exist.txt", "not found"), (".", "is a directory")] {
        let stderr = format!("error: IoError(\"read {path}: {why}\")\n");
        assert_read_fails(cc, &scratch, path, &stderr);
    }
}

fn permission_denied_is_an_error_line(cc: &Compiler) {
    let scratch = Scratch::new("perm-denied");
    let secret = scratch.join("secret.txt");
    std::fs::write(&secret, "top secret").expect("write secret");
    give_away(&secret);
    std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o000)).expect("chmod 000");
    assert_read_fails(
        cc,
        &scratch,
        "secret.txt",
        "error: IoError(\"read secret.txt: permission denied\")\n",
    );
}

/// A link that loops inside the directory a program reads from is the
/// program's `other error`, as `ELOOP` is (RFC-0006 §4.5 #4).
fn link_loop_is_other_error(cc: &Compiler) {
    let scratch = Scratch::new("link-loop");
    symlink("loop", scratch.join("loop")).expect("create a link loop");
    assert_read_fails(
        cc,
        &scratch,
        "loop",
        "error: IoError(\"read loop: other error\")\n",
    );
}

fn non_utf8_arguments_are_replaced_with_fffd(cc: &Compiler) {
    let src = "\
import std.env;

fn main() {
    let args = env.args();
    print(len(args), len(args[0]), args[0]);
}
";
    let scratch = Scratch::new("non-utf8-args");
    let program = cc.build_source("badargs", src, scratch.path());
    let args = [OsStr::from_bytes(b"caf\xe9")];
    let out = run_in(scratch.path(), &program, &args, b"");
    out.assert_is(0, "1 4 caf\u{FFFD}\n".as_bytes(), b"");
}
