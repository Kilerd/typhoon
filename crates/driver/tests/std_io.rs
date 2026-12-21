//! End-to-end standard library I/O tests covering behaviors outside the golden
//! corpus (RFC-0006 §4.12 #6–#7, §4.17):
//!
//! * Node.js loader smoke test comparing raw stdout/stderr bytes and exit codes
//!   against the native binary (arguments, piped stdin, fixtures, leading BOM,
//!   a line longer than the 8 KiB wasm output buffer, and `not found` /
//!   `is a directory` error lines); a character split across two
//!   `host_write` calls is tested in `host_imports.rs`;
//! * prompt-and-reply pipe test (native and Node.js) with a timeout proving
//!   that stdout flushes before stdin refills (§4.3 #7);
//! * standard input on a pipe in non-blocking mode, which waits for input on
//!   both backends instead of failing with `EAGAIN` (§4.3 #2, #6), and
//!   standard output on a full one, which waits to drain instead of dropping
//!   output or the prompt (§4.3 #7, §4.11);
//! * `permission denied` with a runtime-created `0o000` file (skipped as root),
//!   and `other error` for a link that loops, alike on every backend;
//! * non-UTF-8 command-line arguments replaced with U+FFFD natively, under
//!   wasmtime and under Node.js (§4.2 #3);
//! * host without file-system support returning `not supported on this host`.

mod common;

use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use typhoon_driver::{BuildOptions, compile_source, wasm};

use common::wasm::{WasmInput, is_available as wasm_is_available, run_wasm_with_io};
use common::{Scratch, require_or_detect_node};

/// Raw stdout/stderr bytes and exit code of one subprocess run.
struct RawRun {
    status: i32,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

/// Runs `program` in `cwd` with `args`, piping `stdin_bytes` to it from a
/// separate thread, and keeps its output as raw bytes.
fn run_raw(program: &Path, args: &[&OsStr], stdin_bytes: &[u8], cwd: &Path) -> RawRun {
    let mut child = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("spawn {}: {e}", program.display()));
    let input = child.stdin.take();
    let out = std::thread::scope(|scope| {
        scope.spawn(move || {
            if let Some(mut input) = input {
                let _ = input.write_all(stdin_bytes);
            }
        });
        child.wait_with_output()
    })
    .expect("wait for the child");
    RawRun {
        status: out.status.code().unwrap_or(-1),
        stdout: out.stdout,
        stderr: out.stderr,
    }
}

/// Compiles `src` to both a native binary and a wasm package, runs both with
/// identical args, stdin, and cwd, and asserts byte-identical stdout, stderr,
/// and exit code.
fn assert_native_matches_node(
    name: &str,
    src: &str,
    args: &[&OsStr],
    stdin_bytes: &[u8],
    cwd: &Path,
) -> RawRun {
    common::ensure_runtime_lib();
    let scratch = Scratch::new(&format!("node-{name}"));
    let native = compile_source(
        &format!("{name}.ty"),
        src,
        &BuildOptions {
            output: Some(scratch.join(name)),
            ..BuildOptions::default()
        },
    )
    .expect("native compiles");
    let wasm_bytes = wasm::compile_to_wasm(&format!("{name}.ty"), src).expect("wasm compiles");
    let pkg = wasm::write_package(name, &wasm_bytes, &scratch.join("pkg")).expect("write package");

    let nat = run_raw(native.binary(), args, stdin_bytes, cwd);
    let mut node_args = Vec::with_capacity(args.len() + 1);
    node_args.push(pkg.loader.as_os_str());
    node_args.extend_from_slice(args);
    let node = run_raw(Path::new("node"), &node_args, stdin_bytes, cwd);

    assert_eq!(
        nat.status,
        node.status,
        "{name}: exit code mismatch (native={}, node={})\nnative stderr: {:?}\nnode stderr: {:?}",
        nat.status,
        node.status,
        String::from_utf8_lossy(&nat.stderr),
        String::from_utf8_lossy(&node.stderr),
    );
    assert_eq!(
        nat.stdout, node.stdout,
        "{name}: raw stdout bytes differ between native and node"
    );
    assert_eq!(
        nat.stderr, node.stderr,
        "{name}: raw stderr bytes differ between native and node"
    );
    nat
}

