//! LLVM IR tests for RFC-0017 PR B: inline `IoError.not_found()`, native-only
//! driver `std.fs`/`std.env` runtime symbols, and zero-diff unused imports.

#[test]
fn io_error_not_found_is_inlined_without_runtime_call() {
    let src = "\
import std.fs;

fn main() {
    let r = fs.read_text(\"missing.txt\");
    if r is Err {
        print(r.not_found());
    }
}
";
    let ir = typhoon_codegen::compile_to_llvm_ir("nf.ty", src)
        .unwrap_or_else(|diags| panic!("{}", diags.join("\n")));
    assert!(
        !ir.contains("not_found"),
        "not_found must be inlined with no runtime declaration:\n{ir}"
    );
    assert!(
        ir.contains("load i64, ptr") && ir.contains("icmp eq i64") && ir.contains(", 1"),
        "expected inline load i64 + icmp eq ..., 1:\n{ir}"
    );
}

#[test]
fn driver_fs_and_env_primitives_lower_to_expected_runtime_symbols() {
    let src = "\
import std.env;
import std.fs;
import std.io;

fn check() -> Result<None, io.IoError> {
    fs.create_dir_all(\"a/b\")?;
    fs.remove_file(\"a/f\")?;
    fs.remove_dir_all(\"a\")?;
    let tmp = fs.make_temp_dir(\"ty-\")?;
    let canon = fs.canonicalize(tmp)?;
    let exe = env.current_exe()?;
    print(canon, exe);
    return Ok(None);
}

fn main() {}
";
    let ir = typhoon_codegen::compile_to_llvm_ir("driver_fs_env.ty", src)
        .unwrap_or_else(|diags| panic!("{}", diags.join("\n")));
    for sym in [
        "@ty_fs_create_dir_all",
        "@ty_fs_remove_file",
        "@ty_fs_remove_dir_all",
        "@ty_fs_make_temp_dir",
        "@ty_fs_canonicalize",
        "@ty_env_current_exe",
    ] {
        assert!(ir.contains(sym), "expected symbol `{sym}` in IR:\n{ir}");
    }
}

#[test]
fn unused_std_fs_and_env_imports_leave_ir_unchanged() {
    let plain = typhoon_codegen::compile_to_llvm_ir("main.ty", "fn main() {\n    print(1);\n}\n")
        .unwrap_or_else(|diags| panic!("{}", diags.join("\n")));
    let with_imports = typhoon_codegen::compile_to_llvm_ir(
        "main.ty",
        "import std.env;\nimport std.fs;\n\nfn main() {\n    print(1);\n}\n",
    )
    .unwrap_or_else(|diags| panic!("{}", diags.join("\n")));
    assert_eq!(with_imports, plain);
}
