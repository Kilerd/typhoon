//! A program the sema tests expect to check, for the tests that look at
//! the HIR it lowers to. It is included next to `check.rs`, as `common`.

use typhoon_sema::hir::Program;

use crate::common::check;

/// Type-checks `src`, panicking with the rendered diagnostics if it does
/// not check.
#[track_caller]
pub fn ok(src: &str) -> Program {
    check(src).unwrap_or_else(|err| panic!("expected the program to check:\n{err}"))
}
