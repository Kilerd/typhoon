//! End-to-end tests for `link_ll` / `run_binary` against hand-written LLVM IR.
//!
//! These are the tests that keep the *backend contract* honest: the symbol
//! names the runtime exports, the `print` output format from DESIGN section
//! 4.6, Boehm GC linkage, and the panic exit code. They do not need the
//! frontend, so they stay green while `typhoon-codegen` is a stub.

mod common;

use std::path::PathBuf;

use typhoon_driver::{
    BuildOptions, DriverError, RunEnv, RunOutput, compile_source, link_ll, run_binary,
    run_binary_with_env,
};

use common::{Scratch, ensure_runtime_lib, fixture};

/// Links a fixture into `scratch` and returns the executable's path.
fn link_fixture(scratch: &Scratch, name: &str, opts: &BuildOptions) -> PathBuf {
    ensure_runtime_lib();
    let stem = name.trim_end_matches(".ll");
    let output = scratch.join(stem);
    link_ll(&fixture(name), &output, opts)
        .unwrap_or_else(|err| panic!("linking {name} failed: {err}"));
    output
}

#[test]
fn runtime_archive_is_discoverable() {
    let lib = ensure_runtime_lib();
    assert!(lib.is_file(), "{} is not a file", lib.display());
    assert_eq!(lib.file_name().unwrap(), "libtyphoon_runtime.a");
}

#[test]
fn hello_prints_exactly_one_line() {
    let scratch = Scratch::new("hello");
    let exe = link_fixture(&scratch, "hello.ll", &BuildOptions::default());
    let out = run_binary(&exe, &[], b"", None).unwrap();
    assert_eq!(out.stdout, b"Hello, Typhoon!\n");
    assert_eq!(out.stderr, b"");
    assert_eq!(out.status, 0);
}

#[test]
fn print_builtins_match_the_design_format() {
    let scratch = Scratch::new("prints");
    let exe = link_fixture(&scratch, "prints.ll", &BuildOptions::default());
    let out = run_binary(&exe, &[], b"", None).unwrap();
    assert_eq!(out.stdout, b"-42\n5.0\nTrue\nFalse\nNone\n7 ok\n");
    assert_eq!(out.status, 0);
}

#[test]
fn gc_allocation_links_and_runs() {
    let scratch = Scratch::new("alloc");
    let exe = link_fixture(&scratch, "alloc.ll", &BuildOptions::default());
    let out = run_binary(&exe, &[], b"", None).unwrap();
    assert_eq!(
        out.status,
        0,
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.stdout, b"200\n");
}

/// A program that allocates 2000 strings, built into `scratch`, and a way to
/// run it in an environment of exactly the given variables.
fn stress_program(scratch: &Scratch) -> impl Fn(&[(&str, &str)]) -> RunOutput {
    ensure_runtime_lib();
    let source = "fn main() {\n    let xs: list<str> = [];\n    for i in range(2000) {\n        \
                  xs.append(f\"n{i}\");\n    }\n    print(len(xs), xs[0], xs[1999]);\n}\n";
    let opts = BuildOptions {
        output: Some(scratch.join("stress")),
        ..BuildOptions::default()
    };
    let artifact = compile_source("stress.ty", source, &opts).expect("compiles");
    move |vars| {
        let env: Vec<_> = vars
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        run_binary_with_env(artifact.binary(), &[], b"", None, RunEnv::Clear(&env)).unwrap()
    }
}

