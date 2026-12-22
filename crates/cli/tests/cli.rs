//! Integration tests for the `typhoon` binary.
//!
//! They pin the CLI contract that scripts and CI depend on: the subcommand
//! surface, where diagnostics go, and the exit codes (0 ok, 1 compile/link
//! error, 2 usage error).

#[path = "../../../tests/support/milestones.rs"]
mod milestones;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// The workspace root (`crates/cli/../..`).
fn repo_root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/cli always has two ancestors")
}

/// Runs the `typhoon` binary built by Cargo for this test.
fn typhoon(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_typhoon"))
        .args(args)
        .current_dir(repo_root())
        .output()
        .expect("failed to run the typhoon binary")
}

fn code(out: &Output) -> i32 {
    out.status
        .code()
        .expect("typhoon should not die from a signal")
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// Environment flag passed to re-exec'd helper subprocesses once the parent
/// test binary has ensured `libtyphoon_runtime.a` is built, preventing
/// concurrent `cargo build -p typhoon-runtime` invocations from racing with
/// sibling `typhoon run` link steps.
const RUNTIME_READY_ENV: &str = "TYPHOON_CLI_RUNTIME_READY";

/// Makes sure `libtyphoon_runtime.a` exists before a test links a binary.
///
/// The runtime is a `staticlib`, so no crate can depend on it and Cargo never
/// builds it for us; the driver's harness does the same thing.
fn ensure_runtime_lib() {
    use std::sync::OnceLock;
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        if std::env::var_os("TYPHOON_RUNTIME_LIB").is_some()
            || std::env::var_os(RUNTIME_READY_ENV).is_some()
        {
            return;
        }
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let out = Command::new(cargo)
            .args(["build", "-p", "typhoon-runtime", "--manifest-path"])
            .arg(repo_root().join("Cargo.toml"))
            .output();
        if let Ok(out) = out {
            assert!(
                out.status.success(),
                "`cargo build -p typhoon-runtime` failed:\n{}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    });
}

/// A unique path in the temp directory that no test writes to twice.
fn temp_output(label: &str) -> PathBuf {
    std::env::temp_dir().join(format!("typhoon-cli-{label}-{}", std::process::id()))
}

// -- usage errors (exit 2) ------------------------------------------------

#[test]
fn no_arguments_is_a_usage_error() {
    let out = typhoon(&[]);
    assert_eq!(code(&out), 2);
    assert!(stderr(&out).contains("Usage"), "{}", stderr(&out));
}

#[test]
fn unknown_subcommand_is_a_usage_error() {
    let out = typhoon(&["frobnicate"]);
    assert_eq!(code(&out), 2);
    assert!(stderr(&out).contains("frobnicate"), "{}", stderr(&out));
}

#[test]
fn unknown_flag_is_a_usage_error() {
    let out = typhoon(&["build", "examples/hello.ty", "--not-a-flag"]);
    assert_eq!(code(&out), 2);
}

#[test]
fn optimisation_level_above_three_is_a_usage_error() {
    let out = typhoon(&["build", "examples/hello.ty", "-O", "9"]);
    assert_eq!(code(&out), 2);
    assert!(stderr(&out).contains("0..=3"), "{}", stderr(&out));
}

#[test]
fn missing_input_file_is_a_usage_error() {
    let out = typhoon(&["build", "definitely-not-here.ty"]);
    assert_eq!(code(&out), 2);
    let err = stderr(&out);
    assert!(err.contains("definitely-not-here.ty"), "{err}");
    assert!(err.contains("cannot read"), "{err}");
}

#[test]
fn missing_input_file_is_a_usage_error_for_every_subcommand() {
    for sub in ["build", "run", "emit-ir", "check"] {
        let out = typhoon(&[sub, "definitely-not-here.ty"]);
        assert_eq!(code(&out), 2, "subcommand `{sub}`: {}", stderr(&out));
    }
}

// -- compile errors (exit 1) ----------------------------------------------

/// A program that parses but does not type-check.
const BAD_SOURCE: &str = "tests/fail/undefined_name.ty";

#[test]
fn build_reports_diagnostics_on_stderr() {
    let output = temp_output("build-bad");
    let out = typhoon(&["build", BAD_SOURCE, "-o", output.to_str().unwrap()]);
    assert_eq!(code(&out), 1, "stderr: {}", stderr(&out));
    assert!(
        stderr(&out).contains("cannot find value `total`"),
        "{}",
        stderr(&out)
    );
    assert!(stdout(&out).is_empty(), "diagnostics must not go to stdout");
    assert!(
        !output.exists(),
        "a failed build must not leave an executable"
    );
}

#[test]
fn check_reports_diagnostics_on_stderr() {
    let out = typhoon(&["check", BAD_SOURCE]);
    assert_eq!(code(&out), 1);
    assert!(stderr(&out).contains("cannot find value `total`"));
    assert!(stdout(&out).is_empty());
}

#[test]
fn emit_ir_prints_no_ir_when_compilation_fails() {
    let out = typhoon(&["emit-ir", BAD_SOURCE]);
    assert_eq!(code(&out), 1);
    assert!(stderr(&out).contains("cannot find value `total`"));
    assert!(
        stdout(&out).is_empty(),
        "no IR may be printed when compilation fails"
    );
}

#[test]
fn run_reports_diagnostics_on_stderr() {
    let out = typhoon(&["run", BAD_SOURCE]);
    assert_eq!(code(&out), 1);
    assert!(stderr(&out).contains("cannot find value `total`"));
}

#[test]
fn a_runtime_panic_propagates_its_exit_code() {
    ensure_runtime_lib();
    let out = typhoon(&["run", "tests/run/panic_div_zero.ty"]);
    assert_eq!(code(&out), 101, "stderr: {}", stderr(&out));
    assert!(
        stderr(&out).contains("panic: integer division by zero"),
        "{}",
        stderr(&out)
    );
}

/// The milestone the compiler implements; raise it together with
/// `CURRENT_MILESTONE` in `crates/driver/tests/golden.rs`.
const CURRENT_MILESTONE: &str = "M4";

#[test]
fn every_example_is_accepted_or_names_its_milestone() {
    // Examples at or below the current milestone must check; the ones carrying
    // a later one must be rejected with a diagnostic that names it, never with
    // a crash or a silent success.
    let current = milestones::rank(CURRENT_MILESTONE)
        .unwrap_or_else(|err| panic!("invalid CURRENT_MILESTONE `{CURRENT_MILESTONE}`: {err}"));
    let examples = std::fs::read_dir(repo_root().join("examples")).unwrap();
    let mut checked = 0;
    for entry in examples.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|e| e != "ty") {
            continue;
        }
        let source = std::fs::read_to_string(&path).unwrap();
        let milestone = milestones::parse_source_milestone(&source)
            .unwrap_or_else(|err| panic!("{}: {err}", path.display()))
            .unwrap_or_else(|| panic!("{} has no `# milestone:` line", path.display()));
        let rel = format!("examples/{}", path.file_name().unwrap().to_string_lossy());
        let out = typhoon(&["check", &rel]);
        if milestone <= current {
            assert_eq!(code(&out), 0, "{rel} must check:\n{}", stderr(&out));
        } else if code(&out) == 0 {
            // A later milestone's feature that has already landed; the golden
            // suite enforces its output once the milestone is raised (or
            // under `TYPHOON_MILESTONE`).
        } else {
            assert_eq!(code(&out), 1, "{rel} must be rejected");
            assert!(
                stderr(&out).contains("not supported yet"),
                "{rel} must say what is missing:\n{}",
                stderr(&out)
            );
        }
        checked += 1;
    }
    assert!(
        checked >= 11,
        "expected at least 11 examples, found {checked}"
    );
}

// -- success paths (exit 0) -----------------------------------------------

#[test]
fn help_exits_zero_and_lists_every_subcommand() {
    let out = typhoon(&["--help"]);
    assert_eq!(code(&out), 0);
    let text = stdout(&out);
    for sub in ["build", "run", "emit-ir", "check"] {
        assert!(text.contains(sub), "`{sub}` missing from --help:\n{text}");
    }
}

#[test]
fn build_help_documents_every_flag() {
    let out = typhoon(&["build", "--help"]);
    assert_eq!(code(&out), 0);
    let text = stdout(&out);
    for flag in ["--output", "--emit-ir", "--keep-temps", "-O"] {
        assert!(
            text.contains(flag),
            "`{flag}` missing from `build --help`:\n{text}"
        );
    }
}

#[test]
fn build_run_and_emit_ir_work_end_to_end() {
    ensure_runtime_lib();
    let output = temp_output("build-hello");
    let _ = std::fs::remove_file(&output);
    let out = typhoon(&[
        "build",
        "examples/hello.ty",
        "-o",
        output.to_str().unwrap(),
        "--emit-ir",
    ]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    assert!(output.is_file(), "the executable was not produced");
    let ir = output.with_extension("ll");
    assert!(ir.is_file(), "--emit-ir must write the module next to it");
    assert!(
        std::fs::read_to_string(&ir)
            .unwrap()
            .contains("@ty_user_main")
    );

    let ran = Command::new(&output).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&ran.stdout), "Hello, Typhoon!\n");

    let out = typhoon(&["run", "examples/hello.ty"]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    assert_eq!(stdout(&out), "Hello, Typhoon!\n");

    let out = typhoon(&["emit-ir", "examples/hello.ty"]);
    assert_eq!(code(&out), 0);
    assert!(
        stdout(&out).contains("define i32 @main()"),
        "{}",
        stdout(&out)
    );

    let out = typhoon(&["check", "examples/hello.ty"]);
    assert_eq!(code(&out), 0);
    assert!(stdout(&out).is_empty(), "check prints nothing on success");

    let _ = std::fs::remove_file(&output);
    let _ = std::fs::remove_file(&ir);
}

#[test]
fn version_exits_zero() {
    let out = typhoon(&["--version"]);
    assert_eq!(code(&out), 0);
    assert!(stdout(&out).contains(env!("CARGO_PKG_VERSION")));
}

// -- programs of several modules (RFC-0005) --------------------------------

/// Writes `files` below a fresh temporary directory, returning it.
fn temp_program(label: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = temp_output(label);
    let _ = std::fs::remove_dir_all(&root);
    for (path, text) in files {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().expect("a file has a parent")).unwrap();
        std::fs::write(path, text).unwrap();
    }
    root
}

