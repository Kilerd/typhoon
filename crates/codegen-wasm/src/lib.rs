//! `typhoon-codegen-wasm` — Typhoon source to a binary WebAssembly module.
//!
//! See `docs/DESIGN.md` §6.2.1. This is the second backend: it lowers the same
//! typed HIR `typhoon-codegen` lowers to LLVM IR, but emits a wasm module
//! directly with [`wasm_encoder`] — no LLVM, no text format, no interpreter.
//! It is what runs Typhoon in a browser (the playground's Run button) and what
//! `typhoon build --target wasm` produces.
//!
//! The emitted module is only half a program: it imports the linear memory and
//! the `ty_*` C ABI from a second instance, `crates/runtime` compiled for
//! `wasm32-unknown-unknown`, so both backends share one runtime implementation
//! byte for byte. A loader instantiates the runtime first, then the user
//! module with the runtime's exports, and calls the user module's `_start`.
//!
//! ```
//! let wasm = typhoon_codegen_wasm::compile_to_wasm(
//!     "main.ty",
//!     "fn main() {\n    print(\"Hello\");\n}\n",
//! )
//! .unwrap();
//! assert_eq!(&wasm[..4], b"\0asm");
//! ```
//!
//! # Shape of the generated module
//!
//! * one wasm function per user function, in HIR order, plus an exported
//!   `_start` that starts the runtime, materialises the string literals, calls
//!   the user's `main` and exits through `ty_rt_exit`;
//! * every local becomes a wasm local — `int` an `i64`, `float` an `f64`,
//!   `bool` an `i32`, every reference an `i32` address, and a `tuple` one local
//!   per member;
//! * string literals live in passive data segments and are copied into
//!   runtime-allocated blocks by `_start`, because the two modules share one
//!   heap and the user module has no static address space of its own.
//!
//! Every module is validated with [`wasmparser`] before it is returned, so a
//! lowering bug fails at compile time rather than as a trap in the browser.

#![warn(missing_docs)]

mod emit;
mod layout;
mod limits;
mod rt;
mod tree_locals;

pub use emit::START_EXPORT;
pub use limits::MAX_WASM_LOCALS;
#[doc(hidden)]
pub use tree_locals::{TreeLocals, tree_locals};

/// Formatting and capture mode for wasm `print` / `eprint` / `repr` lowering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PrintContext {
    /// Top-level `print`: strings print verbatim, no capture buffer is open.
    Stdout,
    /// Top-level `eprint`: strings print verbatim inside a capture buffer.
    Stderr,
    /// Inside a container or `repr`: strings print quoted inside a capture buffer.
    Repr,
}

impl PrintContext {
    pub(crate) fn top_level(stderr: bool) -> Self {
        if stderr {
            PrintContext::Stderr
        } else {
            PrintContext::Stdout
        }
    }

    pub(crate) fn is_quoted(self) -> bool {
        matches!(self, PrintContext::Repr)
    }

    pub(crate) fn in_capture(self) -> bool {
        matches!(self, PrintContext::Stderr | PrintContext::Repr)
    }
}

use typhoon_diag::{Diagnostic, Diagnostics, SourceMap, render};
use typhoon_sema::hir;
use typhoon_std_sources::StdSources;

/// Context in which a native-only diagnostic is rendered, determining its help
/// text (RFC-0012 §4.6 #4, RFC-0013 §4.8 #2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeOnlyContext<'a> {
    /// Command-line compiler (`typhoon build --target wasm <entry>`).
    Cli {
        /// Display path of the entry file shown in the suggested command.
        entry: &'a str,
    },
    /// Browser playground (runs WebAssembly only).
    Playground,
}

