//! The playground pipeline over single files and the repository examples.

use super::*;

use std::fs;
use std::path::PathBuf;

/// The repository's `examples/` directory.
fn examples_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples")
}

/// All diagnostics of one run, joined, for substring assertions.
fn all_diagnostics(output: &PlaygroundOutput) -> String {
    output.diagnostics.join("\n")
}

#[test]
fn hello_world_compiles() {
    let out = compile_playground("fn main() {\n    print(\"Hello, Typhoon!\");\n}\n");
    assert!(out.ok, "diagnostics: {}", all_diagnostics(&out));
    assert!(out.diagnostics.is_empty());
    let ir = out.llvm_ir.expect("hello world produces IR");
    assert!(ir.contains("ty_print_str"), "IR was:\n{ir}");
    assert!(out.hir.expect("hello world type-checks").contains("main"));
    assert!(out.tokens.contains("Fn @0..2"));
    assert!(out.ast.starts_with("Module"));
}

#[test]
fn syntax_error_still_dumps_tokens_and_ast() {
    let out = compile_playground("def main() {\n    print(1)\n}\n");
    assert!(!out.ok);
    assert!(
        all_diagnostics(&out).contains("`fn`"),
        "expected a hint about `fn`, got: {}",
        all_diagnostics(&out)
    );
    assert!(!out.tokens.is_empty(), "tokens are dumped even on error");
    assert!(
        !out.ast.is_empty(),
        "the parser recovers and returns a tree"
    );
    // Type checking is skipped once the parser reported an error.
    assert!(out.hir.is_none());
    assert!(out.llvm_ir.is_none());
}

#[test]
fn type_error_is_reported() {
    let out = compile_playground("fn main() {\n    let x: str = 1;\n}\n");
    assert!(!out.ok);
    assert!(
        all_diagnostics(&out).contains("mismatched types"),
        "got: {}",
        all_diagnostics(&out)
    );
    // The tree parsed, so both dumps are there and only the IR is missing.
    assert!(!out.ast.is_empty());
    assert!(out.llvm_ir.is_none());
}

#[test]
fn current_milestone_examples_compile() {
    let mut checked = 0;
    for entry in fs::read_dir(examples_dir()).expect("examples/ is readable") {
        let path = entry.expect("readable entry").path();
        if path.extension().is_none_or(|ext| ext != "ty") {
            continue;
        }
        let source = fs::read_to_string(&path).expect("readable example");
        // Each example declares the milestone it belongs to (DESIGN 7.1);
        // later ones are expected to be rejected with a diagnostic.
        if !source.contains("# milestone: M0") && !source.contains("# milestone: M1") {
            continue;
        }
        let out = compile_playground(&source);
        assert!(
            out.ok,
            "{} should compile, got:\n{}",
            path.display(),
            all_diagnostics(&out)
        );
        assert!(out.llvm_ir.is_some());
        checked += 1;
    }
    assert!(
        checked > 0,
        "found no M0/M1 examples in {:?}",
        examples_dir()
    );
}

#[test]
fn hostile_input_never_panics() {
    // The playground compiles on every keystroke, so it sees half-written
    // and plainly broken programs constantly: each must come back as an
    // output, never as a panic (which on wasm is an unrecoverable trap).
    let sources = [
        "",
        "\n\n\n",
        "fn",
        "fn main(",
        "fn main():",
        "fn main() {\n    print(1)\n",            // unclosed brace
        "fn main() {\n    print(\"unclosed\n}\n", // unterminated string
        "fn main() {\n    print(999999999999999999999999)\n}\n",
        "fn main() {\n    print(0x)\n}\n",
        "fn main() {\n    }\n}\n", // stray closing brace
        "struct C {\n    x: int\n}\n",
        "fn main() {\n    print(f\"{1 +}\")\n}\n",
        "🌀 = 1\n",
        "fn main() {\n    return;\n}\n\nfn main() {\n    return;\n}\n", // duplicate name
    ];
    for source in sources {
        let out = compile_playground(source);
        // Whatever the verdict, the two invariants the page relies on hold.
        assert_eq!(
            out.ok,
            out.llvm_ir.is_some(),
            "`ok` and `llvm_ir` disagree for {source:?}"
        );
        assert!(
            out.ok || !out.diagnostics.is_empty(),
            "{source:?} failed without a diagnostic"
        );
        assert!(!out.ast.is_empty(), "no AST dump for {source:?}");
    }
}

