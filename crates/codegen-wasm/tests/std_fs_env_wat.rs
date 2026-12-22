//! WAT and diagnostic tests for RFC-0017 PR B: inline `IoError.not_found()` on
//! WebAssembly and mixed-target `std.fs` / `std.env` native-only help messages.

#[test]
fn io_error_not_found_is_inlined_without_runtime_import() {
    let src = "\
import std.fs;

fn main() {
    let r = fs.read_text(\"missing.txt\");
    if r is Err {
        print(r.not_found());
    }
}
";
    let wasm = typhoon_codegen_wasm::compile_to_wasm("nf.ty", src)
        .unwrap_or_else(|diags| panic!("{}", diags.join("\n")));
    let wat = wasmprinter::print_bytes(&wasm).expect("valid wasm prints");
    assert!(
        !wat.contains("not_found"),
        "not_found must not import any runtime function:\n{wat}"
    );
    let main_start = wat.find("(func $ty_user_main").expect("main func");
    let after_start = &wat[main_start + 1..];
    let main_end = after_start
        .find("\n  (func ")
        .map_or(wat.len(), |off| main_start + 1 + off);
    let main_body = &wat[main_start..main_end];
    let main_lines: Vec<&str> = main_body.lines().map(str::trim).collect();
    let has_inline_seq = main_lines
        .windows(3)
        .any(|w| w[0].starts_with("i64.load") && w[1] == "i64.const 1" && w[2] == "i64.eq");
    assert!(
        has_inline_seq,
        "expected consecutive `i64.load` / `i64.const 1` / `i64.eq` in $ty_user_main:\n{main_body}"
    );
}

#[test]
fn native_fs_and_env_functions_rejected_on_wasm_with_specific_help() {
    let fs_src = "\
import std.fs;

fn main() {
    let _ = fs.create_dir_all(\"a\");
}
";
    let fs_errs = typhoon_codegen_wasm::compile_to_wasm("fs_native.ty", fs_src)
        .expect_err("fs.create_dir_all must fail on wasm");
    let fs_joined = fs_errs.join("\n");
    assert!(
        fs_joined.contains("`fs.create_dir_all` is only available on the native target")
            && fs_joined.contains(
                "this `std.fs` function is only available on the native target; build a native binary with `typhoon build fs_native.ty`"
            ),
        "unexpected wasm diagnostic:\n{fs_joined}"
    );

    let env_src = "\
import std.env;

fn main() {
    let _ = env.current_exe();
}
";
    let env_errs = typhoon_codegen_wasm::compile_to_wasm("env_native.ty", env_src)
        .expect_err("env.current_exe must fail on wasm");
    let env_joined = env_errs.join("\n");
    assert!(
        env_joined.contains("`env.current_exe` is only available on the native target")
            && env_joined.contains(
                "this `std.env` function is only available on the native target; build a native binary with `typhoon build env_native.ty`"
            ),
        "unexpected wasm diagnostic:\n{env_joined}"
    );
}
