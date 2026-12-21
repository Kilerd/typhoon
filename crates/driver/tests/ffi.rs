//! End-to-end driver integration tests for RFC-0007 C FFI (§4.4, §4.5, §4.10, §4.11).

mod common;

use std::fs;
use std::process::Command;

use common::Scratch;
use typhoon_driver::{
    BuildOptions, DriverError, Target, compile_path, compile_path_to_wasm, run_binary, toolchain,
};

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
#[test]
fn links_object_file_and_static_archive() {
    common::ensure_runtime_lib();
    let scratch = Scratch::new("ffi-archive");
    let c_path = scratch.join("fixture.c");
    let obj_path = scratch.join("fixture.o");
    let ar_path = scratch.join("libfixture.a");
    fs::write(&c_path, FIXTURE_C).expect("write fixture.c");

    let clang = toolchain::clang();
    let cc = Command::new(&clang)
        .args(["-O2", "-c"])
        .arg(&c_path)
        .arg("-o")
        .arg(&obj_path)
        .output()
        .expect("spawn clang -c");
    assert!(
        cc.status.success(),
        "clang -c failed: {}",
        String::from_utf8_lossy(&cc.stderr)
    );

    let ar = Command::new("ar")
        .args(["rcs"])
        .arg(&ar_path)
        .arg(&obj_path)
        .output()
        .expect("spawn ar rcs");
    assert!(
        ar.status.success(),
        "ar rcs failed: {}",
        String::from_utf8_lossy(&ar.stderr)
    );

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
        let opts = BuildOptions {
            output: Some(scratch.join(&format!("bin_{label}"))),
            ..BuildOptions::default()
        };
        let artifact = compile_path(&ty_path, &opts)
            .unwrap_or_else(|err| panic!("{label} build failed:\n{err}"));
        let out = run_binary(artifact.binary(), &[], b"", None).expect("run binary");
        assert_eq!(out.status, 0);
        assert_eq!(out.stdout, b"42\nok-\xef\xbf\xbd!\n");
    }
}

/// Link-time errors: missing file, disallowed system library, C compile error,
/// linker script disguised as `.a`, and invalid `.o` (§4.4 #4–#5, §4.5 #3, §4.11 #6).
#[test]
fn link_time_errors_report_clear_diagnostics() {
    common::ensure_runtime_lib();
    let scratch = Scratch::new("ffi-link-errors");

    // 1. Missing file
    let missing = scratch.join("missing.ty");
    fs::write(
        &missing,
        "@link(\"does_not_exist.c\")\nextern m { fn f(); }\nfn main() { m.f(); }\n",
    )
    .unwrap();
    let err = compile_path(&missing, &BuildOptions::default()).unwrap_err();
    let rendered = err.to_string();
    assert!(
        rendered.contains("cannot find `does_not_exist.c`"),
        "got:\n{rendered}"
    );

    // 2. Disallowed system library
    let syslib = scratch.join("syslib.ty");
    fs::write(
        &syslib,
        "@link(\"ssl\")\nextern s { fn f(); }\nfn main() { s.f(); }\n",
    )
    .unwrap();
    let err = compile_path(&syslib, &BuildOptions::default()).unwrap_err();
    let rendered = err.to_string();
    assert!(
        rendered.contains("linking `ssl` would add a dynamic dependency"),
        "got:\n{rendered}"
    );
    let expected_note = if cfg!(target_os = "macos") {
        "allowed system libraries on this target: `System`, `c`, `m`"
    } else {
        "allowed system libraries on this target: `c`, `m`, `dl`, `pthread`, `rt`, `util`, `gcc_s`"
    };
    assert!(
        rendered.contains(expected_note),
        "expected `{expected_note}` in:\n{rendered}"
    );

    // 3. C compile error
    let bad_c = scratch.join("broken.c");
    fs::write(&bad_c, "int broken(void) { return UNDEFINED_SYMBOL; }\n").unwrap();
    let bad_c_ty = scratch.join("bad_c.ty");
    fs::write(
        &bad_c_ty,
        "@link(\"broken.c\")\nextern b { fn broken() -> c_int; }\nfn main() { print(b.broken()); }\n",
    )
    .unwrap();
    let err = compile_path(&bad_c_ty, &BuildOptions::default()).unwrap_err();
    assert!(
        matches!(err, DriverError::Link(_)),
        "expected DriverError::Link, got: {err:?}"
    );

    // 4. Linker script disguised as `.a`
    let fake_a = scratch.join("libfake.a");
    fs::write(&fake_a, "GROUP ( /usr/lib/libssl.so )\n").unwrap();
    let fake_a_ty = scratch.join("fake_a.ty");
    fs::write(
        &fake_a_ty,
        "@link(\"libfake.a\")\nextern a { fn f(); }\nfn main() { a.f(); }\n",
    )
    .unwrap();
    let err = compile_path(&fake_a_ty, &BuildOptions::default()).unwrap_err();
    let rendered = err.to_string();
    assert!(
        rendered.contains("`libfake.a` is not a static archive"),
        "got:\n{rendered}"
    );
    assert!(rendered.contains("linker scripts"), "got:\n{rendered}");

    // 5. Text file disguised as `.o`
    let fake_o = scratch.join("fake.o");
    fs::write(&fake_o, "INPUT(libssl.so)\n").unwrap();
    let fake_o_ty = scratch.join("fake_o.ty");
    fs::write(
        &fake_o_ty,
        "@link(\"fake.o\")\nextern o { fn f(); }\nfn main() { o.f(); }\n",
    )
    .unwrap();
    let err = compile_path(&fake_o_ty, &BuildOptions::default()).unwrap_err();
    let rendered = err.to_string();
    assert!(
        rendered.contains("`fake.o` is not a relocatable object file"),
        "got:\n{rendered}"
    );
}

