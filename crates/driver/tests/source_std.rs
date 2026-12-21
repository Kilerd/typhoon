//! Integration, regression, and permanent invariant tests for source-written
//! standard library modules (RFC-0012 §4.1–§4.9).

mod common;

use std::fs;
use std::path::PathBuf;

use common::Scratch;
use common::wasm::{WasmInput, run_wasm_with_io};
use typhoon_ast as ast;
use typhoon_diag::{Diagnostics, SourceMap, render};
use typhoon_driver::{
    BuildOptions, DriverError, check_path, check_path_with_std_sources,
    compile_path_to_ir_with_std_sources, compile_path_to_wasm_with_std_sources,
    compile_path_with_std_sources, compile_source, compile_source_with_std_sources, compile_to_ir,
    compile_to_ir_with_std_sources, run_binary,
};
use typhoon_std_sources::{STD_SOURCE_MODULES, StdSourceModule, StdSources, Targets};

const STD_BUG_NOTE: &str = "this error occurred inside the built-in standard library; this is a bug in the Typhoon compiler";
const STD_INTERNAL_NOTE: &str = "this item is internal to the standard library";

/// Synthetic portable `std` table exercising consts, structs, `_`-prefixed
/// fields, traits, methods, private helpers, virtual `std` bridge (`std.io` /
/// `std.fs`), submodules, and bounded + unbounded definition-checked generics.
static PORTABLE_STD: &[StdSourceModule] = &[
    StdSourceModule {
        path: "std.extra",
        display_name: "<std>/extra.ty",
        source: "\
pub fn exported_helper() -> int {
    return 99;
}

fn secret_helper() -> int {
    return 1;
}
",
        targets: Targets::Both,
    },
    StdSourceModule {
        path: "std.ns.leaf",
        display_name: "<std>/ns/leaf.ty",
        source: "\
pub fn leaf_val() -> int {
    return 7;
}
",
        targets: Targets::Both,
    },
    StdSourceModule {
        path: "std.textfmt",
        display_name: "<std>/textfmt.ty",
        source: "\
import std.io;
import std.fs;
import std.textfmt.wrap;

pub const DEFAULT_WIDTH: int = 8;

pub trait Format {
    fn format(self) -> str;
}

pub struct Boxed {
    label: str
    _pad: str
}

impl Boxed {
    pub fn new(label: str) -> Self {
        return Self(label=label, _pad=\" \");
    }

    pub fn render(self) -> str {
        return surround(self.label, self._pad);
    }

    fn secret(self) -> str {
        return self.label;
    }
}

fn surround(text: str, pad: str) -> str {
    return f\"[{pad}{text}{pad}]\";
}

pub fn show_fmt<T: Format>(x: T) -> str {
    return wrap.bracket(x.format());
}

pub fn id<T>(x: T) -> T {
    return x;
}

pub fn read_trimmed(path: str) -> Result<str, io.IoError> {
    let raw = fs.read_text(path)?;
    return Ok(raw.strip());
}
",
        targets: Targets::Both,
    },
    StdSourceModule {
        path: "std.textfmt.sub",
        display_name: "<std>/textfmt/sub.ty",
        source: "\
pub fn tag(s: str) -> str {
    return f\"({s})\";
}
",
        targets: Targets::Both,
    },
    StdSourceModule {
        path: "std.textfmt.wrap",
        display_name: "<std>/textfmt/wrap.ty",
        source: "\
pub fn bracket(s: str) -> str {
    return f\"<{s}>\";
}
",
        targets: Targets::Both,
    },
];

/// Synthetic native-only source `std` module that internally uses virtual
/// `std.signal` (testing internal suppression of native-only uses).
static NATIVE_DEMO_STD: &[StdSourceModule] = &[StdSourceModule {
    path: "std.native_demo",
    display_name: "<std>/native_demo.ty",
    source: "\
import std.signal;

pub struct Handle {
    _id: int
}

impl Handle {
    pub fn create(n: int) -> Self {
        return Self(_id=n);
    }

    pub fn ping(self) -> int {
        return self._id + 1;
    }
}

pub struct Box<T> {
    value: T
}

impl<T> Box<T> {
    pub fn make(value: T) -> Self {
        return Self(value=value);
    }

    pub fn get(self) -> T {
        return self.value;
    }
}

pub fn run() -> int {
    if signal.shutdown_requested() {
        return 1;
    }
    return 42;
}
",
    targets: Targets::NativeOnly,
}];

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

// ---------------------------------------------------------------------------
// §4.9 #1 Diagnostic-preservation regressions (1–6) + verbatim source name
// ---------------------------------------------------------------------------

