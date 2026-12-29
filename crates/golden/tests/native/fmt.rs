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
        fmt_root_refuses_read_only_file,
        fmt_unprivileged_preserves_non_supplementary_gid_in_setgid_dir,
        fmt_reads_through_search_only_ancestor,
        fmt_refuses_multi_hardlinked_file,
        fmt_preserves_permission_bits,
        fmt_stdout_write_error_is_reported,
        fmt_check_two_files_to_file_writes_both_lines,
        fmt_stdout_append_preserves_prefix,
        fmt_rejects_unsearchable_directory,
        fmt_crlf_file_round_trips,
        fmt_pattern_forms_keep_their_meaning,
        fmt_unicode_filename_formats_in_place,
        fmt_non_utf8_filename_in_directory_rejected,
        fmt_stdin_nul_is_rejected,
        fmt_trailing_slash_on_regular_file_rejected,
        fmt_stdout_root_directory_rejected,
        fmt_refuses_file_with_setuid_bit,
        fmt_succeeds_under_restrictive_umask,
    ]
}

/// The canonical form of `scratch.path()`, with every intermediate symlink
/// resolved (`/var` → `/private/var` on macOS). The test's own symbolic-link
/// fixtures must sit under this real root so they don't get flagged as
/// "intermediate symlink" by the walker. **Every** test routes its paths
/// through this helper (never the raw `scratch.path()`), so a macOS tmpdir
/// never becomes "intermediate symlink" in the walker's eyes. We never
/// canonicalize the target path itself — only the scratch root — so the
/// walker still sees the suffix the test crafted (e.g. a trailing `/`,
/// a `..`, or a symlink leaf).
fn canon_root(scratch: &Scratch) -> PathBuf {
    std::fs::canonicalize(scratch.path())
        .unwrap_or_else(|e| panic!("canonicalize {}: {e}", scratch.path().display()))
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
    let root = canon_root(&dir);
    let a = root.join("a.ty");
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
    let root = canon_root(&dir);
    let a = root.join("a.ty");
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
    let root = canon_root(&dir);
    let a = root.join("a.ty");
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
    let root = canon_root(&dir);
    let a = root.join("a.ty");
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
    let root = canon_root(&dir);
    let nested: PathBuf = root.join("nested");
    std::fs::create_dir_all(&nested).expect("mkdir nested");
    let a = root.join("a.ty");
    let b = nested.join("b.ty");
    write(&a, NEEDS_FORMAT);
    write(&b, NEEDS_FORMAT);
    // Hidden entries must be skipped: this file would not even parse.
    let hidden_dir = root.join(".hidden");
    std::fs::create_dir_all(&hidden_dir).expect("mkdir hidden");
    write(&hidden_dir.join("skip.ty"), "@@not valid@@\n");
    let out = ended(&mut command(cc, &["fmt", utf8(root.as_path())]));
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    assert_eq!(read(&a), CANONICAL, "a.ty must be formatted");
    assert_eq!(read(&b), CANONICAL, "nested/b.ty must be formatted");
}

fn fmt_rejects_syntax_errors(cc: &Compiler) {
    let dir = Scratch::new("fmt-bad");
    let root = canon_root(&dir);
    let a = root.join("a.ty");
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
    let root = canon_root(&dir);
    let a = root.join("a.ty");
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
    for needle in ["--check", "--stdout", "--color", "<PATH>..."] {
        assert!(
            out.stdout.contains(needle),
            "help missing `{needle}`:\n{}",
            out.stdout,
        );
    }
}

