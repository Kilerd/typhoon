//! LLVM IR snapshot pinning `@main(i32 %argc, ptr %argv)`, `ty_rt_set_args`,
//! and every RFC-0006 standard library runtime call (§4.8, §4.17).

const PROGRAM: &str = "\
import std.env;
import std.fs;
import std.io;

fn main() -> Result<None, io.IoError> {
    let args = env.args();
    print(len(args));
    let line = io.read_line()?;
    if line is not None {
        print(line);
    }
    let rest = io.read_stdin()?;
    print(len(rest));
    let file = fs.read_text(\"data.txt\");
    if file is Err {
        print(file.message(), file);
    }
    return Ok(None);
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

/// The standard library imports, as a program would write them.
const IMPORTS: &str = "import std.env;\nimport std.fs;\nimport std.io;\n\n";

/// Both forms of `main`, neither calling the standard library.
const MAINS: [&str; 2] = [
    "fn main() {\n    print(1);\n}\n",
    "fn main() -> Result<None, str> {\n    print(1);\n    return Ok(None);\n}\n",
];

fn ir(source: &str) -> String {
    typhoon_codegen::compile_to_llvm_ir("main.ty", source)
        .unwrap_or_else(|diags| panic!("{}", diags.join("\n")))
}

/// Importing the standard library without calling it leaves the IR byte for
/// byte as it is without the imports, for both forms of `main` (§4.13 #1).
#[test]
fn unused_std_imports_leave_the_ir_unchanged() {
    for main in MAINS {
        let plain = ir(main);
        assert_eq!(ir(&format!("{IMPORTS}{main}")), plain, "{main}");
        assert!(plain.contains("define i32 @main()"), "{plain}");
        assert!(!plain.contains("ty_rt_set_args"), "{plain}");
    }
}

/// A program that reads input but never calls `env.args()` keeps the
/// argument-free `@main()` (§4.8 #3).
#[test]
fn std_io_without_env_args_keeps_main_without_arguments() {
    let ir = ir("import std.io;\n\n\
         fn main() -> Result<None, io.IoError> {\n    \
         print(io.read_line()?);\n    return Ok(None);\n}\n");
    assert!(ir.contains("define i32 @main()"), "{ir}");
    assert!(ir.contains("@ty_io_read_line"), "{ir}");
    for absent in ["@main(i32", "ty_rt_set_args", "ty_env_args"] {
        assert!(!ir.contains(absent), "unexpected {absent} in:\n{ir}");
    }
}
