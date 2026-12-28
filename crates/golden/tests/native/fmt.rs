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
        fmt_check_preserves_mtime_on_canonical_source,
        fmt_stdout_writes_to_stdout_and_leaves_disk,
        fmt_recurses_into_directories,
        fmt_skips_target_directory,
        fmt_rejects_syntax_errors,
        fmt_check_rejects_check_with_stdout,
        fmt_stdin_is_formatted,
        fmt_non_utf8_path_is_a_usage_error,
        fmt_help_lists_the_flags,
        fmt_dash_mixed_with_path_is_a_usage_error,
        fmt_deduplicates_overlapping_paths,
        fmt_refuses_explicit_symbolic_link,
        fmt_skips_symlink_inside_directory,
        fmt_atomic_write_never_truncates_on_failure,
        fmt_stdout_write_error_is_reported,
        fmt_crlf_file_round_trips,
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

fn fmt_check_preserves_mtime_on_canonical_source(cc: &Compiler) {
    let dir = Scratch::new("fmt-mtime");
    let a = dir.join("a.ty");
    write(&a, CANONICAL);
    // Back-date the mtime via `touch -t` so the system call under test — a
    // conditional atomic rewrite — must choose not to rewrite the file in
    // order for `before == after` to hold.
    let status = Command::new("touch")
        .args(["-t", "200001010000"])
        .arg(&a)
        .status()
        .expect("backdate mtime via /usr/bin/touch");
    assert!(status.success(), "touch -t failed: {status:?}");
    let before = std::fs::metadata(&a)
        .expect("stat before")
        .modified()
        .unwrap();
    let out = ended(&mut command(cc, &["fmt", utf8(&a)]));
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    let after = std::fs::metadata(&a)
        .expect("stat after")
        .modified()
        .unwrap();
    assert_eq!(
        before, after,
        "formatter must not rewrite a canonical file, so mtime must not change",
    );
    assert_eq!(read(&a), CANONICAL, "content unchanged");
}

fn fmt_skips_target_directory(cc: &Compiler) {
    let dir = Scratch::new("fmt-target");
    let target = dir.join("target");
    std::fs::create_dir_all(&target).expect("mkdir target");
    let inside = target.join("skip.ty");
    // A file that would not parse: if the walker descended, the whole run
    // would fail. Its presence here proves `target/` is skipped.
    write(&inside, "@@ invalid @@\n");
    let visible = dir.join("ok.ty");
    write(&visible, NEEDS_FORMAT);
    let out = ended(&mut command(cc, &["fmt", utf8(dir.path())]));
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    assert_eq!(read(&visible), CANONICAL);
    assert_eq!(
        read(&inside),
        "@@ invalid @@\n",
        "target/ must be untouched"
    );
}

fn fmt_dash_mixed_with_path_is_a_usage_error(cc: &Compiler) {
    let dir = Scratch::new("fmt-dash-mixed");
    let a = dir.join("a.ty");
    write(&a, CANONICAL);
    let out = ended(&mut command(cc, &["fmt", "-", utf8(&a)]));
    assert_eq!(out.code, 2, "stderr: {}", out.stderr);
    assert!(
        out.stderr.contains("stdin"),
        "message must explain `-` is stdin: {}",
        out.stderr,
    );
    let out2 = ended(&mut command(cc, &["fmt", "-", "-"]));
    assert_eq!(out2.code, 2, "double `-` is a usage error: {}", out2.stderr);
}

fn fmt_deduplicates_overlapping_paths(cc: &Compiler) {
    let dir = Scratch::new("fmt-dedup");
    let a = dir.join("a.ty");
    write(&a, NEEDS_FORMAT);
    let out = ended(&mut command(
        cc,
        &["fmt", "--check", utf8(&a), utf8(&a), utf8(dir.path())],
    ));
    assert_eq!(out.code, 1, "stderr: {}", out.stderr);
    let mentions = out.stdout.matches("a.ty").count();
    assert_eq!(
        mentions, 1,
        "a.ty must be reported exactly once in --check output:\n{}",
        out.stdout,
    );
}

fn fmt_refuses_explicit_symbolic_link(cc: &Compiler) {
    use std::os::unix::fs::symlink;
    let dir = Scratch::new("fmt-sym-file");
    let real = dir.join("real.ty");
    write(&real, NEEDS_FORMAT);
    let link = dir.join("link.ty");
    symlink(&real, &link).expect("create a symlink");
    let out = ended(&mut command(cc, &["fmt", utf8(&link)]));
    assert_eq!(out.code, 1, "stderr: {}", out.stderr);
    assert!(
        out.stderr.contains("symbolic link"),
        "must say the link is refused: {}",
        out.stderr,
    );
    assert_eq!(read(&real), NEEDS_FORMAT, "the real file must be untouched");
}

