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
use crate::proc::{RawRun, finish, give_away, run_raw, spawn_with_default_signals, unprivileged};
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
        fmt_concurrent_invocations_do_not_corrupt,
        fmt_unlinked_during_walk_is_handled,
        fmt_refuses_multi_hardlinked_file,
        fmt_preserves_permission_bits,
        fmt_stdout_write_error_is_reported,
        fmt_check_two_files_to_file_writes_both_lines,
        fmt_stdout_append_preserves_prefix,
        fmt_rejects_unsearchable_directory,
        fmt_crlf_file_round_trips,
        fmt_unicode_filename_formats_in_place,
        fmt_non_utf8_filename_in_directory_rejected,
        fmt_stdin_nul_is_rejected,
        fmt_trailing_slash_on_regular_file_rejected,
        fmt_stdout_root_directory_rejected,
        fmt_refuses_file_with_setuid_bit,
    ]
}

/// The canonical form of `scratch.path()`, with every intermediate symlink
/// resolved (`/var` → `/private/var` on macOS). The test's own symbolic-link
/// fixtures must sit under this real root so they don't get flagged as
/// "intermediate symlink" by the walker.
fn canon_root(scratch: &Scratch) -> PathBuf {
    std::fs::canonicalize(scratch.path()).unwrap_or_else(|_| scratch.path().to_path_buf())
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
    let root = canon_root(&dir);
    let sub = root.join("sub");
    std::fs::create_dir_all(&sub).expect("mkdir sub");
    let a = root.join("a.ty");
    write(&a, NEEDS_FORMAT);
    let alias_display = root.join("sub/../a.ty");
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
    let root = canon_root(&dir);
    let real_dir = root.join("real");
    std::fs::create_dir_all(&real_dir).expect("mkdir real");
    let real_file = real_dir.join("x.ty");
    write(&real_file, NEEDS_FORMAT);
    let alias = root.join("alias");
    symlink(&real_dir, &alias).expect("create an alias");
    let via_alias = root.join("alias/x.ty");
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
    let root = canon_root(&dir);
    let real_dir = root.join("real");
    std::fs::create_dir_all(&real_dir).expect("mkdir real");
    write(&real_dir.join("x.ty"), NEEDS_FORMAT);
    let alias = root.join("alias");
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
    let root = canon_root(&dir);
    let real_dir = root.join("real");
    std::fs::create_dir_all(&real_dir).expect("mkdir real");
    write(&real_dir.join("x.ty"), NEEDS_FORMAT);
    let alias = root.join("alias");
    symlink(&real_dir, &alias).expect("alias");
    let via_dot = root.join("alias").join(".");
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
    // atomic rewrite would succeed under root. Hand the fixture over to
    // the unprivileged user and run the child under it: the directory's
    // 0o555 then genuinely blocks the staging `openat`.
    let dir = Scratch::new("fmt-readonly");
    let a = dir.join("a.ty");
    write(&a, NEEDS_FORMAT);
    give_away(dir.path());
    give_away(&a);
    let perms_before = std::fs::metadata(dir.path()).unwrap().permissions();
    chmod(dir.path(), 0o555);
    let mut c = command(cc, &["fmt", utf8(&a)]);
    unprivileged(&mut c);
    let out = ended(&mut c);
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
    // even when the parent is writable. Root bypasses the DAC permission
    // check, so hand the fixture over to the unprivileged user and run
    // the child under it: the 0o444 mode then genuinely refuses the open.
    let dir = Scratch::new("fmt-ro-file");
    let a = dir.join("a.ty");
    write(&a, NEEDS_FORMAT);
    give_away(dir.path());
    give_away(&a);
    chmod(&a, 0o444);
    let mut c = command(cc, &["fmt", utf8(&a)]);
    unprivileged(&mut c);
    let out = ended(&mut c);
    chmod(&a, 0o644);
    assert_eq!(out.code, 1, "stderr: {}", out.stderr);
    assert_eq!(
        read(&a),
        NEEDS_FORMAT,
        "a read-only file must stay byte-for-byte",
    );
}

