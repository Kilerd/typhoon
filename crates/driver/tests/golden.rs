//! The Typhoon golden test harness (DESIGN section 7.1).
//!
//! Every `.ty` file under `tests/run/`, `tests/fail/` and `examples/` becomes
//! its own named test case, so `cargo test` reports `run/while_sum`,
//! `examples/fib`, `fail/undefined_name`, … individually.
//!
//! A subdirectory holding a `main.ty` is one case too, named after the
//! directory (`run/geometry`): a program of several modules, compiled from
//! `main.ty` as its entry file, whose other `.ty` files are its modules
//! (RFC-0005 §4.7 #2). Its directives live in `main.ty` alone, and its
//! `# error:` lines match diagnostics from any of its files.
//!
//! # File directives
//!
//! Directives are whole-line comments anywhere in the file:
//!
//! | directive | meaning |
//! |---|---|
//! | `# expect: <line>` | one expected line of stdout, in order |
//! | `# error: <substring>` | a substring the rendered diagnostics must contain |
//! | `# errors: <n>` | exactly how many errors a `tests/fail/` file reports |
//! | `# milestone: M0` | the milestone this file starts being enforced at |
//! | `# exit: <code>` | the expected exit status, `0` when absent |
//! | `# stderr: <substring>` | a substring the program's stderr must contain |
//! | `# wasm: skip <reason>` | do not run this file on the wasm backend |
//!
//! `tests/run/` and `examples/` files must compile, run with the expected exit
//! code (`0` unless `# exit:` says otherwise) and produce exactly the
//! `# expect:` lines. `# exit:` and `# stderr:` are what makes a runtime panic
//! testable: a panicking program exits 101 and prints `panic: ...` on stderr.
//! `tests/fail/` files must fail to compile with diagnostics containing every
//! `# error:` substring.
//!
//! # Two backends
//!
//! Every `tests/run/` and `examples/` case runs **twice**: once as a native
//! binary (`run/<name>`) and once as a wasm module under `wasmtime`
//! (`wasm/run/<name>`), against the same `# expect:` lines, the same `# exit:`
//! and the same `# stderr:` substrings. That is the point of having a second
//! backend in the same repository: any place where the two disagree is a bug in
//! one of them, and the suite says which file it is (DESIGN §6.2.1).
//!
//! `# wasm: skip <reason>` opts a file out of the wasm pass. The only honest
//! reason today is that v1 of the wasm backend has no collector, so a program
//! written to stress the GC runs out of memory instead. `tests/fail/` needs no
//! wasm pass at all: both backends share the whole frontend, so a program that
//! fails to compile fails identically.
//!
//! # Milestones
//!
//! Files above [`CURRENT_MILESTONE`] are reported as *ignored* rather than
//! failed, so the suite can carry the test cases for future milestones from
//! day one. Set `TYPHOON_MILESTONE=M1` to raise the bar without editing this
//! file.

mod common;
#[path = "golden/layout.rs"]
mod layout;
#[path = "golden/milestone_tests.rs"]
mod milestone_tests;

use std::path::{Path, PathBuf};

use libtest_mimic::{Arguments, Failed, Trial};
use typhoon_driver::{
    BuildOptions, DriverError, compile_path, compile_path_to_ir, compile_path_to_wasm,
    compile_source, compile_to_ir, run_binary,
};

use common::wasm::{compile_and_run, is_available as wasm_is_available, run_wasm};
use common::{Scratch, repo_root, unified_diff};

/// The milestone whose test cases are currently enforced (DESIGN section 8).
///
/// Raise this as milestones land; anything above it is reported as ignored.
const CURRENT_MILESTONE: &str = "M3";

/// Ordered milestones matching `docs/DESIGN.md` section 8.
///
/// Each entry's index is its rank: a case whose milestone ranks above the
/// enforced milestone is reported as ignored.
const MILESTONES: &[&str] = &[
    "M0", "M1", "M2", "W1", "M3", "M4", "H1", "H2", "H3", "B1", "B2", "B3", "B4", "B5", "M5", "M6",
];

/// What a `.ty` file asserts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Must compile, run and print the `# expect:` lines.
    Run,
    /// Must fail to compile with diagnostics matching the `# error:` lines.
    Fail,
}

