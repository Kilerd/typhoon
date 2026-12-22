//! Compile-time checks for WebAssembly module limits.
//!
//! WebAssembly caps each function at 50,000 locals. Catching functions that
//! exceed this cap during emission lets both the CLI (`typhoon build --target
//! wasm`) and the browser playground report a formal compile-time diagnostic
//! pointing at the offending function instead of failing post-emission module
//! validation with an internal error.

use typhoon_diag::{Diagnostic, FileId, SourceMap, Span, render};
use typhoon_sema::hir;

use crate::emit::Body;

/// The maximum number of locals a single WebAssembly function may have
/// (parameters plus declared locals), matching WebAssembly's validation limit.
pub const MAX_WASM_LOCALS: usize = 50_000;

/// One emitted function whose WebAssembly local count exceeds
/// [`MAX_WASM_LOCALS`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LocalOverflow {
    pub(crate) function: String,
    pub(crate) span: Span,
    pub(crate) locals: usize,
    pub(crate) is_entry: bool,
}

/// Failure during wasm module emission before validation.
#[derive(Debug)]
pub(crate) enum EmitError {
    /// A native-only call reached wasm emission.
    NativeOnly(String),
    /// One or more functions exceeded [`MAX_WASM_LOCALS`].
    TooManyLocals(Vec<LocalOverflow>),
}

impl EmitError {
    /// Renders the error as one or more formal diagnostics, attaching source
    /// snippets when `sources` is provided.
    pub(crate) fn render_all(self, sources: Option<&SourceMap>) -> Vec<String> {
        match self {
            EmitError::NativeOnly(message) => vec![message],
            EmitError::TooManyLocals(overflows) => {
                let empty = SourceMap::new();
                let map = sources.unwrap_or(&empty);
                local_overflow_diagnostics(&overflows, sources)
                    .iter()
                    .map(|diag| render(diag, map, false))
                    .collect()
            }
        }
    }

    /// Renders the error as a single string for APIs returning `Result<_, String>`.
    pub(crate) fn into_message(self) -> String {
        self.render_all(None).join("\n\n")
    }
}

/// Checks every emitted function body against [`MAX_WASM_LOCALS`].
pub(crate) fn check_function_locals(
    bodies: &[Body],
    program: &hir::Program,
) -> Result<(), Vec<LocalOverflow>> {
    let mut overflows = Vec::new();
    for (index, body) in bodies.iter().enumerate() {
        let count = body.locals.len().saturating_add(body.n_params as usize);
        if count <= MAX_WASM_LOCALS {
            continue;
        }
        if let Some(func) = program.functions.get(index) {
            overflows.push(LocalOverflow {
                function: func.name.clone(),
                span: func.span,
                locals: count,
                is_entry: false,
            });
        } else {
            overflows.push(LocalOverflow {
                function: body.name.clone(),
                span: program.function(program.main).span,
                locals: count,
                is_entry: true,
            });
        }
    }
    if overflows.is_empty() {
        Ok(())
    } else {
        Err(overflows)
    }
}

/// Builds formal [`Diagnostic`] values for every overflowing function.
pub(crate) fn local_overflow_diagnostics(
    overflows: &[LocalOverflow],
    sources: Option<&SourceMap>,
) -> Vec<Diagnostic> {
    overflows
        .iter()
        .map(|overflow| build_overflow_diagnostic(overflow, sources))
        .collect()
}

fn build_overflow_diagnostic(overflow: &LocalOverflow, sources: Option<&SourceMap>) -> Diagnostic {
    let count = overflow.locals;
    let (message, label, help) = if overflow.is_entry {
        (
            format!(
                "WebAssembly entry point `{}` requires {count} locals, exceeding the limit of {MAX_WASM_LOCALS}",
                overflow.function
            ),
            format!("entry point requires {count} WebAssembly locals (limit is {MAX_WASM_LOCALS})"),
            "reduce the size of `main`'s return type or split large operations into helper functions",
        )
    } else {
        (
            format!(
                "function `{}` requires {count} WebAssembly locals, exceeding the limit of {MAX_WASM_LOCALS}",
                overflow.function
            ),
            format!("requires {count} WebAssembly locals (limit is {MAX_WASM_LOCALS})"),
            "split this function into smaller helper functions, or break up large tuples or `match` statements",
        )
    };
    let mut diag = Diagnostic::error(message);
    if overflow.span.file != FileId::DUMMY {
        let span = sources.map_or(overflow.span, |map| header_span(overflow.span, map));
        diag = diag.with_label(span, label);
    }
    diag.with_help(help)
}

/// Narrows a function's span to its header (up to the first `{` or newline) so
/// diagnostics for very large functions highlight the signature cleanly.
fn header_span(span: Span, sources: &SourceMap) -> Span {
    let Some(text) = sources.try_text(span.file) else {
        return span;
    };
    let start = (span.start as usize).min(text.len());
    let end = (span.end as usize).min(text.len()).max(start);
    let Some(slice) = text.get(start..end) else {
        return span;
    };
    let cut = slice.find(['\n', '{']).unwrap_or(slice.len());
    let trimmed = slice[..cut].trim_end();
    if trimmed.is_empty() {
        return span;
    }
    Span {
        file: span.file,
        start: span.start,
        end: span.start.saturating_add(trimmed.len() as u32),
    }
}
