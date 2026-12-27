//! Checks of how the compiler under test is chosen and run. They run no real
//! compiler: a shell script, `fake_compiler.sh`, stands in for it, and does
//! what the case it is given says.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use libtest_mimic::{Failed, Trial};

use super::case_tests::write_files;
use super::check;
use super::compiler::{
    COMPILER, COMPILER_GC_STRESS, Compiler, REQUIRE_COMPILER, RUNTIME_LIB, count_errors,
    resolve_path,
};
use super::gc_stress::GC_STRESS;
use super::scratch::Scratch;

/// Registers the checks of the compiler under test.
pub(super) fn trials() -> Vec<Trial> {
    vec![
        check("external/error_count", error_count_check),
        check("external/path_resolution", path_resolution_check),
        check("external/gc_stress", gc_stress_check),
        check("external/switches", switches_check),
        check("external/required", from_env_check),
        #[cfg(unix)]
        check("external/run_cases", fake::run_cases_check),
        #[cfg(unix)]
        check("external/directory_case", fake::directory_case_check),
        #[cfg(unix)]
        check("external/fail_cases", fake::fail_cases_check),
        #[cfg(unix)]
        check("external/not_run", fake::not_run_check),
    ]
}

/// The harness hands `TYPHOON_GC_STRESS` on to the compiler as it has it,
/// unless the compiler is not to be stressed.
fn gc_stress_check() -> Result<(), Failed> {
    for (stressed, expected) in [(true, None), (false, Some(None))] {
        let compiler = Compiler {
            path: PathBuf::from("cc"),
            runtime_lib: PathBuf::new(),
            stressed,
        };
        let command = compiler.command();
        // `None`: inherited. `Some(None)`: removed.
        let got = command
            .get_envs()
            .find(|(name, _)| *name == GC_STRESS)
            .map(|(_, value)| value);
        if got != expected {
            return Err(Failed::from(format!(
                "stressed: {stressed}: expected {expected:?}, got {got:?}"
            )));
        }
    }
    Ok(())
}

/// What [`Compiler::from_env`] makes of the environment `vars`, with a path
/// relative to `root`; a runtime library is always set.
fn from_vars(vars: &[(&str, &OsStr)], root: &Path) -> Result<Option<Compiler>, String> {
    let lib = OsStr::new("lib/runtime.a");
    let var = |name: &str| {
        let found = vars.iter().find(|(var, _)| *var == name);
        let default = (name == RUNTIME_LIB).then_some(lib);
        found
            .map(|(_, value)| *value)
            .or(default)
            .map(OsStr::to_os_string)
    };
    Compiler::from_env(var, root)
}

/// An on/off setting takes `0` and `1`, has its default when unset or empty,
/// and refuses anything else, naming what it accepts.
fn switches_check() -> Result<(), Failed> {
    let scratch = Scratch::new("golden-switches");
    write_files(scratch.path(), &[("lib/runtime.a", "")])?;
    let compiler = (COMPILER, OsStr::new("typhoon"));
    for (value, expected) in [
        (None, true),
        (Some(""), true),
        (Some("0"), false),
        (Some("1"), true),
    ] {
        let mut vars = vec![compiler];
        vars.extend(value.map(|value| (COMPILER_GC_STRESS, OsStr::new(value))));
        let found = from_vars(&vars, scratch.path())?;
        if found.as_ref().map(|compiler| compiler.stressed) != Some(expected) {
            return Err(Failed::from(format!("{value:?} gave {found:?}")));
        }
    }
    let mut refused = [
        "2",
        "00",
        " 0",
        "0 ",
        "1 ",
        "off",
        "true",
        "no",
        "16,poison",
    ]
    .map(OsStr::new)
    .to_vec();
    #[cfg(unix)]
    refused.push(std::os::unix::ffi::OsStrExt::from_bytes(b"0\xff"));
    for (name, default) in [(COMPILER_GC_STRESS, 1), (REQUIRE_COMPILER, 0)] {
        for bad in &refused {
            let wanted = format!(
                "{name} must be `0` or `1` (or empty or unset, the same as `{default}`), got {bad:?}"
            );
            let found = from_vars(&[compiler, (name, bad)], scratch.path());
            if found.as_ref().err() != Some(&wanted) {
                return Err(Failed::from(format!("{name}={bad:?} gave {found:?}")));
            }
        }
    }
    Ok(())
}

