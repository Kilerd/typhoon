//! LLVM IR emission tests for C FFI edge cases (RFC-0007).

use typhoon_diag::{Diagnostics, SourceMap, Span};
use typhoon_sema::hir::{self, ExternCall, ExternRet};
use typhoon_sema::types::TypeId;

/// An `extern` call targeting a symbol already declared by the runtime
/// (such as a future `std` module binding `ty_rt_flush_stdout`) must not emit
/// a duplicate `declare` line in LLVM IR.
#[test]
fn extern_declaration_deduplicates_against_runtime_declarations() {
    let src = "fn main() {\n    print(1);\n}\n";
    let mut sources = SourceMap::new();
    let mut diags = Diagnostics::new();
    let modules = typhoon_loader::load_single_source("std_test.ty", src, &mut sources, &mut diags);
    let file = modules.last().expect("entry module").file;
    let mut program = typhoon_sema::check_program_single_file(&modules, &mut diags)
        .expect("minimal program checks cleanly");
    assert!(!diags.has_errors());

    let main_fn = &mut program.functions[program.main.index()];
    main_fn.body.stmts.push(hir::Stmt::Expr(hir::Expr {
        kind: hir::ExprKind::ExternCall(ExternCall {
            symbol: "ty_rt_flush_stdout".to_string(),
            display: "rt.ty_rt_flush_stdout".to_string(),
            params: Vec::new(),
            ret: ExternRet::Void,
            args: Vec::new(),
        }),
        ty: TypeId::UNIT,
        span: Span::new(file, 0, 0),
    }));

    let ir = typhoon_codegen::emit_program(&program);
    let decl_count = ir
        .lines()
        .filter(|line| line.starts_with("declare ") && line.contains("@ty_rt_flush_stdout("))
        .count();
    assert_eq!(
        decl_count, 1,
        "expected exactly one declaration for @ty_rt_flush_stdout:\n{ir}"
    );
}
