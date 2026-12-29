//! Tests of the command line that scripts and CI depend on (DESIGN §6.3): the
//! subcommands, which stream a message goes to, and the exit codes (0 for
//! success, 1 for a program that is rejected or cannot be linked, 2 for a wrong
//! command line); how `run` treats the program it starts; the hidden `dump-*`
//! commands; and that a program compiles to the same code every time.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::compiler::{Compiler, RUNTIME_LIB, repo_root};
use crate::milestones;
use crate::proc::{KillOnDrop, RawRun, finish, run_raw, spawn_with_default_signals};
use crate::run::{Test, tests};
use crate::scratch::Scratch;
use crate::streams::{Lines, recv_line, spawn_line_reader, text};

/// How long one command may take, with the program that it runs.
const LIMIT: Duration = Duration::from_secs(60);

/// The setting whose value the compiler checks, although it has no limit.
const MEMORY_LIMIT: &str = "TYPHOON_MEMORY_LIMIT";

/// The tests of this file.
pub(super) fn tests() -> Vec<Test> {
    tests![
        no_arguments_is_a_usage_error,
        unknown_subcommand_is_a_usage_error,
        unknown_flag_is_a_usage_error,
        optimisation_level_above_three_is_a_usage_error,
        missing_input_file_is_a_usage_error,
        missing_input_file_is_a_usage_error_for_every_subcommand,
        build_reports_diagnostics_on_stderr,
        check_reports_diagnostics_on_stderr,
        emit_ir_prints_no_ir_when_compilation_fails,
        run_reports_diagnostics_on_stderr,
        a_runtime_panic_propagates_its_exit_code,
        every_example_is_accepted_or_names_its_milestone,
        help_exits_zero_and_lists_every_subcommand,
        build_help_documents_every_flag,
        build_run_and_emit_ir_work_end_to_end,
        version_exits_zero,
        every_subcommand_loads_the_modules_beside_the_entry_file,
        a_missing_module_is_a_compile_error,
        run_forwards_arguments_and_standard_input_to_the_program,
        run_forwards_arguments_that_are_not_utf8,
        a_non_utf8_compiler_argument_is_a_usage_error,
        a_non_utf8_option_value_is_a_usage_error,
        a_non_utf8_attached_output_value_is_a_usage_error,
        a_non_utf8_positional_after_dash_dash_is_a_usage_error_for_check,
        help_short_circuits_past_a_non_utf8_argument,
        run_propagates_process_exit_status,
        run_sigint_to_process_group_exits_130,
        run_sigint_with_blocked_runner_mask_still_exits_130,
        run_sigint_resets_inherited_sig_ign_in_test_helper,
        run_sigint_caught_by_program_returns_program_status,
        run_second_sigint_to_catching_program_exits_130,
        run_maps_child_signal_death_to_128_plus_signal,
        unusable_memory_limit_is_a_usage_error,
        a_usable_memory_limit_changes_nothing,
        help_describes_the_memory_limit,
        what_clang_prints_is_passed_on,
        dump_subcommands_are_hidden_from_help,
        dump_subcommands_report_usage_error_on_missing_file,
        dump_tokens_succeeds_and_rejects_lex_errors,
        dump_ast_succeeds_and_rejects_parse_errors,
        dump_hir_succeeds_on_multi_module_and_rejects_sema_errors,
        a_match_on_the_work_limit_compiles_to_the_same_code_in_one_process,
        a_match_on_the_work_limit_compiles_to_the_same_code_in_each_process,
    ]
}

/// How a run of the compiler ended, which no signal may end.
struct Ended {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Ended {
    fn of(out: RawRun) -> Ended {
        let stderr = text(out.stderr);
        let Some(code) = out.status.code() else {
            panic!("the compiler ended with {}:\n{stderr}", out.status);
        };
        Ended {
            code,
            stdout: text(out.stdout),
            stderr,
        }
    }

    /// The command failed with `code`, printed nothing on stdout and `message`,
    /// among other things, on stderr.
    fn assert_failed(&self, code: i32, message: &str) {
        assert_eq!(self.code, code, "stderr: {}", self.stderr);
        assert!(self.stderr.contains(message), "{}", self.stderr);
        assert_eq!(self.stdout, "", "a failure is reported on stderr alone");
    }

    /// The command succeeded and printed exactly `stdout`, and nothing on
    /// stderr.
    fn assert_printed(&self, stdout: &str) {
        assert_eq!(self.code, 0, "stderr: {}", self.stderr);
        assert_eq!((&*self.stdout, &*self.stderr), (stdout, ""));
    }

