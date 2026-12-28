//! Native integration tests for `typhoon fmt`: the subcommand's exit codes,
//! behaviour across `--check`, `--stdout`, in-place write, directory
//! recursion, stdin, and refusal on broken source. Byte-level comparisons
//! check that unchanged files are not rewritten.
//!
//! Scope: every scenario the self-tests in `compiler/fmt/tests.ty` cannot
//! reach, since they cover language-level formatting but not file I/O.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crate::compiler::{Compiler, repo_root};
use crate::proc::{RawRun, run_raw};
use crate::run::{Test, tests};
use crate::scratch::Scratch;
use crate::streams::text;

/// How long one command may take.
const LIMIT: Duration = Duration::from_secs(60);

pub(super) fn tests() -> Vec<Test> {
    tests![
        fmt_in_place_is_idempotent,
        fmt_check_passes_on_canonical_source,
        fmt_check_reports_and_leaves_non_canonical_source,
        fmt_stdout_writes_to_stdout_and_leaves_disk,
        fmt_recurses_into_directories,
        fmt_rejects_syntax_errors,
        fmt_check_rejects_check_with_stdout,
        fmt_stdin_is_formatted,
        fmt_non_utf8_path_is_a_usage_error,
        fmt_help_lists_the_flags,
    ]
}

fn command(cc: &Compiler, args: &[&str]) -> Command {
    let mut c = cc.command();
    c.args(args).current_dir(repo_root());
    c.env_remove("TYPHOON_TIMINGS");
    c
}

struct Ended {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Ended {
    fn of(out: RawRun) -> Ended {
        let stderr = text(out.stderr);
        let Some(code) = out.status.code() else {
            panic!(
                "typhoon fmt did not exit normally ({}):\n{stderr}",
                out.status
            );
        };
        Ended {
            code,
            stdout: text(out.stdout),
            stderr,
        }
    }
}

fn ended(c: &mut Command) -> Ended {
    Ended::of(run_raw(c, b"", LIMIT))
}

fn ended_stdin(c: &mut Command, input: &[u8]) -> Ended {
    Ended::of(run_raw(c, input, LIMIT))
}

fn utf8(path: &Path) -> &str {
    path.to_str().expect("a UTF-8 path")
}

fn write(path: &Path, contents: &str) {
    std::fs::write(path, contents).expect("write a source file");
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).expect("read a source file")
}

// ------ Cases ------------------------------------------------------------

const CANONICAL: &str = "fn main() {\n    print(\"hi\");\n}\n";
const NEEDS_FORMAT: &str = "fn main() {\n    print(\"hi\")  ;  \n}\n";

fn fmt_in_place_is_idempotent(cc: &Compiler) {
    let dir = Scratch::new("fmt-idem");
    let a = dir.join("a.ty");
    write(&a, NEEDS_FORMAT);
    let out = ended(&mut command(cc, &["fmt", utf8(&a)]));
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    let after = read(&a);
    assert_eq!(after, CANONICAL, "first pass did not canonicalize");
    // A second pass must not change the file.
    let out2 = ended(&mut command(cc, &["fmt", utf8(&a)]));
    assert_eq!(out2.code, 0, "stderr: {}", out2.stderr);
    assert_eq!(read(&a), CANONICAL, "not idempotent");
}

fn fmt_check_passes_on_canonical_source(cc: &Compiler) {
    let dir = Scratch::new("fmt-check-ok");
    let a = dir.join("a.ty");
    write(&a, CANONICAL);
    let out = ended(&mut command(cc, &["fmt", "--check", utf8(&a)]));
    assert_eq!(
        out.code, 0,
        "stderr: {}\nstdout: {}",
        out.stderr, out.stdout
    );
    assert_eq!(out.stdout, "", "--check must say nothing on a clean file");
    assert_eq!(read(&a), CANONICAL, "--check must not touch the file");
}

