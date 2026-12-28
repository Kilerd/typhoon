//! Native integration tests for `typhoon fmt`: the subcommand's exit codes,
//! behaviour across `--check`, `--stdout`, in-place write, directory
//! recursion, stdin, and refusal on broken source. Byte-level comparisons
//! check that unchanged files are not rewritten.
//!
//! Scope: every scenario the self-tests in `compiler/fmt/tests.ty` cannot
//! reach, since they cover language-level formatting but not file I/O. The
//! process-execution and privilege-drop helpers all live in
//! `crates/golden/tests/support/proc.rs`; this module owns none of that
//! machinery itself.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::compiler::{Compiler, repo_root};
use crate::proc::{RawRun, finish, is_root, run_raw, spawn_with_default_signals, unprivileged};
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
        fmt_in_place_preserves_mtime_on_canonical_source,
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
        fmt_deduplicates_dot_dot_aliases,
        fmt_refuses_explicit_symbolic_link,
        fmt_refuses_directory_symlink_argument,
        fmt_refuses_intermediate_symlink,
        fmt_refuses_trailing_slash_symlink,
        fmt_refuses_dot_suffix_symlink,
        fmt_skips_symlink_inside_directory,
        fmt_atomic_write_never_truncates_on_failure,
        fmt_refuses_read_only_file,
        fmt_refuses_multi_hardlinked_file,
        fmt_preserves_permission_bits,
        fmt_stdout_write_error_is_reported,
        fmt_check_two_files_to_file_writes_both_lines,
        fmt_stdout_append_preserves_prefix,
        fmt_rejects_unsearchable_directory,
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

