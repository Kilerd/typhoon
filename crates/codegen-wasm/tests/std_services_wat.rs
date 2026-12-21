//! WAT snapshots pinning `eprint` argument evaluation before `ty_eprint_begin`,
//! `process.exit` followed by `unreachable`, and zero-diff unused imports for
//! RFC-0010 (§4.12 #4–#5, §4.17 #1, §4.20 #5).

const EPRINT_AND_EXIT: &str = "\
import std.process;

fn make(n: int) -> int {
    print(n);
    return n + 1;
}

fn main() {
    eprint(\"val:\", make(41));
    process.exit(3);
}
";

#[test]
fn eprint_and_process_exit_wat() {
    let wasm = typhoon_codegen_wasm::compile_to_wasm("std_services.ty", EPRINT_AND_EXIT)
        .unwrap_or_else(|diags| panic!("{}", diags.join("\n")));
    let wat = wasmprinter::print_bytes(&wasm).expect("valid wasm prints");
    let main_idx = wat.find("$ty_user_main").expect("main func");
    let main_body = &wat[main_idx..];
    let call_make = main_body.find("call $ty_user_make").expect("calls make");
    let eprint_begin = main_body
        .find("call $ty_eprint_begin")
        .expect("calls ty_eprint_begin");
    assert!(
        call_make < eprint_begin,
        "eprint arguments must evaluate before ty_eprint_begin:\n{main_body}"
    );
    assert!(
        main_body.contains("call $ty_process_exit\n    unreachable"),
        "{main_body}"
    );
    insta::assert_snapshot!(wat);
}

#[test]
fn unused_new_std_imports_leave_module_unchanged() {
    let plain = typhoon_codegen_wasm::compile_to_wasm("main.ty", "fn main() {\n    print(1);\n}\n")
        .unwrap_or_else(|diags| panic!("{}", diags.join("\n")));
    let with_imports = typhoon_codegen_wasm::compile_to_wasm(
        "main.ty",
        "import std.process;\nimport std.time;\n\nfn main() {\n    print(1);\n}\n",
    )
    .unwrap_or_else(|diags| panic!("{}", diags.join("\n")));
    assert_eq!(with_imports, plain);
}