fn fmt_check_reports_and_leaves_non_canonical_source(cc: &Compiler) {
    let dir = Scratch::new("fmt-check-dirty");
    let a = dir.join("a.ty");
    write(&a, NEEDS_FORMAT);
    let out = ended(&mut command(cc, &["fmt", "--check", utf8(&a)]));
    assert_eq!(out.code, 1, "stderr: {}", out.stderr);
    assert!(
        out.stdout.contains("a.ty"),
        "--check must name the file in its output: {}",
        out.stdout
    );
    assert_eq!(read(&a), NEEDS_FORMAT, "--check must not rewrite the file");
}

fn fmt_stdout_writes_to_stdout_and_leaves_disk(cc: &Compiler) {
    let dir = Scratch::new("fmt-stdout");
    let a = dir.join("a.ty");
    write(&a, NEEDS_FORMAT);
    let out = ended(&mut command(cc, &["fmt", "--stdout", utf8(&a)]));
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    assert_eq!(
        out.stdout, CANONICAL,
        "stdout must carry the formatted text"
    );
    assert_eq!(read(&a), NEEDS_FORMAT, "--stdout must not write to disk");
}

fn fmt_recurses_into_directories(cc: &Compiler) {
    let dir = Scratch::new("fmt-dir");
    let nested: PathBuf = dir.join("nested");
    std::fs::create_dir_all(&nested).expect("mkdir nested");
    let a = dir.join("a.ty");
    let b = nested.join("b.ty");
    write(&a, NEEDS_FORMAT);
    write(&b, NEEDS_FORMAT);
    // Hidden entries must be skipped: this file would not even parse.
    let hidden_dir = dir.join(".hidden");
    std::fs::create_dir_all(&hidden_dir).expect("mkdir hidden");
    write(&hidden_dir.join("skip.ty"), "@@not valid@@\n");
    let out = ended(&mut command(cc, &["fmt", utf8(dir.path())]));
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    assert_eq!(read(&a), CANONICAL, "a.ty must be formatted");
    assert_eq!(read(&b), CANONICAL, "nested/b.ty must be formatted");
}

fn fmt_rejects_syntax_errors(cc: &Compiler) {
    let dir = Scratch::new("fmt-bad");
    let a = dir.join("a.ty");
    // Unterminated `(` in a function signature: the parser refuses.
    let original = "fn main( {}\n";
    write(&a, original);
    let out = ended(&mut command(cc, &["fmt", utf8(&a)]));
    assert_eq!(out.code, 1, "stderr: {}", out.stderr);
    assert_eq!(
        read(&a),
        original,
        "a rejected file must stay byte-for-byte"
    );
}

fn fmt_check_rejects_check_with_stdout(cc: &Compiler) {
    let dir = Scratch::new("fmt-flags");
    let a = dir.join("a.ty");
    write(&a, CANONICAL);
    let out = ended(&mut command(cc, &["fmt", "--check", "--stdout", utf8(&a)]));
    assert_eq!(out.code, 2, "stderr: {}", out.stderr);
    assert!(
        out.stderr.contains("--check") && out.stderr.contains("--stdout"),
        "must mention both options: {}",
        out.stderr
    );
}

fn fmt_stdin_is_formatted(cc: &Compiler) {
    let out = ended_stdin(&mut command(cc, &["fmt", "-"]), NEEDS_FORMAT.as_bytes());
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    assert_eq!(out.stdout, CANONICAL, "stdin must round-trip canonical");
}

fn fmt_non_utf8_path_is_a_usage_error(cc: &Compiler) {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let mut c = cc.command();
    c.current_dir(repo_root());
    c.env_remove("TYPHOON_TIMINGS");
    c.arg("fmt");
    c.arg(OsStr::from_bytes(b"not-\xFFutf8"));
    let out = ended(&mut c);
    assert_eq!(out.code, 2, "stderr: {}", out.stderr);
    assert!(out.stderr.contains("UTF-8"), "stderr: {}", out.stderr);
}

fn fmt_help_lists_the_flags(cc: &Compiler) {
    let out = ended(&mut command(cc, &["fmt", "--help"]));
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    for needle in ["--check", "--stdout", "<PATH>..."] {
        assert!(
            out.stdout.contains(needle),
            "help missing `{needle}`:\n{}",
            out.stdout,
        );
    }
}
