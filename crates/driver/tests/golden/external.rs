//! External compiler mode (`TYPHOON_COMPILER`) for the golden test harness.
//!
//! When `TYPHOON_COMPILER` is set, native `tests/run`, `examples`, and
//! `tests/fail` cases invoke that executable (`build` / `check`) instead of
//! calling the in-process Rust driver library.

use std::path::{Path, PathBuf};
use std::process::Command;

use libtest_mimic::{Failed, Trial};

use super::common;
use super::{Case, check_output, gc_stress};
use typhoon_driver::{RunEnv, run_binary_with_env};

/// Returns the configured external compiler path when `TYPHOON_COMPILER` is
/// set and non-empty. Relative paths with separators (such as
/// `target/release/typhoon`) are resolved against the repository root when not
/// present in the test process's working directory (`crates/driver`).
pub(super) fn external_compiler() -> Option<PathBuf> {
    std::env::var_os("TYPHOON_COMPILER")
        .filter(|value| !value.is_empty())
        .map(|raw| resolve_compiler_path(PathBuf::from(raw), common::repo_root()))
}

/// Resolves a relative compiler path containing a path separator against
/// `repo_root` when it is not found relative to the current directory.
fn resolve_compiler_path(path: PathBuf, repo_root: &Path) -> PathBuf {
    if path.is_absolute() || path.components().count() <= 1 {
        return path;
    }
    if path.exists() {
        return path.canonicalize().unwrap_or(path);
    }
    let from_root = repo_root.join(&path);
    if from_root.exists() {
        return from_root.canonicalize().unwrap_or(from_root);
    }
    from_root
}

/// Builds a command for `compiler`, preserving `TYPHOON_GC_STRESS` when set in
/// the harness environment so GC-pressure runs stress external compilers too.
fn compiler_command(compiler: &Path) -> Command {
    let mut cmd = Command::new(compiler);
    if let Some(stress) = std::env::var_os("TYPHOON_GC_STRESS") {
        cmd.env("TYPHOON_GC_STRESS", stress);
    }
    cmd
}

/// Builds `case` with `compiler` (`build <entry> -o <bin>`), runs the
/// resulting binary, and checks all golden expectations.
pub(super) fn run_case_external(case: &Case, compiler: &Path) -> Result<(), Failed> {
    let scratch = common::Scratch::new("golden-ext");
    let bin_dir = scratch.join("bin");
    std::fs::create_dir_all(&bin_dir)?;
    let stem = case
        .path
        .file_stem()
        .map_or_else(|| "out".to_string(), |s| s.to_string_lossy().into_owned());
    let bin_path = bin_dir.join(stem);

    let runtime_lib = common::ensure_runtime_lib();
    let built = compiler_command(compiler)
        .arg("build")
        .arg(&case.path)
        .arg("-o")
        .arg(&bin_path)
        .env("TYPHOON_RUNTIME_LIB", runtime_lib)
        .output()
        .map_err(|err| {
            Failed::from(format!(
                "{}: failed to run `{}`: {err}",
                case.name,
                compiler.display()
            ))
        })?;
    if !built.status.success() {
        return Err(Failed::from(format!(
            "{} did not compile with `{}` (status {}):\nstdout:\n{}\nstderr:\n{}",
            case.name,
            compiler.display(),
            built.status,
            String::from_utf8_lossy(&built.stdout),
            String::from_utf8_lossy(&built.stderr),
        )));
    }

    let cwd = case.working_dir(&scratch)?;
    let stdin = case.stdin()?;
    let output = run_binary_with_env(
        &bin_path,
        &case.directives.args,
        &stdin,
        Some(&cwd),
        RunEnv::Clear(&gc_stress::native_env(&case.directives.env)?),
    )?;
    check_output(
        &case.name,
        &case.directives,
        output.status,
        &output.stdout,
        &output.stderr,
    )
}

/// Checks `case` with `compiler` (`check <entry>`), requiring exit code 1,
/// matching `# error:` substrings, and verifying `# errors: N`.
pub(super) fn fail_case_external(case: &Case, compiler: &Path) -> Result<(), Failed> {
    let out = compiler_command(compiler)
        .arg("check")
        .arg(&case.path)
        .output()
        .map_err(|err| {
            Failed::from(format!(
                "{}: failed to run `{}`: {err}",
                case.name,
                compiler.display()
            ))
        })?;
    if out.status.success() {
        return Err(Failed::from(format!(
            "{} compiled successfully with `{}`, but it must be rejected",
            case.name,
            compiler.display()
        )));
    }
    if out.status.code() != Some(1) {
        return Err(Failed::from(format!(
            "{}: expected exit code 1 from `{}`, got {:?}\nstderr:\n{}",
            case.name,
            compiler.display(),
            out.status.code(),
            String::from_utf8_lossy(&out.stderr),
        )));
    }

    let rendered = String::from_utf8_lossy(&out.stderr);
    let missing: Vec<&String> = case
        .directives
        .errors
        .iter()
        .filter(|expected| !rendered.contains(expected.as_str()))
        .collect();
    if !missing.is_empty() {
        return Err(Failed::from(format!(
            "{}: diagnostics are missing {:?}\nrendered diagnostics:\n{rendered}",
            case.name, missing
        )));
    }
    let count = count_stderr_errors(&rendered);
    match case.directives.error_count {
        Some(want) if want != count => Err(Failed::from(format!(
            "{}: expected {want} errors, got {count}\nrendered diagnostics:\n{rendered}",
            case.name
        ))),
        _ => Ok(()),
    }
}

/// Counts top-level error diagnostics in plain rendered stderr by matching
/// `error:` and `error[...]` line prefixes.
fn count_stderr_errors(rendered: &str) -> usize {
    rendered
        .lines()
        .filter(|line| line.starts_with("error:") || line.starts_with("error["))
        .count()
}

/// Registers meta-tests for external compiler mode helpers.
pub(super) fn trials() -> Vec<Trial> {
    vec![
        Trial::test("harness/external/error_count", error_count_check).with_kind("golden"),
        Trial::test("harness/external/path_resolution", path_resolution_check).with_kind("golden"),
    ]
}

fn path_resolution_check() -> Result<(), Failed> {
    let scratch = common::Scratch::new("golden-ext-path");
    let bin = scratch.join("target/release/typhoon");
    std::fs::create_dir_all(bin.parent().unwrap())?;
    std::fs::write(&bin, b"stub")?;

    let resolved = resolve_compiler_path(PathBuf::from("target/release/typhoon"), scratch.path());
    let want = bin.canonicalize()?;
    if resolved != want {
        return Err(Failed::from(format!(
            "expected relative compiler path to resolve to {}, got {}",
            want.display(),
            resolved.display()
        )));
    }
    let bare = resolve_compiler_path(PathBuf::from("typhoon"), scratch.path());
    if bare != Path::new("typhoon") {
        return Err(Failed::from(format!(
            "expected bare command name to stay unchanged, got {}",
            bare.display()
        )));
    }
    Ok(())
}

fn error_count_check() -> Result<(), Failed> {
    let sample = "\
error: first problem
 --> main.ty:1:1
  |
1 | error: not a diagnostic header
  | ^^^^^^
  = note: error: also not a diagnostic header
  = help: fix it

error[E001]: second problem
 --> main.ty:2:1
  |
2 | bad
  | ^^^
warning: ignored warning
";
    let got = count_stderr_errors(sample);
    if got != 2 {
        return Err(Failed::from(format!(
            "expected 2 errors in sample stderr, got {got}"
        )));
    }
    Ok(())
}
