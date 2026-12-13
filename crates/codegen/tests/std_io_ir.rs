//! LLVM IR snapshot pinning `@main(i32 %argc, ptr %argv)`, `ty_rt_set_args`,
//! and every RFC-0006 standard library runtime call (§4.8, §4.17).

const PROGRAM: &str = "\
import std.env
import std.fs
import std.io

fn main() -> Result<None, io.IoError> {
    let args = env.args()
    print(len(args))
    let line = io.read_line()?
    if line is not None {
        print(line)
    }
    let rest = io.read_stdin()?
    print(len(rest))
    let file = fs.read_text(\"data.txt\")
    if file is Err {
        print(file.message(), file)
    }
    return Ok(None)
}
";

#[test]
fn std_io_all_functions() {
    let ir = typhoon_codegen::compile_to_llvm_ir("std_io.ty", PROGRAM)
        .unwrap_or_else(|diags| panic!("{}", diags.join("\n")));
    assert!(
        ir.contains("define i32 @main(i32 %argc, ptr %argv)"),
        "{ir}"
    );
    assert!(
        ir.contains("call void @ty_rt_set_args(i32 %argc, ptr %argv)"),
        "{ir}"
    );
    for sym in [
        "@ty_env_args",
        "@ty_io_read_line",
        "@ty_io_read_stdin",
        "@ty_fs_read_text",
        "@ty_io_error_message",
        "@ty_print_io_error",
    ] {
        assert!(ir.contains(sym), "missing {sym} in:\n{ir}");
    }
    insta::assert_snapshot!(ir);
}