fn fmt_in_place_preserves_mtime_on_canonical_source(cc: &Compiler) {
    let dir = Scratch::new("fmt-mtime");
    let root = canon_root(&dir);
    let a = root.join("a.ty");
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
    let root = canon_root(&dir);
    let target = root.join("target");
    std::fs::create_dir_all(&target).expect("mkdir target");
    let inside = target.join("skip.ty");
    // A file that would not parse: if the walker descended, the whole run
    // would fail. Its presence here proves `target/` is skipped.
    write(&inside, "@@ invalid @@\n");
    let visible = root.join("ok.ty");
    write(&visible, NEEDS_FORMAT);
    let out = ended(&mut command(cc, &["fmt", utf8(root.as_path())]));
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
    let root = canon_root(&dir);
    let a = root.join("a.ty");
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
    let root = canon_root(&dir);
    let a = root.join("a.ty");
    write(&a, NEEDS_FORMAT);
    let out = ended(&mut command(
        cc,
        &["fmt", "--check", utf8(&a), utf8(&a), utf8(root.as_path())],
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

/// Guards, arms without braces, `if let` and `while let`, with as few spaces
/// as they can have, no indentation and CRLF line ends.
const PATTERNS: &str = "\
union Tok{
Num(int)
Word(text:str,at:int)
End
}
fn name(tok:Tok,words:list<str>)->str{
match tok{
# Before an arm.
Tok.Num(n)if n==0=>\"zero\",
Tok.Num(-1)=>\"minus\",Tok.Num(_)=>\"number\",
Tok.Word(text=text, ..)if(
text in words# In a guard.
and len(words)==1
)=>(if let True=text==\"x\"{ \"x!\" }else{ text }),
Tok.Word(..)=>{ \"word\" },
_=>\"end\"
}
}
fn main(){
for tok in[Tok.Num(0),Tok.Num(-1),Tok.Num(7),Tok.Word(text=\"x\",at=1),Tok.Word(text=\"y\",at=2),Tok.End]{
print(name(tok,[\"x\"]));
}
let mut n=0;
while let 0|1|2=n{ n+=1; }
if let 4=n{}else if let(3,m)=(n,-n){ print(m); }
}
";

const PATTERNS_FORMATTED: &str = "\
union Tok {
    Num(int)
    Word(text: str, at: int)
    End
}
fn name(tok: Tok, words: list<str>) -> str {
    match tok {
        # Before an arm.
        Tok.Num(n) if n == 0 => \"zero\",
        Tok.Num(-1) => \"minus\", Tok.Num(_) => \"number\",
        Tok.Word(text=text, ..) if (
            text in words  # In a guard.
            and len(words) == 1
        ) => (if let True = text == \"x\" { \"x!\" } else { text }),
        Tok.Word(..) => { \"word\" },
        _ => \"end\"
    }
}
fn main() {
    for tok in [Tok.Num(0), Tok.Num(-1), Tok.Num(7), Tok.Word(text=\"x\", at=1), Tok.Word(text=\"y\", at=2), Tok.End] {
        print(name(tok, [\"x\"]));
    }
    let mut n = 0;
    while let 0 | 1 | 2 = n { n += 1; }
    if let 4 = n {} else if let (3, m) = (n, -n) { print(m); }
}
";

fn fmt_pattern_forms_keep_their_meaning(cc: &Compiler) {
    let dir = Scratch::new("fmt-patterns");
    let root = canon_root(&dir);
    let a = root.join("a.ty");
    write(&a, &PATTERNS.replace('\n', "\r\n"));
    let shown = "zero\nminus\nnumber\nx!\nword\nend\n-3\n";
    for _ in 0..2 {
        let ran = ended(&mut command(cc, &["run", utf8(&a)]));
        assert_eq!(ran.code, 0, "stderr: {}", ran.stderr);
        assert_eq!(ran.stdout, shown);
        let out = ended(&mut command(cc, &["fmt", utf8(&a)]));
        assert_eq!(out.code, 0, "stderr: {}", out.stderr);
        assert_eq!(read(&a), PATTERNS_FORMATTED);
    }
    let out = ended(&mut command(cc, &["fmt", "--check", utf8(&a)]));
    assert_eq!(out.code, 0, "stdout: {}", out.stdout);
    // A source that the parser rejects is left alone.
    let broken = PATTERNS.replace("=>{ \"word\" },", "=>\"word\"");
    write(&a, &broken);
    let out = ended(&mut command(cc, &["fmt", utf8(&a)]));
    assert_eq!(out.code, 1, "stderr: {}", out.stderr);
    assert!(
        out.stderr
            .contains("expected `,` after the match arm, found `_`"),
        "stderr: {}",
        out.stderr
    );
    assert_eq!(read(&a), broken);
}

#[path = "fmt_safety.rs"]
mod safety;
use safety::*;