/// Without a compiler a run is only refused when it requires one; with one,
/// both of its paths are found, or the run is refused as well.
fn from_env_check() -> Result<(), Failed> {
    let scratch = Scratch::new("golden-from-env");
    let root = scratch.path();
    write_files(root, &[("lib/runtime.a", ""), ("bin/typhoon", "")])?;
    let [none, off, on, path, missing] =
        ["", "0", "1", "bin/typhoon", "lib/none.a"].map(OsStr::new);

    let without = [
        (vec![], false),
        (vec![(COMPILER, none)], false),
        (vec![(REQUIRE_COMPILER, none)], false),
        (vec![(REQUIRE_COMPILER, off)], false),
        // Nothing else matters then.
        (vec![(RUNTIME_LIB, missing)], false),
        (vec![(REQUIRE_COMPILER, on)], true),
        (vec![(REQUIRE_COMPILER, on), (COMPILER, none)], true),
    ];
    for (vars, refused) in without {
        let as_wanted = match from_vars(&vars, root) {
            Ok(None) => !refused,
            Ok(Some(_)) => false,
            Err(err) => {
                refused
                    && err.starts_with(
                        "TYPHOON_GOLDEN_REQUIRE_COMPILER=1, but TYPHOON_COMPILER is not set",
                    )
            }
        };
        if !as_wanted {
            return Err(Failed::from(format!(
                "{vars:?}: refused should be {refused}"
            )));
        }
    }

    for required in [none, off, on] {
        let found = from_vars(&[(REQUIRE_COMPILER, required), (COMPILER, path)], root)?;
        let paths = found.map(|compiler| (compiler.path, compiler.runtime_lib));
        let bin = root.join("bin/typhoon").canonicalize()?;
        let lib = root.join("lib/runtime.a").canonicalize()?;
        if paths != Some((bin, lib)) {
            return Err(Failed::from(format!("{required:?} gave {paths:?}")));
        }
    }
    match from_vars(&[(COMPILER, path), (RUNTIME_LIB, missing)], root) {
        Err(err) if err.contains(RUNTIME_LIB) && err.contains("does not exist") => Ok(()),
        other => Err(Failed::from(format!("a missing runtime gave {other:?}"))),
    }
}

/// A relative path with a separator may start at the repository root; a bare
/// name is left for the search path.
fn path_resolution_check() -> Result<(), Failed> {
    let scratch = Scratch::new("golden-path");
    let bin = scratch.join("target/release/typhoon");
    std::fs::create_dir_all(scratch.join("target/release"))?;
    std::fs::write(&bin, b"stub")?;
    let real = bin.canonicalize()?;
    let missing = scratch.join("target/debug/typhoon");
    // This one exists wherever the test runs, and comes before `../..` of the root.
    let here = Path::new("../..");
    for (path, wanted) in [
        (Path::new("target/release/typhoon"), real.as_path()),
        (&bin, &bin),
        (Path::new("target/debug/typhoon"), &missing),
        (Path::new("typhoon"), Path::new("typhoon")),
        (here, &here.canonicalize()?),
    ] {
        let resolved = resolve_path(path.to_path_buf(), scratch.path());
        if resolved != wanted {
            return Err(Failed::from(format!(
                "expected {path:?} to resolve to {wanted:?}, got {resolved:?}"
            )));
        }
    }
    Ok(())
}

/// Only the first line of a diagnostic counts, not the source it shows.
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
errors: not one either
";
    let got = count_errors(sample);
    if got != 2 {
        return Err(Failed::from(format!(
            "expected 2 errors in sample stderr, got {got}"
        )));
    }
    Ok(())
}

/// Whole cases, with the script as the compiler.
#[cfg(unix)]
mod fake {
    use super::super::case::{Case, Kind};
    use super::*;

    fn compiler() -> Compiler {
        let script = "tests/golden/fake_compiler.sh";
        Compiler {
            path: Path::new(env!("CARGO_MANIFEST_DIR")).join(script),
            runtime_lib: PathBuf::from("/runtime.a"),
            stressed: true,
        }
    }

    /// Runs the case `source`; it has to pass, or to fail with `problem` in
    /// the message.
    fn expect(kind: Kind, source: &str, problem: Option<&str>) -> Result<(), Failed> {
        let scratch = Scratch::new("golden-fake");
        let path = scratch.join("fake.ty");
        std::fs::write(&path, source)?;
        let case = Case::new("run/fake".to_string(), path, kind, false, source);
        expect_result(source, compiler().test(&case), problem)
    }

