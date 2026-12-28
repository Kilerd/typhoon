//! Tests of the standard library as a program on disk sees it (RFC-0012 §4.9):
//!
//! * the errors of `import` that end the compilation before any type is
//!   checked, how many there are and in which order;
//! * a `std.ty` or `std/` next to the program is never taken for the library;
//! * a program that is itself named `std.ty` has none of its privileges.

use std::path::{Path, PathBuf};

use crate::compiler::Compiler;
use crate::run::{Test, tests};
use crate::scratch::Scratch;

/// What an error inside the standard library says, and no other.
const STD_BUG_NOTE: &str = "this error occurred inside the built-in standard library; this is a \
                            bug in the Typhoon compiler";

/// The tests of this file.
pub(super) fn tests() -> Vec<Test> {
    tests![
        module_std_and_nested_unknown_std_are_errors,
        std_eq_and_missing_module_are_both_reported,
        std_eq_ends_before_the_types_are_checked,
        local_std_is_never_loaded_and_std_ty_is_unprivileged,
    ]
}

/// Writes `dir/name`, in whichever directory that is.
fn write_file(dir: &Scratch, name: &str, source: &str) -> PathBuf {
    let file = dir.join(name);
    let parent = file.parent().expect("the file is in a directory");
    std::fs::create_dir_all(parent).expect("create the directory");
    std::fs::write(&file, source).expect("write the source file");
    file
}

/// Checks that `check` rejects `file` with an error for each of `messages`, in
/// this order, and with no other. Returns all that it says.
fn assert_errors(cc: &Compiler, file: &Path, messages: &[&str]) -> String {
    let Err(rendered) = cc.check(file) else {
        panic!("{} was accepted", file.display());
    };
    let errors: Vec<&str> = rendered
        .lines()
        .filter(|line| line.starts_with("error"))
        .collect();
    let expected: Vec<String> = messages
        .iter()
        .map(|text| format!("error: {text}"))
        .collect();
    assert_eq!(errors, expected, "{rendered}");
    rendered
}

fn module_std_and_nested_unknown_std_are_errors(cc: &Compiler) {
    let dir = Scratch::new("module-std");
    let main = write_file(
        &dir,
        "main.ty",
        "import std;\nimport std.os;\n\nfn main() {}\n",
    );
    assert_errors(
        cc,
        &main,
        &[
            "the standard library is not a module",
            "cannot find module `std.os`",
        ],
    );

    let nested = write_file(&dir, "nested.ty", "import std.os.Socket;\n\nfn main() {}\n");
    assert_errors(cc, &nested, &["cannot find module `std.os`"]);
}

fn std_eq_and_missing_module_are_both_reported(cc: &Compiler) {
    let dir = Scratch::new("std-eq-and-nope");
    let main = write_file(
        &dir,
        "main.ty",
        "import std.Eq;\nimport nope;\n\nfn main() {}\n",
    );
    assert_errors(
        cc,
        &main,
        &[
            "`Eq` cannot appear in an import path",
            "cannot find module `nope`",
        ],
    );
}

/// Without the import, the type error is the one that is reported.
fn std_eq_ends_before_the_types_are_checked(cc: &Compiler) {
    let dir = Scratch::new("std-eq-skips-sema");
    let body = "fn main() {\n    let x: str = 1;\n}\n";
    let main = write_file(&dir, "main.ty", &format!("import std.Eq;\n\n{body}"));
    let rendered = assert_errors(cc, &main, &["`Eq` cannot appear in an import path"]);
    assert!(!rendered.contains("mismatched types"), "{rendered}");

    let main = write_file(&dir, "main.ty", body);
    assert_errors(
        cc,
        &main,
        &["mismatched types: expected `str`, found `int`"],
    );
}

fn local_std_is_never_loaded_and_std_ty_is_unprivileged(cc: &Compiler) {
    let dir = Scratch::new("std-isolation");
    write_file(&dir, "std.ty", "syntax error {{{{\n");
    write_file(&dir, "std/foo.ty", "syntax error {{{{\n");
    let main = write_file(&dir, "main.ty", "import std.foo;\n\nfn main() {}\n");
    let rendered = assert_errors(cc, &main, &["cannot find module `std.foo`"]);
    assert!(!rendered.contains("syntax error"), "{rendered}");

    // The program may be named `std.ty`. It must not declare functions of the
    // runtime, as the library does (RFC-0007 §4.6 #3, RFC-0012 §4.3 #2), and is
    // not told that its errors are those of the library.
    let dir = Scratch::new("std-entry");
    write_file(&dir, "std/helper.ty", "");
    let entry = write_file(
        &dir,
        "std.ty",
        "extern rt {\n    fn ty_print_int(n: int);\n}\n\nfn main() {}\n",
    );
    let rendered = assert_errors(
        cc,
        &entry,
        &["the C name `ty_print_int` is reserved for the Typhoon runtime"],
    );
    assert!(!rendered.contains(STD_BUG_NOTE), "{rendered}");

    // Its items share their names with the files in `std/` (RFC-0005 §4.2 #5).
    let entry = write_file(&dir, "std.ty", "fn helper() {}\n\nfn main() {}\n");
    assert_errors(
        cc,
        &entry,
        &["item `helper` of module `std` has the same path as the module file `std/helper.ty`"],
    );
}
