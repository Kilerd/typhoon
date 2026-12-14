//! LLVM IR tests for RFC-0013 `IoError.would_block()` inlining and zero-diff
//! unused `std.net` imports (§4.9 #1, #3).

#[test]
fn io_error_would_block_is_inlined_without_runtime_call() {
    let src = "\
import std.fs

fn main() {
    let r = fs.read_text(\"missing.txt\")
    if r is Err {
        print(r.would_block())
    }
}
";
    let ir = typhoon_codegen::compile_to_llvm_ir("wb.ty", src)
        .unwrap_or_else(|diags| panic!("{}", diags.join("\n")));
    assert!(
        !ir.contains("would_block"),
        "would_block must be inlined with no runtime declaration:\n{ir}"
    );
    assert!(
        ir.contains("load i64, ptr") && ir.contains("icmp eq i64") && ir.contains(", 7"),
        "expected inline load i64 + icmp eq ..., 7:\n{ir}"
    );
}

#[test]
fn unused_std_net_import_leaves_ir_unchanged() {
    let plain = typhoon_codegen::compile_to_llvm_ir("main.ty", "fn main() {\n    print(1)\n}\n")
        .unwrap_or_else(|diags| panic!("{}", diags.join("\n")));
    let with_net = typhoon_codegen::compile_to_llvm_ir(
        "main.ty",
        "import std.net\n\nfn main() {\n    print(1)\n}\n",
    )
    .unwrap_or_else(|diags| panic!("{}", diags.join("\n")));
    assert_eq!(with_net, plain);
}