/// One collected `.ty` file, or directory of modules.
#[derive(Debug, Clone)]
struct Case {
    name: String,
    /// The file, or the `main.ty` of a directory case.
    path: PathBuf,
    kind: Kind,
    directives: Directives,
    /// Whether this is a directory case, compiled from its entry file with
    /// the modules around it.
    dir: bool,
}

/// Everything a `.ty` file declares about itself.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Directives {
    /// The milestone rank this case starts being enforced at, `None` when the
    /// file forgot to declare one.
    milestone: Option<usize>,
    /// The expected lines of stdout, in order.
    expect: Vec<String>,
    /// Substrings every rendered diagnostic set must contain.
    errors: Vec<String>,
    /// How many errors the file must report, when it pins the number — so
    /// that a cascade of follow-up errors cannot creep back in.
    error_count: Option<usize>,
    /// The expected exit status; `None` means `0`.
    exit: Option<i32>,
    /// Substrings the program's stderr must contain.
    stderr: Vec<String>,
    /// Why this file cannot run on the wasm backend, when it cannot.
    wasm_skip: Option<String>,
    /// A malformed `# wasm:` line, reported by the manifest meta-test.
    wasm_bad: Option<String>,
}

impl Directives {
    /// The milestone rank the case is enforced at; a file without the directive
    /// is treated as M0 and flagged by the manifest meta-test.
    fn milestone(&self) -> usize {
        self.milestone.unwrap_or(0)
    }

    /// The exit status the program must have.
    fn exit(&self) -> i32 {
        self.exit.unwrap_or(0)
    }
}

/// Returns the rank of `text` in [`MILESTONES`].
///
/// Unknown names return an error listing every valid milestone rather than
/// silently falling back to M0.
fn milestone_rank(text: &str) -> Result<usize, String> {
    let trimmed = text.trim();
    MILESTONES
        .iter()
        .position(|&name| name == trimmed)
        .ok_or_else(|| {
            format!(
                "unknown milestone `{trimmed}`; valid milestones are: {}",
                MILESTONES.join(", ")
            )
        })
}

/// Resolves the enforced milestone rank from an optional `TYPHOON_MILESTONE`
/// override value, falling back to [`CURRENT_MILESTONE`] when unset or empty.
fn resolve_milestone(override_var: Option<&str>) -> Result<usize, String> {
    match override_var.filter(|v| !v.is_empty()) {
        Some(value) => milestone_rank(value).map_err(|err| format!("TYPHOON_MILESTONE: {err}")),
        None => milestone_rank(CURRENT_MILESTONE),
    }
}

/// The milestone the suite enforces, honouring the `TYPHOON_MILESTONE` override.
fn current_milestone() -> usize {
    let env_val = std::env::var("TYPHOON_MILESTONE").ok();
    resolve_milestone(env_val.as_deref()).unwrap_or_else(|err| panic!("{err}"))
}

/// Extracts the value of a whole-line `# <key>: <value>` directive.
fn directive<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let line = line.trim();
    let rest = line.strip_prefix('#')?.trim_start();
    let rest = rest.strip_prefix(key)?;
    let rest = rest.strip_prefix(':')?;
    // A single leading space is the separator, everything after it is payload.
    Some(rest.strip_prefix(' ').unwrap_or(rest))
}

/// Reads all directives out of a source file.
fn parse_directives(source: &str) -> Result<Directives, String> {
    let mut directives = Directives::default();
    for line in source.lines() {
        if let Some(v) = directive(line, "milestone") {
            let rank =
                milestone_rank(v).map_err(|err| format!("invalid `# milestone: {v}`: {err}"))?;
            directives.milestone = Some(rank);
        } else if let Some(v) = directive(line, "expect") {
            directives.expect.push(v.to_string());
        } else if let Some(v) = directive(line, "error") {
            directives.errors.push(v.to_string());
        } else if let Some(v) = directive(line, "errors") {
            directives.error_count = Some(v.trim().parse().unwrap_or_else(|_| {
                panic!("`# errors: {v}` is not a number");
            }));
        } else if let Some(v) = directive(line, "exit") {
            directives.exit = Some(v.trim().parse().unwrap_or_else(|_| {
                panic!("`# exit: {v}` is not a number");
            }));
        } else if let Some(v) = directive(line, "stderr") {
            directives.stderr.push(v.to_string());
        } else if let Some(v) = directive(line, "wasm") {
            // The only form is `skip <reason>`; anything else is a typo that
            // would silently stop enforcing the wasm pass.
            match v.trim().strip_prefix("skip") {
                Some(reason) if !reason.trim().is_empty() => {
                    directives.wasm_skip = Some(reason.trim().to_string());
                }
                _ => directives.wasm_bad = Some(v.trim().to_string()),
            }
        }
    }
    Ok(directives)
}