#[test]
fn later_milestone_features_report_the_milestone() {
    // Constructs the parser accepts but the current subset does not
    // implement are rejected with a diagnostic naming the milestone they
    // arrive in, rather than a panic (README, "Status"). Skipped once the
    // feature lands, so that this test does not fight the compiler's own
    // progress.
    let out = compile_playground("fn main() {\n    let xs = {1: 2};\n    print(xs);\n}\n");
    if !out.ok {
        assert!(
            all_diagnostics(&out).contains('M'),
            "expected a milestone in: {}",
            all_diagnostics(&out)
        );
    }
}

#[test]
fn output_round_trips_through_json() {
    let out = compile_playground("fn main() {\n    print(1 + 2);\n}\n");
    let json = compile("fn main() {\n    print(1 + 2);\n}\n");
    let parsed: PlaygroundOutput = serde_json::from_str(&json).expect("valid JSON");
    assert_eq!(parsed.ok, out.ok);
    assert_eq!(parsed.llvm_ir, out.llvm_ir);
    assert_eq!(parsed.tokens, out.tokens);
    assert_eq!(parsed.ast, out.ast);
    assert_eq!(parsed.hir, out.hir);
    assert_eq!(parsed.diagnostics, out.diagnostics);

    let value: serde_json::Value = serde_json::from_str(&json).expect("valid JSON");
    for key in [
        "ok",
        "diagnostics",
        "tokens",
        "ast",
        "hir",
        "llvm_ir",
        "timings_ms",
    ] {
        assert!(value.get(key).is_some(), "missing key `{key}`");
    }
    assert!(value["timings_ms"]["codegen"].is_number());
}

#[test]
fn empty_source_is_an_error_not_a_panic() {
    let out = compile_playground("");
    assert!(!out.ok);
    assert!(all_diagnostics(&out).contains("main"));
}

/// The bytes of a [`WasmOutput`], decoded from its base64 field.
fn wasm_bytes(output: &WasmOutput) -> Vec<u8> {
    let encoded = output.wasm.as_ref().expect("a module was produced");
    BASE64.decode(encoded).expect("valid standard base64")
}

#[test]
fn hello_world_compiles_to_a_wasm_module() {
    let out = compile_wasm_playground("fn main() {\n    print(\"Hello, Typhoon!\");\n}\n");
    assert!(out.ok, "diagnostics: {}", out.diagnostics.join("\n"));
    assert!(out.diagnostics.is_empty());
    // The magic number is all this crate checks: `compile_to_wasm`
    // validates the module itself before returning it.
    assert_eq!(&wasm_bytes(&out)[..4], b"\0asm");
}

#[test]
fn type_error_produces_no_wasm() {
    let out = compile_wasm_playground("fn main() {\n    let x: str = 1;\n}\n");
    assert!(!out.ok);
    assert!(out.wasm.is_none());
    assert!(
        out.diagnostics.join("\n").contains("mismatched types"),
        "got: {:?}",
        out.diagnostics
    );
}

#[test]
fn wasm_output_round_trips_through_json() {
    let source = "fn main() {\n    print(1 + 2);\n}\n";
    let json = compile_wasm(source);
    let parsed: WasmOutput = serde_json::from_str(&json).expect("valid JSON");
    assert!(parsed.ok);
    assert_eq!(
        wasm_bytes(&parsed),
        wasm_bytes(&compile_wasm_playground(source))
    );

    // The page reads these four keys and nothing else.
    let value: serde_json::Value = serde_json::from_str(&json).expect("valid JSON");
    for key in ["ok", "diagnostics", "wasm", "compile_ms"] {
        assert!(value.get(key).is_some(), "missing key `{key}`");
    }
    assert!(value["compile_ms"].is_number());
    assert!(value["wasm"].is_string());

    let broken = compile_wasm("fn main() {\n    let x: str = 1;\n}\n");
    let value: serde_json::Value = serde_json::from_str(&broken).expect("valid JSON");
    assert_eq!(value["ok"], serde_json::Value::Bool(false));
    assert!(value["wasm"].is_null());
    assert!(
        !value["diagnostics"]
            .as_array()
            .expect("an array")
            .is_empty()
    );
}

