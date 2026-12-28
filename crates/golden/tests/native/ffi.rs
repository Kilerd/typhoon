//! Tests of the RFC-0007 C FFI (§4.4, §4.5, §4.11): what `@link` builds, links
//! and refuses.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::Command;

use crate::build::{clang, output};
use crate::compiler::Compiler;
use crate::run::{Test, tests};
use crate::scratch::Scratch;

/// The tests of this file.
pub(super) fn tests() -> Vec<Test> {
    tests![
        links_object_file_and_static_archive,
        link_time_errors_report_clear_diagnostics,
        c_compile_error_is_a_link_error,
        entry_file_named_std_cannot_bind_runtime_symbols,
        link_input_starting_with_dash_is_rejected,
        calling_extern_block_as_function_checks_arguments_once,
        symlinked_c_source_resolves_sibling_header_and_deduplicates,
    ]
}

/// Runs `binary`, which exits with 0; its stdout.
fn stdout_of(binary: &Path) -> Vec<u8> {
    let out = output(&mut Command::new(binary));
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    out.stdout
}

/// What the compiler says about `dir/name` when it is told to build it; there
/// must be no executable then.
fn refused(cc: &Compiler, dir: &Scratch, name: &str) -> String {
    let binary = dir.join("refused");
    let Err(rendered) = cc.build(&dir.join(name), &binary, &[]) else {
        panic!("{name} was built, but it must be refused");
    };
    assert!(!binary.exists(), "{name} was refused, but left a binary");
    rendered
}

const FIXTURE_C: &str = r#"
#include <stdint.h>

int64_t add_pair(int64_t a, int64_t b) {
    return a + b;
}

const char *non_utf8_greeting(void) {
    static const unsigned char raw[] = { 'o', 'k', '-', 0xFF, '!', 0 };
    return (const char *)raw;
}
"#;

