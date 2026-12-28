//! The native golden test suite of Typhoon (DESIGN section 7.1).
//!
//! The suite is the `golden` test of this package, `tests/golden.rs`. It runs
//! the compiler that `TYPHOON_COMPILER` names over `tests/run/`, `examples/`
//! and `tests/fail/`, and links with none itself:
//!
//! ```sh
//! TYPHOON_COMPILER=/path/to/typhoon cargo test -p typhoon-golden --test golden
//! ```
//!
//! This library is empty; Cargo wants every package to have a target that is
//! not a test.