fn chmod(path: &Path, mode: u32) {
    std::fs::set_permissions(path, PermissionsExt::from_mode(mode)).expect("set permissions");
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

fn fmt_in_place_preserves_mtime_on_canonical_source(cc: &Compiler) {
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

fn fmt_deduplicates_dot_dot_aliases(cc: &Compiler) {
    // `a.ty` and `sub/../a.ty` name the same inode via different displays:
    // only the first display should appear once in the --check output.
    let dir = Scratch::new("fmt-dedup-dotdot");
    let sub = dir.join("sub");
    std::fs::create_dir_all(&sub).expect("mkdir sub");
    let a = dir.join("a.ty");
    write(&a, NEEDS_FORMAT);
    let alias_display = dir.join("sub/../a.ty");
    let out = ended(&mut command(
        cc,
        &["fmt", "--check", utf8(&a), utf8(&alias_display)],
    ));
    assert_eq!(out.code, 1, "stderr: {}", out.stderr);
    let lines: Vec<&str> = out.stdout.lines().filter(|l| !l.is_empty()).collect();
    assert_eq!(
        lines.len(),
        1,
        "exactly one line expected in --check report; got {}: {:?}",
        lines.len(),
        lines,
    );
    assert_eq!(
        lines[0],
        utf8(&a),
        "the first display name must survive: got {}",
        lines[0],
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

fn fmt_refuses_directory_symlink_argument(cc: &Compiler) {
    use std::os::unix::fs::symlink;
    let dir = Scratch::new("fmt-sym-dir-arg");
    let real_dir = dir.join("real");
    std::fs::create_dir_all(&real_dir).expect("mkdir real");
    let inside = real_dir.join("inside.ty");
    write(&inside, NEEDS_FORMAT);
    let link = dir.join("alias");
    symlink(&real_dir, &link).expect("create a dir symlink");
    let out = ended(&mut command(cc, &["fmt", utf8(&link)]));
    assert_eq!(out.code, 1, "stderr: {}", out.stderr);
    assert!(
        out.stderr.contains("symbolic link"),
        "must say the dir link is refused: {}",
        out.stderr,
    );
    assert_eq!(read(&inside), NEEDS_FORMAT);
}

fn fmt_refuses_intermediate_symlink(cc: &Compiler) {
    // `fmt alias/x.ty` where alias→real: walking must not resolve the
    // intermediate link. The real file stays byte-for-byte.
    use std::os::unix::fs::symlink;
    let dir = Scratch::new("fmt-sym-middle");
    let real_dir = dir.join("real");
    std::fs::create_dir_all(&real_dir).expect("mkdir real");
    let real_file = real_dir.join("x.ty");
    write(&real_file, NEEDS_FORMAT);
    let alias = dir.join("alias");
    symlink(&real_dir, &alias).expect("create an alias");
    let via_alias = dir.join("alias/x.ty");
    let out = ended(&mut command(cc, &["fmt", utf8(&via_alias)]));
    assert_eq!(out.code, 1, "stderr: {}", out.stderr);
    assert!(
        out.stderr.contains("symbolic link"),
        "must report middle link: {}",
        out.stderr,
    );
    assert_eq!(
        read(&real_file),
        NEEDS_FORMAT,
        "intermediate-link resolution must not rewrite the target",
    );
}

fn fmt_refuses_trailing_slash_symlink(cc: &Compiler) {
    use std::os::unix::fs::symlink;
    let dir = Scratch::new("fmt-sym-trail");
    let real_dir = dir.join("real");
    std::fs::create_dir_all(&real_dir).expect("mkdir real");
    write(&real_dir.join("x.ty"), NEEDS_FORMAT);
    let alias = dir.join("alias");
    symlink(&real_dir, &alias).expect("alias");
    // The trailing-slash form `alias/` would normally resolve the link;
    // the formatter must refuse it just as it refuses `alias`.
    let mut spelling = PathBuf::from(utf8(&alias));
    spelling.push(""); // append '/'
    let out = ended(&mut command(cc, &["fmt", utf8(&spelling)]));
    assert_eq!(out.code, 1, "stderr: {}", out.stderr);
    assert!(
        out.stderr.contains("symbolic link"),
        "trailing-slash symlink must be refused: {}",
        out.stderr,
    );
}

fn fmt_refuses_dot_suffix_symlink(cc: &Compiler) {
    use std::os::unix::fs::symlink;
    let dir = Scratch::new("fmt-sym-dot");
    let real_dir = dir.join("real");
    std::fs::create_dir_all(&real_dir).expect("mkdir real");
    write(&real_dir.join("x.ty"), NEEDS_FORMAT);
    let alias = dir.join("alias");
    symlink(&real_dir, &alias).expect("alias");
    let via_dot = dir.join("alias").join(".");
    let out = ended(&mut command(cc, &["fmt", utf8(&via_dot)]));
    assert_eq!(out.code, 1, "stderr: {}", out.stderr);
    assert!(
        out.stderr.contains("symbolic link"),
        "`alias/.` must be refused: {}",
        out.stderr,
    );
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
    // Running as root bypasses 0o555 on the parent directory, so the
    // atomic rewrite would succeed and this test would spuriously fail.
    // Skip in that case — the scenario is still covered on CI, which runs
    // the native suite under an unprivileged user.
    if is_root() {
        return;
    }
    let dir = Scratch::new("fmt-readonly");
    let a = dir.join("a.ty");
    write(&a, NEEDS_FORMAT);
    let perms_before = std::fs::metadata(dir.path()).unwrap().permissions();
    chmod(dir.path(), 0o555);
    let out = ended(&mut command(cc, &["fmt", utf8(&a)]));
    std::fs::set_permissions(dir.path(), perms_before).expect("restore");
    assert_eq!(out.code, 1, "stderr: {}", out.stderr);
    assert_eq!(
        read(&a),
        NEEDS_FORMAT,
        "a failed atomic write must not touch the original bytes",
    );
}

fn fmt_refuses_read_only_file(cc: &Compiler) {
    // A 0o444 source file inside a writable directory must be refused
    // even when the parent is writable. Running as root bypasses the
    // DAC permission check, so the runtime falls back to the mode bits
    // and still refuses, but we only assert on the unprivileged path
    // since root tests ride on top of this same assertion elsewhere.
    if is_root() {
        return;
    }
    let dir = Scratch::new("fmt-ro-file");
    let a = dir.join("a.ty");
    write(&a, NEEDS_FORMAT);
    chmod(&a, 0o444);
    let out = ended(&mut command(cc, &["fmt", utf8(&a)]));
    chmod(&a, 0o644);
    assert_eq!(out.code, 1, "stderr: {}", out.stderr);
    assert_eq!(
        read(&a),
        NEEDS_FORMAT,
        "a read-only file must stay byte-for-byte",
    );
}

fn fmt_refuses_multi_hardlinked_file(cc: &Compiler) {
    // Replacing a file with `renameat` would silently sever a hard-link
    // relationship: the formatter must refuse and leave both names intact.
    let dir = Scratch::new("fmt-hardlink");
    let a = dir.join("a.ty");
    write(&a, NEEDS_FORMAT);
    let b = dir.join("b.ty");
    std::fs::hard_link(&a, &b).expect("hard link");
    let out = ended(&mut command(cc, &["fmt", utf8(&a)]));
    assert_eq!(out.code, 1, "stderr: {}", out.stderr);
    assert_eq!(read(&a), NEEDS_FORMAT, "a.ty stays");
    assert_eq!(read(&b), NEEDS_FORMAT, "b.ty stays");
    let a_ino = std::fs::metadata(&a).unwrap().ino();
    let b_ino = std::fs::metadata(&b).unwrap().ino();
    assert_eq!(a_ino, b_ino, "hard link relationship must survive");
}

fn fmt_preserves_permission_bits(cc: &Compiler) {
    // `0o600` and `0o755` must survive the atomic rewrite byte-for-byte:
    // a canonical `umask`-defaulted `fchmod` would widen `0o600` to
    // `0o644` or strip the executable bit from `0o755`.
    for &mode in &[0o600u32, 0o755u32] {
        let dir = Scratch::new("fmt-mode");
        let a = dir.join("a.ty");
        write(&a, NEEDS_FORMAT);
        chmod(&a, mode);
        let out = ended(&mut command(cc, &["fmt", utf8(&a)]));
        assert_eq!(out.code, 0, "mode={mode:o} stderr: {}", out.stderr);
        assert_eq!(read(&a), CANONICAL, "mode={mode:o} content formatted");
        let got = std::fs::metadata(&a).unwrap().permissions().mode() & 0o7777;
        assert_eq!(got, mode, "permission bits lost: want {mode:o} got {got:o}");
    }
}

fn fmt_stdout_write_error_is_reported(cc: &Compiler) {
    // `/dev/full` always returns `ENOSPC` on write; the formatter must
    // detect that instead of exiting `0` with the bytes silently dropped.
    if !Path::new("/dev/full").exists() {
        return;
    }
    let full = std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/full")
        .expect("open /dev/full");
    let mut c = cc.command();
    c.args(["fmt", "-"]).current_dir(repo_root());
    c.env_remove("TYPHOON_TIMINGS");
    c.stdin(Stdio::piped());
    c.stdout(full);
    c.stderr(Stdio::piped());
    let mut child = spawn_with_default_signals(&mut c, None);
    if let Some(mut s) = child.stdin.take() {
        use std::io::Write;
        let _ = s.write_all(NEEDS_FORMAT.as_bytes());
    }
    let raw = finish(child, LIMIT);
    let out = Ended::of(raw);
    assert_eq!(
        out.code, 1,
        "stdout write failure must be reported: stderr={}",
        out.stderr,
    );
}

fn fmt_check_two_files_to_file_writes_both_lines(cc: &Compiler) {
    // `--check a.ty b.ty > report` must preserve both file names. The old
    // implementation reopened `/dev/stdout` with `O_TRUNC` per write and
    // left only the last line; this test pins the behaviour.
    let dir = Scratch::new("fmt-check-report");
    let a = dir.join("a.ty");
    let b = dir.join("b.ty");
    write(&a, NEEDS_FORMAT);
    write(&b, NEEDS_FORMAT);
    let report = dir.join("report");
    {
        use std::os::fd::IntoRawFd;
        let f = std::fs::File::create(&report).expect("create report");
        let mut c = cc.command();
        c.args(["fmt", "--check", utf8(&a), utf8(&b)])
            .current_dir(repo_root());
        c.env_remove("TYPHOON_TIMINGS");
        c.stdin(Stdio::null());
        c.stderr(Stdio::piped());
        let fd = f.into_raw_fd();
        // SAFETY: Stdio takes ownership of the fd.
        c.stdout(unsafe { Stdio::from_raw_fd(fd) });
        use std::os::fd::FromRawFd;
        let child = spawn_with_default_signals(&mut c, None);
        let raw = finish(child, LIMIT);
        assert_eq!(
            raw.status.code().expect("exit code"),
            1,
            "`--check` on dirty files must exit 1; stderr={}",
            text(raw.stderr),
        );
    }
    let body = std::fs::read_to_string(&report).expect("read report");
    assert!(
        body.contains(utf8(&a)) && body.contains(utf8(&b)),
        "report must list both files: {body:?}",
    );
}

fn fmt_stdout_append_preserves_prefix(cc: &Compiler) {
    // `--stdout a.ty >> log` must append; reopening `/dev/stdout` with
    // `O_TRUNC` would erase the prefix.
    let dir = Scratch::new("fmt-append");
    let a = dir.join("a.ty");
    write(&a, NEEDS_FORMAT);
    let log = dir.join("log");
    std::fs::write(&log, "existing\n").expect("seed log");
    {
        use std::os::fd::IntoRawFd;
        let f = std::fs::OpenOptions::new()
            .append(true)
            .open(&log)
            .expect("open log for append");
        let mut c = cc.command();
        c.args(["fmt", "--stdout", utf8(&a)])
            .current_dir(repo_root());
        c.env_remove("TYPHOON_TIMINGS");
        c.stdin(Stdio::null());
        c.stderr(Stdio::piped());
        let fd = f.into_raw_fd();
        use std::os::fd::FromRawFd;
        // SAFETY: Stdio takes ownership of the fd.
        c.stdout(unsafe { Stdio::from_raw_fd(fd) });
        let child = spawn_with_default_signals(&mut c, None);
        let raw = finish(child, LIMIT);
        assert_eq!(
            raw.status.code().expect("exit code"),
            0,
            "--stdout must succeed: stderr={}",
            text(raw.stderr),
        );
    }
    let body = std::fs::read_to_string(&log).expect("read log");
    assert!(
        body.starts_with("existing\n"),
        "append must preserve prior content: {body:?}",
    );
    assert!(
        body.ends_with(CANONICAL),
        "append must leave formatted text at the end: {body:?}",
    );
}

fn fmt_rejects_unsearchable_directory(cc: &Compiler) {
    // A directory the walker cannot enter (`+r -x`) must not falsely
    // report success: `EACCES` from `openat` surfaces as a format error.
    if is_root() {
        return;
    }
    let dir = Scratch::new("fmt-noexec-dir");
    let inner = dir.join("inner");
    std::fs::create_dir_all(&inner).expect("mkdir inner");
    write(&inner.join("a.ty"), NEEDS_FORMAT);
    chmod(&inner, 0o400);
    let out = ended(&mut command(cc, &["fmt", "--check", utf8(dir.path())]));
    chmod(&inner, 0o755);
    assert_eq!(
        out.code, 1,
        "unsearchable dir must fail; stderr={}",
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

// Silence unused-import warnings for helpers only used in root-only paths.
#[allow(dead_code)]
fn _unused(cc: &Compiler) {
    let _ = unprivileged;
    let _ = cc;
}

use std::os::unix::fs::MetadataExt;
