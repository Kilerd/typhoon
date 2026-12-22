//! Integration tests for the hidden differential dump subcommands:
//! `dump-tokens`, `dump-ast`, and `dump-hir`.

use std::path::Path;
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

#[test]
fn dump_subcommands_are_hidden_from_help() {
    let out = typhoon(&["--help"]);
    assert_eq!(code(&out), 0);
    let help = stdout(&out);
    for hidden in ["dump-tokens", "dump-ast", "dump-hir"] {
        assert!(
            !help.contains(hidden),
            "hidden subcommand `{hidden}` appeared in --help:\n{help}"
        );
    }
}

#[test]
fn dump_subcommands_report_usage_error_on_missing_file() {
    for sub in ["dump-tokens", "dump-ast", "dump-hir"] {
        let out = typhoon(&[sub, "definitely-not-here.ty"]);
        assert_eq!(code(&out), 2, "subcommand `{sub}`: {}", stderr(&out));
        assert!(stdout(&out).is_empty(), "subcommand `{sub}` wrote stdout");
        assert!(
            stderr(&out).contains("cannot read"),
            "subcommand `{sub}` stderr: {}",
            stderr(&out)
        );
    }
}

#[test]
fn dump_tokens_succeeds_and_rejects_lex_errors() {
    let ok = typhoon(&["dump-tokens", "examples/hello.ty"]);
    assert_eq!(code(&ok), 0, "stderr: {}", stderr(&ok));
    assert!(stderr(&ok).is_empty());
    let text = stdout(&ok);
    assert!(text.contains("Fn @"), "{text}");
    assert!(text.contains("Ident `main`"), "{text}");
    assert!(text.contains("Eof @"), "{text}");

    let scratch = std::env::temp_dir().join(format!(
        "typhoon-cli-dump-tokens-bad-{}.ty",
        std::process::id()
    ));
    std::fs::write(&scratch, "fn main() {\n    let s = \"unterminated;\n}\n").unwrap();
    let bad = typhoon(&["dump-tokens", scratch.to_str().unwrap()]);
    let _ = std::fs::remove_file(&scratch);
    assert_eq!(code(&bad), 1, "stderr: {}", stderr(&bad));
    assert!(stdout(&bad).is_empty(), "bad lex must not write stdout");
    assert!(stderr(&bad).contains("error:"), "{}", stderr(&bad));
}

#[test]
fn dump_ast_succeeds_and_rejects_parse_errors() {
    let ok = typhoon(&["dump-ast", "examples/hello.ty"]);
    assert_eq!(code(&ok), 0, "stderr: {}", stderr(&ok));
    assert!(stderr(&ok).is_empty());
    let text = stdout(&ok);
    assert!(text.starts_with("Module @"), "{text}");
    assert!(text.contains("FnDecl `main`"), "{text}");

    let bad = typhoon(&["dump-ast", "tests/fail/semicolon_missing.ty"]);
    assert_eq!(code(&bad), 1, "stderr: {}", stderr(&bad));
    assert!(stdout(&bad).is_empty(), "bad parse must not write stdout");
    assert!(stderr(&bad).contains("error:"), "{}", stderr(&bad));
}

#[test]
fn dump_hir_succeeds_on_multi_module_and_rejects_sema_errors() {
    let ok = typhoon(&["dump-hir", "tests/run/modules_imports/main.ty"]);
    assert_eq!(code(&ok), 0, "stderr: {}", stderr(&ok));
    assert!(stderr(&ok).is_empty());
    let text = stdout(&ok);
    assert!(text.contains("sym=ty_user_main"), "{text}");
    assert!(text.contains("mod=<entry>"), "{text}");

    let bad = typhoon(&["dump-hir", "tests/fail/undefined_name.ty"]);
    assert_eq!(code(&bad), 1, "stderr: {}", stderr(&bad));
    assert!(stdout(&bad).is_empty(), "bad sema must not write stdout");
    assert!(
        stderr(&bad).contains("cannot find value `total`"),
        "{}",
        stderr(&bad)
    );
}