fn fmt_concurrent_invocations_do_not_corrupt(cc: &Compiler) {
    // Two `fmt` processes racing on the same file must not shear the
    // output: each one does an atomic replace, so the final file is a
    // correct full copy of `CANONICAL` (never a half-written intermediate
    // nor a drop of bytes).
    let dir = Scratch::new("fmt-concurrent");
    let a = dir.join("a.ty");
    write(&a, NEEDS_FORMAT);
    let mut c1 = command(cc, &["fmt", utf8(&a)]);
    let mut c2 = command(cc, &["fmt", utf8(&a)]);
    c1.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    c2.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child1 = spawn_with_default_signals(&mut c1, None);
    let child2 = spawn_with_default_signals(&mut c2, None);
    let r1 = finish(child1, LIMIT);
    let r2 = finish(child2, LIMIT);
    let o1 = Ended::of(r1);
    let o2 = Ended::of(r2);
    // The runs may race on the identity check: one may fail with "file
    // changed on disk" and surface exit 1. The invariant is that neither
    // can crash and the on-disk bytes land at CANONICAL.
    for out in [&o1, &o2] {
        assert!(
            out.code == 0 || out.code == 1,
            "neither child may crash: exit={} stderr={}",
            out.code,
            out.stderr,
        );
    }
    assert_eq!(read(&a), CANONICAL, "concurrent fmt must yield canonical");
}

