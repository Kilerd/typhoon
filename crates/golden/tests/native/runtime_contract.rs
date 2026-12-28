//! Tests of what a program gets from the runtime it is linked with (DESIGN
//! §4.6, §5.1): how `print` writes, the garbage collector and its pressure
//! mode, how a panic ends; and of the options of `build`.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use crate::build::output;
use crate::compiler::{Compiler, GC_STRESS, repo_root};
use crate::deps;
use crate::proc::{RawRun, effective_status, run_raw};
use crate::run::{Test, tests};
use crate::scratch::Scratch;

/// How long a program may run.
const LIMIT: Duration = Duration::from_secs(30);

/// The tests of this file.
pub(super) fn tests() -> Vec<Test> {
    tests![
        hello_prints_exactly_one_line,
        print_builtins_match_the_design_format,
        gc_allocation_links_and_runs,
        gc_stress_mode_is_read_at_startup,
        gc_stress_mode_refuses_a_disabled_collector,
        panic_flushes_stdout_and_exits_101,
        every_optimisation_level_links_and_behaves_the_same,
        opt_level_above_three_is_rejected,
        keep_temps_leaves_the_ll_file_next_to_the_binary,
        without_keep_temps_no_ll_file_is_left_behind,
        output_directories_are_created_on_demand,
        frontend_diagnostics_are_reported_once,
        native_binary_statically_links_libgc,
    ]
}

const HELLO: &str = "fn main() {\n    print(\"Hello, Typhoon!\");\n}\n";

fn run(program: &Path) -> RawRun {
    run_raw(&mut Command::new(program), b"", LIMIT)
}

/// The example that a new user builds first.
fn hello_prints_exactly_one_line(cc: &Compiler) {
    let scratch = Scratch::new("hello");
    let program = scratch.join("hello");
    cc.build(&repo_root().join("examples/hello.ty"), &program, &[])
        .unwrap_or_else(|err| panic!("examples/hello.ty did not compile:\n{err}"));
    run(&program).assert_is(0, b"Hello, Typhoon!\n", b"");
}

fn print_builtins_match_the_design_format(cc: &Compiler) {
    let source = "\
fn main() {
    let nothing: int | None = None;
    print(-42);
    print(5.0);
    print(True);
    print(False);
    print(nothing);
    print(7, \"ok\");
}
";
    let scratch = Scratch::new("prints");
    let program = cc.build_source("prints", source, scratch.path());
    run(&program).assert_is(0, b"-42\n5.0\nTrue\nFalse\nNone\n7 ok\n", b"");
}

/// 200 times 1 MiB without pointers, and as much with, written to at both ends
/// and not kept. A heap of 64 MiB is enough only when they are collected: by the
/// collector on its own account, and when the pressure mode makes it.
fn gc_allocation_links_and_runs(cc: &Compiler) {
    let source = "\
fn main() {
    let mut mib = \"x\";
    for _ in range(20) {
        mib = mib + mib;
    }
    let mut count = 0;
    while count < 200 {
        let text = mib + \"y\";
        let words = [text for _ in range(65536)];
        if words[0].startswith(\"x\") and words[-1].endswith(\"y\") {
            count = count + 1;
        }
    }
    print(count);
}
";
    let scratch = Scratch::new("alloc");
    let program = cc.build_source("alloc", source, scratch.path());
    // Whatever mode the environment of the tests asks for: under pressure alone
    // it would not show that the collector starts by itself.
    for stress in ["", "16,poison"] {
        let mut command = Command::new(&program);
        command
            .env(GC_STRESS, stress)
            .env("GC_MAXIMUM_HEAP_SIZE", (64 << 20).to_string());
        run_raw(&mut command, b"", LIMIT).assert_is(0, b"200\n", b"");
    }
}

/// A program that allocates 2000 strings, built into `scratch`, and a way to
/// run it in an environment of exactly the given variables.
fn stress_program(cc: &Compiler, scratch: &Scratch) -> impl Fn(&[(&str, &str)]) -> RawRun {
    let source = "fn main() {\n    let xs: list<str> = [];\n    for i in range(2000) {\n        \
                  xs.append(f\"n{i}\");\n    }\n    print(len(xs), xs[0], xs[1999]);\n}\n";
    let program = cc.build_source("stress", source, scratch.path());
    move |vars| {
        let mut command = Command::new(&program);
        command.env_clear().envs(vars.iter().copied());
        run_raw(&mut command, b"", LIMIT)
    }
}

/// Asserts that `out` is the stress program's normal output.
fn assert_ran(out: &RawRun, label: &str) {
    assert_eq!(effective_status(out.status), 0, "{label}: {out:?}");
    assert_eq!(out.stdout, b"2000 n0 n1999\n", "{label}");
}

