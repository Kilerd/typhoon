//! The native golden test suite (DESIGN section 7.1).
//!
//! Every `.ty` file under `tests/run/`, `tests/fail/` and `examples/` is its
//! own named test case, so `cargo test` reports `run/while_sum`,
//! `examples/fib`, `fail/undefined_name`, … individually.
//!
//! A subdirectory holding a `main.ty` is one case too, named after the
//! directory (`run/geometry`): a program of several modules, compiled from
//! `main.ty` as its entry file, whose other `.ty` files are its modules
//! (RFC-0005 §4.7 #2) and whose non-`.ty` files (including `.c` fixtures for
//! `@link(...)`, RFC-0007 §4.11 #3) live beside them. Its directives live in
//! `main.ty` alone, and its `# error:` lines match diagnostics from any of its
//! files.
//!
//! # The compiler under test
//!
//! The suite links with no compiler. It runs the executable that
//! `TYPHOON_COMPILER` names, whatever language that is written in: `build` for
//! `tests/run/` and `examples/`, `check` for `tests/fail/`.
//!
//! | variable | meaning |
//! |---|---|
//! | `TYPHOON_COMPILER` | the compiler; a relative path with a separator may start at the repository root |
//! | `TYPHOON_GOLDEN_REQUIRE_COMPILER` | `1`: fail without `TYPHOON_COMPILER` |
//! | `TYPHOON_RUNTIME_LIB` | the runtime to link; built with Cargo when unset |
//! | `TYPHOON_GC_STRESS` | the GC pressure mode, passed on to every program and to the compiler |
//! | `TYPHOON_COMPILER_GC_STRESS` | `0`: keep the pressure away from the compiler |
//! | `TYPHOON_MILESTONE` | the milestone to enforce instead of [`CURRENT_MILESTONE`] |
//!
//! Without a compiler only the `harness/` checks run, which test this suite and
//! the golden files. No case is then reported at all, not even as ignored.
//!
//! # File directives
//!
//! Directives are whole-line comments anywhere in the file:
//!
//! | directive | meaning |
//! |---|---|
//! | `# expect: <line>` | one expected line of stdout, in order |
//! | `# error: <substring>` | a substring the rendered diagnostics must contain |
//! | `# errors: <n>` | exactly how many errors a `tests/fail/` file reports |
//! | `# milestone: M0` | the milestone this file starts being enforced at |
//! | `# exit: <code>` | the expected exit status, `0` when absent |
//! | `# stderr: <substring>` | a substring the program's stderr must contain |
//! | `# stderr-exact: <line>` | one expected line of stderr, byte for byte, in order |
//! | `# arg: <value>` | one command-line argument, payload kept verbatim |
//! | `# env: <NAME>=<value>` | one environment variable of the program, value kept verbatim |
//! | `# stdin: <line>` | appends `<line>\n` to standard input, payload kept verbatim |
//! | `# stdin-file: <name>` | raw bytes of `<name>` in a directory case as standard input |
//! | `# wasm: skip <reason>` | for a WebAssembly backend; only checked for its form here |
//! | `# wasm: error <substring>` | for a WebAssembly backend; only checked for its form here |
//!
//! `tests/run/` and `examples/` files must compile, run with the expected exit
//! code (`0` unless `# exit:` says otherwise) and produce exactly the
//! `# expect:` lines. `# exit:`, `# stderr:` and `# stderr-exact:` test runtime
//! panics and `Err` returns from `main`. `tests/fail/` files must fail to
//! compile with diagnostics containing every `# error:` substring.
//!
//! # Milestones
//!
//! Files above [`CURRENT_MILESTONE`] are reported as *ignored* rather than
//! failed, so the suite can carry the test cases for future milestones from
//! day one. Set `TYPHOON_MILESTONE=M1` to raise the bar without editing this
//! file.

#[path = "golden/case.rs"]
mod case;
#[path = "golden/case_tests.rs"]
mod case_tests;
#[path = "golden/compiler.rs"]
mod compiler;
#[path = "golden/compiler_tests.rs"]
mod compiler_tests;
#[path = "golden/directives.rs"]
mod directives;
#[path = "golden/directives_tests.rs"]
mod directives_tests;
#[path = "golden/gc_stress.rs"]
mod gc_stress;
#[path = "golden/imports.rs"]
mod imports;
#[path = "golden/imports_tests.rs"]
mod imports_tests;
#[path = "golden/layout.rs"]
mod layout;
#[path = "golden/layout_tests.rs"]
mod layout_tests;
#[path = "golden/manifest.rs"]
mod manifest;
#[path = "golden/milestone_tests.rs"]
mod milestone_tests;
#[path = "../../../tests/support/milestones.rs"]
mod milestones;
#[path = "golden/output.rs"]
mod output;
#[path = "golden/process.rs"]
mod process;
#[path = "golden/runtime_lib.rs"]
mod runtime_lib;
#[path = "../../../tests/support/scratch.rs"]
mod scratch;
#[path = "golden/tokens.rs"]
mod tokens;

