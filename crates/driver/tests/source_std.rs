//! Diagnostic-preservation regressions for the unified single-source loader
//! pipeline (RFC-0012 §4.2 #2, §4.7 #2, §4.9 #1).

mod common;

use std::fs;
use std::path::PathBuf;

use common::Scratch;
use typhoon_driver::{BuildOptions, DriverError, check_path, compile_source, compile_to_ir};

fn write_file(dir: &Scratch, rel: &str, contents: &str) -> PathBuf {
    let path = dir.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dir");
    }
    fs::write(&path, contents).expect("write test file");
    path
}

fn compile_errors(result: Result<impl std::fmt::Debug, DriverError>) -> Vec<String> {
    match result {
        Err(DriverError::Compile(diags)) => diags,
        other => panic!("expected DriverError::Compile, got {other:?}"),
    }
}

/// Runs all three single-file entry points (`compile_to_ir`, `compile_source`,
/// `typhoon_codegen_wasm::compile_to_wasm`) and asserts they produce identical
/// diagnostic lists.
fn single_file_errors(name: &str, src: &str) -> Vec<String> {
    let ir_diags = compile_errors(compile_to_ir(name, src));
    let src_diags = compile_errors(compile_source(name, src, &BuildOptions::default()));
    let wasm_diags = typhoon_codegen_wasm::compile_to_wasm(name, src)
        .expect_err("expected single-file wasm compilation to fail");
    assert_eq!(
        src_diags, ir_diags,
        "compile_source disagreed with compile_to_ir"
    );
    assert_eq!(
        wasm_diags, ir_diags,
        "compile_to_wasm disagreed with compile_to_ir"
    );
    ir_diags
}

#[test]
fn single_file_import_and_type_error_both_reported_in_order() {
    // RFC-0012 §4.9 #1 regression 1.
    let src = "\
import helper

fn main() {
    let x: str = 1
}
";
    let diags = single_file_errors("main.ty", src);
    assert_eq!(diags.len(), 2, "got diagnostics:\n{}", diags.join("\n"));
    assert!(
        diags[0].contains("cannot find module `helper`")
            && diags[0].contains("no modules are loaded")
            && diags[0].contains("compile the entry file by path to load its imports"),
        "unexpected first diagnostic:\n{}",
        diags[0]
    );
    assert!(
        diags[1].contains("mismatched types"),
        "unexpected second diagnostic:\n{}",
        diags[1]
    );
}

#[test]
fn single_file_import_and_syntax_error_reports_only_syntax_error() {
    // RFC-0012 §4.9 #1 regression 2.
    let src = "\
import helper

def main() {}
";
    let diags = single_file_errors("main.ty", src);
    assert_eq!(diags.len(), 1, "got diagnostics:\n{}", diags.join("\n"));
    assert!(
        diags[0].contains("`fn`"),
        "expected syntax error diagnostic:\n{}",
        diags[0]
    );
    assert!(
        !diags[0].contains("cannot find module"),
        "import error leaked past syntax error:\n{}",
        diags[0]
    );
}

#[test]
fn single_file_std_nope_and_std_eq_preserves_order_and_reports_once() {
    // RFC-0012 §4.9 #1 regression 3: `std.nope` precedes `std.Eq` in source
    // order, and `std.Eq` is reported by `sema` once (never duplicated by the
    // loader). With `as e`, only the path-segment error fires on line 2; with
    // bare `import std.Eq`, `add_binding` also rejects binding `Eq`.
    let aliased = "\
import std.nope
import std.Eq as e

fn main() {}
";
    let diags = single_file_errors("main.ty", aliased);
    assert_eq!(diags.len(), 2, "got diagnostics:\n{}", diags.join("\n"));
    assert!(
        diags[0].contains("cannot find module `std.nope`"),
        "unexpected first diagnostic:\n{}",
        diags[0]
    );
    assert!(
        diags[1].contains("`Eq` cannot appear in an import path"),
        "unexpected second diagnostic:\n{}",
        diags[1]
    );

    let bare = "\
import std.nope
import std.Eq

fn main() {}
";
    let bare_diags = single_file_errors("main.ty", bare);
    assert_eq!(
        bare_diags.len(),
        3,
        "got diagnostics:\n{}",
        bare_diags.join("\n")
    );
    assert!(bare_diags[0].contains("cannot find module `std.nope`"));
    assert!(bare_diags[1].contains("`Eq` cannot appear in an import path"));
    assert!(bare_diags[2].contains("`Eq` is the name of a builtin trait"));
    assert_eq!(
        bare_diags
            .iter()
            .filter(|d| d.contains("`Eq` cannot appear in an import path"))
            .count(),
        1
    );
}

