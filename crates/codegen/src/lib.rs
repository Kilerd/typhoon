//! `typhoon-codegen` — Typhoon source to textual LLVM IR.
//!
//! See `docs/DESIGN.md` §6.2: the M0–M4 backend emits **text** LLVM IR
//! (LLVM 18+ syntax, opaque `ptr`) and hands it to the system `clang` for
//! optimisation and linking. There is no `llvm-sys` / `inkwell` dependency.
//!
//! The crate owns the last step of the pipeline and nothing else:
//! [`emit_program`] lowers a checked [`hir::Program`], one file or a whole
//! multi-module program (RFC-0005 §4.6 #4), and [`compile_to_llvm_ir`] runs
//! [`typhoon_loader::load_single_source`] and
//! [`typhoon_sema::check_program_single_file`] on one file first. It never
//! looks at the AST itself (DESIGN §6.1).
//!
//! ```
//! let ir = typhoon_codegen::compile_to_llvm_ir(
//!     "main.ty",
//!     "fn main() {\n    print(1 + 2);\n}\n",
//! )
//! .unwrap();
//! assert!(ir.contains("define i32 @main()"));
//! assert!(ir.contains("@ty_user_main"));
//! ```
//!
//! # Shape of the generated module
//!
//! * every user function becomes one `define internal`, its symbol mangled to
//!   `ty_user_<name>` (a method to `ty_method_<class>.<name>`) so that it can
//!   never collide with a C symbol or with another user function;
//! * every local becomes one `alloca` in the entry block plus loads and
//!   stores — `clang -O2` runs `mem2reg` and puts them back in registers;
//! * `@main` starts the runtime, calls the user's `main` and exits through
//!   `ty_rt_exit`, which flushes stdout.

#![warn(missing_docs)]

mod emit;

use typhoon_diag::{Diagnostics, SourceMap, render};
use typhoon_sema::hir;
use typhoon_std_sources::StdSources;

/// Lowers a checked program to textual LLVM IR: one module, whatever number
/// of source modules the program has, every symbol taken from the HIR.
pub fn emit_program(program: &hir::Program) -> String {
    emit::emit_module(program)
}

/// Formats a `f64` constant in the canonical LLVM IR spelling used by codegen.
#[doc(hidden)]
pub fn format_float_literal(value: f64) -> String {
    emit::float_literal(value)
}

/// Compiles one Typhoon source file to textual LLVM IR.
///
/// `file_name` is used only for diagnostics; `source` is the file's contents.
///
/// # Errors
///
/// Returns the rendered compiler diagnostics, one string per diagnostic, when
/// the program does not compile.
pub fn compile_to_llvm_ir(file_name: &str, source: &str) -> Result<String, Vec<String>> {
    compile_to_llvm_ir_with_std_sources(file_name, source, StdSources::production())
}

/// Like [`compile_to_llvm_ir`], with an explicit [`StdSources`] table for
/// integration tests (RFC-0012 §4.9 #1).
///
/// # Errors
///
/// As [`compile_to_llvm_ir`].
#[doc(hidden)]
pub fn compile_to_llvm_ir_with_std_sources(
    file_name: &str,
    source: &str,
    std_sources: StdSources,
) -> Result<String, Vec<String>> {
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
        Some(program) if !diags.has_errors() => Ok(emit_program(&program)),
        _ => Err(render_all(&diags, &sources)),
    }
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
