//! End-to-end standard library I/O tests covering behaviors outside the golden
//! corpus (RFC-0006 §4.12 #6–#7, §4.17):
//!
//! * Node.js loader smoke test comparing raw stdout/stderr bytes and exit codes
//!   against the native binary (arguments, piped stdin, fixtures, leading BOM,
//!   a multi-byte UTF-8 character straddling the 8 KiB wasm flush boundary,
//!   and `not found` / `is a directory` error lines);
//! * prompt-and-reply pipe test (native and Node.js) with a timeout proving
//!   that stdout flushes before stdin refills (§4.3 #7);
//! * standard input on a pipe in non-blocking mode, which waits for input on
//!   both backends instead of failing with `EAGAIN` (§4.3 #2, #6);
//! * `permission denied` with a runtime-created `0o000` file (skipped as root);
//! * non-UTF-8 command-line arguments replaced with U+FFFD (§4.2 #3);
//! * host without file-system support returning `not supported on this host`.

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use typhoon_driver::{BuildOptions, compile_source, wasm};

use common::Scratch;
use common::wasm::{WasmInput, is_available as wasm_is_available, run_wasm_with_io};

/// Returns `true` when `node` is installed, or panics when
/// `TYPHOON_REQUIRE_NODE=1` is set and `node` is missing (RFC-0006 §4.12 #6).
fn require_or_detect_node() -> bool {
    let required = std::env::var("TYPHOON_REQUIRE_NODE").ok().as_deref() == Some("1");
    let found = Command::new("node")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !found && required {
        panic!("TYPHOON_REQUIRE_NODE=1 is set, but `node` is not installed or not on PATH");
    }
    found
}

/// Raw stdout/stderr bytes and exit code of one subprocess run.
struct RawRun {
    status: i32,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

/// Runs `program` in `cwd` with `args`, piping `stdin_bytes` to it from a
/// separate thread, and keeps its output as raw bytes.
fn run_raw(program: &Path, args: &[&str], stdin_bytes: &[u8], cwd: &Path) -> RawRun {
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
    args: &[&str],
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
    let loader_str = pkg.loader.to_string_lossy().into_owned();
    let mut node_args = Vec::with_capacity(args.len() + 1);
    node_args.push(loader_str.as_str());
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
import std.env
import std.fs
import std.io

fn main() -> Result<None, io.IoError> {
    let bom = fs.read_text(\"bom.txt\")?
    print(bom)
    print(env.args())
    let line = io.read_line()?
    print(line)
    print(fs.read_text(\"note.txt\")?)
    return Ok(None)
}
";
    let bom_out = assert_native_matches_node(
        "bom_io",
        bom_src,
        &["first arg", "", "台风"],
        b"piped line\r\n",
        fixtures.path(),
    );
    assert!(
        bom_out.stdout.starts_with(b"\xef\xbb\xbfhello bom\n"),
        "leading BOM must be preserved verbatim: {:?}",
        &bom_out.stdout[..bom_out.stdout.len().min(32)]
    );

    // 2. Multi-byte UTF-8 character straddling the wasm runtime's 8 KiB flush boundary.
    let boundary_src = "\
fn main() {
    let mut pad = \"x\"
    for _ in range(13) {
        pad = pad + pad
    }
    # 8192 bytes; slice to 8190 so the 3-byte char `台` straddles byte 8192.
    let s = pad[:8190] + \"台风café\"
    print(s)
}
";
    let boundary_out =
        assert_native_matches_node("utf8_8k", boundary_src, &[], b"", fixtures.path());
    assert_eq!(boundary_out.stdout.len(), 8190 + "台风café\n".len());

    // 3. `not found` error line and exit code 1.
    let not_found_src = "\
import std.fs
import std.io

fn main() -> Result<None, io.IoError> {
    let _ = fs.read_text(\"does_not_exist.txt\")?
    return Ok(None)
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
import std.fs
import std.io

fn main() -> Result<None, io.IoError> {
    let _ = fs.read_text(\".\")?
    return Ok(None)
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
import std.io

fn main() -> Result<None, io.IoError> {
    print(\"prompt?\")
    let line = io.read_line()?
    if line is not None {
        print(f\"got: {line}\")
    }
    return Ok(None)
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
import std.io

fn main() -> Result<None, io.IoError> {
    print(\"ready\")
    let first = io.read_line()?
    print(f\"line: {first}\")
    let rest = io.read_stdin()?
    print(f\"rest: {repr(rest)}\")
    return Ok(None)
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

#[cfg(unix)]
fn is_root() -> bool {
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    // SAFETY: `geteuid` is an infallible POSIX query with no preconditions.
    unsafe { geteuid() == 0 }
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
import std.fs
import std.io

fn main() -> Result<None, io.IoError> {
    let _ = fs.read_text(\"secret.txt\")?
    return Ok(None)
}
";
    let native = compile_source(
        "perm.ty",
        src,
        &BuildOptions {
            output: Some(scratch.join("perm")),
            ..BuildOptions::default()
        },
    )
    .expect("native compiles");
    let nat = run_raw(native.binary(), &[], b"", scratch.path());
    assert_eq!(nat.status, 1);
    assert_eq!(
        nat.stderr,
        b"error: IoError(\"read secret.txt: permission denied\")\n"
    );

    if wasm_is_available() {
        let wasm_bytes = wasm::compile_to_wasm("perm.ty", src).expect("wasm compiles");
        let out = run_wasm_with_io(
            &wasm_bytes,
            WasmInput {
                root_dir: Some(scratch.path().to_path_buf()),
                ..WasmInput::default()
            },
        )
        .expect("wasmtime runs");
        assert_eq!(out.status, 1);
        assert_eq!(
            out.stderr,
            "error: IoError(\"read secret.txt: permission denied\")\n"
        );
        if require_or_detect_node() {
            let pkg =
                wasm::write_package("perm", &wasm_bytes, &scratch.join("pkg")).expect("write pkg");
            let loader_str = pkg.loader.to_string_lossy().into_owned();
            let node = run_raw(
                Path::new("node"),
                &[loader_str.as_str()],
                b"",
                scratch.path(),
            );
            assert_eq!(node.status, 1);
            assert_eq!(
                node.stderr,
                b"error: IoError(\"read secret.txt: permission denied\")\n"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn non_utf8_arguments_are_replaced_with_fffd() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    common::ensure_runtime_lib();
    let src = "\
import std.env

fn main() {
    let args = env.args()
    print(len(args), len(args[0]), args[0])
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
    let out = Command::new(native.binary())
        .arg(OsStr::from_bytes(raw_arg))
        .output()
        .expect("run native");
    assert!(out.status.success());
    let expected = "1 4 caf\u{FFFD}\n".as_bytes();
    assert_eq!(out.stdout, expected);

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
        assert_eq!(wout.status, 0);
        assert_eq!(wout.stdout, "1 4 caf\u{FFFD}\n");
    }
}

#[test]
fn host_without_filesystem_returns_not_supported() {
    if !wasm_is_available() {
        return;
    }
    let src = "\
import std.fs

fn main() {
    let r = fs.read_text(\"data.txt\")
    if r is Err {
        print(r.message())
    }
}
";
    let wasm_bytes = wasm::compile_to_wasm("nofs.ty", src).expect("wasm compiles");
    // `root_dir: None` mirrors the playground host (RFC-0006 §4.10 #3).
    let out = run_wasm_with_io(&wasm_bytes, WasmInput::default()).expect("wasmtime runs");
    assert_eq!(out.status, 0);
    assert_eq!(out.stdout, "read data.txt: not supported on this host\n");
}
