//! The Typhoon golden test harness (DESIGN section 7.1).
//!
//! Every `.ty` file under `tests/run/`, `tests/fail/` and `examples/` becomes
//! its own named test case, so `cargo test` reports `run/while_sum`,
//! `examples/fib`, `fail/undefined_name`, … individually.
//!
//! A subdirectory holding a `main.ty` is one case too, named after the
//! directory (`run/geometry`): a program of several modules, compiled from
//! `main.ty` as its entry file, whose other `.ty` files are its modules
//! (RFC-0005 §4.7 #2) and whose non-`.ty` files (including `.c` fixtures for
//! `@link(...)`, RFC-0007 §4.11 #3) live beside them. Its directives live in
//! `main.ty` alone, and its `# error:` lines match diagnostics from any of its
//! files.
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
//! | `# stderr-exact: <line>` | one expected line of stderr, byte for byte, in order |
//! | `# arg: <value>` | one command-line argument, payload kept verbatim |
//! | `# stdin: <line>` | appends `<line>\n` to standard input, payload kept verbatim |
//! | `# stdin-file: <name>` | raw bytes of `<name>` in a directory case as standard input |
//! | `# wasm: skip <reason>` | exempt a resource-limit case (`memory...` or `stack...`) |
//! | `# wasm: error <substring>` | assert wasm compile-time rejection containing `<substring>` |
//!
//! `tests/run/` and `examples/` files must compile, run with the expected exit
//! code (`0` unless `# exit:` says otherwise) and produce exactly the
//! `# expect:` lines. `# exit:`, `# stderr:` and `# stderr-exact:` test runtime
//! panics and `Err` returns from `main`. `tests/fail/` files must fail to
//! compile with diagnostics containing every `# error:` substring.
//!
//! # Two backends
//!
//! Every `tests/run/` and `examples/` case runs **twice**: once as a native
//! binary (`run/<name>`) and once as a wasm module under `wasmtime`
//! (`wasm/run/<name>`), with the same arguments, standard input, and working
//! directory, against the same expectations (RFC-0006 §4.11–§4.12, RFC-0007
//! §4.10 #6, §4.11 #1).
//!
//! `# wasm: error <substring>` is for native-only cases (programs calling C):
//! the wasm pass asserts that compilation fails with diagnostics containing
//! `<substring>`. `# wasm: skip <reason>` opts a case out of the wasm pass
//! strictly for the resource boundary of RFC-0006 §4.11: `<reason>` must begin
//! with `memory` or `stack`. `tests/fail/` needs no wasm pass at all: both
//! backends share the whole frontend.
//!
//! # Milestones
//!
//! Files above [`CURRENT_MILESTONE`] are reported as *ignored* rather than
//! failed, so the suite can carry the test cases for future milestones from
//! day one. Set `TYPHOON_MILESTONE=M1` to raise the bar without editing this
//! file. Set `TYPHOON_COMPILER=<path>` (optionally with `TYPHOON_RUNTIME_LIB`)
//! to drive the native suite through an external compiler binary instead of
//! the in-process driver.

mod common;
#[path = "golden/directives.rs"]
mod directives;
#[path = "golden/external.rs"]
mod external;
#[path = "golden/gc_stress.rs"]
mod gc_stress;
#[path = "golden/layout.rs"]
mod layout;
#[path = "golden/milestone_tests.rs"]
mod milestone_tests;
#[path = "../../../tests/support/milestones.rs"]
mod milestones;
#[path = "golden/output.rs"]
mod output;
#[path = "golden/stdin_file_tests.rs"]
mod stdin_file_tests;

use std::path::{Path, PathBuf};

use directives::{Directives, directive_parser_check, parse_directives, wasm_skip_check};
use output::check_output;

use libtest_mimic::{Arguments, Failed, Trial};
use typhoon_driver::{
    BuildOptions, DriverError, RunEnv, check_path, compile_path, compile_path_to_ir,
    compile_path_to_wasm, compile_source, compile_to_ir, run_binary_with_env,
};

