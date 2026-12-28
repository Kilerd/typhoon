//! Runs the tests that build programs with the compiler under test, each of
//! them as a case of its own.

use std::process::ExitCode;
use std::sync::Arc;

use libtest_mimic::{Arguments, Trial};

use super::compiler::{COMPILER, Compiler, repo_root};

/// The name of a test, and the test itself, which fails by panicking.
pub(super) type Test = (&'static str, fn(&Compiler));

/// The tests of one file, under its name.
pub(super) type Suite = (&'static str, Vec<Test>);

/// Lists functions as [`Test`]s with their own names.
macro_rules! tests {
    ($($(#[$attr:meta])* $test:ident),+ $(,)?) => {
        vec![$($(#[$attr])* (stringify!($test), $test as fn(&crate::compiler::Compiler))),+]
    };
}
pub(super) use tests;

/// Runs `checks`, which need no compiler, and all tests of `suites` with the
/// compiler that the environment names.
///
/// Without one, the tests are not reported at all, not even as ignored, and
/// `suites` is not called. The run fails instead when
/// `TYPHOON_GOLDEN_REQUIRE_COMPILER=1` asks for a compiler.
pub(super) fn run(checks: Vec<Trial>, suites: fn() -> Vec<Suite>) -> ExitCode {
    let args = Arguments::from_args();
    let mut trials = checks;
    match Compiler::from_env(|name| std::env::var_os(name), repo_root()) {
        Ok(Some(compiler)) => {
            let compiler = Arc::new(compiler);
            for (suite, tests) in suites() {
                for (name, test) in tests {
                    let compiler = Arc::clone(&compiler);
                    trials.push(Trial::test(format!("{suite}/{name}"), move || {
                        test(&compiler);
                        Ok(())
                    }));
                }
            }
        }
        Ok(None) => eprintln!(
            "note: {COMPILER} is not set, so no program is tested; set it to a compiler to run \
             these tests"
        ),
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::FAILURE;
        }
    }
    libtest_mimic::run(&args, trials).exit_code()
}