/// Asserts that `out` is a panic before `main` whose message has `message`.
fn assert_refused(out: &RawRun, message: &str, label: &str) {
    assert_eq!(effective_status(out.status), 101, "{label}: {out:?}");
    assert_eq!(out.stdout, b"", "{label}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains(message), "{label}: {stderr}");
}

/// `TYPHOON_GC_STRESS` (DESIGN §5.1.1) is read at startup: the strongest
/// setting runs an allocating program correctly, and a malformed value stops
/// the program before `main` instead of running it unstressed.
fn gc_stress_mode_is_read_at_startup(cc: &Compiler) {
    let scratch = Scratch::new("gc-stress");
    let run = stress_program(cc, &scratch);
    for good in ["", "1", "1,poison", "16,poison"] {
        assert_ran(&run(&[(GC_STRESS, good)]), good);
    }
    for bad in ["0", "16,", "16,Poison", "x"] {
        assert_refused(&run(&[(GC_STRESS, bad)]), "TYPHOON_GC_STRESS must be", bad);
    }
}

/// With the collector disabled (`GC_DONT_GC`) the forced collections would do
/// nothing, so the pressure mode refuses to run instead of passing silently;
/// without the pressure mode the program runs as before.
fn gc_stress_mode_refuses_a_disabled_collector(cc: &Compiler) {
    let scratch = Scratch::new("gc-stress-disabled");
    let run = stress_program(cc, &scratch);
    assert_ran(&run(&[("GC_DONT_GC", "1")]), "GC_DONT_GC alone");
    for stress in ["16", "1,poison"] {
        let out = run(&[("GC_DONT_GC", "1"), (GC_STRESS, stress)]);
        assert_refused(&out, "which is disabled (GC_DONT_GC)", stress);
    }
}

/// What is on stdout before the panic must not be lost.
fn panic_flushes_stdout_and_exits_101(cc: &Compiler) {
    let source = "\
fn main() {
    print(\"before\");
    let xs = [1, 2];
    print(xs[len(xs)]);
}
";
    let scratch = Scratch::new("panic");
    let program = cc.build_source("panic", source, scratch.path());
    run(&program).assert_is(101, b"before\n", b"panic: list index out of range\n");
}

fn every_optimisation_level_links_and_behaves_the_same(cc: &Compiler) {
    let scratch = Scratch::new("optlevels");
    for level in ["0", "1", "2", "3"] {
        let name = format!("hello-O{level}");
        let program = cc.build_source_with(&name, HELLO, scratch.path(), &["-O", level]);
        run(&program).assert_is(0, b"Hello, Typhoon!\n", b"");
    }
}

fn opt_level_above_three_is_rejected(cc: &Compiler) {
    let scratch = Scratch::new("badopt");
    let program = scratch.join("hello");
    let mut build = cc.command();
    build.args(["build", "-O", "4", "-o"]).arg(&program);
    let out = output(build.arg(repo_root().join("examples/hello.ty")));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("invalid value '4' for '-O"), "{stderr}");
    assert!(!program.exists(), "a refused build must not leave a binary");
}

fn keep_temps_leaves_the_ll_file_next_to_the_binary(cc: &Compiler) {
    let scratch = Scratch::new("keeptemps");
    let program = cc.build_source_with("hello", HELLO, scratch.path(), &["--keep-temps"]);
    let ll = std::fs::read_to_string(program.with_extension("ll")).expect("read hello.ll");
    assert!(ll.contains("ty_print_str"), "not the IR of the program");
}

fn without_keep_temps_no_ll_file_is_left_behind(cc: &Compiler) {
    let scratch = Scratch::new("notemps");
    cc.build_source("hello", HELLO, scratch.path());
    let left: Vec<_> = std::fs::read_dir(scratch.path())
        .expect("list the directory")
        .map(|entry| entry.expect("read an entry").file_name())
        .collect();
    assert_eq!(left, ["hello"], "only the program is left");
}

fn output_directories_are_created_on_demand(cc: &Compiler) {
    let scratch = Scratch::new("nested");
    let program = cc.build_source("hello", HELLO, &scratch.join("a/b/c"));
    run(&program).assert_is(0, b"Hello, Typhoon!\n", b"");
}

/// `build` rejects a program that `check` rejects, with one error.
fn frontend_diagnostics_are_reported_once(cc: &Compiler) {
    let scratch = Scratch::new("bad");
    let file = scratch.join("bad.ty");
    std::fs::write(&file, "fn main() {\n    print(nope);\n}\n").expect("write bad.ty");
    let program = scratch.join("bad");
    for rejected in [cc.build(&file, &program, &[]), cc.check(&file)] {
        let rendered = rejected.expect_err("the program must be rejected");
        assert!(
            rendered.starts_with("error: cannot find value `nope`"),
            "{rendered}"
        );
        assert_eq!(rendered.matches("error: ").count(), 1, "{rendered}");
    }
    assert!(!program.exists(), "a rejected program must not be built");
}

/// The program allocates, so the collector is in it, and still needs nothing
/// but the libraries of the system.
fn native_binary_statically_links_libgc(cc: &Compiler) {
    let source = "struct Boxed {\n    value: int\n}\n\nfn main() {\n    let b = \
                  Boxed(value=42);\n    print(b.value);\n}\n";
    let scratch = Scratch::new("static-gc");
    for level in ["0", "2"] {
        let name = format!("static-gc-O{level}");
        let program = cc.build_source_with(&name, source, scratch.path(), &["-O", level]);
        run(&program).assert_is(0, b"42\n", b"");
        deps::assert_system_only(&program);
    }
}
