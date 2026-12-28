//! The compiler under test: the executable that `TYPHOON_COMPILER` names,
//! driven through its `build` and `check` commands.
//!
//! A compiler written in Typhoon reads `TYPHOON_GC_STRESS` itself, so a GC
//! pressure run slows it down along with the programs it builds. Set
//! `TYPHOON_COMPILER_GC_STRESS=0` to keep the pressure on those programs only.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use libtest_mimic::Failed;

use super::case::{Case, Kind};
use super::gc_stress::{self, GC_STRESS};
use super::output::check_output;
use super::scratch::Scratch;
use super::{process, runtime_lib};

pub(super) const COMPILER: &str = "TYPHOON_COMPILER";

/// The runtime archive to link; this suite builds one when it is not set.
pub(super) const RUNTIME_LIB: &str = "TYPHOON_RUNTIME_LIB";

/// Whether a run without [`COMPILER`] is an error rather than a run of the
/// `harness/` checks alone.
pub(super) const REQUIRE_COMPILER: &str = "TYPHOON_GOLDEN_REQUIRE_COMPILER";

/// Whether [`GC_STRESS`] reaches the compiler too: `0` keeps it away.
pub(super) const COMPILER_GC_STRESS: &str = "TYPHOON_COMPILER_GC_STRESS";

/// The compiler under test and how it is run.
#[derive(Debug)]
pub(super) struct Compiler {
    pub(super) path: PathBuf,
    /// What the programs it builds are linked with.
    pub(super) runtime_lib: PathBuf,
    /// Whether it runs under the harness's own [`GC_STRESS`].
    pub(super) stressed: bool,
}

impl Compiler {
    /// The compiler that the environment names, or `None` when it names none.
    ///
    /// `var` reads an environment variable; relative paths may start at `root`,
    /// the repository root.
    ///
    /// # Errors
    ///
    /// When a setting has a value it cannot have, when [`REQUIRE_COMPILER`]
    /// asks for a compiler and there is none, or without a runtime library.
    pub(super) fn from_env(
        var: impl Fn(&str) -> Option<OsString>,
        root: &Path,
    ) -> Result<Option<Compiler>, String> {
        let set = |name| var(name).filter(|value| !value.is_empty());
        let required = switch(REQUIRE_COMPILER, set(REQUIRE_COMPILER).as_deref(), false)?;
        let Some(path) = set(COMPILER) else {
            if required {
                return Err(format!(
                    "{REQUIRE_COMPILER}=1, but {COMPILER} is not set: without a compiler no \
                     golden case would run"
                ));
            }
            return Ok(None);
        };
        Ok(Some(Compiler {
            path: resolve_path(PathBuf::from(path), root),
            stressed: switch(COMPILER_GC_STRESS, set(COMPILER_GC_STRESS).as_deref(), true)?,
            // Once, before any test thread needs it.
            runtime_lib: match set(RUNTIME_LIB) {
                Some(path) => runtime_lib::named(PathBuf::from(path), root)?,
                None => runtime_lib::build(root)?,
            },
        }))
    }

    /// Runs `case` as its kind asks for.
    pub(super) fn test(&self, case: &Case) -> Result<(), Failed> {
        if !case.directives.malformed.is_empty() {
            return Err(Failed::from(format!(
                "{}: {}",
                case.name,
                case.directives.malformed.join("\n")
            )));
        }
        match case.kind {
            Kind::Run => self.build_and_run(case),
            Kind::Fail => self.reject(case),
        }
    }

    /// Builds `case` (`build <entry> -o <bin>`), runs the resulting binary, and
    /// checks all it expects of the run.
    fn build_and_run(&self, case: &Case) -> Result<(), Failed> {
        let scratch = Scratch::new("golden");
        let bin_dir = scratch.join("bin");
        std::fs::create_dir_all(&bin_dir)?;
        let binary = bin_dir.join(case.path.file_stem().unwrap_or(OsStr::new("out")));

        let mut build = self.command();
        build.arg("build").arg(&case.path).arg("-o").arg(&binary);
        build.env(RUNTIME_LIB, &self.runtime_lib);
        let built = self.output(build, case)?;
        if !built.status.success() {
            return Err(Failed::from(format!(
                "{} did not compile with `{}` ({}):\nstdout:\n{}\nstderr:\n{}",
                case.name,
                self.path.display(),
                built.status,
                String::from_utf8_lossy(&built.stdout),
                String::from_utf8_lossy(&built.stderr),
            )));
        }

        let env = gc_stress::program_env(&case.directives.env)?;
        let cwd = case.working_dir(&scratch)?;
        let output = process::run(&binary, &case.directives.args, &env, &cwd, &case.stdin()?)
            .map_err(|err| {
                Failed::from(format!("{}: failed to run the program: {err}", case.name))
            })?;
        check_output(&case.name, &case.directives, &output)
    }