#[test]
fn node_loader_matches_native_raw_bytes() {
    if !wasm_is_available() || !require_or_detect_node() {
        return;
    }

    let fixtures = Scratch::new("node-fixtures");
    std::fs::write(fixtures.join("bom.txt"), b"\xef\xbb\xbfhello bom\n").expect("write bom.txt");
    std::fs::write(fixtures.join("note.txt"), "台风 note\n").expect("write note.txt");

    // 1. Leading U+FEFF BOM printed first + args + stdin + fixture file.
    let bom_src = "\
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
    let bom_out = assert_native_matches_node(
        "bom_io",
        bom_src,
        &["first arg", "", "台风"].map(OsStr::new),
        b"piped line\r\n",
        fixtures.path(),
    );
    assert!(
        bom_out.stdout.starts_with(b"\xef\xbb\xbfhello bom\n"),
        "leading BOM must be preserved verbatim: {:?}",
        &bom_out.stdout[..bom_out.stdout.len().min(32)]
    );

    // 2. A line longer than the wasm runtime's 8 KiB output buffer, with
    // multi-byte characters past byte 8192. One `print` hands the buffer the
    // whole line, so it reaches the host in one write; `host_imports.rs` splits
    // a character across two writes.
    let boundary_src = "\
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
    let boundary_out =
        assert_native_matches_node("utf8_8k", boundary_src, &[], b"", fixtures.path());
    assert_eq!(boundary_out.stdout.len(), 8190 + "台风café\n".len());

    // 3. `not found` error line and exit code 1.
    let not_found_src = "\
import std.fs;
import std.io;

fn main() -> Result<None, io.IoError> {
    let _ = fs.read_text(\"does_not_exist.txt\")?;
    return Ok(None);
}
";
    let nf = assert_native_matches_node("not_found", not_found_src, &[], b"", fixtures.path());
    assert_eq!(nf.status, 1);
    assert_eq!(
        nf.stderr,
        b"error: IoError(\"read does_not_exist.txt: not found\")\n"
    );

    // 4. `is a directory` error line and exit code 1.
    let is_dir_src = "\
import std.fs;
import std.io;

fn main() -> Result<None, io.IoError> {
    let _ = fs.read_text(\".\")?;
    return Ok(None);
}
";
    let dir = assert_native_matches_node("is_dir", is_dir_src, &[], b"", fixtures.path());
    assert_eq!(dir.status, 1);
    assert_eq!(dir.stderr, b"error: IoError(\"read .: is a directory\")\n");
}

/// Drives a prompt-and-reply child over pipes: the parent waits to read the
/// prompt line BEFORE writing the answer, with a timeout so a missing flush
/// fails instead of deadlocking (RFC-0006 §4.3 #7, §4.17).
fn verify_prompt_flush_pipe(program: &Path, args: &[&str]) {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("spawn {}: {e}", program.display()));

    let mut child_stdin = child.stdin.take().expect("piped stdin");
    let child_stdout = child.stdout.take().expect("piped stdout");

    let (tx, rx) = mpsc::channel();
    let reader_thread = std::thread::spawn(move || {
        let mut reader = BufReader::new(child_stdout);
        let mut prompt = String::new();
        let _ = reader.read_line(&mut prompt);
        let _ = tx.send(prompt);
        let mut rest = String::new();
        let _ = reader.read_to_string(&mut rest);
        rest
    });

    let prompt = match rx.recv_timeout(Duration::from_secs(10)) {
        Ok(line) => line,
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "timed out waiting for prompt from {} — stdout was not flushed before read_line",
                program.display()
            );
        }
    };
    assert_eq!(prompt, "prompt?\n");

    child_stdin.write_all(b"answer42\n").expect("write reply");
    child_stdin.flush().expect("flush reply");
    drop(child_stdin);

    let rest = reader_thread.join().expect("reader thread");
    let status = child.wait().expect("wait child");
    assert!(status.success(), "child exited with {status}");
    assert_eq!(rest, "got: answer42\n");
}

#[test]
fn prompt_flushes_before_read_line_on_pipe_native_and_node() {
    common::ensure_runtime_lib();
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
    let native = compile_source(
        "prompt.ty",
        src,
        &BuildOptions {
            output: Some(scratch.join("prompt")),
            ..BuildOptions::default()
        },
    )
    .expect("native compiles");
    verify_prompt_flush_pipe(native.binary(), &[]);

    if wasm_is_available() && require_or_detect_node() {
        let wasm_bytes = wasm::compile_to_wasm("prompt.ty", src).expect("wasm compiles");
        let pkg =
            wasm::write_package("prompt", &wasm_bytes, &scratch.join("pkg")).expect("write pkg");
        let loader = pkg.loader.to_string_lossy().into_owned();
        verify_prompt_flush_pipe(Path::new("node"), &[loader.as_str()]);
    }
}

