//! LLVM IR snapshot pinning RFC-0007 C FFI declarations, conversions, flush,
//! keep-alive, and zero-diff for programs with unused `extern` blocks (§4.11 #6, §4.12).

const PROGRAM: &str = "\
extern libc {
    fn strlen(s: c_str) -> int;
    fn abs(n: c_int) -> c_int;
    fn check_flag(b: bool) -> bool;
    fn getenv(name: c_str) -> c_str | None;
    fn malloc(n: int) -> c_ptr;
    fn free(p: c_ptr | None);
}

fn main() {
    print(libc.strlen(\"hi\"));
    print(libc.abs(-7));
    print(libc.check_flag(True));
    let v = libc.getenv(\"X\");
    if v is not None {
        print(v);
    }
    let p = libc.malloc(8);
    libc.free(p);
}
";

#[test]
fn ffi_surface_ir() {
    let ir = typhoon_codegen::compile_to_llvm_ir("ffi.ty", PROGRAM)
        .unwrap_or_else(|diags| panic!("{}", diags.join("\n")));
    for needle in [
        "declare i64 @strlen(ptr) nounwind",
        "declare i32 @abs(i32) nounwind",
        "declare zeroext i1 @check_flag(i1 zeroext) nounwind",
        "declare ptr @getenv(ptr) nounwind",
        "declare ptr @malloc(i64) nounwind",
        "declare void @free(ptr) nounwind",
        "declare void @ty_rt_flush_stdout() nounwind",
        "declare ptr @ty_ffi_str_to_c(ptr, ptr, i64) nounwind",
        "declare ptr @ty_ffi_c_to_str_opt(ptr) nounwind",
        "declare void @ty_ffi_keep_alive(ptr) nounwind",
        "call void @ty_rt_flush_stdout()",
        "trunc i64",
        "sext i32",
        "call zeroext i1 @check_flag(i1 zeroext",
        "returned NULL",
        "out of range for c_int",
    ] {
        assert!(ir.contains(needle), "missing `{needle}` in:\n{ir}");
    }
    insta::assert_snapshot!(ir);
}

#[test]
fn unused_extern_block_leaves_ir_byte_identical() {
    let plain =
        typhoon_codegen::compile_to_llvm_ir("main.ty", "fn main() {\n    print(1);\n}\n").unwrap();
    let with_unused = typhoon_codegen::compile_to_llvm_ir(
        "main.ty",
        "@link(\"unused.c\")\n\
         extern libc {\n\
             fn strlen(s: c_str) -> int;\n\
             fn abs(n: c_int) -> c_int;\n\
         }\n\
         \n\
         fn main() {\n\
             print(1);\n\
         }\n",
    )
    .unwrap();
    assert_eq!(with_unused, plain);
}