    /// The command succeeded, printed `part`, among other things, on stdout and
    /// nothing on stderr.
    fn assert_printed_part(&self, part: &str) {
        assert_eq!((self.code, &*self.stderr), (0, ""));
        assert!(self.stdout.contains(part), "{}", self.stdout);
    }
}

/// The compiler with `args`, in the root of the repository. It is not to report
/// how long it took on stderr, which these tests compare.
fn command(cc: &Compiler, args: &[&str]) -> Command {
    let mut command = cc.command();
    command.args(args).current_dir(repo_root());
    command.env_remove("TYPHOON_TIMINGS");
    command.env(RUNTIME_LIB, &cc.runtime_lib);
    command
}

/// Runs `command`, one of [`command`], to its end, with nothing on stdin.
fn ended(command: &mut Command) -> Ended {
    Ended::of(run_raw(command, b"", LIMIT))
}

/// Runs the compiler with `args`.
fn typhoon(cc: &Compiler, args: &[&str]) -> Ended {
    ended(&mut command(cc, args))
}

/// `path`, in a temporary directory, as text for the command line.
fn utf8(path: &Path) -> &str {
    path.to_str().expect("a UTF-8 path")
}

/// Writes `files` into a new directory, and returns it with the path of the
/// first one.
fn program(label: &str, files: &[(&str, &str)]) -> (Scratch, PathBuf) {
    let dir = Scratch::new(label);
    for (name, source) in files {
        std::fs::write(dir.join(name), source).expect("write a source file");
    }
    let first = dir.join(files[0].0);
    (dir, first)
}

/// The names in the directory `dir`, sorted.
fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .expect("list the directory")
        .map(|entry| entry.expect("read an entry").file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

// -- usage errors (exit 2) ------------------------------------------------

fn no_arguments_is_a_usage_error(cc: &Compiler) {
    typhoon(cc, &[]).assert_failed(2, "Usage");
}

fn unknown_subcommand_is_a_usage_error(cc: &Compiler) {
    typhoon(cc, &["frobnicate"]).assert_failed(2, "frobnicate");
}

/// Runs `build examples/hello.ty` with `options`, which it refuses with
/// `message` before it writes anything.
fn assert_build_refuses(cc: &Compiler, options: &[&str], message: &str) {
    let dir = Scratch::new("cli-usage");
    let output = dir.join("hello");
    let mut build = command(cc, &["build", "examples/hello.ty", "-o"]);
    ended(build.arg(&output).args(options)).assert_failed(2, message);
    assert!(!output.exists(), "a refused build must not leave a program");
}

fn unknown_flag_is_a_usage_error(cc: &Compiler) {
    assert_build_refuses(cc, &["--not-a-flag"], "--not-a-flag");
}

fn optimisation_level_above_three_is_a_usage_error(cc: &Compiler) {
    assert_build_refuses(cc, &["-O", "9"], "0..=3");
}

fn missing_input_file_is_a_usage_error(cc: &Compiler) {
    let out = typhoon(cc, &["build", "definitely-not-here.ty"]);
    out.assert_failed(2, "definitely-not-here.ty");
    out.assert_failed(2, "cannot read");
}

fn missing_input_file_is_a_usage_error_for_every_subcommand(cc: &Compiler) {
    for name in ["build", "run", "emit-ir", "check"] {
        typhoon(cc, &[name, "definitely-not-here.ty"]).assert_failed(2, "cannot read");
    }
}

// -- compile errors (exit 1) ----------------------------------------------

/// A program that parses but does not type-check, and why.
const BAD_SOURCE: &str = "tests/fail/undefined_name.ty";
const BAD_SOURCE_ERROR: &str = "cannot find value `total`";

fn build_reports_diagnostics_on_stderr(cc: &Compiler) {
    let dir = Scratch::new("cli-build-bad");
    let output = dir.join("bad");
    let build = || {
        let mut build = command(cc, &["build", BAD_SOURCE, "--emit-ir", "-o"]);
        ended(build.arg(&output)).assert_failed(1, BAD_SOURCE_ERROR);
    };
    build();
    assert_eq!(
        names_in(dir.path()),
        [""; 0],
        "a failed build leaves a file"
    );

    // What an earlier build left stays as it was.
    for name in ["bad", "bad.ll"] {
        std::fs::write(dir.join(name), name).expect("write an earlier output");
    }
    build();
    for name in ["bad", "bad.ll"] {
        let left = std::fs::read_to_string(dir.join(name)).expect("read an earlier output");
        assert_eq!(left, name);
    }
}

fn check_reports_diagnostics_on_stderr(cc: &Compiler) {
    typhoon(cc, &["check", BAD_SOURCE]).assert_failed(1, BAD_SOURCE_ERROR);
}

fn emit_ir_prints_no_ir_when_compilation_fails(cc: &Compiler) {
    typhoon(cc, &["emit-ir", BAD_SOURCE]).assert_failed(1, BAD_SOURCE_ERROR);
}

fn run_reports_diagnostics_on_stderr(cc: &Compiler) {
    typhoon(cc, &["run", BAD_SOURCE]).assert_failed(1, BAD_SOURCE_ERROR);
}

fn a_runtime_panic_propagates_its_exit_code(cc: &Compiler) {
    let out = typhoon(cc, &["run", "tests/run/panic_div_zero.ty"]);
    assert_eq!(out.code, 101, "stderr: {}", out.stderr);
    let message = "panic: integer division by zero";
    assert!(out.stderr.contains(message), "{}", out.stderr);
}

/// Examples at or below the current milestone must check; the ones that carry a
/// later one must be rejected with a diagnostic that says what is missing, never
/// with a crash.
fn every_example_is_accepted_or_names_its_milestone(cc: &Compiler) {
    let current = milestones::rank(milestones::CURRENT_MILESTONE).expect("the current milestone");
    let mut checked = 0;
    for name in names_in(&repo_root().join("examples")) {
        if !name.ends_with(".ty") {
            continue;
        }
        let file = format!("examples/{name}");
        let source = std::fs::read_to_string(repo_root().join(&file)).expect("read the example");
        let milestone = milestones::parse_source_milestone(&source)
            .unwrap_or_else(|err| panic!("{file}: {err}"))
            .unwrap_or_else(|| panic!("{file} has no `# milestone:` line"));
        let out = typhoon(cc, &["check", &file]);
        // A feature of a later milestone may have landed already; the golden
        // suite enforces its output once the milestone is raised.
        if milestone <= current || out.code == 0 {
            assert_eq!(out.code, 0, "{file} must check:\n{}", out.stderr);
        } else {
            out.assert_failed(1, "not supported yet");
        }
        checked += 1;
    }
    assert!(checked >= 11, "only {checked} examples");
}

// -- success paths (exit 0) -----------------------------------------------

fn help_exits_zero_and_lists_every_subcommand(cc: &Compiler) {
    let out = typhoon(cc, &["--help"]);
    for name in ["build", "run", "emit-ir", "check"] {
        out.assert_printed_part(&format!("\n  {name} "));
    }
}

fn build_help_documents_every_flag(cc: &Compiler) {
    let out = typhoon(cc, &["build", "--help"]);
    for flag in ["--output", "--emit-ir", "--keep-temps", "-O", "--color"] {
        out.assert_printed_part(flag);
    }
}

fn build_run_and_emit_ir_work_end_to_end(cc: &Compiler) {
    let dir = Scratch::new("cli-hello");
    let output = dir.join("hello");
    let mut build = command(cc, &["build", "examples/hello.ty", "--emit-ir", "-o"]);
    ended(build.arg(&output)).assert_printed("");
    assert_eq!(names_in(dir.path()), ["hello", "hello.ll"]);
    let ir = std::fs::read_to_string(dir.join("hello.ll")).expect("read hello.ll");
    assert!(ir.contains("@ty_user_main"), "{ir}");
    run_raw(&mut Command::new(&output), b"", LIMIT).assert_is(0, b"Hello, Typhoon!\n", b"");

    typhoon(cc, &["run", "examples/hello.ty"]).assert_printed("Hello, Typhoon!\n");
    let printed = typhoon(cc, &["emit-ir", "examples/hello.ty"]);
    printed.assert_printed_part("define i32 @main()");
    assert_eq!(printed.stdout, ir, "`emit-ir` and `build --emit-ir` differ");
    typhoon(cc, &["check", "examples/hello.ty"]).assert_printed("");
}

/// The compiler has the version of the workspace, which the release workflow
/// checks as well.
fn version_exits_zero(cc: &Compiler) {
    let version = format!("typhoon {}\n", env!("CARGO_PKG_VERSION"));
    typhoon(cc, &["--version"]).assert_printed(&version);
}

// -- programs of several modules (RFC-0005) --------------------------------

fn every_subcommand_loads_the_modules_beside_the_entry_file(cc: &Compiler) {
    let files = [
        (
            "main.ty",
            "import stats;\n\nfn main() {\n    print(stats.average(2.0, 5.0));\n}\n",
        ),
        (
            "stats.ty",
            "pub fn average(a: float, b: float) -> float { return (a + b) / 2.0; }\n\n\
             fn main() { print(average(1.0, 2.0)); }\n",
        ),
    ];
    let (dir, main) = program("cli-modules", &files);
    typhoon(cc, &["run", utf8(&main)]).assert_printed("3.5\n");
    // Any module can be the entry file; its own `main` then runs.
    typhoon(cc, &["run", utf8(&dir.join("stats.ty"))]).assert_printed("1.5\n");
    typhoon(cc, &["emit-ir", utf8(&main)]).assert_printed_part("@ty_user_stats$average");
    typhoon(cc, &["check", utf8(&main)]).assert_printed("");
}

fn a_missing_module_is_a_compile_error(cc: &Compiler) {
    let source = "import nope;\n\nfn main() {}\n";
    let (_dir, main) = program("cli-missing-module", &[("main.ty", source)]);
    typhoon(cc, &["check", utf8(&main)]).assert_failed(1, "cannot find module `nope`");
}

// -- what `run` passes on (RFC-0006, RFC-0010 §4.3) --------------------------

fn run_forwards_arguments_and_standard_input_to_the_program(cc: &Compiler) {
    let source = "import std.env;\nimport std.io;\n\n\
                  fn main() -> Result<None, io.IoError> {\n    \
                  print(env.args());\n    print(io.read_stdin()?);\n    return Ok(None);\n}\n";
    let (_dir, main) = program("cli-input", &[("main.ty", source)]);
    let mut run = command(cc, &["run", utf8(&main), "--", "a", "b c"]);
    let out = Ended::of(run_raw(&mut run, b"piped\n", LIMIT));
    out.assert_printed("[\"a\", \"b c\"]\npiped\n\n");
}

/// As the program sees them, in `std.env.args_bytes()`: a byte that is not
/// UTF-8 reaches the program unchanged. The program writes each of its
/// arguments to stdout as raw bytes, with `|` between them, so that this test
/// can compare the whole output byte for byte. Mixes an empty argument, a
/// non-UTF-8 byte, a second `--` (which is forwarded, not another separator)
/// and a normal trailing word.
fn run_forwards_arguments_that_are_not_utf8(cc: &Compiler) {
    let source = "import std.env;\nimport std.io;\n\n\
                  fn main() {\n    \
                  let args = env.args_bytes();\n    \
                  let mut i = 0;\n    \
                  while i < len(args) {\n        \
                  if i > 0 {\n            \
                  io.write(b\"|\");\n        \
                  }\n        \
                  io.write(args[i]);\n        \
                  i += 1;\n    \
                  }\n}\n";
    let (_dir, main) = program("cli-raw-args", &[("main.ty", source)]);
    let mut run = command(cc, &["run", utf8(&main), "--"]);
    run.args([
        OsStr::from_bytes(b""),
        OsStr::from_bytes(b"caf\xe9"),
        OsStr::from_bytes(b"--"),
        OsStr::from_bytes(b"ok"),
    ]);
    let out = run_raw(&mut run, b"", LIMIT);
    out.assert_is(0, b"|caf\xe9|--|ok", b"");
}

/// A byte that is not UTF-8 in an argument the compiler reads for itself is a
/// clean usage error with exit code 2: through `v0.2.0` the compiler silently
/// replaced it with U+FFFD, which could turn a nonexistent path into a
/// different one.
fn a_non_utf8_compiler_argument_is_a_usage_error(cc: &Compiler) {
    let mut run = command(cc, &["run"]);
    let out = Ended::of(run_raw(run.arg(OsStr::from_bytes(b"caf\xe9")), b"", LIMIT));
    out.assert_failed(2, "not valid UTF-8");
    assert_eq!(&*out.stdout, "", "stdout: {}", out.stdout);
}

/// A non-UTF-8 value given to an option whose value is a separate argument.
fn a_non_utf8_option_value_is_a_usage_error(cc: &Compiler) {
    let mut run = command(cc, &["run", "examples/hello.ty", "-O"]);
    let out = Ended::of(run_raw(run.arg(OsStr::from_bytes(b"\xe9")), b"", LIMIT));
    out.assert_failed(2, "-O <LEVEL>");
    assert!(out.stderr.contains("not valid UTF-8"), "{}", out.stderr);
    assert_eq!(&*out.stdout, "", "stdout: {}", out.stdout);
}

/// A non-UTF-8 value attached to `--output=` within the same argument.
fn a_non_utf8_attached_output_value_is_a_usage_error(cc: &Compiler) {
    let mut build = command(cc, &["build", "examples/hello.ty"]);
    // `--output=\xe9` as one argument: valid UTF-8 up to the `=`, then \xe9.
    let out = Ended::of(run_raw(
        build.arg(OsStr::from_bytes(b"--output=\xe9")),
        b"",
        LIMIT,
    ));
    out.assert_failed(2, "not valid UTF-8");
    assert_eq!(&*out.stdout, "", "stdout: {}", out.stdout);
}

/// `check` does not forward: a non-UTF-8 positional after `--` is still a
/// usage error. ($'caf\xe9' after `--` would have been a positional file name
/// for `check`, which this rejects.)
fn a_non_utf8_positional_after_dash_dash_is_a_usage_error_for_check(cc: &Compiler) {
    let mut check = command(cc, &["check", "--"]);
    let out = Ended::of(run_raw(
        check.arg(OsStr::from_bytes(b"caf\xe9")),
        b"",
        LIMIT,
    ));
    out.assert_failed(2, "not valid UTF-8");
    assert_eq!(&*out.stdout, "", "stdout: {}", out.stdout);
}

/// `--help` short-circuits: a non-UTF-8 argument that comes after it is never
/// decoded, so the command prints help and exits 0.
fn help_short_circuits_past_a_non_utf8_argument(cc: &Compiler) {
    let mut build = command(cc, &["build", "--help"]);
    let out = Ended::of(run_raw(build.arg(OsStr::from_bytes(b"\xe9")), b"", LIMIT));
    out.assert_printed_part("Compile a program to a native executable");
}

fn run_propagates_process_exit_status(cc: &Compiler) {
    let source = "import std.process;\n\nfn main() {\n    print(\"bye\");\n    \
                  process.exit(3);\n}\n";
    let (_dir, main) = program("cli-exit", &[("main.ty", source)]);
    let out = typhoon(cc, &["run", utf8(&main)]);
    assert_eq!(
        (out.code, &*out.stdout, &*out.stderr),
        (3, "bye\n", ""),
        "the program chose its exit code"
    );
}

// -- signals during `run` (RFC-0010 §4.5 #8) ---------------------------------

/// `typhoon run` and the program it started, in a process group of their own, as
/// a shell makes one for a job. All of it is killed when this is dropped.
struct Job {
    child: KillOnDrop,
    lines: Lines,
    /// Where `run` keeps the program.
    tmp: Scratch,
    _source: Scratch,
}

/// Sets what `SIGINT` does in this process. Safe between `fork` and `exec`.
fn set_sigint(disposition: libc::sighandler_t) -> std::io::Result<()> {
    // SAFETY: all zeroes is a valid `sigaction`, and both functions are
    // async-signal-safe.
    let rc = unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = disposition;
        libc::sigemptyset(&mut action.sa_mask);
        libc::sigaction(libc::SIGINT, &action, std::ptr::null_mut())
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Adds `SIGINT` to the signals this process blocks. Safe between `fork` and
/// `exec`.
fn block_sigint() -> std::io::Result<()> {
    // SAFETY: all zeroes is a valid `sigset_t`, and all three functions are
    // async-signal-safe.
    let rc = unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGINT);
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut())
    };
    if rc != 0 {
        return Err(std::io::Error::from_raw_os_error(rc));
    }
    Ok(())
}