#[test]
fn single_file_import_and_type_error_both_reported_in_order() {
    let src = "\
import helper;

fn main() {
    let x: str = 1;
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
    let src = "\
import helper;

def main() {}
";
    let diags = single_file_errors("main.ty", src);
    assert_eq!(diags.len(), 1, "got diagnostics:\n{}", diags.join("\n"));
    assert!(
        diags[0].contains("unknown keyword `def`"),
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
    let aliased = "\
import std.nope;
import std.Eq as e;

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
import std.nope;
import std.Eq;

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
    assert!(
        bare_diags[2].contains("pick another name with `as`"),
        "unexpected third diagnostic:\n{}",
        bare_diags[2]
    );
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
    let dir = Scratch::new("module-std");
    let main_ty = write_file(
        &dir,
        "main.ty",
        "\
import std;
import std.os;

fn main() {}
",
    );
    let diags = compile_errors(check_path(&main_ty));
    assert_eq!(diags.len(), 2, "got diagnostics:\n{}", diags.join("\n"));
    assert!(diags[0].contains("the standard library is not a module"));
    assert!(diags[1].contains("cannot find module `std.os`"));

    let nested_ty = write_file(
        &dir,
        "nested.ty",
        "\
import std.os.Socket;

fn main() {}
",
    );
    let nested_diags = compile_errors(check_path(&nested_ty));
    assert_eq!(nested_diags.len(), 1);
    assert!(nested_diags[0].contains("cannot find module `std.os`"));
}

#[test]
fn path_mode_std_eq_and_missing_module_both_reported_by_loader() {
    let dir = Scratch::new("std-eq-and-nope");
    let main_ty = write_file(
        &dir,
        "main.ty",
        "\
import std.Eq;
import nope;

fn main() {}
",
    );
    let diags = compile_errors(check_path(&main_ty));
    assert_eq!(diags.len(), 2, "got diagnostics:\n{}", diags.join("\n"));
    assert!(diags[0].contains("`Eq` cannot appear in an import path"));
    assert!(diags[1].contains("cannot find module `nope`"));
}

#[test]
fn path_mode_std_eq_and_type_error_skips_sema() {
    let dir = Scratch::new("std-eq-skips-sema");
    let main_ty = write_file(
        &dir,
        "main.ty",
        "\
import std.Eq;

fn main() {
    let x: str = 1;
}
",
    );
    let diags = compile_errors(check_path(&main_ty));
    assert_eq!(diags.len(), 1, "got diagnostics:\n{}", diags.join("\n"));
    assert!(diags[0].contains("`Eq` cannot appear in an import path"));
    assert!(!diags[0].contains("mismatched types"));
}

#[test]
fn single_file_preserves_verbatim_source_name_in_diagnostics() {
    let src = "fn main() {\n    let x: str = 1;\n}\n";
    let diags = single_file_errors("a//b.ty", src);
    assert_eq!(diags.len(), 1, "got diagnostics:\n{}", diags.join("\n"));
    assert!(
        diags[0].contains("a//b.ty:2:"),
        "expected verbatim path `a//b.ty` in diagnostic:\n{}",
        diags[0]
    );
}

// ---------------------------------------------------------------------------
// §4.9 #1 End-to-end portable source `std` across both backends & entry points
// ---------------------------------------------------------------------------

#[test]
fn end_to_end_portable_source_std_runs_identically_on_native_and_wasm() {
    common::ensure_runtime_lib();
    let std_sources = StdSources(PORTABLE_STD);
    let dir = Scratch::new("portable-std");
    write_file(&dir, "note.txt", "  hello from disk  \n");
    let src = "\
import std.textfmt;
import std.textfmt.Boxed;
import std.textfmt.Format;
import std.textfmt.wrap as w;
import std.io;

struct Tag {
    name: str
}

impl Format for Tag {
    fn format(self) -> str {
        return Boxed.new(self.name).render();
    }
}

fn main() -> Result<None, io.IoError> {
    let t = Tag(name=\"ok\");
    print(t.format(), textfmt.DEFAULT_WIDTH);
    print(textfmt.show_fmt(t), w.bracket(\"hi\"));
    print(textfmt.id(123), textfmt.id(\"abc\"));
    let content = textfmt.read_trimmed(\"note.txt\")?;
    print(content);
    return Ok(None);
}
";
    let main_ty = write_file(&dir, "main.ty", src);

    // 1. Path-mode native build + run.
    let artifact = compile_path_with_std_sources(&main_ty, &BuildOptions::default(), std_sources)
        .expect("native path build succeeds");
    let native_out =
        run_binary(artifact.binary(), &[], b"", Some(dir.path())).expect("native binary runs");
    assert_eq!(native_out.status, 0);
    let expected = b"[ ok ] 8\n<[ ok ]> <hi>\n123 abc\nhello from disk\n";
    assert_eq!(native_out.stdout, expected);

    // 2. Path-mode wasm build + wasmtime run (byte-identical output).
    let wasm = compile_path_to_wasm_with_std_sources(&main_ty, std_sources)
        .expect("wasm path build succeeds");
    let wasm_out = run_wasm_with_io(
        &wasm,
        WasmInput {
            root_dir: Some(dir.path().to_path_buf()),
            ..WasmInput::default()
        },
    )
    .expect("wasm runs under wasmtime");
    assert_eq!(wasm_out.status, 0);
    assert_eq!(wasm_out.stdout, native_out.stdout);

    // 3. Single-file entry points (`compile_source`, `compile_to_ir`, `compile_to_wasm`).
    let sf_artifact =
        compile_source_with_std_sources("main.ty", src, &BuildOptions::default(), std_sources)
            .expect("single-file native build succeeds");
    let sf_out =
        run_binary(sf_artifact.binary(), &[], b"", Some(dir.path())).expect("sf binary runs");
    assert_eq!(sf_out.stdout, expected);

    let sf_ir = compile_to_ir_with_std_sources("main.ty", src, std_sources).expect("sf IR");
    let path_ir = compile_path_to_ir_with_std_sources(&main_ty, std_sources).expect("path IR");
    assert_eq!(sf_ir, path_ir);
    assert!(sf_ir.contains("@ty_user_std$textfmt$read_trimmed"));

    let sf_wasm =
        typhoon_codegen_wasm::compile_to_wasm_with_std_sources("main.ty", src, std_sources)
            .expect("single-file wasm succeeds");
    assert_eq!(sf_wasm, wasm);
}

#[test]
fn namespace_prefix_and_method_import_diagnostics_match_spec() {
    let std_sources = StdSources(PORTABLE_STD);

    // Namespace prefix (`std.ns` has only `std.ns.leaf`).
    let ns_diags = compile_errors(compile_to_ir_with_std_sources(
        "main.ty",
        "import std.ns;\n\nfn main() {}\n",
        std_sources,
    ));
    assert_eq!(ns_diags.len(), 1, "{}", ns_diags.join("\n"));
    assert!(
        ns_diags[0].contains("cannot find module `std.ns`"),
        "{}",
        ns_diags[0]
    );
    assert!(
        ns_diags[0].contains(
            "`std.ns` is a namespace containing submodules; import one, such as `import std.ns.leaf`"
        ),
        "{}",
        ns_diags[0]
    );
    assert!(
        ns_diags[0].contains("`std.env`, `std.extra`, `std.fs`, `std.io`, `std.net`, `std.ns.leaf`, `std.process`, `std.signal`, `std.textfmt`, `std.textfmt.sub`, `std.textfmt.wrap`, `std.time`"),
        "expected sorted union of virtual and source std modules:\n{}",
        ns_diags[0]
    );

    // Method/associated fn import on a source `std` module (`k >= 4`, grandparent in StdSources).
    let meth_diags = compile_errors(compile_to_ir_with_std_sources(
        "main.ty",
        "import std.textfmt.Boxed.new;\n\nfn main() {}\n",
        std_sources,
    ));
    assert_eq!(meth_diags.len(), 1, "{}", meth_diags.join("\n"));
    assert!(
        meth_diags[0].contains("cannot find module or item `std.textfmt.Boxed.new`"),
        "{}",
        meth_diags[0]
    );
    assert!(
        meth_diags[0].contains(
            "methods and associated functions cannot be imported; write `import std.textfmt.Boxed` and call `Boxed.new(...)`"
        ),
        "{}",
        meth_diags[0]
    );
}

// ---------------------------------------------------------------------------
// §4.9 #1 Isolation (local `std.ty` / `std/` ignored; entry `std.ty` unprivileged)
// ---------------------------------------------------------------------------

#[test]
fn local_std_directory_is_never_loaded_and_std_ty_entry_is_unprivileged() {
    let dir = Scratch::new("std-isolation");
    write_file(&dir, "std.ty", "syntax error {{{{\n");
    write_file(&dir, "std/foo.ty", "syntax error {{{{\n");
    let main_ty = write_file(&dir, "main.ty", "import std.foo;\n\nfn main() {}\n");

    let diags = compile_errors(check_path(&main_ty));
    assert_eq!(diags.len(), 1, "{}", diags.join("\n"));
    assert!(diags[0].contains("cannot find module `std.foo`"));
    assert!(!diags[0].contains("syntax error"));

    // User entry file literally named `std.ty` has `is_std == false`:
    // `ty_*` externs remain forbidden (RFC-0007 §4.6 #3, RFC-0012 §4.3 #2),
    // and its own `std/helper.ty` still obeys RFC-0005 §4.2 #5.
    let entry_dir = Scratch::new("std-entry");
    write_file(&entry_dir, "std/helper.ty", "");
    let std_entry = write_file(
        &entry_dir,
        "std.ty",
        "\
extern rt {
    fn ty_print_int(n: int);
}

fn main() {}
",
    );
    let entry_diags = compile_errors(check_path(&std_entry));
    assert_eq!(entry_diags.len(), 1, "{}", entry_diags.join("\n"));
    assert!(
        entry_diags[0].contains("the C name `ty_print_int` is reserved for the Typhoon runtime"),
        "{}",
        entry_diags[0]
    );
    assert!(
        !entry_diags[0].contains(STD_BUG_NOTE),
        "user std.ty must not get compiler-bug note:\n{}",
        entry_diags[0]
    );

    let conflict_entry = write_file(&entry_dir, "std.ty", "fn helper() {}\n\nfn main() {}\n");
    let conflict_diags = compile_errors(check_path(&conflict_entry));
    assert_eq!(conflict_diags.len(), 1, "{}", conflict_diags.join("\n"));
    assert!(
        conflict_diags[0].contains(
            "item `helper` of module `std` has the same path as the module file `std/helper.ty`"
        ),
        "{}",
        conflict_diags[0]
    );
}

// ---------------------------------------------------------------------------
// §4.9 #1 Rules & error paths
// ---------------------------------------------------------------------------

#[test]
fn std_reverse_import_is_rejected_without_touching_user_files() {
    static BAD_STD: &[StdSourceModule] = &[StdSourceModule {
        path: "std.bad",
        display_name: "<std>/bad.ty",
        source: "import helper;\n\npub fn f() {}\n",
        targets: Targets::Both,
    }];
    let dir = Scratch::new("std-reverse");
    write_file(&dir, "helper.ty", "pub fn h() {}\n");
    let main_ty = write_file(&dir, "main.ty", "import std.bad;\n\nfn main() {}\n");

    let diags = compile_errors(check_path_with_std_sources(&main_ty, StdSources(BAD_STD)));
    assert_eq!(diags.len(), 1, "{}", diags.join("\n"));
    assert!(
        diags[0]
            .contains("standard library module `std.bad` cannot import non-`std` module `helper`"),
        "{}",
        diags[0]
    );
    assert!(
        diags[0].contains("standard library modules may only import `std` modules"),
        "{}",
        diags[0]
    );
    assert!(diags[0].contains("--> <std>/bad.ty:1:8"), "{}", diags[0]);
    assert!(
        diags[0].contains("reached through this import"),
        "{}",
        diags[0]
    );
    assert!(diags[0].contains(STD_BUG_NOTE), "{}", diags[0]);
}

#[test]
fn std_import_cycle_is_rejected_with_std_path_and_bug_note() {
    static CYCLE_STD: &[StdSourceModule] = &[
        StdSourceModule {
            path: "std.a",
            display_name: "<std>/a.ty",
            source: "import std.b;\n",
            targets: Targets::Both,
        },
        StdSourceModule {
            path: "std.b",
            display_name: "<std>/b.ty",
            source: "import std.a;\n",
            targets: Targets::Both,
        },
    ];
    let diags = compile_errors(compile_to_ir_with_std_sources(
        "main.ty",
        "import std.a;\n\nfn main() {}\n",
        StdSources(CYCLE_STD),
    ));
    assert_eq!(diags.len(), 1, "{}", diags.join("\n"));
    assert!(
        diags[0].contains("import cycle: main -> std.a -> std.b -> std.a"),
        "{}",
        diags[0]
    );
    assert!(diags[0].contains("--> <std>/b.ty:1:1"), "{}", diags[0]);
    assert!(
        diags[0].contains("reached through this import"),
        "{}",
        diags[0]
    );
    assert!(diags[0].contains(STD_BUG_NOTE), "{}", diags[0]);
}

#[test]
fn extern_block_inside_source_std_module_is_forbidden() {
    static EXTERN_STD: &[StdSourceModule] = &[StdSourceModule {
        path: "std.ext",
        display_name: "<std>/ext.ty",
        source: "\
extern libc {
    fn abs(n: c_int) -> c_int;
}

pub fn f() -> int {
    return 0;
}
",
        targets: Targets::NativeOnly,
    }];
    let diags = compile_errors(compile_to_ir_with_std_sources(
        "main.ty",
        "import std.ext;\n\nfn main() {}\n",
        StdSources(EXTERN_STD),
    ));
    assert_eq!(diags.len(), 1, "{}", diags.join("\n"));
    assert!(
        diags[0].contains("`extern` blocks are not allowed in standard library modules"),
        "{}",
        diags[0]
    );
    assert!(
        diags[0].contains(
            "standard library modules call runtime primitives through virtual `std` modules"
        ),
        "{}",
        diags[0]
    );
    assert!(diags[0].contains("--> <std>/ext.ty:1:1"), "{}", diags[0]);
    assert!(diags[0].contains(STD_BUG_NOTE), "{}", diags[0]);
}

#[test]
fn portable_std_module_cannot_depend_on_native_only_module() {
    static BAD_DEP_STD: &[StdSourceModule] = &[
        StdSourceModule {
            path: "std.nat",
            display_name: "<std>/nat.ty",
            source: "pub fn n() -> int {\n    return 1;\n}\n",
            targets: Targets::NativeOnly,
        },
        StdSourceModule {
            path: "std.port_src",
            display_name: "<std>/port_src.ty",
            source: "import std.nat;\n\npub fn f() -> int {\n    return nat.n();\n}\n",
            targets: Targets::Both,
        },
        StdSourceModule {
            path: "std.port_virt",
            display_name: "<std>/port_virt.ty",
            source: "import std.signal;\n\npub fn g() -> bool {\n    return signal.shutdown_requested();\n}\n",
            targets: Targets::Both,
        },
    ];
    let src_diags = compile_errors(compile_to_ir_with_std_sources(
        "main.ty",
        "import std.port_src;\n\nfn main() {}\n",
        StdSources(BAD_DEP_STD),
    ));
    assert_eq!(src_diags.len(), 2, "{}", src_diags.join("\n"));
    assert!(
        src_diags[0].contains(
            "portable standard library module `std.port_src` cannot depend on native-only module or item `std.nat`"
        ),
        "{}",
        src_diags[0]
    );
    assert!(
        src_diags[1].contains(
            "portable standard library module `std.port_src` cannot depend on native-only module or item `nat.n`"
        ),
        "{}",
        src_diags[1]
    );
    for d in &src_diags {
        assert!(d.contains(STD_BUG_NOTE), "{d}");
    }

    let virt_diags = compile_errors(compile_to_ir_with_std_sources(
        "main.ty",
        "import std.port_virt;\n\nfn main() {}\n",
        StdSources(BAD_DEP_STD),
    ));
    assert_eq!(virt_diags.len(), 2, "{}", virt_diags.join("\n"));
    assert!(
        virt_diags[0].contains(
            "portable standard library module `std.port_virt` cannot depend on native-only module or item `std.signal`"
        ),
        "{}",
        virt_diags[0]
    );
    assert!(
        virt_diags[1].contains(
            "portable standard library module `std.port_virt` cannot depend on native-only module or item `signal.shutdown_requested`"
        ),
        "{}",
        virt_diags[1]
    );
    for d in &virt_diags {
        assert!(d.contains(STD_BUG_NOTE), "{d}");
    }
}

#[test]
fn private_access_coherence_and_suggestions_adjust_help_for_std() {
    let std_sources = StdSources(PORTABLE_STD);

    // 1. Private free function + private method in `std.textfmt`.
    let priv_diags = compile_errors(compile_to_ir_with_std_sources(
        "main.ty",
        "\
import std.textfmt;

fn main() {
    print(textfmt.surround(\"a\", \" \"));
    let b = textfmt.Boxed.new(\"x\");
    print(b.secret());
}
",
        std_sources,
    ));
    assert_eq!(priv_diags.len(), 2, "{}", priv_diags.join("\n"));
    assert!(priv_diags[0].contains("function `surround` is private to module `std.textfmt`"));
    assert!(priv_diags[0].contains("--> main.ty:4:"));
    assert!(priv_diags[0].contains("<std>/textfmt.ty:"));
    assert!(priv_diags[0].contains(STD_INTERNAL_NOTE));
    assert!(!priv_diags[0].contains("mark it `pub`"));
    assert!(!priv_diags[0].contains(STD_BUG_NOTE));

    assert!(priv_diags[1].contains("method `secret` of `std.textfmt.Boxed` is private"));
    assert!(priv_diags[1].contains("--> main.ty:6:"));
    assert!(priv_diags[1].contains("<std>/textfmt.ty:"));
    assert!(priv_diags[1].contains(STD_INTERNAL_NOTE));
    assert!(!priv_diags[1].contains("mark it `pub`"));
    assert!(!priv_diags[1].contains(STD_BUG_NOTE));

    // 2. Foreign inherent impl, foreign trait impl, and foreign dunder on `std.textfmt.Boxed`.
    let coh_diags = compile_errors(compile_to_ir_with_std_sources(
        "main.ty",
        "\
import std.textfmt.Boxed;
import std.textfmt.Format;

trait LocalDunder {
    fn __repr__(self) -> str;
}

impl Boxed {
    fn extra(self) {}
}

impl Format for Boxed {
    fn format(self) -> str {
        return \"x\";
    }
}

impl LocalDunder for Boxed {
    fn __repr__(self) -> str {
        return \"x\";
    }
}

fn main() {}
",
        std_sources,
    ));
    assert_eq!(coh_diags.len(), 3, "{}", coh_diags.join("\n"));
    assert!(coh_diags[0].contains("wrap the struct in a local struct"));
    assert!(!coh_diags[0].contains("move this `impl` block into module"));
    assert!(coh_diags[1].contains("wrap the struct in a local struct"));
    assert!(!coh_diags[1].contains("implement it in module `std.textfmt`"));
    assert!(
        coh_diags[2]
            .contains("how a struct prints, compares and hashes is fixed by its own module")
    );
    assert!(!coh_diags[2].contains("move this"));

    // 3. `no_such_item` suggestions: unimported submodule, loaded `pub` item, never private helper.
    let sug_diags = compile_errors(compile_to_ir_with_std_sources(
        "main.ty",
        "\
import std.extra;
import std.textfmt;

fn main() {
    let _ = textfmt.sub;
    let _ = textfmt.exported_helper;
    let _ = textfmt.secret_helper;
}
",
        std_sources,
    ));
    assert_eq!(sug_diags.len(), 3, "{}", sug_diags.join("\n"));
    assert!(
        sug_diags[0].contains("import it with `import std.textfmt.sub`"),
        "{}",
        sug_diags[0]
    );
    assert!(
        sug_diags[1].contains(
            "`exported_helper` is in `std.extra`; write `import std.extra.exported_helper`"
        ),
        "{}",
        sug_diags[1]
    );
    assert!(
        !sug_diags[2].contains("std.extra"),
        "private helper in another std module must not be suggested:\n{}",
        sug_diags[2]
    );

    // 4. Private `std` struct field (`visible_field`), private `std` struct
    //    `pub` method (`MemberVis::Struct`), and private `std` trait method
    //    (`MemberVis::Trait`) all replace user-edit help with `STD_INTERNAL_NOTE`.
    static PRIV_MEMBERS_STD: &[StdSourceModule] = &[StdSourceModule {
        path: "std.priv_members",
        display_name: "<std>/priv_members.ty",
        source: "\
trait SecretTrait {
    fn hidden_op(self) -> int;
}

pub struct PubItem {
    v: int
}

impl SecretTrait for PubItem {
    fn hidden_op(self) -> int {
        return self.v;
    }
}

struct HiddenStruct {
    n: int
}

impl HiddenStruct {
    pub fn peek(self) -> int {
        return self.n;
    }
}

pub fn leak_hidden() -> HiddenStruct {
    return HiddenStruct(n=7);
}
",
        targets: Targets::Both,
    }];
    let trait_diags = compile_errors(compile_to_ir_with_std_sources(
        "main.ty",
        "\
import std.priv_members.PubItem;

fn main() {
    let p = PubItem(v=1);
    print(p.hidden_op());
}
",
        StdSources(PRIV_MEMBERS_STD),
    ));
    let trait_err = trait_diags
        .iter()
        .find(|d| d.contains("comes from the private trait"))
        .unwrap_or_else(|| panic!("expected private trait diag:\n{}", trait_diags.join("\n")));
    assert!(trait_err.contains("--> main.ty:5:"), "{trait_err}");
    assert!(trait_err.contains(STD_INTERNAL_NOTE), "{trait_err}");
    assert!(!trait_err.contains("mark the trait `pub`"), "{trait_err}");
    assert!(!trait_err.contains(STD_BUG_NOTE), "{trait_err}");

    let field_diags = compile_errors(compile_to_ir_with_std_sources(
        "main.ty",
        "\
import std.priv_members;

fn main() {
    let h = priv_members.leak_hidden();
    print(h.n, h.peek());
}
",
        StdSources(PRIV_MEMBERS_STD),
    ));
    let field_err = field_diags
        .iter()
        .find(|d| d.contains("field `n` of `std.priv_members.HiddenStruct` is private"))
        .unwrap_or_else(|| panic!("expected visible_field diag:\n{}", field_diags.join("\n")));
    assert!(field_err.contains("--> main.ty:5:"), "{field_err}");
    assert!(field_err.contains(STD_INTERNAL_NOTE), "{field_err}");
    assert!(
        !field_err.contains("every field of a `pub struct`"),
        "{field_err}"
    );
    assert!(!field_err.contains(STD_BUG_NOTE), "{field_err}");
    let struct_method_err = field_diags
        .iter()
        .find(|d| d.contains("method `peek` of `std.priv_members.HiddenStruct` is private"))
        .unwrap_or_else(|| {
            panic!(
                "expected private struct method diag:\n{}",
                field_diags.join("\n")
            )
        });
    assert!(
        struct_method_err.contains("--> main.ty:5:"),
        "{struct_method_err}"
    );
    assert!(
        struct_method_err.contains(STD_INTERNAL_NOTE),
        "{struct_method_err}"
    );
    assert!(
        !struct_method_err.contains("make `std.priv_members.HiddenStruct` pub"),
        "{struct_method_err}"
    );
    assert!(
        !struct_method_err.contains(STD_BUG_NOTE),
        "{struct_method_err}"
    );
    assert!(
        !sug_diags[2].contains("no file"),
        "std module missing-item diagnostic must not mention filesystem path:\n{}",
        sug_diags[2]
    );
}

#[test]
fn std_generics_are_definition_checked_and_user_instantiation_errors_point_at_user() {
    // 1. Unbounded generic function & generic struct method rejected at definition
    //    time even without any user instantiation.
    static BAD_GEN_STD: &[StdSourceModule] = &[StdSourceModule {
        path: "std.badgen",
        display_name: "<std>/badgen.ty",
        source: "\
pub fn bad_fn<T>(x: T) -> T {
    return x + x;
}

pub struct Holder<T> {
    v: T
}

impl<T> Holder<T> {
    pub fn bad_method(self) -> T {
        return self.v + self.v;
    }
}
",
        targets: Targets::Both,
    }];
    let def_diags = compile_errors(compile_to_ir_with_std_sources(
        "main.ty",
        "import std.badgen;\n\nfn main() {}\n",
        StdSources(BAD_GEN_STD),
    ));
    assert_eq!(def_diags.len(), 2, "{}", def_diags.join("\n"));
    for d in &def_diags {
        assert!(d.contains("--> <std>/badgen.ty:"), "{d}");
        assert!(d.contains("reached through this import"), "{d}");
        assert!(d.contains(STD_BUG_NOTE), "{d}");
    }

    // 2. User trait-bound violation on a `std` generic: primary on user call site,
    //    `<std>/...` secondary only, NO compiler-bug note.
    let bound_diags = compile_errors(compile_to_ir_with_std_sources(
        "main.ty",
        "\
import std.textfmt;

struct Plain { x: int }

fn main() {
    print(textfmt.show_fmt(Plain(x=1)));
}
",
        StdSources(PORTABLE_STD),
    ));
    assert_eq!(bound_diags.len(), 1, "{}", bound_diags.join("\n"));
    assert!(
        bound_diags[0].contains("--> main.ty:6:"),
        "{}",
        bound_diags[0]
    );
    assert!(
        bound_diags[0].contains("<std>/textfmt.ty:"),
        "{}",
        bound_diags[0]
    );
    assert!(!bound_diags[0].contains("--> <std>/"), "{}", bound_diags[0]);
    assert!(!bound_diags[0].contains(STD_BUG_NOTE), "{}", bound_diags[0]);

    // 3. User-triggered polymorphic recursion depth limit whose failing call is
    //    inside a valid `std` generic: `finalize_std_diag` promotes the user's
    //    instantiation site to primary, demotes `<std>/...` to secondary, and
    //    omits the compiler-bug note (RFC-0012 §4.5 #3).
    static POLY_STD: &[StdSourceModule] = &[StdSourceModule {
        path: "std.poly",
        display_name: "<std>/poly.ty",
        source: "\
fn wrap_inner<T>(x: T) -> list<T> {
    return [x];
}

pub fn wrap<T>(x: T) -> list<T> {
    return wrap_inner(x);
}
",
        targets: Targets::Both,
    }];
    let poly_diags = compile_errors(compile_to_ir_with_std_sources(
        "main.ty",
        "\
import std.poly;

fn dive<T>(x: T) -> int {
    let next = poly.wrap(x);
    return dive(next);
}

fn main() {
    print(dive(1));
}
",
        StdSources(POLY_STD),
    ));
    assert!(!poly_diags.is_empty(), "expected depth-limit diagnostic");
    assert!(
        poly_diags.iter().any(|d| d.contains("<std>/poly.ty:")),
        "expected `<std>/poly.ty:` secondary label:\n{}",
        poly_diags.join("\n")
    );
    for d in &poly_diags {
        assert!(d.contains("--> main.ty:"), "{d}");
        assert!(!d.contains("--> <std>/"), "{d}");
        assert!(!d.contains(STD_BUG_NOTE), "{d}");
    }

    // 4. Deliberate internal type error inside `<std>/...`: `<std>/...` primary,
    //    entry `import` secondary, and compiler-bug note (RFC-0012 §4.5 #4).
    static BROKEN_STD: &[StdSourceModule] = &[StdSourceModule {
        path: "std.broken",
        display_name: "<std>/broken.ty",
        source: "pub fn oops() -> int {\n    return \"not an int\";\n}\n",
        targets: Targets::Both,
    }];
    let broken_diags = compile_errors(compile_to_ir_with_std_sources(
        "main.ty",
        "import std.broken;\n\nfn main() {}\n",
        StdSources(BROKEN_STD),
    ));
    assert_eq!(broken_diags.len(), 1, "{}", broken_diags.join("\n"));
    assert!(
        broken_diags[0].contains("--> <std>/broken.ty:2:"),
        "{}",
        broken_diags[0]
    );
    assert!(
        broken_diags[0].contains("reached through this import"),
        "{}",
        broken_diags[0]
    );
    assert!(
        broken_diags[0].contains(STD_BUG_NOTE),
        "{}",
        broken_diags[0]
    );
}

#[test]
fn std_disjointness_and_one_meaning_per_path_enforced() {
    // Disjointness: a source `std` module with the same path as virtual `std.io`.
    static HYBRID_STD: &[StdSourceModule] = &[StdSourceModule {
        path: "std.io",
        display_name: "<std>/io.ty",
        source: "pub fn fake() {}\n",
        targets: Targets::Both,
    }];
    let hybrid_diags = compile_errors(compile_to_ir_with_std_sources(
        "main.ty",
        "import std.io;\n\nfn main() {}\n",
        StdSources(HYBRID_STD),
    ));
    let hybrid_err = hybrid_diags
        .iter()
        .find(|d| d.contains("defined as both a source module and a virtual module"))
        .unwrap_or_else(|| panic!("expected disjointness diag:\n{}", hybrid_diags.join("\n")));
    assert!(hybrid_err.contains("--> <std>/io.ty:1:1"), "{hybrid_err}");
    assert!(
        hybrid_err.contains("reached through this import"),
        "{hybrid_err}"
    );
    assert!(hybrid_err.contains(STD_BUG_NOTE), "{hybrid_err}");

    // One meaning per path inside `std`: `<std>/foo/bar.ty` formatting.
    static COLLIDE_STD: &[StdSourceModule] = &[
        StdSourceModule {
            path: "std.foo",
            display_name: "<std>/foo.ty",
            source: "pub fn bar() {}\n",
            targets: Targets::Both,
        },
        StdSourceModule {
            path: "std.foo.bar",
            display_name: "<std>/foo/bar.ty",
            source: "pub fn baz() {}\n",
            targets: Targets::Both,
        },
    ];
    let collide_diags = compile_errors(compile_to_ir_with_std_sources(
        "main.ty",
        "import std.foo;\n\nfn main() {}\n",
        StdSources(COLLIDE_STD),
    ));
    assert_eq!(collide_diags.len(), 1, "{}", collide_diags.join("\n"));
    assert!(
        collide_diags[0].contains(
            "item `bar` of module `std.foo` has the same path as the module file `<std>/foo/bar.ty`"
        ),
        "{}",
        collide_diags[0]
    );
    assert!(
        collide_diags[0].contains(STD_BUG_NOTE),
        "{}",
        collide_diags[0]
    );
}

// ---------------------------------------------------------------------------
// §4.9 #1 Native-only source `std` (direct + indirect, call counting)
// ---------------------------------------------------------------------------

#[test]
fn native_only_source_std_direct_and_indirect_with_exact_use_counts() {
    common::ensure_runtime_lib();
    let std_sources = StdSources(NATIVE_DEMO_STD);
    let dir = Scratch::new("native-source-std");

    // Direct: 3 imports + 5 name-resolvable calls = 8 total uses -> "7 more places".
    // The value-receiver method calls `h.ping()` and `b.get()` are NOT counted.
    let direct_src = "\
import std.native_demo as nd;
import std.native_demo.run;
import std.native_demo.Handle;

fn main() {
    let a = nd.run();
    let b = run();
    let h = Handle.create(10);
    let h2 = nd.Handle.create(20);
    let boxed = nd.Box<int>.make(5);
    print(a, b, h.ping(), h2.ping(), boxed.get());
}
";
    let direct_ty = write_file(&dir, "direct.ty", direct_src);
    let artifact = compile_path_with_std_sources(&direct_ty, &BuildOptions::default(), std_sources)
        .expect("native direct build succeeds");
    let out = run_binary(artifact.binary(), &[], b"", None).expect("direct binary runs");
    assert_eq!(out.status, 0);
    assert_eq!(out.stdout, b"42 42 11 21 5\n");

    let wasm_diags = compile_errors(compile_path_to_wasm_with_std_sources(
        &direct_ty,
        std_sources,
    ));
    assert_eq!(wasm_diags.len(), 1, "{}", wasm_diags.join("\n"));
    let d = &wasm_diags[0];
    assert!(
        d.contains("`std.native_demo` is only available on the native target"),
        "{d}"
    );
    assert!(d.contains("native-only standard library module"), "{d}");
    assert!(
        d.contains("the program uses native-only items at 7 more places"),
        "expected exactly 8 uses (3 imports + 5 name-resolvable calls, excluding value-receiver calls):\n{d}"
    );
    assert!(
        d.contains(
            "`std.native_demo` cannot run on WebAssembly; build a native binary with `typhoon build"
        ),
        "{d}"
    );
    assert!(!d.contains("--> <std>/"), "{d}");
    assert!(
        !d.contains("std.signal"),
        "internal std.signal use leaked:\n{d}"
    );

    // Value-receiver-only usage: still rejected on wasm via the `import`, with 1 more place (Handle.create).
    let method_only_src = "\
import std.native_demo.Handle;

fn main() {
    let h = Handle.create(1);
    print(h.ping(), h.ping(), h.ping());
}
";
    let method_diags = typhoon_codegen_wasm::compile_to_wasm_with_std_sources(
        "main.ty",
        method_only_src,
        std_sources,
    )
    .expect_err("must reject on wasm");
    assert_eq!(method_diags.len(), 1);
    assert!(
        method_diags[0].contains("`std.native_demo.Handle` is only available on the native target"),
        "{}",
        method_diags[0]
    );
    assert!(
        method_diags[0].contains("native-only standard library item"),
        "{}",
        method_diags[0]
    );
    assert!(
        method_diags[0].contains("the program uses native-only items at 1 more place"),
        "value-receiver calls must not be counted:\n{}",
        method_diags[0]
    );

    // Single-segment generic associated call `Item<T>.f()` is counted alongside its import.
    let single_assoc_src = "\
import std.native_demo.Box;

fn main() {
    let b = Box<int>.make(7);
    print(b.get());
}
";
    let single_assoc_diags = typhoon_codegen_wasm::compile_to_wasm_with_std_sources(
        "main.ty",
        single_assoc_src,
        std_sources,
    )
    .expect_err("must reject on wasm");
    assert_eq!(single_assoc_diags.len(), 1);
    assert!(
        single_assoc_diags[0]
            .contains("`std.native_demo.Box` is only available on the native target"),
        "{}",
        single_assoc_diags[0]
    );
    assert!(
        single_assoc_diags[0].contains("the program uses native-only items at 1 more place"),
        "expected single-segment `Box<int>.make(7)` counted once (excluding `b.get()`):\n{}",
        single_assoc_diags[0]
    );

    // Indirect via `server.ty` imported by `main.ty`.
    write_file(
        &dir,
        "server.ty",
        "\
import std.native_demo;

pub fn start() -> int {
    return native_demo.run();
}
",
    );
    let main_ty = write_file(
        &dir,
        "main.ty",
        "\
import server;

fn main() {
    print(server.start());
}
",
    );
    let ind_art = compile_path_with_std_sources(&main_ty, &BuildOptions::default(), std_sources)
        .expect("indirect native build succeeds");
    let ind_out = run_binary(ind_art.binary(), &[], b"", None).expect("indirect binary runs");
    assert_eq!(ind_out.status, 0);
    assert_eq!(ind_out.stdout, b"42\n");

    let ind_diags = compile_errors(compile_path_to_wasm_with_std_sources(&main_ty, std_sources));
    assert_eq!(ind_diags.len(), 1, "{}", ind_diags.join("\n"));
    let d = &ind_diags[0];
    assert!(
        d.contains("`std.native_demo` is only available on the native target"),
        "{d}"
    );
    assert!(d.contains("server.ty:1:8"), "{d}");
    assert!(d.contains("main.ty:1:1"), "{d}");
    assert!(d.contains("reached through this import"), "{d}");
    assert!(
        d.contains("the program uses native-only items at 1 more place"),
        "{d}"
    );
    assert!(!d.contains("--> <std>/"), "{d}");
}

// ---------------------------------------------------------------------------
// §4.9 #1 Zero-diff test (empty vs populated `StdSources`)
// ---------------------------------------------------------------------------

#[test]
fn non_users_have_byte_identical_ir_and_wasm_under_populated_std_sources() {
    let empty = StdSources(&[]);
    let synthetic = StdSources(PORTABLE_STD);
    let production = StdSources::production();
    let cases = [
        common::repo_root().join("examples/fib.ty"),
        common::repo_root().join("examples/prototype/main.ty"),
        common::repo_root().join("tests/run/std_io_write.ty"),
    ];
    for path in cases {
        let ir_empty = compile_path_to_ir_with_std_sources(&path, empty).expect("empty IR");
        let ir_pop = compile_path_to_ir_with_std_sources(&path, synthetic).expect("populated IR");
        let ir_prod =
            compile_path_to_ir_with_std_sources(&path, production).expect("production IR");
        assert_eq!(ir_empty, ir_pop, "synthetic IR diff on {}", path.display());
        assert_eq!(
            ir_empty,
            ir_prod,
            "production IR diff on {}",
            path.display()
        );

        let wasm_empty = compile_path_to_wasm_with_std_sources(&path, empty).expect("empty wasm");
        let wasm_pop =
            compile_path_to_wasm_with_std_sources(&path, synthetic).expect("populated wasm");
        let wasm_prod =
            compile_path_to_wasm_with_std_sources(&path, production).expect("production wasm");
        assert_eq!(
            wasm_empty,
            wasm_pop,
            "synthetic wasm diff on {}",
            path.display()
        );
        assert_eq!(
            wasm_empty,
            wasm_prod,
            "production wasm diff on {}",
            path.display()
        );
    }
}

// ---------------------------------------------------------------------------
// §4.9 #2 Permanent workspace invariant test over `STD_SOURCE_MODULES`
// ---------------------------------------------------------------------------

/// Verifies every §4.9 #2 invariant for every module in `std_sources`:
/// zero diagnostics of any severity, no `fn main`, disjoint from virtual `std`,
/// and every `Targets::Both` module has zero `native_only_uses` and produces
/// valid WebAssembly.
fn verify_std_sources_invariants(std_sources: StdSources) -> Result<(), String> {
    for entry in std_sources.0 {
        let entry_src = format!("import {};\n\nfn main() {{}}\n", entry.path);
        let mut sources = SourceMap::new();
        let mut diags = Diagnostics::new();
        let modules = typhoon_loader::load_single_source_with_std_sources(
            "check_std.ty",
            &entry_src,
            std_sources,
            &mut sources,
            &mut diags,
        );
        if !diags.is_empty() {
            let rendered: Vec<String> = diags.iter().map(|d| render(d, &sources, false)).collect();
            return Err(format!(
                "module `{}` produced loader diagnostics:\n{}",
                entry.path,
                rendered.join("\n")
            ));
        }
        for parsed in &modules {
            if parsed.is_std {
                for item in &parsed.module.items {
                    if let ast::Item::Fn(decl) = item
                        && decl.name.as_str() == "main"
                    {
                        return Err(format!(
                            "standard library module `{}` must not declare `fn main`",
                            parsed.path
                        ));
                    }
                }
            }
        }
        let program = typhoon_sema::check_program_single_file_with_std_sources(
            &modules,
            std_sources,
            &mut diags,
        );
        if !diags.is_empty() {
            let rendered: Vec<String> = diags.iter().map(|d| render(d, &sources, false)).collect();
            return Err(format!(
                "module `{}` produced sema diagnostics:\n{}",
                entry.path,
                rendered.join("\n")
            ));
        }
        let Some(program) = program else {
            return Err(format!("module `{}` failed to produce HIR", entry.path));
        };
        if entry.targets == Targets::Both {
            if !program.native_only_uses.is_empty() {
                return Err(format!(
                    "portable module `{}` recorded native-only uses: {:?}",
                    entry.path, program.native_only_uses
                ));
            }
            typhoon_codegen_wasm::emit_program(&program).map_err(|err| {
                format!(
                    "portable module `{}` failed wasm emission: {err}",
                    entry.path
                )
            })?;
        }
        // When `entry.path` lives under a virtual `std.<m>` parent (e.g.
        // `std.io.buf` under `std.io`), ensure importing the virtual parent
        // still succeeds alongside `entry.path` (RFC-0012 §4.2 #2–#3).
        let mut parent = entry.path;
        while let Some((head, _)) = parent.rsplit_once('.') {
            parent = head;
            if parent.matches('.').count() == 1 && std_sources.find(parent).is_none() {
                let probe = format!("import {parent};\n\nfn main() {{}}\n");
                if compile_to_ir_with_std_sources("probe.ty", &probe, StdSources(&[])).is_ok() {
                    let both = format!(
                        "import {parent};\nimport {};\n\nfn main() {{}}\n",
                        entry.path
                    );
                    compile_to_ir_with_std_sources("check_parent.ty", &both, std_sources).map_err(
                        |err| {
                            format!(
                                "virtual parent `{parent}` failed when `{}` is registered:\n{err}",
                                entry.path,
                            )
                        },
                    )?;
                }
            }
        }
    }
    Ok(())
}

#[test]
fn source_submodule_under_virtual_std_preserves_parent_import_and_suggestions() {
    common::ensure_runtime_lib();
    static VIRTUAL_SUB_STD: &[StdSourceModule] = &[StdSourceModule {
        path: "std.io.buf",
        display_name: "<std>/io/buf.ty",
        source: "\
import std.io;

pub fn format_line(s: str) -> str {
    return f\"[buf:{s}]\";
}

pub fn write_buf(s: str) {
    io.write(format_line(s));
}
",
        targets: Targets::Both,
    }];
    let std_sources = StdSources(VIRTUAL_SUB_STD);

    // 1. `import std.io` and `import std.io as x` still resolve to virtual `std.io`.
    for (stmt, call, word) in [
        ("import std.io;", "io", "plain"),
        ("import std.io as x;", "x", "alias"),
    ] {
        let src = format!("{stmt}\n\nfn main() {{\n    {call}.write(\"{word}\\n\");\n}}\n");
        let art =
            compile_source_with_std_sources("main.ty", &src, &BuildOptions::default(), std_sources)
                .unwrap_or_else(|e| panic!("expected virtual std.io to compile:\n{e}"));
        let out = run_binary(art.binary(), &[], b"", None).expect("run native");
        assert_eq!(out.status, 0);
        assert_eq!(out.stdout, format!("{word}\n").as_bytes());
    }

    // 2. `import std.io` and `import std.io.buf` work together on native and wasm.
    let combined = "\
import std.io;
import std.io.buf;

fn main() {
    io.write(\"a:\");
    buf.write_buf(\"ok\");
    print(\"\");
}
";
    let dir = Scratch::new("virtual-sub-std");
    let main_ty = write_file(&dir, "main.ty", combined);
    let art = compile_path_with_std_sources(&main_ty, &BuildOptions::default(), std_sources)
        .expect("combined native build");
    let out = run_binary(art.binary(), &[], b"", None).expect("run combined");
    assert_eq!(out.status, 0);
    assert_eq!(out.stdout, b"a:[buf:ok]\n");

    let wasm_bytes =
        compile_path_to_wasm_with_std_sources(&main_ty, std_sources).expect("combined wasm build");
    let wasm_out = run_wasm_with_io(&wasm_bytes, WasmInput::default()).expect("run combined wasm");
    assert_eq!(wasm_out.stdout, out.stdout);

    // 3. `io.buf` suggests importing the source submodule `std.io.buf` (RFC-0012 §4.5 #2).
    let sug_diags = compile_errors(compile_to_ir_with_std_sources(
        "main.ty",
        "import std.io;\n\nfn main() {\n    let _ = io.buf;\n}\n",
        std_sources,
    ));
    assert_eq!(sug_diags.len(), 1, "{}", sug_diags.join("\n"));
    assert!(
        sug_diags[0].contains("import it with `import std.io.buf`"),
        "{}",
        sug_diags[0]
    );

    // 4. Invariant harness verifies virtual-parent coexistence too.
    verify_std_sources_invariants(std_sources)
        .expect("synthetic virtual-parent source submodule table passes invariants");
}

#[test]
fn production_std_sources_satisfy_all_permanent_invariants() {
    assert_eq!(StdSources::production().0, STD_SOURCE_MODULES);
    verify_std_sources_invariants(StdSources::production())
        .expect("production STD_SOURCE_MODULES must satisfy all RFC-0012 §4.9 #2 invariants");

    // Exercise the invariant harness itself on populated portable + native-only
    // tables and verify it catches an illegal `fn main` inside `<std>/...`.
    verify_std_sources_invariants(StdSources(PORTABLE_STD))
        .expect("synthetic portable std table passes all invariants");
    verify_std_sources_invariants(StdSources(NATIVE_DEMO_STD))
        .expect("synthetic native-only std table passes all invariants");

    static MAIN_IN_STD: &[StdSourceModule] = &[StdSourceModule {
        path: "std.has_main",
        display_name: "<std>/has_main.ty",
        source: "fn main() {}\n",
        targets: Targets::Both,
    }];
    let err = verify_std_sources_invariants(StdSources(MAIN_IN_STD))
        .expect_err("`fn main` in std must be rejected");
    assert!(err.contains("must not declare `fn main`"), "{err}");
}