/// Asserts that `out` is the stress program's normal output.
fn assert_ran(out: &RunOutput, label: &str) {
    assert_eq!(
        out.status,
        0,
        "{label}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.stdout, b"2000 n0 n1999\n", "{label}");
}

/// Asserts that `out` is a panic before `main` whose message has `message`.
fn assert_refused(out: &RunOutput, message: &str, label: &str) {
    assert_eq!(out.status, 101, "{label}");
    assert_eq!(out.stdout, b"", "{label}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains(message), "{label}: {stderr}");
}

/// `TYPHOON_GC_STRESS` (DESIGN §5.1.1) is read at startup: the strongest
/// setting runs an allocating program correctly, and a malformed value stops
/// the program before `main` instead of running it unstressed.
#[test]
fn gc_stress_mode_is_read_at_startup() {
    let scratch = Scratch::new("gc-stress");
    let run = stress_program(&scratch);
    for good in ["", "1", "1,poison", "16,poison"] {
        assert_ran(&run(&[("TYPHOON_GC_STRESS", good)]), good);
    }
    for bad in ["0", "16,", "16,Poison", "x"] {
        let out = run(&[("TYPHOON_GC_STRESS", bad)]);
        assert_refused(&out, "TYPHOON_GC_STRESS must be", bad);
    }
}

/// With the collector disabled (`GC_DONT_GC`) the forced collections would do
/// nothing, so the pressure mode refuses to run instead of passing silently;
/// without the pressure mode the program runs as before.
#[test]
fn gc_stress_mode_refuses_a_disabled_collector() {
    let scratch = Scratch::new("gc-stress-disabled");
    let run = stress_program(&scratch);
    assert_ran(&run(&[("GC_DONT_GC", "1")]), "GC_DONT_GC alone");
    for stress in ["16", "1,poison"] {
        let out = run(&[("GC_DONT_GC", "1"), ("TYPHOON_GC_STRESS", stress)]);
        assert_refused(&out, "which is disabled (GC_DONT_GC)", stress);
    }
}

#[test]
fn panic_flushes_stdout_and_exits_101() {
    let scratch = Scratch::new("panic");
    let exe = link_fixture(&scratch, "panic.ll", &BuildOptions::default());
    let out = run_binary(&exe, &[], b"", None).unwrap();
    assert_eq!(out.status, 101);
    // Buffered stdout written before the panic must not be lost.
    assert_eq!(out.stdout, b"before\n");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("panic: index out of range"),
        "stderr was: {:?}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn invalid_ir_surfaces_clang_diagnostics() {
    ensure_runtime_lib();
    let scratch = Scratch::new("invalid");
    let err = link_ll(
        &fixture("invalid.ll"),
        &scratch.join("invalid"),
        &BuildOptions::default(),
    )
    .expect_err("broken IR must not link");
    let DriverError::Link(message) = &err else {
        panic!("expected DriverError::Link, got {err:?}");
    };
    assert!(!message.trim().is_empty(), "clang's message was empty");
    assert!(
        message.contains("missing") || message.contains("error"),
        "clang's message did not mention the problem: {message}"
    );
    assert!(err.to_string().contains("linking failed"));
    assert!(
        !scratch.join("invalid").exists(),
        "a broken link must not leave a binary"
    );
}

#[test]
fn every_optimisation_level_links_and_behaves_the_same() {
    let scratch = Scratch::new("optlevels");
    for level in 0..=3u8 {
        let opts = BuildOptions {
            opt_level: level,
            ..BuildOptions::default()
        };
        ensure_runtime_lib();
        let exe = scratch.join(&format!("hello-O{level}"));
        link_ll(&fixture("hello.ll"), &exe, &opts)
            .unwrap_or_else(|err| panic!("-O{level} failed: {err}"));
        let out = run_binary(&exe, &[], b"", None).unwrap();
        assert_eq!(out.stdout, b"Hello, Typhoon!\n", "-O{level}");
        assert_eq!(out.status, 0, "-O{level}");
    }
}

#[test]
fn opt_level_above_three_is_rejected() {
    let opts = BuildOptions {
        opt_level: 4,
        ..BuildOptions::default()
    };
    let scratch = Scratch::new("badopt");
    let err = link_ll(&fixture("hello.ll"), &scratch.join("x"), &opts).unwrap_err();
    assert!(matches!(err, DriverError::InvalidOptLevel(4)), "{err:?}");
}

#[test]
fn keep_temps_leaves_the_ll_file_next_to_the_binary() {
    let scratch = Scratch::new("keeptemps");
    let opts = BuildOptions {
        keep_temps: true,
        ..BuildOptions::default()
    };
    let exe = link_fixture(&scratch, "hello.ll", &opts);
    let ll = exe.with_extension("ll");
    assert!(ll.is_file(), "{} was not kept", ll.display());
    assert!(
        std::fs::read_to_string(&ll)
            .unwrap()
            .contains("ty_print_str")
    );
}

#[test]
fn without_keep_temps_no_ll_file_is_left_behind() {
    let scratch = Scratch::new("notemps");
    let exe = link_fixture(&scratch, "hello.ll", &BuildOptions::default());
    assert!(!exe.with_extension("ll").exists());
}

#[test]
fn output_directories_are_created_on_demand() {
    let scratch = Scratch::new("nested");
    ensure_runtime_lib();
    let exe = scratch.join("a/b/c/hello");
    link_ll(&fixture("hello.ll"), &exe, &BuildOptions::default()).unwrap();
    assert_eq!(
        run_binary(&exe, &[], b"", None).unwrap().stdout,
        b"Hello, Typhoon!\n"
    );
}

#[test]
fn run_binary_forwards_arguments() {
    // `/bin/echo` stands in for a Typhoon program until argv is wired up.
    let out = run_binary(
        std::path::Path::new("/bin/echo"),
        &["a".into(), "b".into()],
        b"",
        None,
    )
    .unwrap();
    assert_eq!(out.stdout, b"a b\n");
    assert_eq!(out.status, 0);
}

#[cfg(unix)]
#[test]
fn run_binary_keeps_output_bytes_that_are_not_utf8() {
    // A lossy decoding would turn the stray byte into U+FFFD, and a test
    // expecting U+FFFD would pass (RFC-0006 §4.12 #1).
    let out = run_binary(std::path::Path::new("/bin/cat"), &[], b"caf\xe9\n", None).unwrap();
    assert_eq!(out.stdout, b"caf\xe9\n");
    assert_eq!(out.status, 0);
}

#[cfg(unix)]
#[test]
fn run_binary_tolerates_a_program_that_ignores_its_input() {
    // `echo` exits without reading: writing the rest of a large input then
    // fails with a broken pipe, which is not an error of the run.
    let input = vec![b'x'; 8 << 20];
    let out = run_binary(
        std::path::Path::new("/bin/echo"),
        &["done".into()],
        &input,
        None,
    )
    .unwrap();
    assert_eq!(out.stdout, b"done\n");
    assert_eq!(out.status, 0);
}

#[test]
fn run_binary_reports_a_missing_executable() {
    let err = run_binary(
        std::path::Path::new("/definitely/not/a/binary"),
        &[],
        b"",
        None,
    )
    .unwrap_err();
    assert!(matches!(err, DriverError::Io(_)), "{err:?}");
}

#[test]
fn compile_source_builds_and_runs_a_real_program() {
    ensure_runtime_lib();
    let src = std::fs::read_to_string(common::repo_root().join("examples/hello.ty")).unwrap();
    let artifact = compile_source("hello.ty", &src, &BuildOptions::default()).unwrap();
    let out = run_binary(artifact.binary(), &[], b"", None).unwrap();
    assert_eq!(out.stdout, b"Hello, Typhoon!\n");
    assert_eq!(out.status, 0);
}

#[test]
fn compile_source_reports_frontend_diagnostics() {
    let err = compile_source(
        "bad.ty",
        "fn main() {\n    print(nope);\n}\n",
        &BuildOptions::default(),
    )
    .unwrap_err();
    assert!(matches!(err, DriverError::Compile(_)), "{err:?}");
    assert_eq!(err.diagnostics().len(), 1);
    assert!(
        err.diagnostics()[0].contains("cannot find value `nope`"),
        "{:?}",
        err.diagnostics()
    );
}

#[test]
fn native_binary_statically_links_libgc() {
    ensure_runtime_lib();
    // Allocate a heap object so GC_init / GC_malloc are guaranteed to be
    // referenced and linked into the resulting executable.
    let src = "struct Boxed {\n    value: int\n}\n\nfn main() {\n    let b = Boxed(value=42);\n    print(b.value);\n}\n";
    for opt_level in [0u8, 2u8] {
        let opts = BuildOptions {
            opt_level,
            ..BuildOptions::default()
        };
        let artifact = compile_source("static_gc.ty", src, &opts)
            .unwrap_or_else(|err| panic!("compile at -O{opt_level} failed: {err}"));
        let ran = run_binary(artifact.binary(), &[], b"", None).unwrap();
        assert_eq!(
            ran.status,
            0,
            "-O{opt_level} stderr: {}",
            String::from_utf8_lossy(&ran.stderr)
        );
        assert_eq!(ran.stdout, b"42\n", "-O{opt_level}");

        let deps = dynamic_library_deps(artifact.binary());
        let gc_deps: Vec<&String> = deps.iter().filter(|line| is_libgc_dep(line)).collect();
        assert!(
            gc_deps.is_empty(),
            "-O{opt_level} binary dynamically links libgc: {gc_deps:?}\nall deps:\n{}",
            deps.join("\n")
        );
    }
}

/// Returns `true` if a `ldd` / `otool -L` line references Boehm GC (`libgc.so*`,
/// `libgc.*.dylib`, etc.) rather than GCC's unwinder `libgcc_s`.
fn is_libgc_dep(line: &str) -> bool {
    line.split_whitespace().any(|token| {
        let base = token
            .rsplit('/')
            .next()
            .unwrap_or(token)
            .to_ascii_lowercase();
        base.starts_with("libgc.") || base.starts_with("libgc-")
    })
}

/// Returns the dynamic library lines reported by `ldd` (Linux) or `otool -L`
/// (macOS) for a compiled executable.
fn dynamic_library_deps(binary: &std::path::Path) -> Vec<String> {
    #[cfg(target_os = "linux")]
    let out = std::process::Command::new("ldd")
        .arg(binary)
        .output()
        .expect("failed to run ldd");

    #[cfg(target_os = "macos")]
    let out = std::process::Command::new("otool")
        .args(["-L"])
        .arg(binary)
        .output()
        .expect("failed to run otool -L");

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = binary;
        return Vec::new();
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        assert!(
            out.status.success(),
            "dynamic dependency check failed for {}: {}",
            binary.display(),
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let skip = usize::from(cfg!(target_os = "macos"));
        stdout
            .lines()
            .skip(skip)
            .map(|line| line.trim().to_string())
            .filter(|line| !line.is_empty())
            .collect()
    }
}

#[test]
fn unified_diff_points_at_the_differing_line() {
    let diff = common::unified_diff("a\nb\nc\n", "a\nX\nc\n");
    assert!(diff.contains("-b"), "{diff}");
    assert!(diff.contains("+X"), "{diff}");
}