/// An entry file named `std.ty` must not bypass the `ty_*` reserved-symbol
/// restriction (RFC-0007 §4.6 #3–#4).
#[test]
fn entry_file_named_std_cannot_bind_runtime_symbols() {
    let scratch = Scratch::new("ffi-std-entry");
    let std_ty = scratch.join("std.ty");
    fs::write(
        &std_ty,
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
    let err = compile_path(&std_ty, &BuildOptions::default()).unwrap_err();
    let rendered = err.to_string();
    assert!(
        rendered.contains("the C name `ty_alloc` is reserved for the Typhoon runtime"),
        "got:\n{rendered}"
    );
}

/// `@link` inputs starting with `-` (even with `.c`/`.o`/`.a` suffixes) are
/// rejected so they can never be interpreted as `clang` flags (RFC-0007 §4.4).
#[test]
fn link_input_starting_with_dash_is_rejected() {
    let scratch = Scratch::new("ffi-dash-link");
    let dash_dir = scratch.join("-fplugin=.");
    fs::create_dir_all(&dash_dir).unwrap();
    fs::write(dash_dir.join("x.c"), "int f(void) { return 1; }\n").unwrap();
    let main_ty = scratch.join("main.ty");
    fs::write(
        &main_ty,
        "@link(\"-fplugin=./x.c\")\n\
         extern bad {\n\
             fn f() -> c_int;\n\
         }\n\
         fn main() {\n\
             print(bad.f());\n\
         }\n",
    )
    .unwrap();
    let err = compile_path(&main_ty, &BuildOptions::default()).unwrap_err();
    let rendered = err.to_string();
    assert!(
        rendered.contains("`@link` input `-fplugin=./x.c` cannot start with `-`"),
        "got:\n{rendered}"
    );
}

/// Calling an `extern` block as a function (`libc(arg)`) checks arguments once
/// rather than duplicating diagnostics inside the arguments.
#[test]
fn calling_extern_block_as_function_checks_arguments_once() {
    let scratch = Scratch::new("ffi-block-call-once");
    let main_ty = scratch.join("main.ty");
    fs::write(
        &main_ty,
        "extern libc {\n\
             fn abs(n: c_int) -> c_int;\n\
         }\n\
         fn main() {\n\
             let _ = libc(missing_var);\n\
         }\n",
    )
    .unwrap();
    let err = compile_path(&main_ty, &BuildOptions::default()).unwrap_err();
    let rendered = err.to_string();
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

/// Multi-module wasm rejection points at the first use, adds a secondary label
/// on the entry module's `import`, counts remaining uses, and writes no files
/// (RFC-0007 §4.10 #2).
#[test]
fn wasm_rejection_reports_import_label_count_and_writes_no_files() {
    let scratch = Scratch::new("ffi-wasm-reject");
    fs::write(
        scratch.join("native_mod.ty"),
        "extern libc {\n\
             fn abs(n: c_int) -> c_int;\n\
         }\n\
         pub fn run() -> int {\n\
             return libc.abs(-1) + libc.abs(-2);\n\
         }\n",
    )
    .unwrap();
    let main_ty = scratch.join("main.ty");
    fs::write(
        &main_ty,
        "import native_mod;\n\nfn main() {\n    print(native_mod.run());\n}\n",
    )
    .unwrap();

    let out_dir = scratch.join("wasm_out");
    let opts = BuildOptions {
        target: Target::Wasm,
        output: Some(out_dir.clone()),
        ..BuildOptions::default()
    };
    let err = compile_path(&main_ty, &opts).unwrap_err();
    let rendered = err.to_string();
    assert!(
        rendered.contains("`libc.abs` is only available on the native target"),
        "got:\n{rendered}"
    );
    assert!(
        rendered.contains("the program calls C functions at 1 more place"),
        "got:\n{rendered}"
    );
    assert!(
        rendered.contains("reached through this import"),
        "got:\n{rendered}"
    );
    let expected_help = format!(
        "build a native binary with `typhoon build {}`",
        main_ty.display()
    );
    assert!(rendered.contains(&expected_help), "got:\n{rendered}");
    assert!(
        !out_dir.exists(),
        "failed wasm build must write no output directory"
    );
}

/// A C call inside a generic function instantiated twice is counted as one
/// native-only use, not two (RFC-0007 §4.10 #1, §4.11 #6).
#[test]
fn wasm_rejection_counts_generic_use_once() {
    let scratch = Scratch::new("ffi-wasm-generic-once");
    let main_ty = scratch.join("main.ty");
    fs::write(
        &main_ty,
        "extern libc {\n\
             fn abs(n: c_int) -> c_int;\n\
         }\n\
         fn wrap<T>(x: T) -> int {\n\
             return libc.abs(-3);\n\
         }\n\
         fn main() {\n\
             print(wrap(1), wrap(\"a\"));\n\
         }\n",
    )
    .unwrap();

    let err = compile_path_to_wasm(&main_ty).unwrap_err();
    let rendered = err.to_string();
    assert!(
        rendered.contains("`libc.abs` is only available on the native target"),
        "got:\n{rendered}"
    );
    assert!(
        !rendered.contains("more place"),
        "single call site in generic function must count once:\n{rendered}"
    );
}

/// Native-only uses inside a list comprehension are reported in source order
/// (element before clause), not evaluation/qualification order (RFC-0007 §4.10 #1).
#[test]
fn wasm_rejection_orders_comprehension_uses_by_source_position() {
    let scratch = Scratch::new("ffi-wasm-comp-order");
    let main_ty = scratch.join("main.ty");
    fs::write(
        &main_ty,
        "extern libc {\n\
             fn toupper(c: c_int) -> c_int;\n\
             fn abs(n: c_int) -> c_int;\n\
         }\n\
         fn main() {\n\
             let xs = [libc.toupper(x) for x in [libc.abs(-97)]];\n\
             print(xs);\n\
         }\n",
    )
    .unwrap();

    let err = compile_path_to_wasm(&main_ty).unwrap_err();
    let rendered = err.to_string();
    assert!(
        rendered.contains("`libc.toupper` is only available on the native target"),
        "expected earliest source-order call `libc.toupper` first, got:\n{rendered}"
    );
    assert!(
        rendered.contains("the program calls C functions at 1 more place"),
        "got:\n{rendered}"
    );
}

/// A symlinked `@link("...")` C source resolves `#include "x.h"` relative to
/// the symlink's directory (not the symlink target's directory), while linking
/// the same underlying file through two paths still compiles and links it once.
#[cfg(unix)]
#[test]
fn symlinked_c_source_resolves_sibling_header_and_deduplicates() {
    use std::os::unix::fs::symlink;

    common::ensure_runtime_lib();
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

    let opts = BuildOptions {
        output: Some(scratch.join("bin_symlink")),
        ..BuildOptions::default()
    };
    let artifact =
        compile_path(&main_ty, &opts).unwrap_or_else(|err| panic!("symlink build failed:\n{err}"));
    let out = run_binary(artifact.binary(), &[], b"", None).expect("run binary");
    assert_eq!(out.status, 0);
    assert_eq!(out.stdout, b"77\n");
}