#[test]
fn path_mode_module_std_and_nested_unknown_std_preserved() {
    // RFC-0012 §4.9 #1 regression 4.
    let dir = Scratch::new("module-std");
    let main_ty = write_file(
        &dir,
        "main.ty",
        "\
import std
import std.net

fn main() {}
",
    );
    let diags = compile_errors(check_path(&main_ty));
    assert_eq!(diags.len(), 2, "got diagnostics:\n{}", diags.join("\n"));
    assert!(
        diags[0].contains("the standard library is not a module"),
        "unexpected first diagnostic:\n{}",
        diags[0]
    );
    assert!(
        diags[1].contains("cannot find module `std.net`"),
        "unexpected second diagnostic:\n{}",
        diags[1]
    );

    let nested_ty = write_file(
        &dir,
        "nested.ty",
        "\
import std.net.Socket

fn main() {}
",
    );
    let nested_diags = compile_errors(check_path(&nested_ty));
    assert_eq!(
        nested_diags.len(),
        1,
        "got diagnostics:\n{}",
        nested_diags.join("\n")
    );
    assert!(
        nested_diags[0].contains("cannot find module `std.net`"),
        "unexpected diagnostic:\n{}",
        nested_diags[0]
    );
}

#[test]
fn path_mode_std_eq_and_missing_module_both_reported_by_loader() {
    // RFC-0012 §4.9 #1 regression 5.
    let dir = Scratch::new("std-eq-and-nope");
    let main_ty = write_file(
        &dir,
        "main.ty",
        "\
import std.Eq
import nope

fn main() {}
",
    );
    let diags = compile_errors(check_path(&main_ty));
    assert_eq!(diags.len(), 2, "got diagnostics:\n{}", diags.join("\n"));
    assert!(
        diags[0].contains("`Eq` cannot appear in an import path"),
        "unexpected first diagnostic:\n{}",
        diags[0]
    );
    assert!(
        diags[1].contains("cannot find module `nope`"),
        "unexpected second diagnostic:\n{}",
        diags[1]
    );
}

#[test]
fn path_mode_std_eq_and_type_error_skips_sema() {
    // RFC-0012 §4.9 #1 regression 6.
    let dir = Scratch::new("std-eq-skips-sema");
    let main_ty = write_file(
        &dir,
        "main.ty",
        "\
import std.Eq

fn main() {
    let x: str = 1
}
",
    );
    let diags = compile_errors(check_path(&main_ty));
    assert_eq!(diags.len(), 1, "got diagnostics:\n{}", diags.join("\n"));
    assert!(
        diags[0].contains("`Eq` cannot appear in an import path"),
        "unexpected diagnostic:\n{}",
        diags[0]
    );
    assert!(
        !diags[0].contains("mismatched types"),
        "sema should be skipped after loader errors:\n{}",
        diags[0]
    );
}

#[test]
fn single_file_preserves_verbatim_source_name_in_diagnostics() {
    // RFC-0012 §4.7 #2: `name` is registered verbatim, not normalized via Path::join.
    let src = "fn main() {\n    let x: str = 1\n}\n";
    let diags = single_file_errors("a//b.ty", src);
    assert_eq!(diags.len(), 1, "got diagnostics:\n{}", diags.join("\n"));
    assert!(
        diags[0].contains("a//b.ty:2:"),
        "expected verbatim path `a//b.ty` in diagnostic:\n{}",
        diags[0]
    );
}