    /// Checks `case` (`check <entry>`): that has to exit with 1 and to report
    /// every `# error:` substring and as many errors as `# errors:` says.
    fn reject(&self, case: &Case) -> Result<(), Failed> {
        let name = &case.name;
        let mut check = self.command();
        check.arg("check").arg(&case.path);
        let checked = self.output(check, case)?;
        if checked.status.success() {
            return Err(Failed::from(format!(
                "{name} compiled successfully with `{}`, but it must be rejected",
                self.path.display()
            )));
        }
        let rendered = String::from_utf8_lossy(&checked.stderr);
        if checked.status.code() != Some(1) {
            return Err(Failed::from(format!(
                "{name}: expected exit code 1 from `{}`, got {}\nstderr:\n{rendered}",
                self.path.display(),
                checked.status,
            )));
        }

        let directives = &case.directives;
        let mut missing = directives.errors.clone();
        missing.retain(|expected| !rendered.contains(expected.as_str()));
        if !missing.is_empty() {
            return Err(Failed::from(format!(
                "{name}: diagnostics are missing {missing:?}\nrendered diagnostics:\n{rendered}"
            )));
        }
        let count = count_errors(&rendered);
        match directives.error_count {
            Some(want) if want != count => Err(Failed::from(format!(
                "{name}: expected {want} errors, got {count}\nrendered diagnostics:\n{rendered}"
            ))),
            _ => Ok(()),
        }
    }

    /// A command that runs the compiler. It inherits the environment of the
    /// harness, but for [`GC_STRESS`] when the compiler is not to be stressed.
    pub(super) fn command(&self) -> Command {
        let mut command = Command::new(&self.path);
        if !self.stressed {
            command.env_remove(GC_STRESS);
        }
        command
    }

    /// Runs `command`, one of [`Self::command`], for `case`.
    fn output(&self, mut command: Command, case: &Case) -> Result<Output, Failed> {
        command.output().map_err(|err| {
            Failed::from(format!(
                "{}: failed to run `{}`: {err}",
                case.name,
                self.path.display()
            ))
        })
    }
}

/// Reads the on/off setting `name`: `1` is on, `0` is off, and it is `default`
/// when unset or empty. Anything else is refused, as a typo would otherwise
/// leave on what it was meant to turn off, or the other way around.
fn switch(name: &str, value: Option<&OsStr>, default: bool) -> Result<bool, String> {
    match value.map(OsStr::to_str) {
        None => Ok(default),
        Some(Some("1")) => Ok(true),
        Some(Some("0")) => Ok(false),
        Some(_) => Err(format!(
            "{name} must be `0` or `1` (or empty or unset, the same as `{}`), got {:?}",
            u8::from(default),
            value.unwrap_or_default()
        )),
    }
}

/// Resolves a path that comes from outside: tests run in the directory of their
/// package, so a relative path with a separator, such as
/// `target/release/typhoon`, may start at the repository root `root` as well.
pub(super) fn resolve_path(path: PathBuf, root: &Path) -> PathBuf {
    if path.is_absolute() || path.components().count() <= 1 {
        return path;
    }
    let path = if path.exists() { path } else { root.join(path) };
    path.canonicalize().unwrap_or(path)
}

/// Counts the errors in rendered diagnostics: the lines that begin with
/// `error:` or `error[`.
pub(super) fn count_errors(rendered: &str) -> usize {
    rendered
        .lines()
        .filter(|line| line.starts_with("error:") || line.starts_with("error["))
        .count()
}