fn fmt_skips_symlink_inside_directory(cc: &Compiler) {
    use std::os::unix::fs::symlink;
    let dir = Scratch::new("fmt-sym-dir");
    let a = dir.join("a.ty");
    write(&a, NEEDS_FORMAT);
    // A symlink to a file outside the tree: if the walker followed it,
    // the outside file would be rewritten. The walker must skip it.
    let outside = Scratch::new("fmt-sym-outside");
    let target = outside.join("outside.ty");
    write(&target, NEEDS_FORMAT);
    let inside = dir.join("outside.ty");
    symlink(&target, &inside).expect("link into the scanned tree");
    // A symlink loop up one directory: if the walker followed it,
    // the run would never end.
    let loop_name = dir.join("loop");
    symlink(dir.path(), &loop_name).expect("link forming a loop");
    let out = ended(&mut command(cc, &["fmt", utf8(dir.path())]));
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    assert_eq!(read(&a), CANONICAL, "a.ty must be formatted");
    assert_eq!(
        read(&target),
        NEEDS_FORMAT,
        "the outside file must stay untouched",
    );
}

fn fmt_atomic_write_never_truncates_on_failure(cc: &Compiler) {
    use std::os::unix::fs::PermissionsExt;
    // Running as root bypasses 0o555 on the parent directory, so the
    // atomic rewrite would succeed and this test would spuriously fail.
    // Skip in that case — the scenario is still covered on CI, which runs
    // the native suite under an unprivileged user.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let dir = Scratch::new("fmt-readonly");
    let a = dir.join("a.ty");
    write(&a, NEEDS_FORMAT);
    // Make the parent directory read-only so the stage directory cannot
    // be created: the formatter must refuse and leave the file byte-for-byte.
    let perms_before = std::fs::metadata(dir.path()).unwrap().permissions();
    std::fs::set_permissions(dir.path(), PermissionsExt::from_mode(0o555))
        .expect("drop write permission");
    let out = ended(&mut command(cc, &["fmt", utf8(&a)]));
    // Restore write permission so the scratch cleanup works.
    std::fs::set_permissions(dir.path(), perms_before).expect("restore");
    assert_eq!(out.code, 1, "stderr: {}", out.stderr);
    assert_eq!(
        read(&a),
        NEEDS_FORMAT,
        "a failed atomic write must not touch the original bytes",
    );
}

fn fmt_stdout_write_error_is_reported(cc: &Compiler) {
    // `/dev/full` always returns ENOSPC on write; the formatter must
    // detect that instead of exiting 0 with the bytes silently dropped.
    if !Path::new("/dev/full").exists() {
        return;
    }
    let out = Ended::of({
        use std::os::fd::{FromRawFd, IntoRawFd};
        let full = std::fs::OpenOptions::new()
            .write(true)
            .open("/dev/full")
            .expect("open /dev/full");
        let mut c = cc.command();
        c.args(["fmt", "-"]).current_dir(repo_root());
        c.env_remove("TYPHOON_TIMINGS");
        c.stdin(std::process::Stdio::piped());
        // Safety: the Stdio takes ownership of the fd.
        let fd = full.into_raw_fd();
        c.stdout(unsafe { std::process::Stdio::from_raw_fd(fd) });
        run_raw_with_stdin(&mut c, NEEDS_FORMAT.as_bytes(), LIMIT)
    });
    assert_eq!(
        out.code, 1,
        "stdout write failure must be reported: stderr={}",
        out.stderr,
    );
}

fn fmt_crlf_file_round_trips(cc: &Compiler) {
    let dir = Scratch::new("fmt-crlf");
    let a = dir.join("a.ty");
    let crlf = "fn main() {\r\n    print(\"hi\");\r\n}\r\n";
    write(&a, crlf);
    let out = ended(&mut command(cc, &["fmt", utf8(&a)]));
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    // After formatting the file is pure LF.
    assert_eq!(read(&a), CANONICAL, "CRLF must be normalized to LF");
    // A second pass is a no-op.
    let out2 = ended(&mut command(cc, &["fmt", utf8(&a)]));
    assert_eq!(out2.code, 0, "stderr: {}", out2.stderr);
    assert_eq!(read(&a), CANONICAL);
}

fn run_raw_with_stdin(c: &mut Command, input: &[u8], limit: Duration) -> RawRun {
    use std::io::Write;
    use std::time::Instant;
    let mut child = c
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn typhoon");
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input);
    }
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait().expect("wait") {
            let stderr = child
                .stderr
                .take()
                .map(|mut s| {
                    let mut buf = Vec::new();
                    use std::io::Read;
                    let _ = s.read_to_end(&mut buf);
                    buf
                })
                .unwrap_or_default();
            return RawRun {
                status,
                stdout: Vec::new(),
                stderr,
            };
        }
        if started.elapsed() > limit {
            let _ = child.kill();
            panic!("typhoon fmt did not exit within {limit:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
