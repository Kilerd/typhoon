//! External compiler mode (`TYPHOON_COMPILER`) for the golden test harness.
//!
//! When `TYPHOON_COMPILER` is set, native `tests/run`, `examples`, and
//! `tests/fail` cases invoke that executable (`build` / `check`) instead of
//! calling the in-process Rust driver library.
//!
//! A compiler written in Typhoon reads `TYPHOON_GC_STRESS` itself, so a GC
//! pressure run slows it down along with the programs it builds. Set
//! `TYPHOON_COMPILER_GC_STRESS=0` to keep the pressure on those programs only.

use std::ffi::{OsStr, OsString};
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

/// The GC pressure mode switch of the native runtime (DESIGN §5.1.1).
const GC_STRESS: &str = "TYPHOON_GC_STRESS";

/// Whether [`GC_STRESS`] reaches the external compiler too: `0` keeps it away.
const COMPILER_GC_STRESS: &str = "TYPHOON_COMPILER_GC_STRESS";

/// Builds a command for `compiler`, preserving `TYPHOON_GC_STRESS` when set in
/// the harness environment so GC-pressure runs stress external compilers too,
/// unless `TYPHOON_COMPILER_GC_STRESS=0` asks for an unstressed compiler.
fn compiler_command(compiler: &Path) -> Command {
    command_with_stress(
        compiler,
        std::env::var_os(GC_STRESS),
        std::env::var_os(COMPILER_GC_STRESS).as_deref(),
    )
}

/// [`compiler_command`] with the harness's [`GC_STRESS`] given as `stress` and
/// its [`COMPILER_GC_STRESS`] as `switch`.
fn command_with_stress(
    compiler: &Path,
    stress: Option<OsString>,
    switch: Option<&OsStr>,
) -> Command {
    let mut cmd = Command::new(compiler);
    if !stresses_compiler(switch).unwrap_or_else(|err| panic!("{err}")) {
        // The child would inherit the variable if it were only left unset here.
        cmd.env_remove(GC_STRESS);
    } else if let Some(stress) = stress {
        cmd.env(GC_STRESS, stress);
    }
    cmd
}

/// Reads [`COMPILER_GC_STRESS`]: unset, empty and `1` pass the pressure mode
/// on, `0` does not, and anything else is refused, as a typo would otherwise
/// run the compiler in the mode it was meant to turn off.
fn stresses_compiler(switch: Option<&OsStr>) -> Result<bool, String> {
    let Some(value) = switch else {
        return Ok(true);
    };
    match value.to_str() {
        Some("" | "1") => Ok(true),
        Some("0") => Ok(false),
        _ => Err(format!(
            "{COMPILER_GC_STRESS} must be `0` or `1` (or empty or unset, the same as `1`), \
             got {value:?}"
        )),
    }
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
        Trial::test("harness/external/gc_stress", compiler_gc_stress_check).with_kind("golden"),
    ]
}

/// What [`COMPILER_GC_STRESS`] does to the compiler's environment: `0` removes
/// [`GC_STRESS`], the other accepted values leave it as the harness has it, and
/// an unknown value is refused with the ones that are accepted.
fn compiler_gc_stress_check() -> Result<(), Failed> {
    let stress = || Some(OsString::from("16,poison"));
    let keep = Some(Some(OsString::from("16,poison")));
    let checks = [
        (None, stress(), keep.clone()),
        (Some(""), stress(), keep.clone()),
        (Some("1"), stress(), keep),
        (Some("0"), stress(), Some(None)),
        (Some("0"), None, Some(None)),
        (None, None, None),
        (Some("1"), None, None),
    ];
    for (switch, harness, expected) in checks {
        let cmd = command_with_stress(Path::new("cc"), harness.clone(), switch.map(OsStr::new));
        let got = cmd
            .get_envs()
            .find(|(name, _)| *name == GC_STRESS)
            .map(|(_, value)| value.map(OsStr::to_os_string));
        if got != expected {
            return Err(Failed::from(format!(
                "switch {switch:?} with harness {harness:?}: expected {expected:?}, got {got:?}"
            )));
        }
    }
    let mut refused = ["2", "00", " 0", "0 ", "off", "false", "no", "16,poison"]
        .map(OsStr::new)
        .to_vec();
    #[cfg(unix)]
    refused.push(std::os::unix::ffi::OsStrExt::from_bytes(b"0\xff"));
    for bad in refused {
        let ending = format!("got {bad:?}");
        match stresses_compiler(Some(bad)) {
            Err(err) if err.contains("must be `0` or `1`") && err.ends_with(&ending) => {}
            other => {
                return Err(Failed::from(format!(
                    "expected {bad:?} to be refused with the accepted values, got {other:?}"
                )));
            }
        }
    }
    Ok(())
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
