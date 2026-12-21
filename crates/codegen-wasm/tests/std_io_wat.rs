//! WAT snapshot pinning every RFC-0006 standard library runtime import and the
//! scratch cell allocation (§4.8, §4.17).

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
    let wasm = typhoon_codegen_wasm::compile_to_wasm("std_io.ty", PROGRAM)
        .unwrap_or_else(|diags| panic!("{}", diags.join("\n")));
    let wat = wasmprinter::print_bytes(&wasm).expect("valid wasm prints");
    for sym in [
        "ty_env_args",
        "ty_io_read_line",
        "ty_io_read_stdin",
        "ty_fs_read_text",
        "ty_io_error_message",
        "ty_print_io_error",
    ] {
        assert!(wat.contains(sym), "missing {sym} in:\n{wat}");
    }
    insta::assert_snapshot!(wat);
}

/// The standard library imports, as a program would write them.
const IMPORTS: &str = "import std.env;\nimport std.fs;\nimport std.io;\n\n";

/// Both forms of `main`, neither calling the standard library.
const MAINS: [&str; 2] = [
    "fn main() {\n    print(1);\n}\n",
    "fn main() -> Result<None, str> {\n    print(1);\n    return Ok(None);\n}\n",
];

fn wasm(source: &str) -> Vec<u8> {
    typhoon_codegen_wasm::compile_to_wasm("main.ty", source)
        .unwrap_or_else(|diags| panic!("{}", diags.join("\n")))
}

/// Importing the standard library without calling it leaves the program
/// module byte for byte as it is without the imports, for both forms of
/// `main` (§4.13 #1).
#[test]
fn unused_std_imports_leave_the_module_unchanged() {
    for main in MAINS {
        let plain = wasm(main);
        assert!(wasm(&format!("{IMPORTS}{main}")) == plain, "{main}");
        let wat = wasmprinter::print_bytes(&plain).expect("valid wasm prints");
        assert!(!wat.contains("ty_env_args"), "{wat}");
    }
}

/// A program that reads input but never calls `env.args()` imports only the
/// runtime functions it calls (§4.8 #3).
#[test]
fn std_io_without_env_args_imports_no_arguments() {
    let module = wasm(
        "import std.io;\n\n\
         fn main() -> Result<None, io.IoError> {\n    \
         print(io.read_line()?);\n    return Ok(None);\n}\n",
    );
    let wat = wasmprinter::print_bytes(&module).expect("valid wasm prints");
    assert!(wat.contains("ty_io_read_line"), "{wat}");
    assert!(!wat.contains("ty_env_args"), "{wat}");
}
