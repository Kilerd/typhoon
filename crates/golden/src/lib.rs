//! The native test suites of Typhoon (DESIGN section 7.1).
//!
//! They are the tests of this package. Each runs the compiler that
//! `TYPHOON_COMPILER` names, and links with none itself:
//!
//! | test | what it tests |
//! |---|---|
//! | `golden` | every file of `tests/run/`, `examples/` and `tests/fail/` |
//! | `native_integration` | what a golden file cannot: the command line, servers, signals, pipes, C code, huge programs |
//! | `std_http_flood` | that a flood of requests to `std.http` takes linear time |
//!
//! ```sh
//! TYPHOON_COMPILER=/path/to/typhoon cargo test -p typhoon-golden --test golden
//! ```
//!
//! This library is empty; Cargo wants every package to have a target that is
//! not a test.