    fn expect_result(
        source: &str,
        result: Result<(), Failed>,
        problem: Option<&str>,
    ) -> Result<(), Failed> {
        let found = result
            .err()
            .map(|err| err.message().unwrap_or_default().to_string());
        let as_wanted = match (&found, problem) {
            (None, None) => true,
            (Some(found), Some(problem)) => found.contains(problem),
            _ => false,
        };
        if as_wanted {
            return Ok(());
        }
        Err(Failed::from(format!(
            "{source}\nexpected the problem {problem:?}, found {found:?}"
        )))
    }

    /// A program is built, gets its arguments, environment and input, and is
    /// held to what it does.
    pub(super) fn run_cases_check() -> Result<(), Failed> {
        let inputs = "\
# arg: a  b
# env: NAME=v  w
# stdin: one
# stdin:  two
# expect: [a  b] [v  w] [/runtime.a] 0
# expect: one
# expect:  two
# stderr-exact: done
# exit: 7
#run printf '[%s] ' \"$@\" \"$NAME\" \"$runtime_lib\"; ls -A | wc -l | tr -d ' '
#run cat; echo done >&2; exit 7
";
        for (source, problem) in [
            (inputs, None),
            (
                "#build echo no such thing >&2; exit 1\n",
                Some("no such thing"),
            ),
            ("#build exit 1\n#run exit 0\n", Some("did not compile")),
            ("# expect: 1\n#run echo 2\n", Some("stdout does not match")),
            ("#run exit 3\n", Some("exited with 3 (expected 0)")),
            ("# exit: 137\n#run kill -9 $$\n", None),
            ("# stderr: x\n#run echo y >&2\n", Some("stderr is missing")),
            ("# exit: x\n#run exit 0\n", Some("is not a number")),
        ] {
            expect(Kind::Run, source, problem)?;
        }
        Ok(())
    }

    /// The program of a directory case runs among copies of its files.
    pub(super) fn directory_case_check() -> Result<(), Failed> {
        let scratch = Scratch::new("golden-fake-dir");
        let source = "\
# stdin-file: data/in.txt
# expect: from stdin
# expect: from the directory
#run cat - data/more.txt; echo changed > data/more.txt
";
        write_files(
            scratch.path(),
            &[
                ("main.ty", source),
                ("data/in.txt", "from stdin\n"),
                ("data/more.txt", "from the directory\n"),
            ],
        )?;
        let path = scratch.join("main.ty");
        let case = Case::new("run/dir".to_string(), path, Kind::Run, true, source);
        // Twice, as the first run must leave the files of the case alone.
        for _ in 0..2 {
            expect_result(source, compiler().test(&case), None)?;
        }
        Ok(())
    }

    /// A program is rejected with exit code 1 and with the errors it says.
    pub(super) fn fail_cases_check() -> Result<(), Failed> {
        let two = "#check echo 'error: one' >&2; echo 'error[E2]: two' >&2; exit 1\n";
        for (directives, check, problem) in [
            ("# error: one\n# error: two\n# errors: 2\n", two, None),
            ("# error: two\n", two, None),
            (
                "# error: one\n# errors: 1\n",
                two,
                Some("expected 1 errors, got 2"),
            ),
            (
                "# error: one\n# error: three\n",
                two,
                Some("missing [\"three\"]"),
            ),
            (
                "# error: x\n",
                "#check exit 0\n",
                Some("compiled successfully"),
            ),
            (
                "# error: x\n",
                "#check echo 'error: x' >&2; exit 2\n",
                Some("expected exit code 1"),
            ),
            (
                "# error: x\n",
                "#check echo 'error: x' >&2; kill -9 $$\n",
                Some("expected exit code 1"),
            ),
            // Diagnostics go to stderr.
            (
                "# error: x\n",
                "#check echo 'error: x'; exit 1\n",
                Some("diagnostics are missing"),
            ),
            ("# errors: x\n", two, Some("is not a number")),
        ] {
            expect(Kind::Fail, &format!("{directives}{check}"), problem)?;
        }
        Ok(())
    }

    /// A compiler that cannot be run fails every case.
    pub(super) fn not_run_check() -> Result<(), Failed> {
        let compiler = Compiler {
            path: PathBuf::from("/nonexistent/typhoon"),
            ..compiler()
        };
        for kind in [Kind::Run, Kind::Fail] {
            let path = PathBuf::from("/nonexistent/a.ty");
            let case = Case::new("run/a".to_string(), path, kind, false, "");
            let problem = Some("failed to run `/nonexistent/typhoon`");
            expect_result("no compiler", compiler.test(&case), problem)?;
        }
        Ok(())
    }
}