use common::wasm::{WasmInput, is_available as wasm_is_available, run_wasm_with_io};
use common::{Scratch, repo_root};

/// The milestone whose test cases are currently enforced (DESIGN section 8).
///
/// Raise this as milestones land; anything above it is reported as ignored.
const CURRENT_MILESTONE: &str = "M4";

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

impl Case {
    /// Where the program runs (RFC-0010 §4.15 #3): always a fresh temporary
    /// directory under `scratch`. For a directory case, holds a copy of every
    /// file in the case's directory (`.ty` sources included); for a single-file
    /// case, empty. Build outputs are never placed inside it.
    fn working_dir(&self, scratch: &Scratch) -> std::io::Result<PathBuf> {
        let cwd = scratch.join("cwd");
        std::fs::create_dir_all(&cwd)?;
        if self.dir
            && let Some(src_dir) = self.path.parent()
        {
            copy_dir_contents(src_dir, &cwd)?;
        }
        Ok(cwd)
    }

    /// The program's standard input: the `# stdin-file:` fixture, or the
    /// `# stdin:` lines, each followed by `\n`.
    fn stdin(&self) -> Result<Vec<u8>, Failed> {
        if let Some(file) = self.directives.stdin_files.first() {
            if let Some(problem) = layout::stdin_file_problem(self, file) {
                return Err(Failed::from(format!("{}: {problem}", self.name)));
            }
            return std::fs::read(self.path.with_file_name(file)).map_err(|err| {
                Failed::from(format!(
                    "{}: cannot read `# stdin-file: {file}`: {err}",
                    self.name
                ))
            });
        }
        let lines = self.directives.stdin.iter();
        Ok(lines.flat_map(|line| line.bytes().chain(*b"\n")).collect())
    }
}

/// Resolves the enforced milestone rank from an optional `TYPHOON_MILESTONE`
/// override value, falling back to [`CURRENT_MILESTONE`] when unset or empty.
fn resolve_milestone(override_var: Option<&str>) -> Result<usize, String> {
    match override_var.filter(|v| !v.is_empty()) {
        Some(value) => milestones::rank(value).map_err(|err| format!("TYPHOON_MILESTONE: {err}")),
        None => milestones::rank(CURRENT_MILESTONE),
    }
}