impl Job {
    /// Starts the program `source`, which prints `ready` when it is. `SIGINT`
    /// has its default effect, even if these tests run where it is ignored, as
    /// in the background of a shell or under `nohup`.
    fn start(cc: &Compiler, source: &str, block_sigint_in_runner: bool) -> Job {
        let (source, main) = program("cli-sigint", &[("main.ty", source)]);
        let tmp = Scratch::new("cli-sigint-tmp");
        let mut run = command(cc, &["run", utf8(&main)]);
        run.env("TMPDIR", tmp.path())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .process_group(0);
        // SAFETY: both functions are safe to call between `fork` and `exec`.
        unsafe {
            run.pre_exec(move || {
                set_sigint(libc::SIG_DFL)?;
                if block_sigint_in_runner {
                    block_sigint()?;
                }
                Ok(())
            });
        }
        let mut child = KillOnDrop::new_pgrp(run.spawn().expect("spawn typhoon run"), false);
        let lines = spawn_line_reader(child.stdout.take().expect("piped stdout"));
        let job = Job {
            child,
            lines,
            tmp,
            _source: source,
        };
        job.expect_line("ready");
        job
    }

    fn expect_line(&self, line: &str) {
        assert_eq!(recv_line(&self.lines, LIMIT, line), format!("{line}\n"));
    }