use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use libtest_mimic::{Arguments, Failed, Trial};

use compiler::Compiler;

/// The milestone whose test cases are currently enforced (DESIGN section 8).
///
/// Raise this as milestones land; anything above it is reported as ignored.
const CURRENT_MILESTONE: &str = "M4";

/// The workspace root (`crates/golden/../..`).
fn repo_root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/golden always has two ancestors")
}

/// Resolves the enforced milestone rank from an optional `TYPHOON_MILESTONE`
/// override value, falling back to [`CURRENT_MILESTONE`] when unset or empty.
fn resolve_milestone(override_var: Option<&str>) -> Result<usize, String> {
    match override_var.filter(|v| !v.is_empty()) {
        Some(value) => milestones::rank(value).map_err(|err| format!("TYPHOON_MILESTONE: {err}")),
        None => milestones::rank(CURRENT_MILESTONE),
    }
}

/// A named check of the suite itself.
fn check(name: &str, run: fn() -> Result<(), Failed>) -> Trial {
    Trial::test(format!("harness/{name}"), run).with_kind("golden")
}

/// The checks that need no compiler.
fn harness_trials() -> Vec<Trial> {
    let mut trials = vec![check("manifest", manifest::check)];
    trials.extend(directives_tests::trials());
    trials.extend(milestone_tests::trials());
    trials.extend(output::trials());
    trials.extend(case_tests::trials());
    trials.extend(layout_tests::trials());
    trials.extend(imports_tests::trials());
    trials.extend(process::trials());
    trials.extend(gc_stress::trials());
    trials.extend(runtime_lib::trials());
    trials.extend(compiler_tests::trials());
    trials
}

/// All that this run tests: the `harness/` checks and, with a compiler, every
/// golden case.
fn trials() -> Result<Vec<Trial>, String> {
    let milestone = std::env::var_os("TYPHOON_MILESTONE");
    let milestone = milestone.as_ref().map(|value| value.to_string_lossy());
    let current = resolve_milestone(milestone.as_deref())?;

    let mut trials = harness_trials();
    let Some(compiler) = Compiler::from_env(|name| std::env::var_os(name), repo_root())? else {
        eprintln!(
            "note: TYPHOON_COMPILER is not set, so only the checks of the harness itself run; \
             set it to a compiler to run the golden cases"
        );
        return Ok(trials);
    };
    let compiler = Arc::new(compiler);
    for case in case::collect(repo_root()) {
        let ignored = case.directives.milestone() > current;
        let compiler = Arc::clone(&compiler);
        trials.push(
            Trial::test(case.name.clone(), move || compiler.test(&case))
                .with_kind("golden")
                .with_ignored_flag(ignored),
        );
    }
    Ok(trials)
}

/// Ensures the process's soft `RLIMIT_FSIZE` is unlimited before running any
/// golden case (RFC-0010 §4.14 #8).
#[cfg(unix)]
fn ensure_unlimited_fsize() -> Result<(), String> {
    let error = |what: &str| format!("cannot {what}: {}", std::io::Error::last_os_error());
    let mut lim = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `lim` is a valid writable `rlimit` struct.
    if unsafe { libc::getrlimit(libc::RLIMIT_FSIZE, &mut lim) } != 0 {
        return Err(error("read RLIMIT_FSIZE"));
    }
    if lim.rlim_cur == libc::RLIM_INFINITY {
        return Ok(());
    }
    if lim.rlim_max != libc::RLIM_INFINITY {
        return Err(format!(
            "RLIMIT_FSIZE hard limit is finite ({}); golden tests require unlimited RLIMIT_FSIZE",
            lim.rlim_max
        ));
    }
    lim.rlim_cur = lim.rlim_max;
    // SAFETY: `lim` is an initialized `rlimit` raising the soft limit to the hard one.
    if unsafe { libc::setrlimit(libc::RLIMIT_FSIZE, &lim) } != 0 {
        return Err(error("raise RLIMIT_FSIZE to unlimited"));
    }
    Ok(())
}

#[cfg(not(unix))]
fn ensure_unlimited_fsize() -> Result<(), String> {
    Ok(())
}

fn main() -> ExitCode {
    let args = Arguments::from_args();
    match ensure_unlimited_fsize().and_then(|()| trials()) {
        Ok(trials) => libtest_mimic::run(&args, trials).exit_code(),
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}
