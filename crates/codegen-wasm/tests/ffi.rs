//! WebAssembly backend rejection tests for native-only FFI programs (RFC-0007 §4.10).

use typhoon_diag::{Diagnostics, SourceMap};

fn check_source(name: &str, src: &str) -> typhoon_sema::hir::Program {
    let mut sources = SourceMap::new();
    let file = sources.add(name, src);
    let mut diags = Diagnostics::new();
    let module = typhoon_parser::parse_module(file, src, &mut diags);
    let program =
        typhoon_sema::check_module(&module, file, &mut diags).expect("program must type-check");
    assert!(!diags.has_errors());
    program
}

/// Calling `emit_program` directly on a native-only program must report a
/// generic help line rather than hardcoding `main.ty`.
#[test]
fn emit_program_native_only_error_does_not_hardcode_main_ty() {
    let src = "extern libc {\n    fn abs(n: c_int) -> c_int\n}\n\nfn main() {\n    print(libc.abs(-3))\n}\n";
    let program = check_source("app.ty", src);
    assert!(!program.native_only_uses.is_empty());

    let err = typhoon_codegen_wasm::emit_program(&program)
        .expect_err("native-only program must be rejected on wasm");
    assert!(
        err.contains("`libc.abs` is only available on the native target"),
        "got:\n{err}"
    );
    assert!(
        !err.contains("main.ty"),
        "fallback help must not hardcode `main.ty`:\n{err}"
    );
}

/// Even if an `ExprKind::ExternCall` reaches wasm emission without a matching
/// `native_only_uses` entry, `emit_program` returns `Err` instead of panicking.
#[test]
fn emit_program_rejects_extern_call_node_without_panicking() {
    let src = "extern libc {\n    fn abs(n: c_int) -> c_int\n}\n\nfn main() {\n    print(libc.abs(-3))\n}\n";
    let mut program = check_source("app.ty", src);
    program.native_only_uses.clear();

    let err = typhoon_codegen_wasm::emit_program(&program)
        .expect_err("ExternCall node must be rejected without panicking");
    assert!(
        err.contains("`libc.abs` is only available on the native target"),
        "got:\n{err}"
    );
    assert!(!err.contains("main.ty"), "got:\n{err}");
}