    /// Sends `SIGINT` to the whole group, as a terminal does for Ctrl-C.
    fn interrupt(&self) {
        let group = libc::pid_t::try_from(self.child.id()).expect("a pid fits pid_t");
        // SAFETY: the leader of the group has not been reaped, so the group is
        // still that of this job.
        let rc = unsafe { libc::kill(-group, libc::SIGINT) };
        assert_eq!(rc, 0, "kill(-{group}, SIGINT) failed");
    }

    /// `run` ends with `code`, after it has removed the program, and nothing
    /// that it started is left to write to stdout.
    fn assert_exits(mut self, code: i32) {
        let status = self.child.wait_within(LIMIT);
        assert_eq!(status.code(), Some(code), "{status}");
        self.lines.assert_end(LIMIT);
        assert_eq!(names_in(self.tmp.path()), [""; 0], "left by `run`");
    }
}

/// Runs for longer than a test waits.
const BUSY_SRC: &str = "import std.io;\nimport std.time;\n\n\
                        fn main() {\n    print(\"ready\");\n    io.flush();\n    \
                        let start = time.monotonic_ns();\n    \
                        while time.monotonic_ns() - start < 120000000000 {\n    }\n}\n";

fn check_sigint_to_process_group(cc: &Compiler, block_sigint_in_runner: bool) {
    let job = Job::start(cc, BUSY_SRC, block_sigint_in_runner);
    job.interrupt();
    job.assert_exits(128 + libc::SIGINT);
}