/// The milestone the suite enforces, honouring the `TYPHOON_MILESTONE` override.
fn current_milestone() -> usize {
    let env_val = std::env::var("TYPHOON_MILESTONE").ok();
    resolve_milestone(env_val.as_deref()).unwrap_or_else(|err| panic!("{err}"))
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

/// Runs one success case: compile, execute, compare stdout/stderr byte for byte.
fn run_case(case: &Case) -> Result<(), Failed> {
    let source = std::fs::read_to_string(&case.path)?;
    let file_name = case
        .path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();

    let scratch = Scratch::new("golden");
    let bin_dir = scratch.join("bin");
    std::fs::create_dir_all(&bin_dir)?;
    let opts = BuildOptions {
        output: Some(bin_dir.join(case.path.file_stem().unwrap().to_string_lossy().as_ref())),
        ..BuildOptions::default()
    };
    let built = if case.dir {
        compile_path(&case.path, &opts)
    } else {
        compile_source(&file_name, &source, &opts)
    };
    let artifact =
        built.map_err(|err| Failed::from(format!("{} did not compile:\n{err}", case.name)))?;

    let cwd = case.working_dir(&scratch)?;
    let stdin = case.stdin()?;
    let output = run_binary_with_env(
        artifact.binary(),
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

    let scratch = Scratch::new("golden-wasm");
    let input = WasmInput {
        args: case
            .directives
            .args
            .iter()
            .map(|a| a.clone().into_bytes())
            .collect(),
        stdin: case.stdin()?,
        root_dir: Some(case.working_dir(&scratch)?),
        memory_limit: None,
        env: case
            .directives
            .env
            .iter()
            .map(|(k, v)| (k.as_bytes().to_vec(), v.as_bytes().to_vec()))
            .collect(),
        ..WasmInput::default()
    };

    let compiled = if case.dir {
        compile_path_to_wasm(&case.path).map_err(|err| err.to_string())
    } else {
        typhoon_codegen_wasm::compile_to_wasm(&file_name, &source)
            .map_err(|diagnostics| diagnostics.join("\n"))
    };

    if let Some(expected_err) = case.directives.wasm_error() {
        return match compiled {
            Ok(_) => Err(Failed::from(format!(
                "wasm/{}: compiled successfully, but `# wasm: error {expected_err}` requires \
                 a compile-time error",
                case.name
            ))),
            Err(rendered) if rendered.contains(expected_err) => Ok(()),
            Err(rendered) => Err(Failed::from(format!(
                "wasm/{}: diagnostics are missing `{expected_err}`\nrendered diagnostics:\n{rendered}",
                case.name
            ))),
        };
    }

    let wasm = compiled.map_err(|err| Failed::from(format!("wasm/{}: {err}", case.name)))?;

    let output = run_wasm_with_io(&wasm, input)
        .map_err(|err| Failed::from(format!("wasm/{}: {err}", case.name)))?;

    check_output(
        &format!("wasm/{}", case.name),
        &case.directives,
        output.status,
        &output.stdout,
        &output.stderr,
    )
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
                // A case that only asserts a panic or error needs no stdout,
                // but it must then say what it expects instead.
                Kind::Run
                    if case.directives.expect.is_empty()
                        && case.directives.exit() == 0
                        && case.directives.stderr.is_empty()
                        && case.directives.stderr_exact.is_empty() =>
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
                    "{}: `# wasm: {bad}` is not a directive; the only forms are \
                     `# wasm: skip <reason>` and `# wasm: error <substring>`",
                    case.name
                ));
            }
            if case.kind == Kind::Fail && case.directives.has_wasm_directive() {
                problems.push(format!(
                    "{} declares `# wasm:`, which is not allowed in `tests/fail`",
                    case.name
                ));
            }
            if case.kind == Kind::Run && case.directives.wasm_skipped() {
                check_wasm_skip_not_native_only(&case, &mut problems);
            }
            layout::check_directives(&case, &mut problems);
        }
    }

    if problems.is_empty() {
        Ok(())
    } else {
        Err(Failed::from(problems.join("\n")))
    }
}

/// Rejects `# wasm: skip` on a native-only case (RFC-0007 §4.11 #1): `skip`
/// is reserved for wasm resource limits, never for programs that call C.
fn check_wasm_skip_not_native_only(case: &Case, problems: &mut Vec<String>) {
    if let Ok(program) = check_path(&case.path)
        && !program.native_only_uses.is_empty()
    {
        problems.push(format!(
            "{}: `# wasm: skip` never applies to a native-only case; \
             use `# wasm: error <substring>` instead",
            case.name
        ));
    }
}

/// Harness self-test: a native-only case using `# wasm: skip` is caught.
fn wasm_skip_native_only_check() -> Result<(), Failed> {
    let scratch = Scratch::new("golden-wasm-skip-native");
    let path = scratch.join("bad_skip.ty");
    let source = "\
# milestone: M3
# wasm: skip memory limit
# expect: 1
extern libc {
    fn abs(n: c_int) -> c_int;
}
fn main() {
    print(libc.abs(-1));
}
";
    std::fs::write(&path, source)?;
    let directives = parse_directives(source).map_err(Failed::from)?;
    let case = Case {
        name: "run/bad_skip".to_string(),
        path,
        kind: Kind::Run,
        directives,
        dir: false,
    };
    let mut problems = Vec::new();
    check_wasm_skip_not_native_only(&case, &mut problems);
    if problems
        .iter()
        .any(|p| p.contains("never applies to a native-only case"))
    {
        Ok(())
    } else {
        Err(Failed::from(format!(
            "expected native-only `# wasm: skip` rejection, got: {problems:?}"
        )))
    }
}

