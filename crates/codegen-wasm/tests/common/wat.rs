//! What the WAT snapshot tests share: compiling a program to WAT, and
//! checking that the WAT holds some text.

/// Compiles `src` to WAT, panicking with the rendered diagnostics on failure.
#[track_caller]
pub fn wat(src: &str) -> String {
    let module = typhoon_codegen_wasm::compile_to_wasm("main.ty", src)
        .unwrap_or_else(|diags| panic!("{}", diags.join("\n")));
    wasmprinter::print_bytes(&module).expect("the module prints")
}

#[track_caller]
pub fn assert_contains(wat: &str, needles: &[&str]) {
    for needle in needles {
        assert!(wat.contains(needle), "missing `{needle}` in:\n{wat}");
    }
}
