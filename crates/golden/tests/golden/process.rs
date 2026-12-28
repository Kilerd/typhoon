//! Runs a compiled program: only with the environment it is given, with its
//! input piped in and its output captured.

use std::io::{self, Write};
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};

use libtest_mimic::Trial;

/// What a program did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Output {
    /// The exit code, or `128 + signal` for a program that a signal ended, as
    /// a POSIX shell reports it.
    pub(super) status: i32,
    pub(super) stdout: Vec<u8>,
    pub(super) stderr: Vec<u8>,
}

/// Runs `program` in the directory `cwd` with the arguments `args`, exactly the
/// environment `env` (RFC-0010 §4.15 #2) and the standard input `stdin`.
///
/// The input is written by a thread of its own (RFC-0006 §4.12 #3), so that a
/// large one cannot deadlock with the output.
///
/// # Errors
///
/// When the program cannot be started or waited for, when that thread cannot
/// be started (the program is then killed), or when writing the input fails for
/// any reason but the program closing it early.
pub(super) fn run(
    program: &Path,
    args: &[String],
    env: &[(String, String)],
    cwd: &Path,
    stdin: &[u8],
) -> io::Result<Output> {
    let mut child = Command::new(program)
        .args(args)
        .env_clear()
        .envs(env.iter().map(|(name, value)| (name, value)))
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let input = child.stdin.take();
    let output = std::thread::scope(|scope| {
        let feeder = std::thread::Builder::new()
            .name("golden stdin".to_owned())
            .spawn_scoped(scope, move || feed(input, stdin));
        let feeder = match feeder {
            Ok(feeder) => feeder,
            Err(err) => {
                // The failed spawn dropped the closure and closed the pipe.
                // Reap the program; the spawn error is the one to report.
                let _ = child.kill();
                let _ = child.wait();
                return Err(err);
            }
        };
        let output = child.wait_with_output();
        let fed = feeder
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("the stdin thread panicked")));
        fed.and(output)
    })?;
    Ok(Output {
        status: exit_code(output.status),
        stdout: output.stdout,
        stderr: output.stderr,
    })
}

/// Writes all of `bytes` to a program's standard input, then closes it.
///
/// A program may exit without reading all of its input, so a broken pipe is
/// not an error of the run; any other write error is, since the program would
/// otherwise have run on part of its input as if it were all of it.
fn feed(input: Option<impl Write>, bytes: &[u8]) -> io::Result<()> {
    let Some(mut input) = input else {
        return Ok(());
    };
    match input.write_all(bytes) {
        Err(err) if err.kind() != io::ErrorKind::BrokenPipe => Err(err),
        _ => Ok(()),
    }
}

/// The exit code of `status`, as [`Output::status`] describes it.
fn exit_code(status: ExitStatus) -> i32 {
    #[cfg(unix)]
    if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
        return 128 + signal;
    }
    status.code().unwrap_or(-1)
}

/// Registers the checks of this module, which take a Unix system as they run
/// its shell.
#[cfg(not(unix))]
pub(super) fn trials() -> Vec<Trial> {
    Vec::new()
}

/// Registers the checks of this module.
#[cfg(unix)]
pub(super) fn trials() -> Vec<Trial> {
    use super::check;

    vec![
        check("process/environment", checks::environment),
        check("process/arguments", checks::arguments_and_directory),
        check("process/input", checks::input),
        check("process/input_errors", checks::input_errors),
        check("process/status", checks::status),
    ]
}

#[cfg(unix)]
mod checks {
    use libtest_mimic::Failed;

    use super::super::scratch::Scratch;
    use super::*;

    /// Runs `sh -c <script> <args>` in `cwd`.
    fn shell(script: &str, args: &[&str], cwd: &Path, stdin: &[u8]) -> io::Result<Output> {
        let args: Vec<String> = ["-c", script]
            .iter()
            .chain(args)
            .map(ToString::to_string)
            .collect();
        run(Path::new("/bin/sh"), &args, &[], cwd, stdin)
    }