/// Recursively copies regular files and directories from `src` into `dst`
/// (RFC-0010 §4.15 #3).
fn copy_dir_contents(src: &Path, dst: &Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        let meta = std::fs::symlink_metadata(&src_path)?;
        if meta.is_dir() {
            std::fs::create_dir_all(&dst_path)?;
            copy_dir_contents(&src_path, &dst_path)?;
        } else if meta.is_file() {
            std::fs::copy(&src_path, &dst_path)?;
        }
    }
    Ok(())
}

/// Ensures the process's soft `RLIMIT_FSIZE` is unlimited before running any
/// golden case (RFC-0010 §4.14 #8).
#[cfg(unix)]
fn ensure_unlimited_fsize() {
    let mut lim = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `lim` is a valid writable `rlimit` struct.
    if unsafe { libc::getrlimit(libc::RLIMIT_FSIZE, &mut lim) } != 0 {
        panic!(
            "cannot read RLIMIT_FSIZE: {}",
            std::io::Error::last_os_error()
        );
    }
    if lim.rlim_cur != libc::RLIM_INFINITY {
        lim.rlim_cur = lim.rlim_max;
        // SAFETY: `lim` is an initialized `rlimit` raising soft limit to hard limit.
        if unsafe { libc::setrlimit(libc::RLIMIT_FSIZE, &lim) } != 0 {
            panic!(
                "cannot raise RLIMIT_FSIZE to unlimited: {}",
                std::io::Error::last_os_error()
            );
        }
        if lim.rlim_cur != libc::RLIM_INFINITY {
            panic!(
                "RLIMIT_FSIZE hard limit is finite ({}); golden tests require unlimited RLIMIT_FSIZE",
                lim.rlim_cur
            );
        }
    }
}

fn main() {
    #[cfg(unix)]
    ensure_unlimited_fsize();

    let args = Arguments::from_args();
    let current = current_milestone();

    // Build the runtime archive once, before any trial thread needs it.
    common::ensure_runtime_lib();

    let mut trials = vec![
        Trial::test("harness/manifest", manifest_check).with_kind("golden"),
        Trial::test("harness/directives", directive_parser_check).with_kind("golden"),
        Trial::test("harness/directives/wasm_skip", wasm_skip_check).with_kind("golden"),
        Trial::test(
            "harness/directives/wasm_skip_native_only",
            wasm_skip_native_only_check,
        )
        .with_kind("golden"),
    ];
    trials.extend(milestone_tests::trials());
    trials.extend(output::trials());
    trials.extend(stdin_file_tests::trials());
    trials.extend(gc_stress::trials());
    trials.extend(external::trials());

    let external_compiler = external::external_compiler();
    // The wasm backend needs the runtime compiled for wasm32; a checkout
    // without that target still runs the native half of the suite. External
    // compiler mode tests the native backend only and omits wasm trials.
    let wasm_ready = external_compiler.is_none() && wasm_is_available();

    for case in collect_cases() {
        let ignored = case.directives.milestone() > current;
        let kind = case.kind;
        let name = case.name.clone();

        // Every running case is also a wasm case, unless it says why not.
        if kind == Kind::Run && external_compiler.is_none() {
            let skipped = case.directives.wasm_skipped();
            let wasm_case = case.clone();
            trials.push(
                Trial::test(format!("wasm/{name}"), move || run_wasm_case(&wasm_case))
                    .with_kind("wasm")
                    .with_ignored_flag(ignored || skipped || !wasm_ready),
            );
        }

        let compiler = external_compiler.clone();
        trials.push(
            Trial::test(name, move || match (kind, compiler.as_deref()) {
                (Kind::Run, Some(bin)) => external::run_case_external(&case, bin),
                (Kind::Fail, Some(bin)) => external::fail_case_external(&case, bin),
                (Kind::Run, None) => run_case(&case),
                (Kind::Fail, None) => fail_case(&case),
            })
            .with_kind("golden")
            .with_ignored_flag(ignored),
        );
    }

    libtest_mimic::run(&args, trials).exit();
}
