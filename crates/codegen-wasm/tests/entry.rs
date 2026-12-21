//! The source-text entry point, `compile_to_wasm`.

use typhoon_codegen_wasm::{compile_to_wasm, validate};

#[test]
fn hello_world_compiles_and_validates() {
    let wasm = compile_to_wasm("hello.ty", "fn main() {\n    print(\"hi\");\n}\n").unwrap();
    assert_eq!(&wasm[..4], b"\0asm");
    validate(&wasm).unwrap();
}

#[test]
fn a_type_error_is_rendered() {
    let errors = compile_to_wasm("bad.ty", "fn main() {\n    let x = 1 + 1.0;\n}\n").unwrap_err();
    assert_eq!(errors.len(), 1);
    assert!(errors[0].contains("mismatched types"), "{}", errors[0]);
    assert!(errors[0].contains("bad.ty:2"), "{}", errors[0]);
}

#[test]
fn a_syntax_error_stops_before_sema() {
    let errors = compile_to_wasm("bad.ty", "def main() {}\n").unwrap_err();
    assert!(!errors.is_empty());
    assert!(
        errors.iter().all(|e| !e.contains("cannot find")),
        "{errors:?}"
    );
}
