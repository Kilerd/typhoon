//! WebAssembly per-function local limit diagnostics (50,000 locals).
//!
//! Functions within the WebAssembly limit compile and validate cleanly;
//! functions exceeding 50,000 locals (parameters plus declared locals) produce
//! a formal compile-time diagnostic naming the function, required local count,
//! limit, and refactoring help — never an `internal error`.

use typhoon_codegen_wasm::MAX_WASM_LOCALS;
use typhoon_diag::{Diagnostics, SourceMap};

/// Generates a function `name` whose parameter plus declared local count is
/// exact: `params` scalar `int` parameters and `declared` scalar `int` locals.
fn fn_with_locals(name: &str, params: usize, declared: usize) -> String {
    let param_list = (0..params)
        .map(|i| format!("p{i}: int"))
        .collect::<Vec<_>>()
        .join(", ");
    let mut body = String::new();
    for i in 0..declared {
        body.push_str(&format!("    let x{i} = 0;\n"));
    }
    format!("fn {name}({param_list}) {{\n{body}}}\n")
}

#[test]
fn exact_boundary_50000_compiles_and_50001_reports_formal_diagnostic() {
    // 10 parameters + 49,990 declared locals = 50,000 total locals: valid.
    let ok_src = format!(
        "{}\nfn main() {{\n    ok(0, 1, 2, 3, 4, 5, 6, 7, 8, 9);\n}}\n",
        fn_with_locals("ok", 10, MAX_WASM_LOCALS - 10)
    );
    let wasm = typhoon_codegen_wasm::compile_to_wasm("boundary.ty", &ok_src)
        .unwrap_or_else(|diags| panic!("expected 50,000 locals to compile:\n{}", diags.join("\n")));
    assert_eq!(&wasm[..4], b"\0asm");

    // 10 parameters + 49,991 declared locals = 50,001 total locals: formal error.
    let fail_src = format!(
        "{}\nfn main() {{\n    too_big(0, 1, 2, 3, 4, 5, 6, 7, 8, 9);\n}}\n",
        fn_with_locals("too_big", 10, MAX_WASM_LOCALS - 9)
    );
    let diags = typhoon_codegen_wasm::compile_to_wasm("overflow.ty", &fail_src)
        .expect_err("expected 50,001 locals to be rejected");
    assert_eq!(
        diags.len(),
        1,
        "expected one diagnostic:\n{}",
        diags.join("\n")
    );
    let rendered = &diags[0];
    assert!(
        !rendered.contains("internal error"),
        "must not emit an internal error:\n{rendered}"
    );
    assert!(
        rendered.contains(
            "function `too_big` requires 50001 WebAssembly locals, exceeding the limit of 50000"
        ),
        "unexpected diagnostic:\n{rendered}"
    );
    assert!(
        rendered.contains("--> overflow.ty:1:1"),
        "expected function span location:\n{rendered}"
    );
    assert!(
        rendered.contains("help: split this function into smaller helper functions"),
        "expected refactoring help:\n{rendered}"
    );
}

#[test]
fn multiple_overflowing_functions_each_get_a_formal_diagnostic() {
    let src = format!(
        "{}\n{}\nfn main() {{\n    first();\n    second();\n}}\n",
        fn_with_locals("first", 0, MAX_WASM_LOCALS + 1),
        fn_with_locals("second", 0, MAX_WASM_LOCALS + 5),
    );
    let diags = typhoon_codegen_wasm::compile_to_wasm("two.ty", &src)
        .expect_err("expected both functions to be rejected");
    assert_eq!(
        diags.len(),
        2,
        "expected two diagnostics:\n{}",
        diags.join("\n")
    );
    assert!(diags[0].contains("function `first` requires 50001 WebAssembly locals"));
    assert!(diags[1].contains("function `second` requires 50005 WebAssembly locals"));
    for d in &diags {
        assert!(!d.contains("internal error"), "{d}");
    }
}

#[test]
fn emit_program_without_sources_still_returns_formal_error() {
    let src = format!(
        "{}\nfn main() {{\n    huge();\n}}\n",
        fn_with_locals("huge", 0, MAX_WASM_LOCALS + 2)
    );
    let mut sources = SourceMap::new();
    let mut diags = Diagnostics::new();
    let modules = typhoon_loader::load_single_source("huge.ty", &src, &mut sources, &mut diags);
    assert!(!diags.has_errors());
    let program =
        typhoon_sema::check_program_single_file(&modules, &mut diags).expect("program type-checks");
    assert!(!diags.has_errors());
    let err = typhoon_codegen_wasm::emit_program(&program)
        .expect_err("expected emit_program to reject >50,000 locals");
    assert!(!err.contains("internal error"), "{err}");
    assert!(
        err.contains(
            "function `huge` requires 50002 WebAssembly locals, exceeding the limit of 50000"
        ),
        "{err}"
    );
    assert!(err.contains("help: split this function"), "{err}");
}