#[test]
fn hostile_input_never_panics_in_the_wasm_backend() {
    // Same contract as `hostile_input_never_panics`: the Run button
    // compiles whatever is in the editor, so every one of these must come
    // back as an output rather than as a trap.
    let sources = [
        "",
        "fn main(",
        "fn main():\n    print(1)\n",
        "fn main() {\n    print(\"unclosed\n}\n",
        "struct C {\n    x: int\n}\n",
        "🌀 = 1\n",
    ];
    for source in sources {
        let out = compile_wasm_playground(source);
        assert_eq!(
            out.ok,
            out.wasm.is_some(),
            "`ok` and `wasm` disagree for {source:?}"
        );
        assert!(
            out.ok || !out.diagnostics.is_empty(),
            "{source:?} failed without a diagnostic"
        );
    }
}

#[test]
fn an_import_is_reported_instead_of_type_checking() {
    let source = "import geo;\n\nfn main() {\n    print(geo.area());\n}\n";
    let out = compile_playground(source);
    assert!(!out.ok);
    assert_eq!(out.diagnostics.len(), 1, "{}", all_diagnostics(&out));
    assert!(
        all_diagnostics(&out).contains(
            "the playground compiles a single file; `import` needs the command-line compiler"
        ),
        "got: {}",
        all_diagnostics(&out)
    );
    assert!(out.hir.is_none());
    assert!(!out.ast.is_empty());

    let run = compile_wasm_playground(source);
    assert!(!run.ok);
    assert!(run.wasm.is_none());
    assert_eq!(run.diagnostics.len(), 1, "{:?}", run.diagnostics);
    assert!(run.diagnostics[0].contains("`import` needs the command-line compiler"));
}

#[test]
fn std_imports_compile_in_the_playground() {
    let source = "\
import std.env;
import std.fs;
import std.io;

fn main() -> Result<None, io.IoError> {
    print(len(env.args()));
    let _ = io.read_line()?;
    let _ = fs.read_text(\"data.txt\");
    return Ok(None);
}
";
    let out = compile_playground(source);
    assert!(out.ok, "diagnostics: {}", all_diagnostics(&out));
    assert!(out.llvm_ir.as_deref().unwrap_or("").contains("ty_env_args"));

    let run = compile_wasm_playground(source);
    assert!(run.ok, "diagnostics: {:?}", run.diagnostics);
    assert_eq!(&wasm_bytes(&run)[..4], b"\0asm");
}

#[test]
fn playground_rejects_c_calls_with_playground_help() {
    let source = "\
extern libc {
    fn abs(n: c_int) -> c_int;
}

fn main() {
    print(libc.abs(-7));
}
";
    let out = compile_playground(source);
    assert!(!out.ok);
    assert!(out.llvm_ir.is_none());
    let diags = all_diagnostics(&out);
    assert!(
        diags.contains("`libc.abs` is only available on the native target"),
        "got:\n{diags}"
    );
    assert!(
        diags.contains(
            "the playground runs WebAssembly; use the command-line compiler to call C functions"
        ),
        "got:\n{diags}"
    );

    let run = compile_wasm_playground(source);
    assert!(!run.ok);
    assert!(run.wasm.is_none());
    let run_diags = run.diagnostics.join("\n");
    assert!(
        run_diags.contains("`libc.abs` is only available on the native target"),
        "got:\n{run_diags}"
    );
    assert!(
        run_diags.contains(
            "the playground runs WebAssembly; use the command-line compiler to call C functions"
        ),
        "got:\n{run_diags}"
    );
}