fn run_sigint_to_process_group_exits_130(cc: &Compiler) {
    check_sigint_to_process_group(cc, false);
}

/// The program must not inherit the mask.
fn run_sigint_with_blocked_runner_mask_still_exits_130(cc: &Compiler) {
    check_sigint_to_process_group(cc, true);
}

/// The two tests above, where `SIGINT` is ignored: in this test binary, started
/// once more.
fn run_sigint_resets_inherited_sig_ign_in_test_helper(cc: &Compiler) {
    const NAME: &str = "cli/run_sigint_resets_inherited_sig_ign_in_test_helper";
    const STARTED_AGAIN: &str = "TYPHOON_TEST_CLI_SIGIGN_CHILD";
    if std::env::var_os(STARTED_AGAIN).is_some() {
        // SAFETY: all zeroes is a valid `sigaction`, which this only reads into.
        let inherited = unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            assert_eq!(
                libc::sigaction(libc::SIGINT, std::ptr::null(), &mut action),
                0
            );
            action.sa_sigaction
        };
        assert_eq!(inherited, libc::SIG_IGN);
        check_sigint_to_process_group(cc, false);
        check_sigint_to_process_group(cc, true);
        return;
    }

    let mut again = Command::new(std::env::current_exe().expect("the path of this test"));
    again
        .args(["--exact", NAME, "--test-threads=1"])
        .env(STARTED_AGAIN, "1")
        .env(RUNTIME_LIB, &cc.runtime_lib)
        .stdin(Stdio::null())
        .stdout(Stdio::piped());
    // SAFETY: the function is safe to call between `fork` and `exec`.
    unsafe {
        again.pre_exec(|| set_sigint(libc::SIG_IGN));
    }
    let child = KillOnDrop::new(again.spawn().expect("start this test again"));
    let out = Ended::of(finish(child, 4 * LIMIT));
    assert_eq!(out.code, 0, "{}", out.stdout);
    assert!(out.stdout.contains("ok. 1 passed;"), "{}", out.stdout);
}

