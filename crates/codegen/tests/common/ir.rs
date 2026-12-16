//! What the LLVM IR snapshot tests share: compiling a program to IR, and
//! checking that the IR holds some text.

/// Compiles `src`, panicking with the rendered diagnostics on failure.
#[track_caller]
pub fn ir(src: &str) -> String {
    typhoon_codegen::compile_to_llvm_ir("main.ty", src)
        .unwrap_or_else(|diags| panic!("{}", diags.join("\n")))
}

#[track_caller]
pub fn assert_contains(ir: &str, needles: &[&str]) {
    for needle in needles {
        assert!(ir.contains(needle), "missing `{needle}` in:\n{ir}");
    }
}