/// Formats the help line for a native-only diagnostic from `(kind, source, ctx)`
/// (RFC-0007 §4.10 #2/#4, RFC-0010 §4.5 #6, RFC-0012 §4.6 #4, RFC-0013 §4.8 #2).
pub(crate) fn native_only_help(
    kind: hir::NativeOnlyKind,
    source: &str,
    ctx: NativeOnlyContext<'_>,
) -> String {
    match (kind, source, ctx) {
        (hir::NativeOnlyKind::ExternCall, _, NativeOnlyContext::Cli { entry }) => format!(
            "C functions cannot run on WebAssembly; build a native binary with `typhoon build {entry}`"
        ),
        (hir::NativeOnlyKind::ExternCall, _, NativeOnlyContext::Playground) => {
            "the playground runs WebAssembly; use the command-line compiler to call C functions"
                .to_string()
        }
        (hir::NativeOnlyKind::StdVirtual, "std.signal", NativeOnlyContext::Cli { entry }) => {
            format!(
                "signals cannot be delivered to a WebAssembly program; build a native binary with `typhoon build {entry}`"
            )
        }
        (hir::NativeOnlyKind::StdVirtual, "std.signal", NativeOnlyContext::Playground) => {
            "the playground runs WebAssembly; use the command-line compiler to handle signals"
                .to_string()
        }
        (hir::NativeOnlyKind::StdVirtual, "std.net", NativeOnlyContext::Cli { entry }) => {
            format!(
                "network sockets cannot be used in a WebAssembly program; build a native binary with `typhoon build {entry}`"
            )
        }
        (hir::NativeOnlyKind::StdVirtual, "std.net", NativeOnlyContext::Playground) => {
            "the playground runs WebAssembly; use the command-line compiler to use network sockets"
                .to_string()
        }
        (hir::NativeOnlyKind::StdVirtual, "std.process", NativeOnlyContext::Cli { entry }) => {
            format!(
                "subprocesses cannot be started in a WebAssembly program; build a native binary with `typhoon build {entry}`"
            )
        }
        (hir::NativeOnlyKind::StdVirtual, "std.process", NativeOnlyContext::Playground) => {
            "the playground runs WebAssembly; use the command-line compiler to run subprocesses"
                .to_string()
        }
        (
            hir::NativeOnlyKind::StdVirtual,
            module @ ("std.fs" | "std.env"),
            NativeOnlyContext::Cli { entry },
        ) => format!(
            "this `{module}` function is only available on the native target; build a native binary with `typhoon build {entry}`"
        ),
        (
            hir::NativeOnlyKind::StdVirtual,
            module @ ("std.fs" | "std.env"),
            NativeOnlyContext::Playground,
        ) => format!(
            "the playground runs WebAssembly; use the command-line compiler for native `{module}` operations"
        ),
        (
            hir::NativeOnlyKind::StdVirtual | hir::NativeOnlyKind::StdSource,
            module,
            NativeOnlyContext::Cli { entry },
        ) => format!(
            "`{module}` cannot run on WebAssembly; build a native binary with `typhoon build {entry}`"
        ),
        (
            hir::NativeOnlyKind::StdVirtual | hir::NativeOnlyKind::StdSource,
            module,
            NativeOnlyContext::Playground,
        ) => format!(
            "the playground runs WebAssembly; use the command-line compiler to use `{module}`"
        ),
    }
}

/// Builds the compile-time diagnostic when `program` has any native-only use
/// (RFC-0007 §4.10 #2, #4; RFC-0010 §4.5 #6; RFC-0012 §4.6 #4; RFC-0013 §4.8 #2),
/// or `None` when the program is portable.
pub fn native_only_diagnostic(
    program: &hir::Program,
    ctx: NativeOnlyContext<'_>,
) -> Option<Diagnostic> {
    let first = program.native_only_uses.first()?;
    let rest = program.native_only_uses.len() - 1;
    let label = match (first.kind, first.form) {
        (hir::NativeOnlyKind::ExternCall, _) => "calls a C function",
        (
            hir::NativeOnlyKind::StdVirtual | hir::NativeOnlyKind::StdSource,
            hir::NativeOnlyForm::ModuleImport,
        ) => "native-only standard library module",
        (
            hir::NativeOnlyKind::StdVirtual | hir::NativeOnlyKind::StdSource,
            hir::NativeOnlyForm::ItemImport,
        ) => "native-only standard library item",
        (
            hir::NativeOnlyKind::StdVirtual | hir::NativeOnlyKind::StdSource,
            hir::NativeOnlyForm::TypeRef,
        ) => "native-only standard library type",
        (
            hir::NativeOnlyKind::StdVirtual | hir::NativeOnlyKind::StdSource,
            hir::NativeOnlyForm::Call,
        ) => "calls a native-only standard library function",
    };
    let mut diag = Diagnostic::error(format!(
        "`{}` is only available on the native target",
        first.display
    ))
    .with_label(first.span, label);
    if let Some(import_span) = first.entry_import {
        diag = diag.with_secondary(
            import_span,
            typhoon_std_sources::REACHED_THROUGH_IMPORT_LABEL,
        );
    }
    if rest > 0 {
        let places = if rest == 1 {
            "1 more place".to_string()
        } else {
            format!("{rest} more places")
        };
        let all_extern = program
            .native_only_uses
            .iter()
            .all(|u| u.kind == hir::NativeOnlyKind::ExternCall);
        let subject = if all_extern {
            "calls C functions"
        } else {
            "uses native-only items"
        };
        diag = diag.with_note(format!("the program {subject} at {places}"));
    }
    let help = native_only_help(first.kind, &first.source, ctx);
    Some(diag.with_help(help))
}

/// Lowers a checked program to a binary wasm module, one module whatever
/// number of source modules the program has (RFC-0005 §4.6 #4), and
/// validates it.
///
/// # Errors
///
/// An error message if the program has native-only uses (RFC-0007 §4.10 #2),
/// if a function exceeds [`MAX_WASM_LOCALS`], or if the emitted module fails
/// validation.
pub fn emit_program(program: &hir::Program) -> Result<Vec<u8>, String> {
    if let Some(first) = program.native_only_uses.first() {
        let help = native_only_help(
            first.kind,
            &first.source,
            NativeOnlyContext::Cli { entry: "<file>" },
        );
        return Err(format!(
            "error: `{}` is only available on the native target\nhelp: {help}",
            first.display,
        ));
    }
    let wasm = emit::emit_module(program).map_err(limits::EmitError::into_message)?;
    validate_emitted(&wasm)
}