/// Collects every `.ty` file in `dir`, naming the cases `<prefix>/<stem>`,
/// and every subdirectory holding a `main.ty`, naming it `<prefix>/<dir>`.
/// A subdirectory without one is no case; [`manifest_check`] reports it.
fn collect_dir(dir: &Path, prefix: &str, kind: Kind, into: &mut Vec<Case>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();

    for path in paths {
        let (entry, is_dir) = if path.is_dir() {
            (path.join("main.ty"), true)
        } else if path.extension().is_some_and(|e| e == "ty") {
            (path.clone(), false)
        } else {
            continue;
        };
        if !entry.is_file() {
            continue;
        }
        let source = match std::fs::read_to_string(&entry) {
            Ok(s) => s,
            Err(err) => panic!("cannot read {}: {err}", entry.display()),
        };
        let directives =
            parse_directives(&source).unwrap_or_else(|err| panic!("{}: {err}", entry.display()));
        let name = if is_dir {
            path.file_name().unwrap().to_string_lossy().into_owned()
        } else {
            path.file_stem().unwrap().to_string_lossy().into_owned()
        };
        into.push(Case {
            name: format!("{prefix}/{name}"),
            path: entry,
            kind,
            directives,
            dir: is_dir,
        });
    }
}

/// Discovers every golden test case in the repository.
fn collect_cases() -> Vec<Case> {
    let root = repo_root();
    let mut cases = Vec::new();
    collect_dir(&root.join("tests/run"), "run", Kind::Run, &mut cases);
    collect_dir(&root.join("examples"), "examples", Kind::Run, &mut cases);
    collect_dir(&root.join("tests/fail"), "fail", Kind::Fail, &mut cases);
    cases
}

/// Runs one success case: compile, execute, compare stdout byte for byte.
fn run_case(case: &Case) -> Result<(), Failed> {
    let source = std::fs::read_to_string(&case.path)?;
    let file_name = case
        .path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();

    let scratch = Scratch::new("golden");
    let opts = BuildOptions {
        output: Some(scratch.join(case.path.file_stem().unwrap().to_string_lossy().as_ref())),
        ..BuildOptions::default()
    };
    let built = if case.dir {
        compile_path(&case.path, &opts)
    } else {
        compile_source(&file_name, &source, &opts)
    };
    let artifact =
        built.map_err(|err| Failed::from(format!("{} did not compile:\n{err}", case.name)))?;

    let output = run_binary(artifact.binary(), &[])?;

    let expected_exit = case.directives.exit();
    if output.status != expected_exit {
        return Err(Failed::from(format!(
            "{} exited with {} (expected {expected_exit})\nstdout:\n{}\nstderr:\n{}",
            case.name, output.status, output.stdout, output.stderr
        )));
    }

    let expected: String = case
        .directives
        .expect
        .iter()
        .map(|line| format!("{line}\n"))
        .collect();
    if output.stdout != expected {
        return Err(Failed::from(format!(
            "{}: stdout does not match the `# expect:` lines\n{}",
            case.name,
            unified_diff(&expected, &output.stdout)
        )));
    }

    let missing: Vec<&String> = case
        .directives
        .stderr
        .iter()
        .filter(|want| !output.stderr.contains(want.as_str()))
        .collect();
    if !missing.is_empty() {
        return Err(Failed::from(format!(
            "{}: stderr is missing {missing:?}\nstderr:\n{}",
            case.name, output.stderr
        )));
    }
    Ok(())
}