/// Puts the pipe end `fd` in non-blocking mode, as a parent process that
/// shares its own descriptor may leave a program's standard input.
#[cfg(unix)]
fn set_nonblocking(fd: &impl std::os::fd::AsRawFd) {
    unsafe extern "C" {
        fn fcntl(fd: i32, cmd: i32, ...) -> i32;
    }
    const F_GETFL: i32 = 3;
    const F_SETFL: i32 = 4;
    #[cfg(target_os = "linux")]
    const O_NONBLOCK: i32 = 0o4000;
    #[cfg(not(target_os = "linux"))]
    const O_NONBLOCK: i32 = 0x4;
    let fd = fd.as_raw_fd();
    // SAFETY: `fd` is an open descriptor that the caller owns; `F_GETFL`
    // takes no argument and `F_SETFL` one `int`.
    unsafe {
        let flags = fcntl(fd, F_GETFL);
        assert!(flags >= 0, "fcntl(F_GETFL) failed");
        assert!(
            fcntl(fd, F_SETFL, flags | O_NONBLOCK) >= 0,
            "fcntl(F_SETFL) failed"
        );
    }
}

/// Runs `program` with standard input on a pipe in non-blocking mode that
/// stays empty until the program has printed its first line, so its first
/// read finds no data (`EAGAIN`). Fails instead of hanging after 10 s.
#[cfg(unix)]
fn run_on_nonblocking_pipe(program: &Path, args: &[&str]) -> RawRun {
    let (input, mut writer) = std::io::pipe().expect("pipe");
    set_nonblocking(&input);
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::from(input))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("spawn {}: {e}", program.display()));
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
    let fail = |child: &mut std::process::Child, what: &str| -> ! {
        let _ = child.kill();
        let _ = child.wait();
        panic!("{}: {what}", program.display());
    };
    if started_rx.recv_timeout(Duration::from_secs(10)).is_err() {
        fail(&mut child, "timed out waiting for the first line");
    }
    // The program now reads from the empty pipe; a write error means it has
    // already given up, which the output assertions report.
    std::thread::sleep(Duration::from_millis(200));
    let _ = writer.write_all(b"first\n");
    std::thread::sleep(Duration::from_millis(100));
    let _ = writer.write_all(b"second\nthird");
    drop(writer);
    let Ok((stdout, stderr)) = done_rx.recv_timeout(Duration::from_secs(10)) else {
        fail(&mut child, "timed out waiting for the program to finish");
    };
    let status = child.wait().expect("wait for the child");
    RawRun {
        status: status.code().unwrap_or(-1),
        stdout,
        stderr,
    }
}

/// A standard input in non-blocking mode with no data yet makes `read_line`
/// wait for input, not fail, with the same bytes on both backends (RFC-0006
/// §4.3 #2, #6, §4.11).
#[cfg(unix)]
#[test]
fn nonblocking_stdin_waits_for_input_on_both_backends() {
    common::ensure_runtime_lib();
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
    let native = compile_source(
        "wait.ty",
        src,
        &BuildOptions {
            output: Some(scratch.join("wait")),
            ..BuildOptions::default()
        },
    )
    .expect("native compiles");
    let nat = run_on_nonblocking_pipe(native.binary(), &[]);
    assert_eq!(
        (nat.status, String::from_utf8_lossy(&nat.stderr).as_ref()),
        (0, "")
    );
    assert_eq!(
        nat.stdout,
        b"ready\nline: first\nrest: \"second\\nthird\"\n"
    );

    if wasm_is_available() && require_or_detect_node() {
        let wasm_bytes = wasm::compile_to_wasm("wait.ty", src).expect("wasm compiles");
        let pkg =
            wasm::write_package("wait", &wasm_bytes, &scratch.join("pkg")).expect("write pkg");
        let loader = pkg.loader.to_string_lossy().into_owned();
        let node = run_on_nonblocking_pipe(Path::new("node"), &[loader.as_str()]);
        assert_eq!(
            node.status,
            nat.status,
            "{}",
            String::from_utf8_lossy(&node.stderr)
        );
        assert_eq!(
            node.stdout, nat.stdout,
            "raw stdout differs between native and node"
        );
        assert_eq!(
            node.stderr, nat.stderr,
            "raw stderr differs between native and node"
        );
    }
}

