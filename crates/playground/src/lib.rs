//! `typhoon-playground` — the typhoon compiler frontend, compiled to
//! WebAssembly for the web playground in `web/`.
//!
//! The crate is a thin shell around the real compiler crates: it runs the
//! pipeline of DESIGN §6.3 (`lexer` → `parser` → `sema` → `codegen`) over a
//! string and collects everything the playground wants to display — rendered
//! diagnostics, the token dump, the AST dump, the typed HIR dump, the textual
//! LLVM IR and per-phase timings — into one [`PlaygroundOutput`].
//!
//! Nothing here shells out or touches the filesystem, so the whole thing runs
//! inside a browser tab. That also makes the playground single-file: the
//! standard library imports `std.env`, `std.io` and `std.fs` work, since
//! their modules are built into the compiler (RFC-0006 §4.10), but a program
//! that imports anything else is reported rather than checked, since its
//! modules live in files only the command-line compiler can read
//! (RFC-0005 §4.7 #4). Turning the LLVM IR into a binary still needs the
//! native driver (`typhoon run file.ty`), but the page does not have to wait
//! for it to run a program: [`compile_wasm_playground`] goes down the second
//! backend of DESIGN §6.2.1 instead and hands the page a wasm module it can
//! instantiate itself.
//!
//! ```
//! let out = typhoon_playground::compile_playground("fn main() {\n    print(1);\n}\n");
//! assert!(out.ok);
//! assert!(out.llvm_ir.unwrap().contains("define i32 @main()"));
//! ```

#![warn(missing_docs)]

mod memory;

pub use memory::{memory_limit_hit, memory_limit_output, memory_limit_wasm_output};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::{Deserialize, Serialize};
use typhoon_diag::{Diagnostic, Diagnostics, SourceMap, render};
use typhoon_std_sources::StdSources;
use wasm_bindgen::prelude::*;
use web_time::Instant;

/// The name the playground's buffer is registered under in the source map; it
/// is what the `--> here:line:col` line of every diagnostic shows.
const FILE_NAME: &str = "playground.ty";

/// How long each phase of the pipeline took, in milliseconds.
///
/// The numbers are wall-clock and measured separately per phase: `parse`
/// includes lexing (the loader drives the parser and lexer itself), while
/// `sema` and `codegen` measure checking and LLVM IR emission once each.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Timings {
    /// Tokenizing the source for the token dump.
    pub lex: f64,
    /// Loading and parsing the source (lexes again internally).
    pub parse: f64,
    /// Name resolution, type checking and lowering to the typed HIR.
    pub sema: f64,
    /// Emitting textual LLVM IR.
    pub codegen: f64,
}

/// Everything the playground displays for one compilation.
///
/// Serialised to JSON by [`compile`]; the field names are the keys the page's
/// `main.js` reads.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlaygroundOutput {
    /// Whether the program compiled: no errors, and LLVM IR was produced.
    pub ok: bool,
    /// Every diagnostic, rendered as plain text (never ANSI-coloured).
    pub diagnostics: Vec<String>,
    /// The token dump ([`typhoon_lexer::dump_tokens`]); always produced.
    pub tokens: String,
    /// The AST dump ([`typhoon_ast::dump`]); always produced, because the
    /// parser recovers from syntax errors and still returns a module.
    pub ast: String,
    /// The typed HIR dump, or `None` when the program did not type-check.
    pub hir: Option<String>,
    /// The textual LLVM IR, or `None` when the program did not compile.
    pub llvm_ir: Option<String>,
    /// Per-phase wall-clock timings.
    pub timings_ms: Timings,
}

/// Runs the whole frontend over `source` and collects what the playground
/// shows.
///
/// Never fails and never panics: a program full of errors comes back with
/// `ok: false`, the diagnostics that explain it, and whatever dumps could
/// still be produced. Phases are skipped the same way the real compiler skips
/// them — type checking a tree with syntax errors would only add noise, so
/// `hir` is `None` as soon as the parser reported an error.
pub fn compile_playground(source: &str) -> PlaygroundOutput {
    compile_playground_with_std_sources(source, StdSources::production())
}