#[test]
fn every_subcommand_loads_the_modules_beside_the_entry_file() {
    ensure_runtime_lib();
    let root = temp_program(
        "modules",
        &[
            (
                "main.ty",
                "import stats;\n\nfn main() {\n    print(stats.average(2.0, 5.0));\n}\n",
            ),
            (
                "stats.ty",
                "pub fn average(a: float, b: float) -> float { return (a + b) / 2.0; }\n\n\
                 fn main() { print(average(1.0, 2.0)); }\n",
            ),
        ],
    );
    let main = root.join("main.ty");
    let main = main.to_str().expect("a UTF-8 temp path");
    let out = typhoon(&["run", main]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    assert_eq!(stdout(&out), "3.5\n");
    // Any module can be the entry file; its own `main` then runs.
    let stats = root.join("stats.ty");
    let out = typhoon(&["run", stats.to_str().expect("a UTF-8 temp path")]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    assert_eq!(stdout(&out), "1.5\n");
    let out = typhoon(&["emit-ir", main]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    assert!(
        stdout(&out).contains("@ty_user_stats$average"),
        "{}",
        stdout(&out)
    );
    let out = typhoon(&["check", main]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_memory_limit_ends_before_the_executable_is_linked() {
    ensure_runtime_lib();
    // 24 MiB of C data in a program that compiles in a few MiB: the
    // dependency check reads the whole executable back, past a limit of
    // 8 MiB that the compilation itself fits in (DESIGN §6.4).
    let root = temp_program(
        "memory-link",
        &[
            (
                "big.c",
                "const char blob[24 << 20] = {1};\n\
                 long byte_at(long i) { return blob[i]; }\n",
            ),
            (
                "main.ty",
                "@link(\"big.c\")\n\
                 extern big {\n    fn byte_at(i: int) -> int;\n}\n\n\
                 fn main() {\n    print(big.byte_at(0));\n}\n",
            ),
        ],
    );
    let main = root.join("main.ty");
    let executable = root.join("main");
    let limited = |args: &[&Path]| {
        Command::new(env!("CARGO_BIN_EXE_typhoon"))
            .args(args)
            .env("TYPHOON_MEMORY_LIMIT", "8")
            .output()
            .expect("failed to run the typhoon binary")
    };

    let out = limited(&[
        Path::new("build"),
        main.as_path(),
        Path::new("-o"),
        executable.as_path(),
    ]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    let size = std::fs::metadata(&executable)
        .expect("the executable")
        .len();
    assert!(size > 24 << 20, "a {size}-byte executable");
    let ran = Command::new(&executable).output().expect("run it");
    assert_eq!(String::from_utf8_lossy(&ran.stdout), "1\n");

    let out = limited(&[Path::new("run"), main.as_path()]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    assert_eq!(stdout(&out), "1\n");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn hello_under_a_tiny_memory_limit_works_or_leaves_nothing() {
    ensure_runtime_lib();
    // Whatever the limit, `build` and `run` either work, or stop with the
    // limit's error having written nothing and left no scratch directory
    // (DESIGN §6.4). The executable that linking reads back is several MiB,
    // more than the smallest of these limits.
    let hello = repo_root().join("examples/hello.ty");
    for mib in ["1", "2", "4", "6"] {
        let root = temp_output(&format!("memory-hello-{mib}"));
        let tmp = root.join("tmp");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&tmp).expect("create the temp directory");
        let executable = root.join("hello");
        let limited = |args: &[&Path]| {
            Command::new(env!("CARGO_BIN_EXE_typhoon"))
                .args(args)
                .env("TYPHOON_MEMORY_LIMIT", mib)
                .env("TMPDIR", &tmp)
                .output()
                .expect("failed to run the typhoon binary")
        };
        let over = format!(
            "error: compiling this program would take more than {mib} MiB of memory\n\
             help: set TYPHOON_MEMORY_LIMIT to a larger number of MiB, or to `off`, to allow more\n"
        );

        let out = limited(&[
            Path::new("build"),
            hello.as_path(),
            Path::new("-o"),
            executable.as_path(),
        ]);
        if code(&out) == 0 {
            let ran = Command::new(&executable).output().expect("run it");
            assert_eq!(String::from_utf8_lossy(&ran.stdout), "Hello, Typhoon!\n");
        } else {
            assert_eq!((code(&out), stderr(&out)), (1, over.clone()), "{mib} MiB");
            assert!(!executable.exists(), "{mib} MiB: an executable was left");
        }

        let out = limited(&[Path::new("run"), hello.as_path()]);
        if code(&out) == 0 {
            assert_eq!(stdout(&out), "Hello, Typhoon!\n");
        } else {
            assert_eq!((code(&out), stderr(&out)), (1, over), "{mib} MiB");
            assert_eq!(stdout(&out), "");
        }
        let left = std::fs::read_dir(&tmp).expect("read tmp").count();
        assert_eq!(left, 0, "{mib} MiB: a scratch directory was left");
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[test]
fn a_missing_module_is_a_compile_error() {
    let root = temp_program(
        "missing-module",
        &[("main.ty", "import nope;\n\nfn main() {}\n")],
    );
    let out = typhoon(&[
        "check",
        root.join("main.ty").to_str().expect("a UTF-8 temp path"),
    ]);
    assert_eq!(code(&out), 1);
    assert!(
        stderr(&out).contains("cannot find module `nope`"),
        "{}",
        stderr(&out)
    );
    let _ = std::fs::remove_dir_all(&root);
}

// -- standard library input (RFC-0006) --------------------------------------

#[test]
fn run_forwards_arguments_and_standard_input_to_the_program() {
    use std::io::Write;
    use std::process::Stdio;

    ensure_runtime_lib();
    let root = temp_program(
        "std-input",
        &[(
            "main.ty",
            "import std.env;\nimport std.io;\n\n\
             fn main() -> Result<None, io.IoError> {\n    \
             print(env.args());\n    print(io.read_stdin()?);\n    return Ok(None);\n}\n",
        )],
    );
    let main = root.join("main.ty");
    let main = main.to_str().expect("a UTF-8 temp path");
    let mut child = Command::new(env!("CARGO_BIN_EXE_typhoon"))
        .args(["run", main, "--", "a", "b c"])
        .current_dir(repo_root())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to run the typhoon binary");
    let mut input = child.stdin.take().expect("a piped stdin");
    input.write_all(b"piped\n").unwrap();
    drop(input);
    let out = child.wait_with_output().unwrap();
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    assert_eq!(stdout(&out), "[\"a\", \"b c\"]\npiped\n\n");
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn run_forwards_arguments_that_are_not_utf8() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    ensure_runtime_lib();
    let root = temp_program(
        "std-raw-args",
        &[(
            "main.ty",
            "import std.env;\n\nfn main() {\n    let args = env.args();\n    \
             print(len(args), len(args[0]), args[0]);\n}\n",
        )],
    );
    let out = Command::new(env!("CARGO_BIN_EXE_typhoon"))
        .arg("run")
        .arg(root.join("main.ty"))
        .arg("--")
        .arg(OsStr::from_bytes(b"caf\xe9"))
        .current_dir(repo_root())
        .output()
        .expect("failed to run the typhoon binary");
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    assert_eq!(out.stdout, "1 4 caf\u{FFFD}\n".as_bytes());
    let _ = std::fs::remove_dir_all(&root);
}

// -- process.exit and signal handling in `typhoon run` (RFC-0010 §4.3, §4.5 #8)

#[test]
fn run_propagates_process_exit_status() {
    ensure_runtime_lib();
    let root = temp_program(
        "process-exit",
        &[(
            "main.ty",
            "import std.process;\n\nfn main() {\n    print(\"bye\");\n    process.exit(3);\n}\n",
        )],
    );
    let out = Command::new(env!("CARGO_BIN_EXE_typhoon"))
        .arg("run")
        .arg(root.join("main.ty"))
        .current_dir(repo_root())
        .output()
        .expect("failed to run the typhoon binary");
    assert_eq!(code(&out), 3, "{}", stderr(&out));
    assert_eq!(stdout(&out), "bye\n");
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(unix)]
fn run_typhoon_in_own_pgrp(main_path: &Path, block_sigint_in_runner: bool) -> std::process::Child {
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_typhoon"));
    cmd.arg("run")
        .arg(main_path)
        .current_dir(repo_root())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: `pre_exec` calls only async-signal-safe POSIX functions
    // (`setpgid`, `sigemptyset`, `sigaction`, `sigaddset`, `pthread_sigmask`).
    unsafe {
        cmd.pre_exec(move || {
            if libc::setpgid(0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            // Reset `SIGINT` to `SIG_DFL` so running tests in a background
            // shell or under `nohup` (where `SIGINT` is inherited as `SIG_IGN`)
            // does not cause `typhoon run` to leave `SIGINT` ignored.
            let mut dfl: libc::sigaction = std::mem::zeroed();
            dfl.sa_sigaction = libc::SIG_DFL;
            libc::sigemptyset(&mut dfl.sa_mask);
            dfl.sa_flags = 0;
            if libc::sigaction(libc::SIGINT, &dfl, std::ptr::null_mut()) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if block_sigint_in_runner {
                let mut set: libc::sigset_t = std::mem::zeroed();
                libc::sigemptyset(&mut set);
                libc::sigaddset(&mut set, libc::SIGINT);
                let rc = libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
                if rc != 0 {
                    return Err(std::io::Error::from_raw_os_error(rc));
                }
            }
            Ok(())
        });
    }
    cmd.spawn().expect("spawn typhoon run")
}

#[cfg(unix)]
struct ChildLineReader {
    rx: std::sync::mpsc::Receiver<std::io::Result<String>>,
}

#[cfg(unix)]
impl ChildLineReader {
    fn spawn(stdout: std::process::ChildStdout, max_lines: usize) -> Self {
        use std::io::{BufRead, BufReader};
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            for _ in 0..max_lines {
                let mut line = String::new();
                let res = reader.read_line(&mut line).map(|_| line);
                if tx.send(res).is_err() {
                    break;
                }
            }
        });
        Self { rx }
    }

    fn expect_line(
        &self,
        expected: &str,
        timeout: std::time::Duration,
        guard: &mut KillPgrpOnDrop,
    ) {
        match self.rx.recv_timeout(timeout) {
            Ok(Ok(line)) if line == expected => {}
            Ok(Ok(line)) => panic!(
                "expected child line {expected:?}, got {line:?} ({})",
                guard.diagnose()
            ),
            Ok(Err(err)) => panic!(
                "failed reading child line {expected:?}: {err} ({})",
                guard.diagnose()
            ),
            Err(err) => panic!(
                "timed out waiting for child line {expected:?}: {err} ({})",
                guard.diagnose()
            ),
        }
    }
}

#[cfg(unix)]
fn wait_for_ready_line(guard: &mut KillPgrpOnDrop) {
    let stdout = guard.child.stdout.take().expect("piped stdout");
    let lines = ChildLineReader::spawn(stdout, 1);
    lines.expect_line("ready\n", std::time::Duration::from_secs(30), guard);
}

/// Kills the child's entire process group and reaps the child if a test
/// assertion or handshake timeout unwinds early (RFC-0010 §4.20 #2).
#[cfg(unix)]
struct KillPgrpOnDrop {
    child: std::process::Child,
    reaped: bool,
}

#[cfg(unix)]
impl KillPgrpOnDrop {
    /// Collects exit status (if already exited), tears down the process group
    /// so no surviving grandchild holds `stderr` open, and reads `stderr` for
    /// failure diagnostics.
    fn diagnose(&mut self) -> String {
        use std::io::Read;
        let status = match self.child.try_wait() {
            Ok(Some(s)) => {
                self.reaped = true;
                format!("exited with {s}")
            }
            Ok(None) => "still running".to_string(),
            Err(err) => format!("try_wait error: {err}"),
        };
        let pgid = -(self.child.id() as libc::pid_t);
        // SAFETY: `pgid` is the negative PID of the process group created via
        // `setpgid(0, 0)`. Killing the group before reading `stderr` ensures
        // no surviving grandchild can keep the pipe write end open.
        unsafe {
            let _ = libc::kill(pgid, libc::SIGKILL);
        }
        if !self.reaped {
            let _ = self.child.wait();
            self.reaped = true;
        }
        let mut err_buf = String::new();
        if let Some(mut stderr) = self.child.stderr.take() {
            let _ = stderr.read_to_string(&mut err_buf);
        }
        format!("status={status}, stderr={err_buf:?}")
    }
}

#[cfg(unix)]
impl Drop for KillPgrpOnDrop {
    fn drop(&mut self) {
        let pgid = -(self.child.id() as libc::pid_t);
        // SAFETY: `pgid` is the negative PID of the process group created via
        // `setpgid(0, 0)`. Always signal the group even if the direct child was
        // already reaped so no surviving grandchild can linger (`ESRCH` is
        // harmless when the group is already empty).
        unsafe {
            let _ = libc::kill(pgid, libc::SIGKILL);
        }
        if !self.reaped {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[cfg(unix)]
fn check_sigint_to_run_pgrp(block_sigint_in_runner: bool) {
    use std::time::{Duration, Instant};

    ensure_runtime_lib();
    let label = if block_sigint_in_runner {
        "run-sigint-blocked"
    } else {
        "run-sigint"
    };
    let root = temp_program(
        label,
        &[(
            "main.ty",
            "import std.io;\nimport std.time;\n\n\
             fn main() {\n    print(\"ready\");\n    io.flush();\n    \
             let t0 = time.monotonic_ns();\n    \
             while time.monotonic_ns() - t0 < 15000000000 {\n        \
             let _ = time.monotonic_ns();\n    }\n}\n",
        )],
    );
    let mut guard = KillPgrpOnDrop {
        child: run_typhoon_in_own_pgrp(&root.join("main.ty"), block_sigint_in_runner),
        reaped: false,
    };
    wait_for_ready_line(&mut guard);

    let pgid = -(guard.child.id() as libc::pid_t);
    // SAFETY: `pgid` is the negative PID of the process group we created with `setpgid(0, 0)`.
    let rc = unsafe { libc::kill(pgid, libc::SIGINT) };
    assert_eq!(rc, 0, "kill(-pgid, SIGINT) failed");

    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = guard.child.try_wait().expect("try_wait") {
            guard.reaped = true;
            break status;
        }
        if Instant::now() >= deadline {
            panic!("timed out waiting for typhoon run to exit after SIGINT");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(status.code(), Some(128 + libc::SIGINT));
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn run_sigint_to_process_group_exits_130() {
    check_sigint_to_run_pgrp(false);
}

#[cfg(unix)]
#[test]
fn run_sigint_with_blocked_runner_mask_still_exits_130() {
    check_sigint_to_run_pgrp(true);
}

#[cfg(unix)]
#[test]
fn run_sigint_resets_inherited_sig_ign_in_test_helper() {
    use std::os::unix::process::CommandExt;

    const GUARD: &str = "TYPHOON_TEST_CLI_SIGIGN_CHILD";
    if std::env::var_os(GUARD).is_none() {
        ensure_runtime_lib();
        let exe = std::env::current_exe().expect("current cli test binary");
        let mut cmd = Command::new(exe);
        cmd.args([
            "--exact",
            "run_sigint_resets_inherited_sig_ign_in_test_helper",
            "--test-threads=1",
        ])
        .env(GUARD, "1")
        .env(RUNTIME_READY_ENV, "1");
        // SAFETY: `pre_exec` calls only async-signal-safe `sigemptyset` and `sigaction`.
        unsafe {
            cmd.pre_exec(|| {
                let mut ign: libc::sigaction = std::mem::zeroed();
                ign.sa_sigaction = libc::SIG_IGN;
                libc::sigemptyset(&mut ign.sa_mask);
                if libc::sigaction(libc::SIGINT, &ign, std::ptr::null_mut()) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let out = cmd.output().expect("spawn SIG_IGN child test");
        let child_out = stdout(&out);
        assert!(
            out.status.success() && child_out.contains("1 passed"),
            "child failed or did not run under inherited SIG_IGN:\nstdout={child_out}\nstderr={}",
            stderr(&out)
        );
        return;
    }

    // Confirm this child genuinely inherited `SIGINT = SIG_IGN` across `exec`.
    // SAFETY: `cur` is a stack-local `sigaction` struct queried for `SIGINT`.
    unsafe {
        let mut cur: libc::sigaction = std::mem::zeroed();
        assert_eq!(libc::sigaction(libc::SIGINT, std::ptr::null(), &mut cur), 0);
        assert_eq!(cur.sa_sigaction, libc::SIG_IGN);
    }
    check_sigint_to_run_pgrp(false);
    check_sigint_to_run_pgrp(true);
}

#[cfg(unix)]
fn wait_for_exit_within(
    guard: &mut KillPgrpOnDrop,
    timeout: std::time::Duration,
) -> std::process::ExitStatus {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if let Some(status) = guard.child.try_wait().expect("try_wait") {
            guard.reaped = true;
            return status;
        }
        if std::time::Instant::now() >= deadline {
            panic!("timed out waiting for typhoon run to exit");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[cfg(unix)]
#[test]
fn run_sigint_caught_by_program_returns_program_status() {
    ensure_runtime_lib();
    let root = temp_program(
        "run-sigint-catch",
        &[(
            "main.ty",
            "import std.io;\nimport std.process;\nimport std.signal;\n\n\
             fn main() {\n    signal.catch_shutdown();\n    print(\"ready\");\n    io.flush();\n    \
             while not signal.shutdown_requested() {\n    }\n    process.exit(7);\n}\n",
        )],
    );
    let mut guard = KillPgrpOnDrop {
        child: run_typhoon_in_own_pgrp(&root.join("main.ty"), false),
        reaped: false,
    };
    wait_for_ready_line(&mut guard);

    let pgid = -(guard.child.id() as libc::pid_t);
    // SAFETY: `pgid` is the negative PID of the process group created via `setpgid(0, 0)`.
    assert_eq!(unsafe { libc::kill(pgid, libc::SIGINT) }, 0);

    let status = wait_for_exit_within(&mut guard, std::time::Duration::from_secs(15));
    assert_eq!(status.code(), Some(7));
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn run_second_sigint_to_catching_program_exits_130() {
    use std::time::Duration;

    ensure_runtime_lib();
    let root = temp_program(
        "run-sigint-twice",
        &[(
            "main.ty",
            "import std.io;\nimport std.signal;\n\n\
             fn main() {\n    signal.catch_shutdown();\n    print(\"ready\");\n    io.flush();\n    \
             while not signal.shutdown_requested() {\n    }\n    print(\"ack\");\n    io.flush();\n    \
             while True {\n        let _ = signal.shutdown_requested();\n    }\n}\n",
        )],
    );
    let mut guard = KillPgrpOnDrop {
        child: run_typhoon_in_own_pgrp(&root.join("main.ty"), false),
        reaped: false,
    };
    let lines = ChildLineReader::spawn(guard.child.stdout.take().expect("piped stdout"), 2);

    lines.expect_line("ready\n", Duration::from_secs(30), &mut guard);
    let pgid = -(guard.child.id() as libc::pid_t);
    // SAFETY: `pgid` is the negative PID of the process group created via `setpgid(0, 0)`.
    assert_eq!(unsafe { libc::kill(pgid, libc::SIGINT) }, 0);
    lines.expect_line("ack\n", Duration::from_secs(15), &mut guard);
    // SAFETY: `pgid` is still the live process group we created above.
    assert_eq!(unsafe { libc::kill(pgid, libc::SIGINT) }, 0);

    let status = wait_for_exit_within(&mut guard, Duration::from_secs(15));
    assert_eq!(status.code(), Some(128 + libc::SIGINT));
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn run_maps_child_signal_death_to_128_plus_signal() {
    ensure_runtime_lib();
    let pipe_root = temp_program(
        "run-sigpipe",
        &[("main.ty", "fn main() {\n    print(\"hello\");\n}\n")],
    );
    let (reader, writer) = std::io::pipe().expect("pipe");
    drop(reader);
    let out = Command::new(env!("CARGO_BIN_EXE_typhoon"))
        .arg("run")
        .arg(pipe_root.join("main.ty"))
        .current_dir(repo_root())
        .stdout(std::process::Stdio::from(writer))
        .stderr(std::process::Stdio::piped())
        .output()
        .expect("run typhoon with closed stdout");
    assert_eq!(out.status.code(), Some(128 + libc::SIGPIPE));
    assert!(out.stderr.is_empty(), "{}", stderr(&out));
    let _ = std::fs::remove_dir_all(&pipe_root);
}

#[test]
fn build_wasm_reports_formal_diagnostic_on_local_overflow() {
    let mut body = String::new();
    for i in 0..50_005 {
        body.push_str(&format!("    let x{i} = 0;\n"));
    }
    let src = format!("fn huge() {{\n{body}}}\n\nfn main() {{\n    huge();\n}}\n");
    let root = temp_program("wasm-local-overflow", &[("main.ty", &src)]);
    let out_dir = root.join("out-wasm");

    let out = Command::new(env!("CARGO_BIN_EXE_typhoon"))
        .args(["build", "--target", "wasm", "-o"])
        .arg(&out_dir)
        .arg(root.join("main.ty"))
        .current_dir(repo_root())
        .output()
        .expect("run typhoon build --target wasm");

    assert_eq!(out.status.code(), Some(1));
    let err = stderr(&out);
    assert!(!err.contains("internal error"), "got:\n{err}");
    assert!(
        err.contains(
            "function `huge` requires 50005 WebAssembly locals, exceeding the limit of 50000"
        ),
        "got:\n{err}"
    );
    assert!(
        err.contains("help: split this function into smaller helper functions"),
        "got:\n{err}"
    );
    assert!(
        !out_dir.exists(),
        "failed build must not create output directory"
    );
    let _ = std::fs::remove_dir_all(&root);
}