/// Writes filler into the pipe end `pipe`, which is in non-blocking mode,
/// until the pipe is full, and returns how many bytes that took.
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

/// Runs `program` with standard output on a pipe in non-blocking mode and
/// makes its writes meet a full pipe (`EAGAIN`) without depending on how
/// fast it starts: the program prints `ready` and waits for a line, and only
/// then does the test fill the pipe and send the line, so the long line the
/// program writes next finds the pipe full. The test then reads past its
/// filler to the long line and the prompt, which must arrive whole before
/// any reply, answers `yes` and reads the rest. Returns the output without
/// the filler; fails instead of hanging after 10 s.
#[cfg(unix)]
fn prompt_on_full_nonblocking_stdout(program: &Path, args: &[&str]) -> RawRun {
    let (reader, output) = std::io::pipe().expect("pipe");
    set_nonblocking(&output);
    let mut filler = output.try_clone().expect("a second write end");
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::from(output))
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("spawn {}: {e}", program.display()));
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
    let fail = |child: &mut std::process::Child, what: &str| -> ! {
        let _ = child.kill();
        let _ = child.wait();
        panic!("{}: {what}", program.display());
    };
    match ready_rx.recv_timeout(Duration::from_secs(10)) {
        Ok(line) if line == b"ready\n" => {}
        Ok(line) => fail(&mut child, &format!("expected `ready`, got {line:?}")),
        Err(_) => fail(&mut child, "timed out waiting for `ready`"),
    }
    // The program waits for its line: fill the pipe, then let it write.
    let filled = fill_pipe(&mut filler);
    drop(filler);
    let _ = input.write_all(b"go\n");
    std::thread::sleep(Duration::from_millis(200));
    let _ = drain_tx.send(filled);
    match prompt_rx.recv_timeout(Duration::from_secs(10)) {
        Ok(true) => {}
        Ok(false) => fail(&mut child, "the prompt line did not follow the long line"),
        Err(_) => fail(&mut child, "timed out waiting for the prompt"),
    }
    // A write error means the program has already given up, which the output
    // assertions report.
    let _ = input.write_all(b"yes\n");
    drop(input);
    let Ok((stdout, stderr)) = done_rx.recv_timeout(Duration::from_secs(10)) else {
        fail(&mut child, "timed out waiting for the program to finish");
    };
    let status = child.wait().expect("wait for the child");
    RawRun {
        status: status.code().unwrap_or(-1),
        stdout,
        stderr,
    }
}

/// Standard output on a full pipe in non-blocking mode loses nothing and
/// still delivers the prompt before the read: writes and flushes wait for
/// the pipe to drain, with the same bytes on both backends (RFC-0006 §4.3
/// #7, §4.11).
#[cfg(unix)]
#[test]
fn full_nonblocking_stdout_waits_on_both_backends() {
    common::ensure_runtime_lib();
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
    let native = compile_source(
        "full.ty",
        src,
        &BuildOptions {
            output: Some(scratch.join("full")),
            ..BuildOptions::default()
        },
    )
    .expect("native compiles");
    let nat = prompt_on_full_nonblocking_stdout(native.binary(), &[]);
    assert_eq!(
        (nat.status, String::from_utf8_lossy(&nat.stderr).as_ref()),
        (0, "")
    );
    assert!(
        nat.stdout == expected,
        "native stdout has {} bytes, expected {}",
        nat.stdout.len(),
        expected.len()
    );

    if wasm_is_available() && require_or_detect_node() {
        let wasm_bytes = wasm::compile_to_wasm("full.ty", src).expect("wasm compiles");
        let pkg =
            wasm::write_package("full", &wasm_bytes, &scratch.join("pkg")).expect("write pkg");
        let loader = pkg.loader.to_string_lossy().into_owned();
        let node = prompt_on_full_nonblocking_stdout(Path::new("node"), &[loader.as_str()]);
        assert_eq!(
            (node.status, node.stderr.as_slice()),
            (nat.status, nat.stderr.as_slice())
        );
        assert!(
            node.stdout == nat.stdout,
            "raw stdout differs between native and node ({} and {} bytes)",
            nat.stdout.len(),
            node.stdout.len()
        );
    }
}

#[cfg(unix)]
fn is_root() -> bool {
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    // SAFETY: `geteuid` is an infallible POSIX query with no preconditions.
    unsafe { geteuid() == 0 }
}