/// Like [`compile_playground`], resolving embedded source `std` modules from
/// an explicit [`StdSources`] table for integration tests (RFC-0012 §4.9 #1).
#[doc(hidden)]
pub fn compile_playground_with_std_sources(
    source: &str,
    std_sources: StdSources,
) -> PlaygroundOutput {
    let mut sources = SourceMap::new();
    let mut diags = Diagnostics::new();

    let started = Instant::now();
    let modules = typhoon_loader::load_single_source_with_std_sources(
        FILE_NAME,
        source,
        std_sources,
        &mut sources,
        &mut diags,
    );
    let parse = millis(started);
    let entry = modules.last();
    let ast = entry.map_or_else(String::new, |m| typhoon_ast::dump(&m.module));
    let (tokens, lex) = dump_entry_tokens(entry, source);

    // The playground compiles one user file in the editor (RFC-0005 §4.7 #4,
    // RFC-0012 §4.7 #4).
    if let Some(entry) = entry {
        reject_imports(&entry.module, &mut diags);
    }
    let (program, sema) = check_playground_program(&modules, std_sources, &mut diags);
    let hir = program.as_ref().map(typhoon_sema::dump_program);

    let mut codegen = 0.0;
    let llvm_ir = if !diags.has_errors()
        && let Some(ref prog) = program
    {
        let started = Instant::now();
        let ir = typhoon_codegen::emit_program(prog);
        codegen = millis(started);
        Some(ir)
    } else {
        None
    };

    PlaygroundOutput {
        ok: llvm_ir.is_some(),
        diagnostics: diags
            .iter()
            .map(|diag| render(diag, &sources, false))
            .collect(),
        tokens,
        ast,
        hir,
        llvm_ir,
        timings_ms: Timings {
            lex,
            parse,
            sema,
            codegen,
        },
    }
}

/// Dumps the raw token stream for the playground entry module, discarding
/// duplicate lexer diagnostics already reported by the loader.
fn dump_entry_tokens(entry: Option<&typhoon_ast::ParsedModule>, source: &str) -> (String, f64) {
    let Some(entry) = entry else {
        return (String::new(), 0.0);
    };
    let mut lexer_diags = Diagnostics::new();
    let started = Instant::now();
    let raw_tokens = typhoon_lexer::tokenize(entry.file, source, &mut lexer_diags);
    let lex = millis(started);
    (typhoon_lexer::dump_tokens(&raw_tokens), lex)
}

/// Runs single-file semantic analysis and playground native-only rejection when
/// earlier phases succeeded without errors.
fn check_playground_program(
    modules: &[typhoon_ast::ParsedModule],
    std_sources: StdSources,
    diags: &mut Diagnostics,
) -> (Option<typhoon_sema::hir::Program>, f64) {
    if diags.has_errors() {
        return (None, 0.0);
    }
    let started = Instant::now();
    let checked =
        typhoon_sema::check_program_single_file_with_std_sources(modules, std_sources, diags);
    let sema = millis(started);
    if let Some(ref prog) = checked
        && let Some(diag) = typhoon_codegen_wasm::native_only_diagnostic(
            prog,
            typhoon_codegen_wasm::NativeOnlyContext::Playground,
        )
    {
        diags.push(diag);
    }
    (checked, sema)
}

/// Reports the non-`std` imports of `module`, which the playground cannot load:
/// it compiles the one file in the editor, while virtual `std.*` modules need
/// no files (RFC-0006 §4.10 #1).
fn reject_imports(module: &typhoon_ast::Module, diags: &mut Diagnostics) -> bool {
    let mut non_std = module
        .imports
        .iter()
        .filter(|import| import.path.first().as_str() != "std");
    let Some(first) = non_std.next() else {
        return false;
    };
    let mut diag = Diagnostic::error(
        "the playground compiles a single file; `import` needs the command-line compiler",
    )
    .with_label(first.span, "this module would be read from another file");
    for import in non_std {
        diag = diag.with_secondary(import.span, "and this one");
    }
    diags.push(diag.with_help("run `typhoon run main.ty` next to the module files"));
    true
}

/// Milliseconds elapsed since `started`, as a float.
fn millis(started: Instant) -> f64 {
    started.elapsed().as_secs_f64() * 1000.0
}

/// Compiles `source` and returns [`PlaygroundOutput`] as a JSON string.
///
/// A string rather than a structured value keeps the JS side free of
/// generated glue for every field, and the payload (LLVM IR, dumps) is text
/// anyway.
///
/// The compilation runs under the memory limit of DESIGN §6.4; crossing it
/// traps the module, and [`memory_limit_output`] is what the page shows then.
#[wasm_bindgen]
pub fn compile(source: &str) -> String {
    let _limit = memory::Armed::for_source(source);
    playground_json(&compile_playground(source))
}

/// [`PlaygroundOutput`] as the JSON string [`compile`] returns.
fn playground_json(output: &PlaygroundOutput) -> String {
    serde_json::to_string(output).unwrap_or_else(|err| {
        // `PlaygroundOutput` is plain strings and floats, so this cannot
        // happen; report it as a diagnostic rather than panicking.
        format!(
            "{{\"ok\":false,\"diagnostics\":[\"internal error: {}\"],\
             \"tokens\":\"\",\"ast\":\"\",\"hir\":null,\"llvm_ir\":null,\
             \"timings_ms\":{{\"lex\":0,\"parse\":0,\"sema\":0,\"codegen\":0}}}}",
            err.to_string().replace('"', "'")
        )
    })
}

