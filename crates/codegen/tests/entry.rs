//! The source-text entry point, `compile_to_llvm_ir`.

use typhoon_codegen::compile_to_llvm_ir;

#[test]
fn hello_world_compiles() {
    let ir = compile_to_llvm_ir("hello.ty", "fn main() {\n    print(\"hi\");\n}\n").unwrap();
    assert!(ir.contains("define internal void @ty_user_main()"), "{ir}");
    assert!(ir.contains("@ty_print_str"), "{ir}");
    assert!(ir.contains("call void @ty_rt_init()"), "{ir}");
}

#[test]
fn a_type_error_is_rendered() {
    let errors =
        compile_to_llvm_ir("bad.ty", "fn main() {\n    let x = 1 + 1.0;\n}\n").unwrap_err();
    assert_eq!(errors.len(), 1);
    assert!(errors[0].contains("mismatched types"), "{}", errors[0]);
    assert!(errors[0].contains("bad.ty:2"), "{}", errors[0]);
}

#[test]
fn a_syntax_error_stops_before_sema() {
    let errors = compile_to_llvm_ir("bad.ty", "def main() {}\n").unwrap_err();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("def"), "{}", errors[0]);
}