    fn expect(what: &str, got: Output, status: i32, stdout: &[u8]) -> Result<(), Failed> {
        if got.status == status && got.stdout == stdout {
            return Ok(());
        }
        Err(Failed::from(format!(
            "{what}: expected status {status} and stdout \"{}\", got {} and \"{}\"",
            stdout.escape_ascii(),
            got.status,
            got.stdout.escape_ascii()
        )))
    }

    /// A program gets its own variables, in full, and none of the harness's.
    pub(super) fn environment() -> Result<(), Failed> {
        if std::env::vars_os().next().is_none() {
            return Err(Failed::from("the harness has no variable to keep back"));
        }
        let env = [("A", "1"), ("EMPTY", ""), ("B", "x=y  z")]
            .map(|(name, value)| (name.to_string(), value.to_string()));
        for vars in [&env[..], &[]] {
            let got = run(Path::new("/usr/bin/env"), &[], vars, Path::new("/"), b"")?;
            let mut lines: Vec<&[u8]> = got.stdout.split_inclusive(|b| *b == b'\n').collect();
            lines.sort();
            let mut wanted: Vec<String> = vars.iter().map(|(n, v)| format!("{n}={v}\n")).collect();
            wanted.sort();
            let sorted = Output {
                stdout: lines.concat(),
                ..got
            };
            expect("env", sorted, 0, wanted.concat().as_bytes())?;
        }
        Ok(())
    }

    /// Arguments arrive as they are, and the program runs where it should.
    pub(super) fn arguments_and_directory() -> Result<(), Failed> {
        let scratch = Scratch::new("process");
        let args = ["", " a  b ", "-x", "é\n$HOME"];
        let got = shell("printf '[%s]' \"$0\" \"$@\"", &args, scratch.path(), b"")?;
        expect("arguments", got, 0, "[][ a  b ][-x][é\n$HOME]".as_bytes())?;

        let real = scratch.path().canonicalize()?;
        let got = shell("pwd -P", &[], scratch.path(), b"")?;
        expect(
            "directory",
            got,
            0,
            format!("{}\n", real.display()).as_bytes(),
        )
    }

    /// More input than a pipe holds arrives in full while the output comes
    /// back, and a program need not read any of it.
    pub(super) fn input() -> Result<(), Failed> {
        let long: Vec<u8> = (0..1_000_000u32).map(|n| (n % 251) as u8).collect();
        let cwd = Path::new("/");
        expect("cat", shell("exec cat", &[], cwd, &long)?, 0, &long)?;
        expect("unread", shell("exit 0", &[], cwd, &long)?, 0, b"")?;
        expect("empty", shell("exec cat", &[], cwd, b"")?, 0, b"")
    }

    /// Only a broken pipe is no error of the run.
    pub(super) fn input_errors() -> Result<(), Failed> {
        struct Broken(io::ErrorKind);
        impl Write for Broken {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(self.0.into())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        feed(Some(Broken(io::ErrorKind::BrokenPipe)), b"x")?;
        match feed(Some(Broken(io::ErrorKind::StorageFull)), b"x") {
            Err(err) if err.kind() == io::ErrorKind::StorageFull => Ok(()),
            other => Err(Failed::from(format!("a failed write gave {other:?}"))),
        }
    }

    /// Exit codes stay as they are; a signal becomes `128 + signal`.
    pub(super) fn status() -> Result<(), Failed> {
        for (script, status) in [
            ("exit 0", 0),
            ("exit 101", 101),
            ("exit 255", 255),
            ("kill -KILL $$", 128 + libc::SIGKILL),
            ("kill -SEGV $$", 128 + libc::SIGSEGV),
        ] {
            expect(
                script,
                shell(script, &[], Path::new("/"), b"")?,
                status,
                b"",
            )?;
        }
        let got = shell("echo out; echo err >&2", &[], Path::new("/"), b"")?;
        if got.stderr != b"err\n" {
            return Err(Failed::from(format!("stderr mixed up: {got:?}")));
        }
        expect("streams", got, 0, b"out\n")?;
        match run(
            Path::new("/nonexistent/program"),
            &[],
            &[],
            Path::new("/"),
            b"",
        ) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            other => Err(Failed::from(format!("a missing program gave {other:?}"))),
        }
    }
}