#[test]
fn playground_rejects_std_signal_with_signal_help() {
    let source = "\
import std.signal;

fn main() {
    signal.catch_shutdown();
    print(signal.shutdown_requested());
}
";
    let out = compile_playground(source);
    assert!(!out.ok);
    assert!(out.llvm_ir.is_none());
    let diags = all_diagnostics(&out);
    assert!(
        diags.contains("`std.signal` is only available on the native target"),
        "got:\n{diags}"
    );
    assert!(
        diags.contains("native-only standard library module"),
        "got:\n{diags}"
    );
    assert!(
        diags.contains("the program uses native-only items at 2 more places"),
        "got:\n{diags}"
    );
    assert!(
        diags.contains(
            "the playground runs WebAssembly; use the command-line compiler to handle signals"
        ),
        "got:\n{diags}"
    );

    let run = compile_wasm_playground(source);
    assert!(!run.ok);
    assert!(run.wasm.is_none());
    let run_diags = run.diagnostics.join("\n");
    assert!(
        run_diags.contains("`std.signal` is only available on the native target"),
        "got:\n{run_diags}"
    );
    assert!(
        run_diags.contains(
            "the playground runs WebAssembly; use the command-line compiler to handle signals"
        ),
        "got:\n{run_diags}"
    );
}

