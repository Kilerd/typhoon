//! LLVM IR snapshots pinning `eprint` argument evaluation before
//! `ty_eprint_begin`, `process.exit` followed by `unreachable`, and zero-diff
//! unused imports for RFC-0010 (§4.12 #4–#5, §4.17 #1, §4.20 #5).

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
fn eprint_and_process_exit_ir() {
    let ir = typhoon_codegen::compile_to_llvm_ir("std_services.ty", EPRINT_AND_EXIT)
        .unwrap_or_else(|diags| panic!("{}", diags.join("\n")));
    let call_make = ir.find("@ty_user_make").expect("calls make");
    let eprint_begin = ir.find("@ty_eprint_begin").expect("calls ty_eprint_begin");
    assert!(
        call_make < eprint_begin,
        "eprint arguments must evaluate before ty_eprint_begin:\n{ir}"
    );
    assert!(
        ir.contains("call void @ty_process_exit(i64 3)\n  unreachable"),
        "{ir}"
    );
    insta::assert_snapshot!(ir);
}

#[test]
fn unused_new_std_imports_leave_ir_unchanged() {
    let plain = typhoon_codegen::compile_to_llvm_ir("main.ty", "fn main() {\n    print(1);\n}\n")
        .unwrap_or_else(|diags| panic!("{}", diags.join("\n")));
    let with_imports = typhoon_codegen::compile_to_llvm_ir(
        "main.ty",
        "import std.process;\nimport std.time;\n\nfn main() {\n    print(1);\n}\n",
    )
    .unwrap_or_else(|diags| panic!("{}", diags.join("\n")));
    assert_eq!(with_imports, plain);
}
