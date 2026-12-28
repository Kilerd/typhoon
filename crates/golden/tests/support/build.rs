//! Builds and checks programs with the compiler under test, on its command
//! line, as a user does.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use super::compiler::{Compiler, RUNTIME_LIB};
use super::scratch::Scratch;

impl Compiler {
    /// `build <options> <file> -o <output>`. The error is what the compiler
    /// says about a program that it rejects or cannot link.
    pub(super) fn build(&self, file: &Path, output: &Path, options: &[&str]) -> Result<(), String> {
        let mut command = self.command();
        command.arg("build").args(options).arg(file);
        command.arg("-o").arg(output);
        command.env(RUNTIME_LIB, &self.runtime_lib);
        accepted(&mut command)
    }

    /// `check <file>`. The error is what the compiler says about a program that
    /// it rejects.
    pub(super) fn check(&self, file: &Path) -> Result<(), String> {
        accepted(self.command().arg("check").arg(file))
    }

    /// Builds the program `source` as `dir/name`, and returns that path. The
    /// source file is not in `dir`, and gone afterwards.
    pub(super) fn build_source(&self, name: &str, source: &str, dir: &Path) -> PathBuf {
        self.build_source_with(name, source, dir, &[])
    }

    /// [`Self::build_source`] with further `options` for `build`.
    pub(super) fn build_source_with(
        &self,
        name: &str,
        source: &str,
        dir: &Path,
        options: &[&str],
    ) -> PathBuf {
        let sources = Scratch::new("source");
        let file = sources.join(&format!("{name}.ty"));
        std::fs::write(&file, source).expect("write the source file");
        let output = dir.join(name);
        self.build(&file, &output, options)
            .unwrap_or_else(|err| panic!("{name} did not compile:\n{err}"));
        assert!(output.is_file(), "{} was not written", output.display());
        output
    }

    /// What the compiler says about the program `source`, which it rejects.
    pub(super) fn rejected_source(&self, name: &str, source: &str) -> String {
        let sources = Scratch::new("source");
        let file = sources.join(&format!("{name}.ty"));
        std::fs::write(&file, source).expect("write the source file");
        let Err(rendered) = self.check(&file) else {
            panic!("{name} compiled, but it must be rejected");
        };
        rendered
    }
}

/// Runs `command`, one of [`Compiler::command`]. The compiler exits with 0, or
/// with 1 and its reasons on stderr; anything else is a failure of the test.
fn accepted(command: &mut Command) -> Result<(), String> {
    let out = output(command);
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    match out.status.code() {
        Some(0) => Ok(()),
        Some(1) => Err(stderr),
        _ => panic!("{command:?} ended with {}:\n{stderr}", out.status),
    }
}

/// Runs `command` to its end, with nothing on stdin.
pub(super) fn output(command: &mut Command) -> Output {
    command
        .output()
        .unwrap_or_else(|err| panic!("cannot run {command:?}: {err}"))
}

/// The C compiler that the compiler under test links with.
pub(super) fn clang() -> Command {
    let set = std::env::var_os("TYPHOON_CLANG").filter(|value| !value.is_empty());
    Command::new(set.unwrap_or_else(|| "clang".into()))
}