#[test]
fn playground_rejects_std_net_with_network_help() {
    let source = "\
import std.net;

fn main() {
    let _ = net.listen(\"127.0.0.1:0\");
}
";
    let out = compile_playground(source);
    assert!(!out.ok);
    assert!(out.llvm_ir.is_none());
    let diags = all_diagnostics(&out);
    assert!(
        diags.contains("`std.net` is only available on the native target"),
        "got:\n{diags}"
    );
    assert!(
        diags.contains("native-only standard library module"),
        "got:\n{diags}"
    );
    assert!(
        diags.contains("the program uses native-only items at 1 more place"),
        "got:\n{diags}"
    );
    assert!(
        diags.contains(
            "the playground runs WebAssembly; use the command-line compiler to use network sockets"
        ),
        "got:\n{diags}"
    );

    let run = compile_wasm_playground(source);
    assert!(!run.ok);
    assert!(run.wasm.is_none());
    let run_diags = run.diagnostics.join("\n");
    assert!(
        run_diags.contains("`std.net` is only available on the native target"),
        "got:\n{run_diags}"
    );
    assert!(
        run_diags.contains(
            "the playground runs WebAssembly; use the command-line compiler to use network sockets"
        ),
        "got:\n{run_diags}"
    );
}

#[test]
fn playground_accepts_unused_extern_declarations() {
    let source = "\
@link(\"unused.c\")
extern libc {
    fn abs(n: c_int) -> c_int;
}

fn main() {
    let p: c_ptr | None = None;
    print(p is None);
}
";
    let out = compile_playground(source);
    assert!(out.ok, "diagnostics: {}", all_diagnostics(&out));
    let run = compile_wasm_playground(source);
    assert!(run.ok, "diagnostics: {:?}", run.diagnostics);
    assert_eq!(&wasm_bytes(&run)[..4], b"\0asm");
}

#[test]
fn playground_llvm_ir_matches_codegen_on_all_examples() {
    let mut checked = 0;
    for entry in fs::read_dir(examples_dir()).expect("examples/ is readable") {
        let path = entry.expect("readable entry").path();
        if path.extension().is_none_or(|ext| ext != "ty") {
            continue;
        }
        let source = fs::read_to_string(&path).expect("readable example");
        let out = compile_playground(&source);
        let expected = typhoon_codegen::compile_to_llvm_ir(FILE_NAME, &source).ok();
        assert_eq!(
            out.llvm_ir,
            expected,
            "playground LLVM IR disagreed with typhoon_codegen on {}",
            path.display()
        );
        checked += 1;
    }
    assert!(checked > 0, "found no examples in {:?}", examples_dir());
}

#[test]
fn grouped_non_std_imports_preserve_exact_playground_diagnostic() {
    let source = "\
import std.io;
import alpha;
import beta;

fn main() {}
";
    let out = compile_playground(source);
    assert!(!out.ok);
    assert_eq!(out.diagnostics.len(), 1, "{}", all_diagnostics(&out));
    let diag = &out.diagnostics[0];
    assert!(
        diag.contains(
            "the playground compiles a single file; `import` needs the command-line compiler"
        ),
        "got:\n{diag}"
    );
    assert!(
        diag.contains("this module would be read from another file"),
        "got:\n{diag}"
    );
    assert!(diag.contains("and this one"), "got:\n{diag}");
    assert!(
        diag.contains("run `typhoon run main.ty` next to the module files"),
        "got:\n{diag}"
    );
    assert!(out.hir.is_none());
    assert!(out.llvm_ir.is_none());

    let run = compile_wasm_playground(source);
    assert!(!run.ok);
    assert_eq!(run.diagnostics, out.diagnostics);
}

#[test]
fn portable_source_std_module_compiles_in_playground() {
    use typhoon_std_sources::{StdSourceModule, StdSources, Targets};

    static SYNTH_STD: &[StdSourceModule] = &[
        StdSourceModule {
            path: "std.textfmt",
            display_name: "<std>/textfmt.ty",
            source: "\
import std.textfmt.wrap;

pub const DEFAULT_WIDTH: int = 8;

pub fn box_label(s: str) -> str {
    return wrap.bracket(s);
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

    let source = "\
import std.textfmt;

fn main() {
    print(textfmt.box_label(\"ok\"), textfmt.DEFAULT_WIDTH);
}
";
    let out = compile_playground_with_std_sources(source, StdSources(SYNTH_STD));
    assert!(out.ok, "diagnostics:\n{}", all_diagnostics(&out));
    assert!(out.diagnostics.is_empty());
    // `tokens` and `ast` dump only `playground.ty`, while `hir` and `llvm_ir`
    // include the imported source `std` modules (RFC-0012 §4.7 #4).
    assert!(!out.ast.contains("bracket"));
    assert!(!out.ast.contains("fn box_label"));
    assert!(!out.tokens.contains("bracket"));
    assert!(
        out.hir
            .as_deref()
            .unwrap_or("")
            .contains("std.textfmt.box_label")
    );
    assert!(
        out.llvm_ir
            .as_deref()
            .unwrap_or("")
            .contains("ty_user_std$textfmt$box_label")
    );

    let run = compile_wasm_playground_with_std_sources(source, StdSources(SYNTH_STD));
    assert!(run.ok, "diagnostics: {:?}", run.diagnostics);
    assert_eq!(&wasm_bytes(&run)[..4], b"\0asm");
}

#[test]
fn native_only_source_std_module_is_rejected_in_playground() {
    use typhoon_std_sources::{StdSourceModule, StdSources, Targets};

    static NATIVE_STD: &[StdSourceModule] = &[StdSourceModule {
        path: "std.native_demo",
        display_name: "<std>/native_demo.ty",
        source: "\
import std.signal;

pub fn run() -> bool {
    return signal.shutdown_requested();
}
",
        targets: Targets::NativeOnly,
    }];

    let source = "\
import std.native_demo;

fn main() {
    print(native_demo.run());
}
";
    let out = compile_playground_with_std_sources(source, StdSources(NATIVE_STD));
    assert!(!out.ok);
    assert!(out.llvm_ir.is_none());
    let diags = all_diagnostics(&out);
    assert!(
        diags.contains("`std.native_demo` is only available on the native target"),
        "got:\n{diags}"
    );
    assert!(
        diags.contains("native-only standard library module"),
        "got:\n{diags}"
    );
    assert!(
        diags.contains("the program uses native-only items at 1 more place"),
        "got:\n{diags}"
    );
    assert!(
        diags.contains(
            "the playground runs WebAssembly; use the command-line compiler to use `std.native_demo`"
        ),
        "got:\n{diags}"
    );
    assert!(
        !diags.contains("--> <std>/"),
        "primary span must not point into <std>/:\n{diags}"
    );

    let run = compile_wasm_playground_with_std_sources(source, StdSources(NATIVE_STD));
    assert!(!run.ok);
    assert!(run.wasm.is_none());
    assert_eq!(run.diagnostics, out.diagnostics);
}

#[test]
fn playground_compiles_production_std_json_and_http_proto() {
    let source = "\
import std.http.proto;
import std.json;

fn main() -> Result<None, str> {
    let w = json.JsonWriter.new();
    w.begin_object();
    w.field_str(\"mime\", proto.mime_type(\"app.wasm\"));
    w.field_str(\"date\", proto.format_http_date(0));
    w.end_object();
    print(w.to_str());
    return Ok(None);
}
";
    let out = compile_playground(source);
    assert!(out.ok, "diagnostics: {}", all_diagnostics(&out));
    assert!(out.llvm_ir.is_some());

    let run = compile_wasm_playground(source);
    assert!(run.ok, "diagnostics: {:?}", run.diagnostics);
    assert_eq!(&wasm_bytes(&run)[..4], b"\0asm");
}

#[test]
fn playground_rejects_production_std_http() {
    let source = "\
import std.http;

fn main() {
    let _ = http.ServerConfig.default();
}
";
    let out = compile_playground(source);
    assert!(!out.ok);
    assert!(out.llvm_ir.is_none());
    let diags = all_diagnostics(&out);
    assert!(
        diags.contains("`std.http` is only available on the native target"),
        "got:\n{diags}"
    );

    let run = compile_wasm_playground(source);
    assert!(!run.ok);
    assert!(run.wasm.is_none());
    assert_eq!(run.diagnostics, out.diagnostics);
}

#[test]
fn memory_limit_outputs_carry_the_limit_error() {
    let expected = "error: compiling this program would take more than 300 MiB of memory\n\
                    help: the command-line compiler takes a higher limit from TYPHOON_MEMORY_LIMIT";

    let out: PlaygroundOutput =
        serde_json::from_str(&memory_limit_output(300 << 20)).expect("PlaygroundOutput JSON");
    assert!(!out.ok);
    assert_eq!(out.diagnostics, [expected]);
    assert!(out.hir.is_none() && out.llvm_ir.is_none());

    let run: WasmOutput =
        serde_json::from_str(&memory_limit_wasm_output(300 << 20)).expect("WasmOutput JSON");
    assert!(!run.ok);
    assert_eq!(run.diagnostics, [expected]);
    assert!(run.wasm.is_none());
}

#[test]
fn entry_points_record_no_limit_hit_for_programs_that_fit() {
    let source = "fn main() {\n    print(1);\n}\n";
    let out: PlaygroundOutput = serde_json::from_str(&compile(source)).expect("JSON");
    assert!(out.ok, "diagnostics: {}", all_diagnostics(&out));
    let run: WasmOutput = serde_json::from_str(&compile_wasm(source)).expect("JSON");
    assert!(run.ok, "diagnostics: {:?}", run.diagnostics);
    assert_eq!(memory_limit_hit(), 0);
}

#[test]
fn playground_rejects_std_process_subprocess_and_keeps_exit_portable() {
    let portable = "import std.process;\n\nfn main() {\n    process.exit(0);\n}\n";
    let ok_out = compile_playground(portable);
    assert!(
        ok_out.ok,
        "process.exit must stay portable: {:?}",
        ok_out.diagnostics
    );
    let ok_wasm = compile_wasm_playground(portable);
    assert!(
        ok_wasm.ok,
        "process.exit wasm must stay portable: {:?}",
        ok_wasm.diagnostics
    );

    let call_src =
        "import std.process;\n\nfn main() {\n    let _ = process.command(\"echo\");\n}\n";
    let out = compile_playground(call_src);
    assert!(!out.ok);
    assert!(out.llvm_ir.is_none());
    let diags = all_diagnostics(&out);
    assert!(
        diags.contains("`process.command` is only available on the native target"),
        "got:\n{diags}"
    );
    assert!(
        diags.contains(
            "the playground runs WebAssembly; use the command-line compiler to run subprocesses"
        ),
        "got:\n{diags}"
    );

    let dead_src = "import std.process;\n\nfn helper(c: process.Command) {\n    c.arg(\"x\");\n}\n\nfn main() {}\n";
    let dead_out = compile_wasm_playground(dead_src);
    assert!(!dead_out.ok);
    assert!(dead_out.wasm.is_none());
    let dead_diags = dead_out.diagnostics.join("\n");
    assert!(
        dead_diags.contains("`process.Command` is only available on the native target"),
        "got:\n{dead_diags}"
    );
    assert!(
        dead_diags.contains("native-only standard library type"),
        "got:\n{dead_diags}"
    );
    assert!(
        dead_diags.contains(
            "the playground runs WebAssembly; use the command-line compiler to run subprocesses"
        ),
        "got:\n{dead_diags}"
    );
}

#[test]
fn playground_rejects_native_fs_and_env_and_keeps_not_found_portable() {
    let portable = "\
import std.env;
import std.fs;

fn main() {
    let _ = env.get(\"HOME\");
    let r = fs.read_text(\"missing.txt\");
    if r is Err {
        print(r.not_found());
    }
}
";
    let ok_out = compile_playground(portable);
    assert!(
        ok_out.ok,
        "portable std.fs/std.env/not_found must compile: {:?}",
        ok_out.diagnostics
    );
    let ok_wasm = compile_wasm_playground(portable);
    assert!(
        ok_wasm.ok,
        "portable std.fs/std.env/not_found wasm must compile: {:?}",
        ok_wasm.diagnostics
    );

    let fs_src = "import std.fs;\n\nfn main() {\n    let _ = fs.create_dir_all(\"a\");\n}\n";
    let fs_out = compile_playground(fs_src);
    assert!(!fs_out.ok);
    assert!(fs_out.llvm_ir.is_none());
    let fs_diags = all_diagnostics(&fs_out);
    assert!(
        fs_diags.contains("`fs.create_dir_all` is only available on the native target"),
        "got:\n{fs_diags}"
    );
    assert!(
        fs_diags.contains(
            "the playground runs WebAssembly; use the command-line compiler for native `std.fs` operations"
        ),
        "got:\n{fs_diags}"
    );
    let fs_wasm = compile_wasm_playground(fs_src);
    assert!(!fs_wasm.ok);
    assert!(fs_wasm.wasm.is_none());
    assert_eq!(fs_wasm.diagnostics, fs_out.diagnostics);

    let env_src = "import std.env;\n\nfn main() {\n    let _ = env.current_exe();\n}\n";
    let env_out = compile_playground(env_src);
    assert!(!env_out.ok);
    assert!(env_out.llvm_ir.is_none());
    let env_diags = all_diagnostics(&env_out);
    assert!(
        env_diags.contains("`env.current_exe` is only available on the native target"),
        "got:\n{env_diags}"
    );
    assert!(
        env_diags.contains(
            "the playground runs WebAssembly; use the command-line compiler for native `std.env` operations"
        ),
        "got:\n{env_diags}"
    );
    let env_wasm = compile_wasm_playground(env_src);
    assert!(!env_wasm.ok);
    assert!(env_wasm.wasm.is_none());
    assert_eq!(env_wasm.diagnostics, env_out.diagnostics);
}

#[test]
fn playground_wasm_reports_formal_diagnostic_on_local_overflow() {
    let mut body = String::new();
    for i in 0..50_005 {
        body.push_str(&format!("    let x{i} = 0;\n"));
    }
    let src = format!("fn huge() {{\n{body}}}\n\nfn main() {{\n    huge();\n}}\n");

    // LLVM IR compilation has no 50,000-local cap.
    let ir_out = compile_playground(&src);
    assert!(
        ir_out.ok,
        "unexpected IR diagnostics: {:?}",
        ir_out.diagnostics
    );

    // WebAssembly compilation must return a formal diagnostic, never an internal error.
    let wasm_out = compile_wasm_playground(&src);
    assert!(!wasm_out.ok);
    assert!(wasm_out.wasm.is_none());
    assert_eq!(wasm_out.diagnostics.len(), 1, "{:?}", wasm_out.diagnostics);
    let diag = &wasm_out.diagnostics[0];
    assert!(!diag.contains("internal error"), "got:\n{diag}");
    assert!(
        diag.contains(
            "function `huge` requires 50005 WebAssembly locals, exceeding the limit of 50000"
        ),
        "got:\n{diag}"
    );
    assert!(diag.contains("--> playground.ty:1:1"), "got:\n{diag}");
    assert!(
        diag.contains("help: split this function into smaller helper functions"),
        "got:\n{diag}"
    );

    // JSON entry point returns the exact same structured diagnostic.
    let parsed: WasmOutput = serde_json::from_str(&compile_wasm(&src)).expect("valid JSON");
    assert!(!parsed.ok);
    assert!(parsed.wasm.is_none());
    assert_eq!(parsed.diagnostics, wasm_out.diagnostics);
}