/// Runs one success case on the wasm backend: compile to a module, run it
/// under `wasmtime` with the host imports the browser loader provides, and hold
/// it to exactly the same expectations as the native binary.
fn run_wasm_case(case: &Case) -> Result<(), Failed> {
    let source = std::fs::read_to_string(&case.path)?;
    let file_name = case
        .path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();

    let output = if case.dir {
        compile_path_to_wasm(&case.path)
            .map_err(|err| err.to_string())
            .and_then(|wasm| run_wasm(&wasm))
    } else {
        compile_and_run(&file_name, &source)
    }
    .map_err(|err| Failed::from(format!("wasm/{}: {err}", case.name)))?;

    let expected_exit = case.directives.exit();
    if output.status != expected_exit {
        return Err(Failed::from(format!(
            "wasm/{} exited with {} (expected {expected_exit})\nstdout:\n{}\nstderr:\n{}",
            case.name, output.status, output.stdout, output.stderr
        )));
    }

    let expected: String = case
        .directives
        .expect
        .iter()
        .map(|line| format!("{line}\n"))
        .collect();
    if output.stdout != expected {
        return Err(Failed::from(format!(
            "wasm/{}: stdout does not match the `# expect:` lines\n{}",
            case.name,
            unified_diff(&expected, &output.stdout)
        )));
    }

    let missing: Vec<&String> = case
        .directives
        .stderr
        .iter()
        .filter(|want| !output.stderr.contains(want.as_str()))
        .collect();
    if !missing.is_empty() {
        return Err(Failed::from(format!(
            "wasm/{}: stderr is missing {missing:?}\nstderr:\n{}",
            case.name, output.stderr
        )));
    }
    Ok(())
}

/// Runs one failure case: compilation must fail with matching diagnostics.
fn fail_case(case: &Case) -> Result<(), Failed> {
    let source = std::fs::read_to_string(&case.path)?;
    let file_name = case
        .path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();

    let compiled = if case.dir {
        compile_path_to_ir(&case.path)
    } else {
        compile_to_ir(&file_name, &source)
    };
    match compiled {
        Ok(_) => Err(Failed::from(format!(
            "{} compiled successfully, but it must be rejected",
            case.name
        ))),
        Err(DriverError::Compile(diagnostics)) => {
            let rendered = diagnostics.join("\n");
            let missing: Vec<&String> = case
                .directives
                .errors
                .iter()
                .filter(|e| !rendered.contains(e.as_str()))
                .collect();
            if !missing.is_empty() {
                return Err(Failed::from(format!(
                    "{}: diagnostics are missing {:?}\nrendered diagnostics:\n{rendered}",
                    case.name, missing
                )));
            }
            let count = diagnostics
                .iter()
                .filter(|d| d.starts_with("error"))
                .count();
            match case.directives.error_count {
                Some(want) if want != count => Err(Failed::from(format!(
                    "{}: expected {want} errors, got {count}\nrendered diagnostics:\n{rendered}",
                    case.name
                ))),
                _ => Ok(()),
            }
        }
        Err(other) => Err(Failed::from(format!(
            "{}: expected a compile error, got {other}",
            case.name
        ))),
    }
}

/// A meta-test asserting that every golden file is well formed.
///
/// Without this, deleting a `# expect:` line would silently weaken the suite.
fn manifest_check() -> Result<(), Failed> {
    let root = repo_root();
    let mut problems = Vec::new();

    for (dir, prefix, kind) in [
        (root.join("tests/run"), "run", Kind::Run),
        (root.join("examples"), "examples", Kind::Run),
        (root.join("tests/fail"), "fail", Kind::Fail),
    ] {
        if !dir.is_dir() {
            problems.push(format!("{} does not exist", dir.display()));
            continue;
        }
        let mut cases = Vec::new();
        collect_dir(&dir, prefix, kind, &mut cases);
        if cases.is_empty() {
            problems.push(format!("{} contains no .ty files", dir.display()));
        }
        layout::check(&dir, prefix, &mut problems);
        for case in cases {
            if case.directives.milestone.is_none() {
                problems.push(format!("{} has no `# milestone:` line", case.name));
            }
            match case.kind {
                // A case that only asserts a panic needs no stdout, but it
                // must then say what it expects instead.
                Kind::Run
                    if case.directives.expect.is_empty()
                        && case.directives.exit() == 0
                        && case.directives.stderr.is_empty() =>
                {
                    problems.push(format!("{} has no `# expect:` lines", case.name));
                }
                Kind::Fail if case.directives.errors.is_empty() => {
                    problems.push(format!("{} has no `# error:` lines", case.name));
                }
                Kind::Fail if case.directives.exit.is_some() => {
                    problems.push(format!(
                        "{} declares `# exit:`, which only applies to a running case",
                        case.name
                    ));
                }
                _ => {}
            }
            if let Some(bad) = &case.directives.wasm_bad {
                problems.push(format!(
                    "{}: `# wasm: {bad}` is not a directive; the only form is \
                     `# wasm: skip <reason>`",
                    case.name
                ));
            }
            if case.kind == Kind::Fail && case.directives.wasm_skip.is_some() {
                problems.push(format!(
                    "{} declares `# wasm: skip`, but a failing case never reaches a backend",
                    case.name
                ));
            }
        }
    }

    if problems.is_empty() {
        Ok(())
    } else {
        Err(Failed::from(problems.join("\n")))
    }
}