/// The result of compiling one program for in-browser execution.
///
/// Serialised to JSON by [`compile_wasm`]; the field names are the keys the
/// page's `worker.js` and `main.js` read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WasmOutput {
    /// Whether a module was produced.
    pub ok: bool,
    /// Every diagnostic, rendered as plain text (never ANSI-coloured); empty
    /// when the program compiled.
    pub diagnostics: Vec<String>,
    /// The module as standard base64 (with padding), or `None` when the
    /// program did not compile.
    ///
    /// Base64 rather than an array of numbers because the payload crosses into
    /// JS as JSON, which has no byte string: a `Uint8Array` would become tens
    /// of thousands of decimal literals, several times the size of the module
    /// it describes.
    pub wasm: Option<String>,
    /// Wall-clock milliseconds spent in the backend.
    pub compile_ms: f64,
}

/// Compiles `source` to a WebAssembly module the page can run itself.
///
/// This is the whole pipeline again, not a continuation of
/// [`compile_playground`]: [`typhoon_codegen_wasm::compile_to_wasm`] only
/// exposes a source-to-module entry point, so a page that shows both the LLVM
/// IR and runs the program parses it twice. That is cheap next to the round
/// trip through a worker, and it keeps the two backends independent — the wasm
/// module the user runs is exactly what `typhoon build --target wasm` would
/// produce for the same file.
///
/// Never fails and never panics; a program that does not compile comes back
/// with `ok: false`, `wasm: None` and the diagnostics that explain it.
pub fn compile_wasm_playground(source: &str) -> WasmOutput {
    compile_wasm_playground_with_std_sources(source, StdSources::production())
}

/// Like [`compile_wasm_playground`], resolving embedded source `std` modules
/// from an explicit [`StdSources`] table for integration tests
/// (RFC-0012 §4.9 #1).
#[doc(hidden)]
pub fn compile_wasm_playground_with_std_sources(
    source: &str,
    std_sources: StdSources,
) -> WasmOutput {
    let started = Instant::now();
    let mut sources = SourceMap::new();
    let mut diags = Diagnostics::new();
    let modules = typhoon_loader::load_single_source_with_std_sources(
        FILE_NAME,
        source,
        std_sources,
        &mut sources,
        &mut diags,
    );
    let rejected = modules
        .last()
        .is_some_and(|entry| reject_imports(&entry.module, &mut diags));
    if rejected || diags.has_errors() {
        return WasmOutput {
            ok: false,
            diagnostics: diags.iter().map(|d| render(d, &sources, false)).collect(),
            wasm: None,
            compile_ms: millis(started),
        };
    }
    let program =
        typhoon_sema::check_program_single_file_with_std_sources(&modules, std_sources, &mut diags);
    let Some(program) = program.filter(|_| !diags.has_errors()) else {
        return WasmOutput {
            ok: false,
            diagnostics: diags.iter().map(|d| render(d, &sources, false)).collect(),
            wasm: None,
            compile_ms: millis(started),
        };
    };
    if let Some(diag) = typhoon_codegen_wasm::native_only_diagnostic(
        &program,
        typhoon_codegen_wasm::NativeOnlyContext::Playground,
    ) {
        diags.push(diag);
        return WasmOutput {
            ok: false,
            diagnostics: diags.iter().map(|d| render(d, &sources, false)).collect(),
            wasm: None,
            compile_ms: millis(started),
        };
    }
    let compiled = typhoon_codegen_wasm::emit_program_with_sources(&program, &sources);
    let compile_ms = millis(started);

    match compiled {
        Ok(module) => WasmOutput {
            ok: true,
            diagnostics: Vec::new(),
            wasm: Some(BASE64.encode(module)),
            compile_ms,
        },
        Err(rendered) => WasmOutput {
            ok: false,
            diagnostics: rendered,
            wasm: None,
            compile_ms,
        },
    }
}

/// Compiles `source` for execution and returns [`WasmOutput`] as a JSON
/// string.
///
/// The counterpart of [`compile`]: a string rather than a structured value, so
/// that the JS side needs no generated glue per field. The memory limit is
/// the same, and [`memory_limit_wasm_output`] is shown for crossing it.
#[wasm_bindgen]
pub fn compile_wasm(source: &str) -> String {
    let _limit = memory::Armed::for_source(source);
    wasm_json(&compile_wasm_playground(source))
}

/// [`WasmOutput`] as the JSON string [`compile_wasm`] returns.
fn wasm_json(output: &WasmOutput) -> String {
    serde_json::to_string(output).unwrap_or_else(|err| {
        // `WasmOutput` is plain strings and a float, so this cannot happen;
        // report it as a diagnostic rather than panicking.
        format!(
            "{{\"ok\":false,\"diagnostics\":[\"internal error: {}\"],\
             \"wasm\":null,\"compile_ms\":0}}",
            err.to_string().replace('"', "'")
        )
    })
}

/// Routes Rust panics to `console.error` with a readable stack, so that a
/// compiler bug shows up in the browser console instead of as an opaque
/// `unreachable` trap.
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen(start)]
pub fn init() {
    console_error_panic_hook::set_once();
}

#[cfg(test)]
#[path = "lib_tests.rs"]
mod tests;
