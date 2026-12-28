//! Runs the golden cases with the compiler under test, through its `build` and
//! `check` commands.

use std::ffi::OsStr;
use std::process::{Command, Output};

use libtest_mimic::Failed;

use super::case::{Case, Kind};
use super::compiler::{Compiler, RUNTIME_LIB};
use super::output::check_output;
use super::scratch::Scratch;
use super::{gc_stress, process};

impl Compiler {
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

/// Counts the errors in rendered diagnostics: the lines that begin with
/// `error:` or `error[`.
pub(super) fn count_errors(rendered: &str) -> usize {
    rendered
        .lines()
        .filter(|line| line.starts_with("error:") || line.starts_with("error["))
        .count()
}