fn run_sigint_caught_by_program_returns_program_status(cc: &Compiler) {
    let source = "import std.io;\nimport std.process;\nimport std.signal;\n\n\
                  fn main() {\n    signal.catch_shutdown();\n    print(\"ready\");\n    \
                  io.flush();\n    while not signal.shutdown_requested() {\n    }\n    \
                  process.exit(7);\n}\n";
    let job = Job::start(cc, source, false);
    job.interrupt();
    job.assert_exits(7);
}

fn run_second_sigint_to_catching_program_exits_130(cc: &Compiler) {
    let source = "import std.io;\nimport std.signal;\n\n\
                  fn main() {\n    signal.catch_shutdown();\n    print(\"ready\");\n    \
                  io.flush();\n    while not signal.shutdown_requested() {\n    }\n    \
                  print(\"ack\");\n    io.flush();\n    while True {\n    }\n}\n";
    let job = Job::start(cc, source, false);
    job.interrupt();
    job.expect_line("ack");
    job.interrupt();
    job.assert_exits(128 + libc::SIGINT);
}

fn run_maps_child_signal_death_to_128_plus_signal(cc: &Compiler) {
    let (reader, writer) = std::io::pipe().expect("make a pipe");
    drop(reader);
    let mut run = command(cc, &["run", "examples/hello.ty"]);
    run.stdin(Stdio::null())
        .stdout(writer)
        .stderr(Stdio::piped());
    let child = spawn_with_default_signals(&mut run, None);
    let out = Ended::of(finish(child, LIMIT));
    assert_eq!((out.code, &*out.stderr), (128 + libc::SIGPIPE, ""));
}

// -- `TYPHOON_MEMORY_LIMIT` (DESIGN §6.4) and what `clang` prints --------------

fn unusable_memory_limit_is_a_usage_error(cc: &Compiler) {
    let reason = |value: &str| match value {
        "17592186044416" => {
            format!("is too large: `{value}` MiB, where the most is 17592186044415 MiB")
        }
        _ => format!("must be a positive whole number of MiB, or `off`, not `{value}`"),
    };
    for value in [
        "lots",
        "0",
        "-5",
        "+5",
        " 5",
        "5 ",
        "1.5",
        " off",
        "17592186044416",
    ] {
        let mut check = command(cc, &["check", "examples/hello.ty"]);
        let out = ended(check.env(MEMORY_LIMIT, value));
        assert_eq!((out.code, &*out.stdout), (2, ""), "{value:?}");
        assert_eq!(
            out.stderr,
            format!("error: {MEMORY_LIMIT} {}\n", reason(value))
        );
    }
}

/// Any other value is accepted, and has no effect: neither the smallest limit
/// stops a compilation, nor does one that the executable is larger than, which
/// is read back to check its dynamic dependencies.
fn a_usable_memory_limit_changes_nothing(cc: &Compiler) {
    for value in ["", "1", "17592186044415", "off", "OFF"] {
        let mut run = command(cc, &["run", "examples/hello.ty"]);
        ended(run.env(MEMORY_LIMIT, value)).assert_printed("Hello, Typhoon!\n");
    }

    let files = [
        (
            "main.ty",
            "@link(\"big.c\")\nextern big {\n    fn byte_at(i: int) -> int;\n}\n\n\
             fn main() {\n    print(big.byte_at(0));\n}\n",
        ),
        (
            "big.c",
            "const char blob[24 << 20] = {1};\nlong byte_at(long i) { return blob[i]; }\n",
        ),
    ];
    let (dir, main) = program("cli-large", &files);
    let output = dir.join("main");
    let mut build = command(cc, &["build", utf8(&main), "-o"]);
    ended(build.arg(&output).env(MEMORY_LIMIT, "8")).assert_printed("");
    let size = std::fs::metadata(&output).expect("the program").len();
    assert!(size > 24 << 20, "a program of {size} bytes");
    run_raw(&mut Command::new(&output), b"", LIMIT).assert_is(0, b"1\n", b"");
}

