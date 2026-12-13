//! Programs of several modules, compiled from their entry file
//! (RFC-0005 §4.7 #1).
//!
//! The loader reads the entry file and every module it imports from the file
//! system, `typhoon-sema` checks them as one program, and the backends lower
//! that one checked program exactly as they lower a single file: one `.ll`
//! and one `clang` run, or one wasm module.

use std::path::Path;
use std::time::Instant;

use typhoon_diag::{Diagnostics, SourceMap, render};
use typhoon_loader::FsProvider;
use typhoon_sema::hir;

use crate::{Artifact, BuildOptions, DriverError, Target};

/// Parses and type-checks one in-memory source file, keeping the [`SourceMap`]
/// for link-time diagnostics.
pub(crate) fn check_source_with_sources(
    name: &str,
    src: &str,
) -> Result<(hir::Program, SourceMap), DriverError> {
    let mut sources = SourceMap::new();
    let file = sources.add(name, src);
    let mut diags = Diagnostics::new();
    let module = typhoon_parser::parse_module(file, src, &mut diags);
    let program = if diags.has_errors() {
        None
    } else {
        typhoon_sema::check_module(&module, file, &mut diags)
    };
    finish_check(program, &diags, sources)
}

/// Loads and type-checks the program whose entry file is `entry`, keeping the
/// [`SourceMap`] so link-time and wasm-rejection diagnostics carry source labels.
fn check_path_with_sources(entry: &Path) -> Result<(hir::Program, SourceMap), DriverError> {
    let mut sources = SourceMap::new();
    let mut diags = Diagnostics::new();
    let modules = typhoon_loader::load(&FsProvider, entry, &mut sources, &mut diags)?;
    let program = if diags.has_errors() {
        None
    } else {
        typhoon_sema::check_program(&modules, &mut diags)
    };
    finish_check(program, &diags, sources)
}

/// Converts the checked program or its diagnostics into a driver result.
fn finish_check(
    program: Option<hir::Program>,
    diags: &Diagnostics,
    sources: SourceMap,
) -> Result<(hir::Program, SourceMap), DriverError> {
    match program {
        Some(program) if !diags.has_errors() => Ok((program, sources)),
        _ => Err(DriverError::Compile(render_all(diags, &sources))),
    }
}

/// Loads and type-checks the program whose entry file is `entry`.
///
/// # Errors
///
/// [`DriverError::Io`] when the entry file cannot be read, and
/// [`DriverError::Compile`] with the rendered diagnostics of every module
/// otherwise. A syntax error or an import that names nothing is reported
/// without type-checking, which would only add noise, as for one file.
pub fn check_path(entry: &Path) -> Result<hir::Program, DriverError> {
    check_path_with_sources(entry).map(|(program, _)| program)
}

/// Compiles the program whose entry file is `entry` to LLVM IR.
///
/// # Errors
///
/// As [`check_path`].
pub fn compile_path_to_ir(entry: &Path) -> Result<String, DriverError> {
    Ok(typhoon_codegen::emit_program(&check_path(entry)?))
}

/// Formats the CLI help line for a native-only program rejected on wasm
/// (RFC-0007 §4.10 #2), keeping the entry path as the user wrote it.
fn native_only_cli_help(entry: &Path) -> String {
    format!(
        "C functions cannot run on WebAssembly; build a native binary with `typhoon build {}`",
        entry.display()
    )
}

/// Compiles the program whose entry file is `entry` to a wasm module.
///
/// # Errors
///
/// As [`check_path`], and [`DriverError::Compile`] with an internal error
/// when the module fails validation.
pub fn compile_path_to_wasm(entry: &Path) -> Result<Vec<u8>, DriverError> {
    let (program, sources) = check_path_with_sources(entry)?;
    let help = native_only_cli_help(entry);
    if let Some(diag) = typhoon_codegen_wasm::native_only_diagnostic(&program, &help) {
        return Err(DriverError::Compile(vec![render(&diag, &sources, false)]));
    }
    typhoon_codegen_wasm::emit_program(&program).map_err(|err| DriverError::Compile(vec![err]))
}

/// Compiles the program whose entry file is `entry`, with every module it
/// imports, to a native executable or a wasm package, as
/// [`compile_source`](crate::compile_source) does for one file.
///
/// # Errors
///
/// As [`compile_source`](crate::compile_source), and [`DriverError::Io`]
/// when the entry file cannot be read.
pub fn compile_path(entry: &Path, opts: &BuildOptions) -> Result<Artifact, DriverError> {
    let name = entry.to_string_lossy();
    match opts.target {
        Target::Wasm => {
            let module = compile_path_to_wasm(entry)?;
            crate::package_wasm(&name, &module, opts)
        }
        Target::Native => {
            let start = Instant::now();
            let (program, sources) = check_path_with_sources(entry)?;
            let links = crate::link::resolve_active_links(&program, &sources)?;
            let ir = typhoon_codegen::emit_program(&program);
            crate::build_native(&name, ir, &links, start.elapsed(), opts)
        }
    }
}

/// Renders every diagnostic, one string each.
fn render_all(diags: &Diagnostics, sources: &SourceMap) -> Vec<String> {
    let rendered: Vec<String> = diags.iter().map(|d| render(d, sources, false)).collect();
    if rendered.is_empty() {
        // Should not happen: checking only fails after a diagnostic.
        return vec!["internal error: compilation failed without a diagnostic".to_string()];
    }
    rendered
}