/// Like [`emit_program`], rendering compile-time wasm diagnostics (such as
/// functions exceeding [`MAX_WASM_LOCALS`]) with source spans from `sources`.
///
/// # Errors
///
/// Rendered diagnostics when the program cannot be lowered to WebAssembly, or
/// a single `internal error` string if validation fails unexpectedly.
pub fn emit_program_with_sources(
    program: &hir::Program,
    sources: &SourceMap,
) -> Result<Vec<u8>, Vec<String>> {
    if let Some(diag) = native_only_diagnostic(program, NativeOnlyContext::Cli { entry: "<file>" })
    {
        return Err(vec![render(&diag, sources, false)]);
    }
    let wasm = emit::emit_module(program).map_err(|err| err.render_all(Some(sources)))?;
    validate_emitted(&wasm).map_err(|err| vec![err])
}

/// Validates a freshly emitted wasm module and wraps unexpected failures as
/// internal errors.
fn validate_emitted(wasm: &[u8]) -> Result<Vec<u8>, String> {
    match validate(wasm) {
        Ok(()) => Ok(wasm.to_vec()),
        Err(message) => Err(format!(
            "internal error: the generated wasm module is invalid: {message}\n\
             note: this is a bug in typhoon-codegen-wasm, please report it"
        )),
    }
}

/// Compiles one Typhoon source file to a binary wasm module.
///
/// `file_name` is used only for diagnostics; `source` is the file's contents.
///
/// # Errors
///
/// Returns the rendered compiler diagnostics, one string per diagnostic, when
/// the program does not compile — or a single `internal error` string if the
/// emitted module fails validation, which is always a bug in this crate.
pub fn compile_to_wasm(file_name: &str, source: &str) -> Result<Vec<u8>, Vec<String>> {
    compile_to_wasm_with_std_sources(file_name, source, StdSources::production())
}

/// Like [`compile_to_wasm`], with an explicit [`StdSources`] table for
/// integration tests (RFC-0012 §4.9 #1).
///
/// # Errors
///
/// As [`compile_to_wasm`].
#[doc(hidden)]
pub fn compile_to_wasm_with_std_sources(
    file_name: &str,
    source: &str,
    std_sources: StdSources,
) -> Result<Vec<u8>, Vec<String>> {
    let (program, sources) = check_for_wasm(file_name, source, std_sources)?;
    emit_program_with_sources(&program, &sources)
}

/// What the wasm backend takes for the decision trees of each function of
/// one Typhoon source file, against what the checker counted for them, for
/// the tests that hold that count to the module (see [`tree_locals`]).
///
/// # Errors
///
/// As [`compile_to_wasm`], or the message of [`tree_locals`].
#[doc(hidden)]
pub fn tree_locals_of(file_name: &str, source: &str) -> Result<Vec<TreeLocals>, Vec<String>> {
    let (program, _) = check_for_wasm(file_name, source, StdSources::production())?;
    tree_locals(&program).map_err(|e| vec![e])
}

/// Loads and checks one source file for wasm: the program and its source map,
/// or the rendered diagnostics, a native-only use among them.
fn check_for_wasm(
    file_name: &str,
    source: &str,
    std_sources: StdSources,
) -> Result<(hir::Program, SourceMap), Vec<String>> {
    let mut sources = SourceMap::new();
    let mut diags = Diagnostics::new();

    let modules = typhoon_loader::load_single_source_with_std_sources(
        file_name,
        source,
        std_sources,
        &mut sources,
        &mut diags,
    );
    // A syntax error leaves error nodes all over the tree; type-checking it
    // would only add noise, so the parser's diagnostics are reported alone.
    let program = if diags.has_errors() {
        None
    } else {
        typhoon_sema::check_program_single_file_with_std_sources(&modules, std_sources, &mut diags)
    };

    match program {
        Some(program) if !diags.has_errors() => {
            if let Some(diag) =
                native_only_diagnostic(&program, NativeOnlyContext::Cli { entry: file_name })
            {
                diags.push(diag);
                return Err(render_all(&diags, &sources));
            }
            Ok((program, sources))
        }
        _ => Err(render_all(&diags, &sources)),
    }
}

/// Validates a wasm module the way an engine would before running it.
///
/// # Errors
///
/// The validator's message, which points at the offending byte offset.
pub fn validate(wasm: &[u8]) -> Result<(), String> {
    wasmparser::Validator::new()
        .validate_all(wasm)
        .map(|_| ())
        .map_err(|err| err.to_string())
}

/// Renders every diagnostic, one string each.
fn render_all(diags: &Diagnostics, sources: &SourceMap) -> Vec<String> {
    let rendered: Vec<String> = diags
        .iter()
        .map(|diag| render(diag, sources, false))
        .collect();
    if rendered.is_empty() {
        // Should not happen: checking only fails after a diagnostic.
        return vec!["internal error: compilation failed without a diagnostic".to_string()];
    }
    rendered
}