/// Compiles `FIXTURE_C` into a `.o` object file and `.a` static archive using
/// `clang -c` and `ar rcs`, then links and runs Typhoon programs against each
/// (RFC-0007 §4.11 #4).
fn links_object_file_and_static_archive(cc: &Compiler) {
    let scratch = Scratch::new("ffi-archive");
    let c_path = scratch.join("fixture.c");
    let obj_path = scratch.join("fixture.o");
    let ar_path = scratch.join("libfixture.a");
    fs::write(&c_path, FIXTURE_C).expect("write fixture.c");

    let mut compile = clang();
    compile.args(["-O2", "-c"]).arg(&c_path);
    compile.arg("-o").arg(&obj_path);
    let mut archive = Command::new("ar");
    archive.arg("rcs").arg(&ar_path).arg(&obj_path);
    for tool in [&mut compile, &mut archive] {
        let out = output(tool);
        assert!(
            out.status.success(),
            "{tool:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    for (label, link_target) in [("object", "fixture.o"), ("archive", "libfixture.a")] {
        let ty_path = scratch.join(&format!("main_{label}.ty"));
        let source = format!(
            "@link(\"{link_target}\")\n\
             extern fx {{\n\
                 fn add_pair(a: int, b: int) -> int;\n\
                 fn non_utf8_greeting() -> c_str;\n\
             }}\n\
             fn main() {{\n\
                 print(fx.add_pair(19, 23));\n\
                 print(fx.non_utf8_greeting());\n\
             }}\n"
        );
        fs::write(&ty_path, source).expect("write main.ty");
        let binary = scratch.join(&format!("bin_{label}"));
        cc.build(&ty_path, &binary, &[])
            .unwrap_or_else(|err| panic!("{label} build failed:\n{err}"));
        assert_eq!(stdout_of(&binary), b"42\nok-\xef\xbf\xbd!\n");
    }
}

/// Link-time errors: missing file, disallowed system library, C compile error,
/// linker script disguised as `.a`, and invalid `.o` (§4.4 #4–#5, §4.5 #3, §4.11 #6).
fn link_time_errors_report_clear_diagnostics(cc: &Compiler) {
    let scratch = Scratch::new("ffi-link-errors");
    let write = |name: &str, text: &str| fs::write(scratch.join(name), text).expect(name);
    let program = |input: &str| {
        format!("@link(\"{input}\")\nextern x {{ fn f(); }}\nfn main() {{ x.f(); }}\n")
    };
    let system_note = if cfg!(target_os = "macos") {
        "allowed system libraries on this target: `System`, `c`, `m`"
    } else {
        "allowed system libraries on this target: `c`, `m`, `dl`, `pthread`, `rt`, `util`, `gcc_s`"
    };
    write("libfake.a", "GROUP ( /usr/lib/libssl.so )\n");
    write("fake.o", "INPUT(libssl.so)\n");
    for (name, input, expected) in [
        (
            "missing.ty",
            "does_not_exist.c",
            &["cannot find `does_not_exist.c`"] as &[&str],
        ),
        (
            "syslib.ty",
            "ssl",
            &["linking `ssl` would add a dynamic dependency", system_note],
        ),
        (
            "fake_a.ty",
            "libfake.a",
            &["`libfake.a` is not a static archive", "linker scripts"],
        ),
        (
            "fake_o.ty",
            "fake.o",
            &["`fake.o` is not a relocatable object file"],
        ),
    ] {
        write(name, &program(input));
        let rendered = refused(cc, &scratch, name);
        for text in expected {
            assert!(rendered.contains(text), "expected `{text}` in:\n{rendered}");
        }
    }
}

/// A C source that does not compile fails the link, with what the C compiler
/// says about it.
fn c_compile_error_is_a_link_error(cc: &Compiler) {
    let scratch = Scratch::new("ffi-c-error");
    fs::write(
        scratch.join("broken.c"),
        "int broken(void) { return UNDEFINED_SYMBOL; }\n",
    )
    .expect("write broken.c");
    fs::write(
        scratch.join("bad_c.ty"),
        "@link(\"broken.c\")\nextern b { fn broken() -> c_int; }\nfn main() { print(b.broken()); }\n",
    )
    .expect("write bad_c.ty");
    let rendered = refused(cc, &scratch, "bad_c.ty");
    assert!(
        rendered.starts_with("linking failed:\n") && rendered.contains("UNDEFINED_SYMBOL"),
        "got:\n{rendered}"
    );
}

/// An entry file named `std.ty` must not bypass the `ty_*` reserved-symbol
/// restriction (RFC-0007 §4.6 #3–#4).
fn entry_file_named_std_cannot_bind_runtime_symbols(cc: &Compiler) {
    let scratch = Scratch::new("ffi-std-entry");
    fs::write(
        scratch.join("std.ty"),
        "extern rt {\n\
             fn ty_alloc(n: int) -> c_ptr;\n\
         }\n\
         fn main() {\n\
             let p = rt.ty_alloc(8);\n\
             let opt: c_ptr | None = p;\n\
             print(opt is None);\n\
         }\n",
    )
    .unwrap();
    let rendered = refused(cc, &scratch, "std.ty");
    assert!(
        rendered.contains("the C name `ty_alloc` is reserved for the Typhoon runtime"),
        "got:\n{rendered}"
    );
}

/// `@link` inputs starting with `-` (even with `.c`/`.o`/`.a` suffixes) are
/// rejected so they can never be interpreted as `clang` flags (RFC-0007 §4.4).
fn link_input_starting_with_dash_is_rejected(cc: &Compiler) {
    let scratch = Scratch::new("ffi-dash-link");
    let dash_dir = scratch.join("-fplugin=.");
    fs::create_dir_all(&dash_dir).unwrap();
    fs::write(dash_dir.join("x.c"), "int f(void) { return 1; }\n").unwrap();
    fs::write(
        scratch.join("main.ty"),
        "@link(\"-fplugin=./x.c\")\n\
         extern bad {\n\
             fn f() -> c_int;\n\
         }\n\
         fn main() {\n\
             print(bad.f());\n\
         }\n",
    )
    .unwrap();
    let rendered = refused(cc, &scratch, "main.ty");
    assert!(
        rendered.contains("`@link` input `-fplugin=./x.c` cannot start with `-`"),
        "got:\n{rendered}"
    );
}

/// Calling an `extern` block as a function (`libc(arg)`) checks arguments once
/// rather than duplicating diagnostics inside the arguments.
fn calling_extern_block_as_function_checks_arguments_once(cc: &Compiler) {
    let scratch = Scratch::new("ffi-block-call-once");
    fs::write(
        scratch.join("main.ty"),
        "extern libc {\n\
             fn abs(n: c_int) -> c_int;\n\
         }\n\
         fn main() {\n\
             let _ = libc(missing_var);\n\
         }\n",
    )
    .unwrap();
    let rendered = refused(cc, &scratch, "main.ty");
    assert!(
        rendered.contains("extern block `libc` is not a value"),
        "got:\n{rendered}"
    );
    assert_eq!(
        rendered.matches("cannot find value `missing_var`").count(),
        1,
        "argument diagnostic must not be duplicated:\n{rendered}"
    );
}

/// A symlinked `@link("...")` C source resolves `#include "x.h"` relative to
/// the symlink's directory (not the symlink target's directory), while linking
/// the same underlying file through two paths still compiles and links it once.
fn symlinked_c_source_resolves_sibling_header_and_deduplicates(cc: &Compiler) {
    let scratch = Scratch::new("ffi-symlink-include");
    let link_dir = scratch.join("link_dir");
    let real_dir = scratch.join("real_dir");
    fs::create_dir_all(&link_dir).expect("create link_dir");
    fs::create_dir_all(&real_dir).expect("create real_dir");

    // Header lives ONLY beside the symlink, not beside the target `.c` file.
    fs::write(link_dir.join("sym_val.h"), "#define SYM_ANSWER 77\n").expect("write header");
    let real_c = real_dir.join("helper_impl.c");
    fs::write(
        &real_c,
        "#include \"sym_val.h\"\n#include <stdint.h>\nint64_t sym_answer(void) { return SYM_ANSWER; }\n",
    )
    .expect("write real helper.c");
    symlink(&real_c, link_dir.join("helper.c")).expect("create symlink");

    // Link both the symlink and the real path to prove deduplication keeps
    // working (otherwise clang would fail with duplicate symbol `sym_answer`).
    let main_ty = scratch.join("main.ty");
    fs::write(
        &main_ty,
        "@link(\"link_dir/helper.c\")\n\
         @link(\"real_dir/helper_impl.c\")\n\
         extern sym {\n\
             fn sym_answer() -> int;\n\
         }\n\
         fn main() {\n\
             print(sym.sym_answer());\n\
         }\n",
    )
    .expect("write main.ty");

    let binary = scratch.join("bin_symlink");
    cc.build(&main_ty, &binary, &[])
        .unwrap_or_else(|err| panic!("symlink build failed:\n{err}"));
    assert_eq!(stdout_of(&binary), b"77\n");
}