/// Runs `src`, compiled as `name`, in `dir` natively, under wasmtime and
/// under Node.js, and checks that each ends `main` with an error and writes
/// exactly `stderr`.
fn assert_fails_alike(name: &str, src: &str, dir: &Path, stderr: &[u8]) {
    let shown = String::from_utf8_lossy(stderr);
    let native = compile_source(
        &format!("{name}.ty"),
        src,
        &BuildOptions {
            output: Some(dir.join(name)),
            ..BuildOptions::default()
        },
    )
    .expect("native compiles");
    let nat = run_raw(native.binary(), &[], b"", dir);
    assert_eq!(
        (nat.status, nat.stderr.as_slice()),
        (1, stderr),
        "native: {shown}"
    );

    if !wasm_is_available() {
        return;
    }
    let wasm_bytes = wasm::compile_to_wasm(&format!("{name}.ty"), src).expect("wasm compiles");
    let out = run_wasm_with_io(
        &wasm_bytes,
        WasmInput {
            root_dir: Some(dir.to_path_buf()),
            ..WasmInput::default()
        },
    )
    .expect("wasmtime runs");
    assert_eq!(
        (out.status, out.stderr.as_slice()),
        (1, stderr),
        "wasmtime: {shown}"
    );

    if require_or_detect_node() {
        let pkg = wasm::write_package(name, &wasm_bytes, &dir.join("pkg")).expect("write pkg");
        let node = run_raw(Path::new("node"), &[pkg.loader.as_os_str()], b"", dir);
        assert_eq!(
            (node.status, node.stderr.as_slice()),
            (1, stderr),
            "node: {shown}"
        );
    }
}

#[cfg(unix)]
#[test]
fn permission_denied_matches_across_backends() {
    use std::os::unix::fs::PermissionsExt;

    if is_root() {
        return;
    }
    common::ensure_runtime_lib();
    let scratch = Scratch::new("perm-denied");
    let secret = scratch.join("secret.txt");
    std::fs::write(&secret, "top secret").expect("write secret");
    std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o000)).expect("chmod 000");

    // Ensure permissions are restored on drop so temp directory cleanup succeeds.
    struct Restore<'a>(&'a Path);
    impl Drop for Restore<'_> {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(self.0, std::fs::Permissions::from_mode(0o644));
        }
    }
    let _guard = Restore(&secret);

    let src = "\
import std.fs;
import std.io;

fn main() -> Result<None, io.IoError> {
    let _ = fs.read_text(\"secret.txt\")?;
    return Ok(None);
}
";
    assert_fails_alike(
        "perm",
        src,
        scratch.path(),
        b"error: IoError(\"read secret.txt: permission denied\")\n",
    );
}