/// A meta-test for the directive parser itself.
fn directive_parser_check() -> Result<(), Failed> {
    let source = "\
# A comment.
# milestone: M2
# expect: 1
# expect:
# error: mismatched types
# errors: 2
# exit: 101
# stderr: panic: integer division by zero
# wasm: skip needs a collector

fn main() {
    print(1)        # expect: not a directive, this is a trailing comment
}
";
    let parsed = parse_directives(source).map_err(Failed::from)?;
    let m2 = milestone_rank("M2").map_err(Failed::from)?;
    let mut problems = Vec::new();
    if parsed.milestone != Some(m2) || parsed.milestone() != m2 {
        problems.push(format!(
            "milestone parsed as {:?}, want {m2}",
            parsed.milestone
        ));
    }
    if parsed.expect != ["1", ""] {
        problems.push(format!(
            "expect parsed as {:?}, want [\"1\", \"\"]",
            parsed.expect
        ));
    }
    if parsed.errors != ["mismatched types"] {
        problems.push(format!("errors parsed as {:?}", parsed.errors));
    }
    if parsed.error_count != Some(2) {
        problems.push(format!("errors count parsed as {:?}", parsed.error_count));
    }
    if parsed.exit != Some(101) || parsed.exit() != 101 {
        problems.push(format!("exit parsed as {:?}, want 101", parsed.exit));
    }
    if parsed.stderr != ["panic: integer division by zero"] {
        problems.push(format!("stderr parsed as {:?}", parsed.stderr));
    }
    if Directives::default().exit() != 0 || Directives::default().milestone() != 0 {
        problems.push("an absent `# exit:` must default to 0".into());
    }
    if parse_directives("fn main() {}\n").map_err(Failed::from)? != Directives::default() {
        problems.push("a file without directives must parse as the default".into());
    }
    if parsed.wasm_skip.as_deref() != Some("needs a collector") {
        problems.push(format!("wasm skip parsed as {:?}", parsed.wasm_skip));
    }
    if parsed.wasm_bad.is_some() {
        problems.push(format!(
            "a valid `# wasm:` line was rejected: {:?}",
            parsed.wasm_bad
        ));
    }
    // A `# wasm:` line that is not `skip <reason>` must be reported, not
    // silently ignored: a typo would quietly stop enforcing the wasm pass.
    for bad in ["# wasm: skip\n", "# wasm: yes\n", "# wasm:\n"] {
        let parsed = parse_directives(bad).map_err(Failed::from)?;
        if parsed.wasm_bad.is_none() || parsed.wasm_skip.is_some() {
            problems.push(format!("`{}` should be reported as malformed", bad.trim()));
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(Failed::from(problems.join("\n")))
    }
}

fn main() {
    let args = Arguments::from_args();
    let current = current_milestone();

    // Build the runtime archive once, before any trial thread needs it.
    common::ensure_runtime_lib();

    let mut trials = vec![
        Trial::test("harness/manifest", manifest_check).with_kind("golden"),
        Trial::test("harness/directives", directive_parser_check).with_kind("golden"),
    ];
    trials.extend(milestone_tests::trials());

    // The wasm backend needs the runtime compiled for wasm32; a checkout
    // without that target still runs the native half of the suite.
    let wasm_ready = wasm_is_available();

    for case in collect_cases() {
        let ignored = case.directives.milestone() > current;
        let kind = case.kind;
        let name = case.name.clone();

        // Every running case is also a wasm case, unless it says why not.
        if kind == Kind::Run {
            let skipped = case.directives.wasm_skip.is_some();
            let wasm_case = case.clone();
            trials.push(
                Trial::test(format!("wasm/{name}"), move || run_wasm_case(&wasm_case))
                    .with_kind("wasm")
                    .with_ignored_flag(ignored || skipped || !wasm_ready),
            );
        }

        trials.push(
            Trial::test(name, move || match kind {
                Kind::Run => run_case(&case),
                Kind::Fail => fail_case(&case),
            })
            .with_kind("golden")
            .with_ignored_flag(ignored),
        );
    }

    libtest_mimic::run(&args, trials).exit();
}