/// What the values are, and that they have no effect.
fn help_describes_the_memory_limit(cc: &Compiler) {
    let out = typhoon(cc, &["--help"]);
    out.assert_printed_part("\nEnvironment:\n");
    let start = format!("\n  {MEMORY_LIMIT} ");
    out.assert_printed_part(&start);

    // Up to the next variable, without the line breaks.
    let (_, entry) = out.stdout.split_once(&start).expect("the entry");
    let entry = entry.split("\n  TYPHOON_").next().expect("its text");
    let entry = entry.split_whitespace().collect::<Vec<_>>().join(" ");
    for part in [
        "positive whole number of MiB",
        "`off`",
        "does not limit its memory",
    ] {
        assert!(entry.contains(part), "no {part:?} in {entry:?}");
    }
}

/// All of it, however much: 32 MiB here. The build then leaves nothing behind.
fn what_clang_prints_is_passed_on(cc: &Compiler) {
    const PRINTED: usize = 32 << 20;
    let dir = Scratch::new("cli-clang");
    let clang = dir.join("clang");
    let script = format!("#!/bin/sh\nhead -c {PRINTED} /dev/zero | tr '\\000' x >&2\nexit 1\n");
    std::fs::write(&clang, script).expect("write the script");
    std::fs::set_permissions(&clang, PermissionsExt::from_mode(0o755)).expect("chmod");
    // Archives without members, which this `clang` never reads.
    for name in ["libtyphoon_runtime.a", "libgc.a"] {
        std::fs::write(dir.join(name), "!<arch>\n").expect("write an archive");
    }

    let (tmp, out) = (Scratch::new("cli-clang-tmp"), Scratch::new("cli-clang-out"));
    let output = out.join("hello");
    for args in [&["build", "--emit-ir", "-o", utf8(&output)][..], &["run"]] {
        let mut failing = command(cc, args);
        failing
            .arg("examples/hello.ty")
            .env("TYPHOON_CLANG", &clang)
            .env(RUNTIME_LIB, dir.join("libtyphoon_runtime.a"))
            .env("TYPHOON_GC_LIB_DIR", dir.path())
            .env("TMPDIR", tmp.path());
        let ended = ended(&mut failing);
        assert_eq!((ended.code, &*ended.stdout), (1, ""), "{args:?}");
        let printed = ended.stderr.strip_prefix("linking failed:\n");
        let printed = printed.unwrap_or_else(|| panic!("{args:?}: {:.200}", ended.stderr));
        let printed = printed.strip_suffix('\n').expect("a line feed at the end");
        assert_eq!(printed.len(), PRINTED, "{args:?}");
        assert!(
            printed.bytes().all(|byte| byte == b'x'),
            "{args:?}: not only `x`"
        );
        for left in [&tmp, &out] {
            assert_eq!(names_in(left.path()), [""; 0], "left by {args:?}");
        }
    }
}

// -- the hidden commands that print what the compiler sees (DESIGN §6.5) ------

const DUMPS: [&str; 3] = ["dump-tokens", "dump-ast", "dump-hir"];

fn dump_subcommands_are_hidden_from_help(cc: &Compiler) {
    let out = typhoon(cc, &["--help"]);
    out.assert_printed_part("check");
    for name in DUMPS {
        assert!(!out.stdout.contains(name), "{}", out.stdout);
    }
}

fn dump_subcommands_report_usage_error_on_missing_file(cc: &Compiler) {
    for name in DUMPS {
        typhoon(cc, &[name, "definitely-not-here.ty"]).assert_failed(2, "cannot read");
    }
}

fn dump_tokens_succeeds_and_rejects_lex_errors(cc: &Compiler) {
    let out = typhoon(cc, &["dump-tokens", "examples/hello.ty"]);
    for part in ["Fn @", "Ident `main`", "Eof @"] {
        out.assert_printed_part(part);
    }
    let source = "fn main() {\n    let s = \"unterminated;\n}\n";
    let (_dir, bad) = program("cli-dump-tokens", &[("bad.ty", source)]);
    typhoon(cc, &["dump-tokens", utf8(&bad)]).assert_failed(1, "error:");
}