/// A link that loops inside the directory a program reads from is the
/// program's `other error` on every backend, as `ELOOP` is natively
/// (RFC-0006 §4.5 #4), not a fault of the test.
#[cfg(unix)]
#[test]
fn link_loop_is_other_error_on_every_backend() {
    common::ensure_runtime_lib();
    let scratch = Scratch::new("link-loop");
    std::os::unix::fs::symlink("loop", scratch.join("loop")).expect("create a link loop");
    let src = "\
import std.fs;
import std.io;

fn main() -> Result<None, io.IoError> {
    let _ = fs.read_text(\"loop\")?;
    return Ok(None);
}
";
    assert_fails_alike(
        "link_loop",
        src,
        scratch.path(),
        b"error: IoError(\"read loop: other error\")\n",
    );
}

#[cfg(unix)]
#[test]
fn non_utf8_arguments_are_replaced_with_fffd() {
    use std::os::unix::ffi::OsStrExt;

    common::ensure_runtime_lib();
    let src = "\
import std.env;

fn main() {
    let args = env.args();
    print(len(args), len(args[0]), args[0]);
}
";
    let scratch = Scratch::new("non-utf8-args");
    let native = compile_source(
        "badargs.ty",
        src,
        &BuildOptions {
            output: Some(scratch.join("badargs")),
            ..BuildOptions::default()
        },
    )
    .expect("native compiles");

    let raw_arg = b"caf\xe9";
    let expected = "1 4 caf\u{FFFD}\n".as_bytes();
    let out = run_raw(
        native.binary(),
        &[OsStr::from_bytes(raw_arg)],
        b"",
        scratch.path(),
    );
    assert_eq!((out.status, out.stdout.as_slice()), (0, expected));

    if wasm_is_available() {
        let wasm_bytes = wasm::compile_to_wasm("badargs.ty", src).expect("wasm compiles");
        let wout = run_wasm_with_io(
            &wasm_bytes,
            WasmInput {
                args: vec![raw_arg.to_vec()],
                ..WasmInput::default()
            },
        )
        .expect("wasmtime runs");
        assert_eq!((wout.status, wout.stdout.as_slice()), (0, expected));

        if require_or_detect_node() {
            let pkg = wasm::write_package("badargs", &wasm_bytes, &scratch.join("pkg"))
                .expect("write package");
            let node = run_raw(
                Path::new("node"),
                &[pkg.loader.as_os_str(), OsStr::from_bytes(raw_arg)],
                b"",
                scratch.path(),
            );
            assert_eq!((node.status, node.stdout.as_slice()), (0, expected));
        }
    }
}

#[test]
fn host_without_filesystem_returns_not_supported() {
    if !wasm_is_available() {
        return;
    }
    let src = "\
import std.fs;

fn main() {
    let r = fs.read_text(\"data.txt\");
    if r is Err {
        print(r.message());
    }
}
";
    let wasm_bytes = wasm::compile_to_wasm("nofs.ty", src).expect("wasm compiles");
    // `root_dir: None` mirrors the playground host (RFC-0006 §4.10 #3).
    let out = run_wasm_with_io(&wasm_bytes, WasmInput::default()).expect("wasmtime runs");
    assert_eq!(out.status, 0);
    assert_eq!(out.stdout, b"read data.txt: not supported on this host\n");
}

#[test]
fn node_loader_read_bytes_matches_native_raw_bytes() {
    if !wasm_is_available() || !require_or_detect_node() {
        return;
    }
    let fixtures = Scratch::new("node-bytes-fixtures");
    // Contains 0x00, 0xFF, and an incomplete 3-byte UTF-8 sequence (\xe2\x82).
    let raw = b"\x00AB\xff\xe2\x82\x00\xfe";
    std::fs::write(fixtures.join("bin.dat"), raw).expect("write bin.dat");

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
    let out = assert_native_matches_node("read_bytes", src, &[], b"", fixtures.path());
    assert_eq!(out.status, 0);
    assert!(
        out.stdout
            .starts_with(b"8\nb\"\\x00AB\\xff\\xe2\\x82\\x00\\xfe\"\n"),
        "unexpected stdout: {:?}",
        String::from_utf8_lossy(&out.stdout)
    );
}

#[test]
fn node_loader_without_read_file_handles_nul_and_not_supported() {
    if !wasm_is_available() || !require_or_detect_node() {
        return;
    }
    let src = "\
import std.fs;

fn main() {
    let r1 = fs.read_bytes(\"a\\0b\");
    if r1 is Err {
        print(r1.message());
    }
    let r2 = fs.read_bytes(\"data.bin\");
    if r2 is Err {
        print(r2.message());
    }
}
";
    let scratch = Scratch::new("node-playground-fs");
    let wasm_bytes = wasm::compile_to_wasm("pg_fs.ty", src).expect("wasm compiles");
    let pkg = wasm::write_package("pg_fs", &wasm_bytes, &scratch.join("pkg")).expect("package");

    let driver = r#"
import { readFileSync } from "node:fs";
import { runTyphoon } from "./loader.mjs";

const [runtime, program] = process.argv.slice(2).map((p) => readFileSync(p));
let out = "";
const { exitCode } = await runTyphoon({
  runtime,
  program,
  stdout: (t) => { out += t; },
  stderr: (t) => { out += "ERR:" + t; },
});
process.stdout.write(JSON.stringify({ exitCode, out }));
"#;
    std::fs::write(scratch.join("loader.mjs"), wasm::LOADER_JS).expect("write loader.mjs");
    std::fs::write(scratch.join("driver.mjs"), driver).expect("write driver.mjs");

    let out = Command::new("node")
        .args([
            scratch.join("driver.mjs").as_os_str(),
            pkg.runtime.as_os_str(),
            pkg.program.as_os_str(),
        ])
        .current_dir(scratch.path())
        .output()
        .expect("run node");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let expected = concat!(
        r#"{"exitCode":0,"out":"read a\u0000b: not found\n"#,
        r#"read data.bin: not supported on this host\n"}"#
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected,
        "unexpected loader output"
    );
}
