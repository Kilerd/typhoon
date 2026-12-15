//! The driver the sema tests share: parse and type-check one source file.

use typhoon_diag::{Diagnostics, SourceMap, render_all};
use typhoon_sema::check_module;
use typhoon_sema::hir::Program;

/// Type-checks `src`, returning the program or the rendered diagnostics.
pub fn check(src: &str) -> Result<Program, String> {
    let mut sources = SourceMap::new();
    let file = sources.add("main.ty", src);
    let mut diags = Diagnostics::new();
    let module = typhoon_parser::parse_module(file, src, &mut diags);
    assert!(
        !diags.has_errors(),
        "the test program must parse:\n{}",
        render_all(&diags, &sources, false)
    );
    check_module(&module, file, &mut diags).ok_or_else(|| render_all(&diags, &sources, false))
}