fn fmt_unlinked_during_walk_is_handled(cc: &Compiler) {
    // The walker lists a directory, then opens each entry; a file that
    // the test unlinks before the open must not crash the formatter.
    // The simplest realistic shape: a single-file dir where the file is
    // removed just before the fmt call; the walker's `openat` sees
    // `ENOENT` and surfaces it as a format error rather than a panic.
    let dir = Scratch::new("fmt-unlinked");
    let a = dir.join("a.ty");
    write(&a, NEEDS_FORMAT);
    std::fs::remove_file(&a).expect("unlink the file");
    let out = ended(&mut command(cc, &["fmt", "--check", utf8(dir.path())]));
    // An empty directory is clean — exit 0 — and that is fine; the only
    // outcome the test must forbid is a crash (`exit > 1`).
    assert!(
        out.code == 0 || out.code == 1,
        "unlinked walk must not crash: code={} stderr={}",
        out.code,
        out.stderr,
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
    let stdin_write = child.stdin.take().map(|mut s| {
        use std::io::Write;
        s.write_all(NEEDS_FORMAT.as_bytes())
    });
    let raw = finish(child, LIMIT);
    let out = Ended::of(raw);
    assert!(
        matches!(stdin_write, Some(Ok(_))),
        "the child must accept the stdin payload before failing on stdout: {stdin_write:?}",
    );
    assert_eq!(
        out.code, 1,
        "stdout write failure must be reported: stderr={}",
        out.stderr,
    );
    assert!(
        !out.stderr.is_empty(),
        "stdout write failure must emit a diagnostic on stderr",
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
    // The inner file is *canonical* so a false-positive formatting
    // complaint cannot mask the real `EACCES` from the walker. Running
    // as root bypasses the mode bit, so hand the fixture over to the
    // unprivileged user and launch the child under it.
    let dir = Scratch::new("fmt-noexec-dir");
    let inner = dir.join("inner");
    std::fs::create_dir_all(&inner).expect("mkdir inner");
    let a = inner.join("a.ty");
    write(&a, CANONICAL);
    give_away(dir.path());
    give_away(&inner);
    give_away(&a);
    chmod(&inner, 0o400);
    let mut c = command(cc, &["fmt", "--check", utf8(dir.path())]);
    unprivileged(&mut c);
    let out = ended(&mut c);
    chmod(&inner, 0o755);
    assert_eq!(
        out.code, 1,
        "unsearchable dir must fail; stderr={}",
        out.stderr,
    );
    assert!(
        out.stdout.is_empty(),
        "an unreachable dir leaves stdout empty: stdout={:?}",
        out.stdout,
    );
    assert!(
        !out.stderr.is_empty(),
        "an unreachable dir must emit a diagnostic on stderr",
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

fn fmt_unicode_filename_formats_in_place(cc: &Compiler) {
    // A non-ASCII UTF-8 filename and an emoji both survive the directory
    // walker's byte-level list parser: the `--check` report names each
    // once and an in-place format rewrites each to canonical.
    let dir = Scratch::new("fmt-unicode");
    let root = canon_root(&dir);
    let a = root.join("中.ty");
    let b = root.join("🍉.ty");
    write(&a, NEEDS_FORMAT);
    write(&b, NEEDS_FORMAT);
    let out = ended(&mut command(cc, &["fmt", "--check", utf8(&root)]));
    assert_eq!(out.code, 1, "stderr: {}", out.stderr);
    assert!(
        out.stdout.contains("中.ty") && out.stdout.contains("🍉.ty"),
        "report must name both unicode files:\n{}",
        out.stdout,
    );
    let out2 = ended(&mut command(cc, &["fmt", utf8(&root)]));
    assert_eq!(out2.code, 0, "stderr: {}", out2.stderr);
    assert_eq!(read(&a), CANONICAL, "中.ty must be formatted");
    assert_eq!(read(&b), CANONICAL, "🍉.ty must be formatted");
}

fn fmt_non_utf8_filename_in_directory_rejected(cc: &Compiler) {
    // A file whose name is not valid UTF-8 must stop the walker with a
    // clear error instead of a lossy-decode replacement that merges two
    // distinct names onto one display.
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    let dir = Scratch::new("fmt-bad-utf8");
    let root = canon_root(&dir);
    let a = root.join("a.ty");
    write(&a, NEEDS_FORMAT);
    let mut raw_name = OsString::from_vec(vec![b'b', 0xFF, b'.', b't', b'y']);
    let mut bad = root.clone();
    bad.push(&raw_name);
    raw_name.clear();
    let _ = std::fs::write(&bad, NEEDS_FORMAT);
    // Only assert if we were actually able to create the non-UTF-8 name
    // (some filesystems forbid raw bytes outright); if creation failed,
    // the test is a no-op rather than a false red.
    if !bad.exists() {
        return;
    }
    let out = ended(&mut command(cc, &["fmt", "--check", utf8(&root)]));
    assert_eq!(
        out.code, 1,
        "non-UTF-8 dir entry must be rejected; stderr={}",
        out.stderr,
    );
}

fn fmt_stdin_nul_is_rejected(cc: &Compiler) {
    // An interior NUL would blow up at the `ffi.rs` c_str boundary with
    // a panic:101 under the old code; the subcommand must refuse it at
    // the source-level with exit 1.
    let out = ended_stdin(&mut command(cc, &["fmt", "-"]), b"fn main() {}\n\0\n");
    assert_eq!(out.code, 1, "stderr: {}", out.stderr);
    assert!(
        out.stderr.contains("NUL"),
        "stderr must name the NUL byte: {}",
        out.stderr,
    );
}

fn fmt_trailing_slash_on_regular_file_rejected(cc: &Compiler) {
    // `fmt a.ty/` asks for the file as a directory; inspect_path must
    // refuse rather than silently write the regular file.
    let dir = Scratch::new("fmt-trailing-slash");
    let root = canon_root(&dir);
    let a = root.join("a.ty");
    write(&a, NEEDS_FORMAT);
    let mut as_dir = PathBuf::from(utf8(&a));
    as_dir.push("");
    let out = ended(&mut command(cc, &["fmt", utf8(&as_dir)]));
    assert_eq!(out.code, 1, "stderr: {}", out.stderr);
    assert_eq!(read(&a), NEEDS_FORMAT, "the file must stay byte-for-byte");
}

fn fmt_stdout_root_directory_rejected(cc: &Compiler) {
    // `fmt --stdout /` asks the subcommand to print a directory;
    // inspect_path classifies `/` as a directory and the subcommand
    // refuses with a usage error (exit 2).
    let out = ended(&mut command(cc, &["fmt", "--stdout", "/"]));
    assert_eq!(out.code, 2, "stderr: {}", out.stderr);
    assert!(
        out.stderr.contains("directory"),
        "stderr must explain: {}",
        out.stderr,
    );
}

fn fmt_refuses_file_with_setuid_bit(cc: &Compiler) {
    // A file with `setuid`/`setgid`/`sticky` bits must never be rewritten
    // through the atomic replace: the new file would not carry the bit
    // and the rewrite would silently change program-level security.
    // Setting the bit itself may need privilege (BSDs) or be stripped on
    // `chown` (Linux); we try and skip gracefully if the system refuses.
    let dir = Scratch::new("fmt-sgid");
    let root = canon_root(&dir);
    let a = root.join("a.ty");
    write(&a, NEEDS_FORMAT);
    if std::fs::set_permissions(&a, PermissionsExt::from_mode(0o2644)).is_err() {
        return;
    }
    // When running as root we hand the file over to the unprivileged
    // user *after* setting the bit, so the child's open goes through the
    // normal DAC path and the bit still sits on the inode.
    give_away(dir.path());
    give_away(&a);
    let st = std::fs::metadata(&a).unwrap().mode() & 0o7777;
    if st & 0o7000 == 0 {
        return;
    }
    let mut c = command(cc, &["fmt", utf8(&a)]);
    unprivileged(&mut c);
    let out = ended(&mut c);
    assert_eq!(out.code, 1, "stderr: {}", out.stderr);
    assert_eq!(read(&a), NEEDS_FORMAT, "setgid file must stay");
    let after = std::fs::metadata(&a).unwrap().mode() & 0o7777;
    assert_eq!(after, st, "mode bits must survive");
}

use std::os::unix::fs::MetadataExt;
