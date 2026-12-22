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
use typhoon_loader::{FsProvider, SourceProvider};
use typhoon_sema::hir;
use typhoon_std_sources::StdSources;

use crate::{Artifact, BuildOptions, Code, Compiled, DriverError, Target};

/// Parses and type-checks one in-memory source file, keeping the [`SourceMap`]
/// for link-time diagnostics.
pub(crate) fn check_source_with_sources(
    name: &str,
    src: &str,
    std_sources: StdSources,
) -> Result<(hir::Program, SourceMap), DriverError> {
    let mut sources = SourceMap::new();
    let mut diags = Diagnostics::new();
    let modules = typhoon_loader::load_single_source_with_std_sources(
        name,
        src,
        std_sources,
        &mut sources,
        &mut diags,
    );
    let program = if diags.has_errors() {
        None
    } else {
        typhoon_sema::check_program_single_file_with_std_sources(&modules, std_sources, &mut diags)
    };
    finish_check(program, &diags, sources)
}

/// Loads, through `provider`, and type-checks the program whose entry file is
/// `entry`, keeping the [`SourceMap`] so link-time and wasm-rejection
/// diagnostics carry source labels.
fn check_path_with_sources(
    provider: &dyn SourceProvider,
    entry: &Path,
    std_sources: StdSources,
) -> Result<(hir::Program, SourceMap), DriverError> {
    let mut sources = SourceMap::new();
    let mut diags = Diagnostics::new();
    let modules = typhoon_loader::load_with_std_sources(
        provider,
        entry,
        std_sources,
        &mut sources,
        &mut diags,
    )?;
    let program = if diags.has_errors() {
        None
    } else {
        typhoon_sema::check_program_with_std_sources(&modules, std_sources, &mut diags)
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
    check_path_with_std_sources(entry, StdSources::production())
}

/// Like [`check_path`], with an explicit [`StdSources`] table for integration
/// tests (RFC-0012 §4.9 #1).
///
/// # Errors
///
/// As [`check_path`].
#[doc(hidden)]
pub fn check_path_with_std_sources(
    entry: &Path,
    std_sources: StdSources,
) -> Result<hir::Program, DriverError> {
    check_path_with_sources(&FsProvider, entry, std_sources).map(|(program, _)| program)
}

/// Compiles the program whose entry file is `entry` to LLVM IR.
///
/// # Errors
///
/// As [`check_path`].
pub fn compile_path_to_ir(entry: &Path) -> Result<String, DriverError> {
    compile_path_to_ir_with_std_sources(entry, StdSources::production())
}

/// Like [`compile_path_to_ir`], reading the program's files through
/// `provider` rather than straight from the file system; the CLI meters them
/// this way for its memory limit (DESIGN §6.4).
///
/// # Errors
///
/// As [`compile_path_to_ir`].
pub fn compile_path_to_ir_with_provider(
    provider: &dyn SourceProvider,
    entry: &Path,
) -> Result<String, DriverError> {
    let (program, _) = check_path_with_sources(provider, entry, StdSources::production())?;
    Ok(typhoon_codegen::emit_program(&program))
}

/// Lexes a single source file read through `provider` and returns its textual
/// token dump.
///
/// # Errors
///
/// [`DriverError::Io`] when `entry` cannot be read, and
/// [`DriverError::Compile`] with the rendered diagnostics if lexing fails.
pub fn dump_tokens_path_with_provider(
    provider: &dyn SourceProvider,
    entry: &Path,
) -> Result<String, DriverError> {
    let source = provider.read_file(entry)?;
    let mut sources = SourceMap::new();
    let mut diags = Diagnostics::new();
    let file = sources.add(entry.display().to_string(), source.clone());
    let tokens = typhoon_lexer::tokenize(file, &source, &mut diags);
    if diags.has_errors() {
        return Err(DriverError::Compile(render_all(&diags, &sources)));
    }
    Ok(typhoon_lexer::dump_tokens(&tokens))
}

/// Parses a single source file read through `provider` and returns its textual
/// AST dump.
///
/// # Errors
///
/// [`DriverError::Io`] when `entry` cannot be read, and
/// [`DriverError::Compile`] with the rendered diagnostics if parsing fails.
pub fn dump_ast_path_with_provider(
    provider: &dyn SourceProvider,
    entry: &Path,
) -> Result<String, DriverError> {
    let source = provider.read_file(entry)?;
    let mut sources = SourceMap::new();
    let mut diags = Diagnostics::new();
    let file = sources.add(entry.display().to_string(), source.clone());
    let module = typhoon_parser::parse_module(file, &source, &mut diags);
    if diags.has_errors() {
        return Err(DriverError::Compile(render_all(&diags, &sources)));
    }
    Ok(typhoon_ast::dump(&module))
}

/// Loads and type-checks the program rooted at `entry` through `provider` and
/// returns its textual HIR dump.
///
/// # Errors
///
/// As [`check_path`].
pub fn dump_hir_path_with_provider(
    provider: &dyn SourceProvider,
    entry: &Path,
) -> Result<String, DriverError> {
    let (program, _) = check_path_with_sources(provider, entry, StdSources::production())?;
    Ok(typhoon_sema::dump_program(&program))
}

/// Like [`compile_path_to_ir`], with an explicit [`StdSources`] table for
/// integration tests (RFC-0012 §4.9 #1).
///
/// # Errors
///
/// As [`compile_path_to_ir`].
#[doc(hidden)]
pub fn compile_path_to_ir_with_std_sources(
    entry: &Path,
    std_sources: StdSources,
) -> Result<String, DriverError> {
    Ok(typhoon_codegen::emit_program(&check_path_with_std_sources(
        entry,
        std_sources,
    )?))
}

/// Compiles the program whose entry file is `entry` to a wasm module.
///
/// # Errors
///
/// As [`check_path`], and [`DriverError::Compile`] with a formal diagnostic
/// when a function exceeds the WebAssembly local limit (or an internal error
/// if validation fails unexpectedly).
pub fn compile_path_to_wasm(entry: &Path) -> Result<Vec<u8>, DriverError> {
    compile_path_to_wasm_with_std_sources(entry, StdSources::production())
}

/// Like [`compile_path_to_wasm`], with an explicit [`StdSources`] table for
/// integration tests (RFC-0012 §4.9 #1).
///
/// # Errors
///
/// As [`compile_path_to_wasm`].
#[doc(hidden)]
pub fn compile_path_to_wasm_with_std_sources(
    entry: &Path,
    std_sources: StdSources,
) -> Result<Vec<u8>, DriverError> {
    compile_path_to_wasm_from(&FsProvider, entry, std_sources)
}

/// Compiles the program whose entry file is `entry`, read through `provider`,
/// to a wasm module.
fn compile_path_to_wasm_from(
    provider: &dyn SourceProvider,
    entry: &Path,
    std_sources: StdSources,
) -> Result<Vec<u8>, DriverError> {
    let (program, sources) = check_path_with_sources(provider, entry, std_sources)?;
    let entry_display = entry.display().to_string();
    let ctx = typhoon_codegen_wasm::NativeOnlyContext::Cli {
        entry: &entry_display,
    };
    if let Some(diag) = typhoon_codegen_wasm::native_only_diagnostic(&program, ctx) {
        return Err(DriverError::Compile(vec![render(&diag, &sources, false)]));
    }
    typhoon_codegen_wasm::emit_program_with_sources(&program, &sources)
        .map_err(DriverError::Compile)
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
    compile_path_with_std_sources(entry, opts, StdSources::production())
}

/// The first half of [`compile_path`], reading the program's files through
/// `provider`: loads, checks and compiles the program in memory, to LLVM IR
/// and the `@link` inputs it needs or to a wasm module, and stops before
/// [`Compiled::write`] creates a file, a directory or a process. The CLI
/// limits the memory of this half only (DESIGN §6.4).
///
/// # Errors
///
/// [`DriverError::Compile`] if the frontend rejects the program, and
/// [`DriverError::Io`] when the entry file cannot be read.
pub fn compile_path_in_memory(
    provider: &dyn SourceProvider,
    entry: &Path,
    opts: &BuildOptions,
) -> Result<Compiled, DriverError> {
    compile_path_in_memory_from(provider, entry, opts, StdSources::production())
}

/// Like [`compile_path`], with an explicit [`StdSources`] table for integration
/// tests (RFC-0012 §4.9 #1).
///
/// # Errors
///
/// As [`compile_path`].
#[doc(hidden)]
pub fn compile_path_with_std_sources(
    entry: &Path,
    opts: &BuildOptions,
    std_sources: StdSources,
) -> Result<Artifact, DriverError> {
    compile_path_in_memory_from(&FsProvider, entry, opts, std_sources)?.write()
}

/// [`compile_path_in_memory`], with an explicit [`StdSources`] table.
fn compile_path_in_memory_from(
    provider: &dyn SourceProvider,
    entry: &Path,
    opts: &BuildOptions,
    std_sources: StdSources,
) -> Result<Compiled, DriverError> {
    let code = match opts.target {
        Target::Wasm => Code::Wasm(compile_path_to_wasm_from(provider, entry, std_sources)?),
        Target::Native => {
            let start = Instant::now();
            let (program, sources) = check_path_with_sources(provider, entry, std_sources)?;
            let links = crate::link::resolve_active_links(&program, &sources)?;
            let ir = typhoon_codegen::emit_program(&program);
            Code::Native {
                ir,
                links,
                frontend: start.elapsed(),
            }
        }
    };
    Ok(Compiled {
        name: entry.to_string_lossy().into_owned(),
        opts: opts.clone(),
        code,
    })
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