fn dump_ast_succeeds_and_rejects_parse_errors(cc: &Compiler) {
    let out = typhoon(cc, &["dump-ast", "examples/hello.ty"]);
    out.assert_printed_part("FnDecl `main`");
    assert!(out.stdout.starts_with("Module @"), "{}", out.stdout);
    typhoon(cc, &["dump-ast", "tests/fail/semicolon_missing.ty"]).assert_failed(1, "error:");
}

fn dump_hir_succeeds_on_multi_module_and_rejects_sema_errors(cc: &Compiler) {
    let out = typhoon(cc, &["dump-hir", "tests/run/modules_imports/main.ty"]);
    for part in ["sym=ty_user_main", "mod=<entry>"] {
        out.assert_printed_part(part);
    }
    typhoon(cc, &["dump-hir", BAD_SOURCE]).assert_failed(1, BAD_SOURCE_ERROR);
}

// -- a `match` compiles to the same code every time (RFC-0008 §4.8 #2) --------
//
// Whether a `match` gets a decision tree depends only on the program: the work
// of building the tree is paid for at fixed rates, not by how often the
// compiler's hash tables compare keys, which could change from run to run. The
// programs here are on the work limit, where one more unit of work decides
// between the tree and the arm-by-arm lowering.

/// How many literals each `match` has.
const LITERALS: usize = 16;

/// How long the literals of a `match` are, in bytes.
///
/// Sixteen literals of 88,000 bytes were on the work limit of a tree when the
/// work was counted as the hash tables compared keys. Sixteen of 131,064 bytes
/// are on the limit as the work is counted now: they build a tree, and a word
/// more each does not.
const LENGTHS: [usize; 2] = [88_000, 131_064];

/// How many functions with the same `match` one process compiles.
const FUNCTIONS: usize = 16;

/// How many processes compile one program.
const PROCESSES: usize = 8;

/// A program of `functions` functions `f0`, `f1`, ... with the same `match`: on
/// [`LITERALS`] `str` literals of `length` bytes each, which differ only in
/// their last bytes, and on `_`.
fn matches_of_literals(functions: usize, length: usize) -> String {
    let arms: String = (0..LITERALS)
        .map(|i| {
            let digits = i.to_string();
            let zeros = "0".repeat(length - digits.len());
            format!("        \"{zeros}{digits}\" => {{ return {i}; }}\n")
        })
        .collect();
    let mut source = String::new();
    for f in 0..functions {
        source += &format!(
            "fn f{f}(s: str) -> int {{\n    match s {{\n{arms}        _ => {{ return -1; }}\n    \
             }}\n}}\n\n"
        );
    }
    let calls: Vec<String> = (0..functions).map(|f| format!("f{f}(\"x\")")).collect();
    source + &format!("fn main() {{\n    print({});\n}}\n", calls.join(", "))
}

/// The LLVM IR of the program `source`.
fn ir_of(cc: &Compiler, source: &str) -> String {
    let (_dir, main) = program("cli-match", &[("literals.ty", source)]);
    let out = typhoon(cc, &["emit-ir", utf8(&main)]);
    assert_eq!((out.code, &*out.stderr), (0, ""));
    out.stdout
}

/// What `ir` has for the function `name` of the program, from its parameters to
/// its closing brace.
fn body_of<'a>(ir: &'a str, name: &str) -> &'a str {
    let head = format!(" @ty_user_{name}(");
    let mut functions = ir.split("\ndefine ").skip(1);
    let function = functions
        .find_map(|function| {
            function
                .split_once(&head)
                .filter(|(kind, _)| !kind.contains('\n'))
        })
        .unwrap_or_else(|| panic!("no function `{name}`"))
        .1;
    let end = function.find("\n}").expect("the end of the function");
    &function[..end]
}

fn a_match_on_the_work_limit_compiles_to_the_same_code_in_one_process(cc: &Compiler) {
    // Not `assert_eq!` for whole functions: they are long.
    let builds_a_tree = |body: &str| body.contains("\n  switch ");
    for length in LENGTHS {
        let ir = ir_of(cc, &matches_of_literals(FUNCTIONS, length));
        let first = body_of(&ir, "f0");
        assert!(builds_a_tree(first), "{length} bytes: no tree in\n{first}");
        for f in 1..FUNCTIONS {
            assert!(
                body_of(&ir, &format!("f{f}")) == first,
                "{length} bytes: `f{f}` compiled to other code than `f0`"
            );
        }
    }
    let over = ir_of(cc, &matches_of_literals(1, LENGTHS[1] + 8));
    let body = body_of(&over, "f0");
    assert!(!builds_a_tree(body), "not on the limit:\n{body}");
}

fn a_match_on_the_work_limit_compiles_to_the_same_code_in_each_process(cc: &Compiler) {
    for length in LENGTHS {
        let source = matches_of_literals(1, length);
        let first = ir_of(cc, &source);
        for process in 1..PROCESSES {
            assert!(
                ir_of(cc, &source) == first,
                "{length} bytes: process {process} compiled to other code than process 0"
            );
        }
    }
}
