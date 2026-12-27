//! The check that every golden file is well formed.

use std::path::Path;

use libtest_mimic::Failed;

use super::case::{Case, Kind, SUITES, collect_dir};
use super::case_tests::write_files;
use super::directives::WasmDirective;
use super::scratch::Scratch;
use super::{layout, repo_root};

/// Every golden file of the repository is well formed.
///
/// Without this, deleting a `# expect:` line would silently weaken the suite.
pub(super) fn check() -> Result<(), Failed> {
    let problems = problems(repo_root());
    if problems.is_empty() {
        Ok(())
    } else {
        Err(Failed::from(problems.join("\n")))
    }
}

/// What is wrong with the golden files below the repository root `root`.
pub(super) fn problems(root: &Path) -> Vec<String> {
    let mut problems = Vec::new();
    for (dir, prefix, kind) in SUITES {
        let dir = root.join(dir);
        if !dir.is_dir() {
            problems.push(format!("{} does not exist", dir.display()));
            continue;
        }
        let cases = collect_dir(&dir, prefix, kind);
        if cases.is_empty() {
            problems.push(format!("{} contains no .ty files", dir.display()));
        }
        layout::check(&dir, prefix, &mut problems);
        for case in &cases {
            check_expectations(case, &mut problems);
            check_wasm(case, &mut problems);
            layout::check_directives(case, &mut problems);
        }
    }
    problems
}

/// A case has a milestone and says what it expects, in terms of its kind.
fn check_expectations(case: &Case, problems: &mut Vec<String>) {
    let name = &case.name;
    let directives = &case.directives;
    if directives.milestone.is_none() {
        problems.push(format!("{name} has no `# milestone:` line"));
    }
    match case.kind {
        // A case that only asserts a panic or error needs no stdout, but it
        // must then say what it expects instead.
        Kind::Run => {
            if directives.expect.is_empty()
                && directives.exit() == 0
                && directives.stderr.is_empty()
                && directives.stderr_exact.is_empty()
            {
                problems.push(format!("{name} has no `# expect:` lines"));
            }
        }
        Kind::Fail => {
            if directives.errors.is_empty() {
                problems.push(format!("{name} has no `# error:` lines"));
            }
            if directives.exit.is_some() {
                problems.push(format!(
                    "{name} declares `# exit:`, which only applies to a running case"
                ));
            }
        }
    }
}

/// `# wasm:` is only for a running case, and `# wasm: skip` never for one that
/// calls C (RFC-0007 §4.11 #1): it is reserved for resource limits. Which
/// functions of `std` a WebAssembly backend lacks is not checked, as that
/// takes a compiler.
fn check_wasm(case: &Case, problems: &mut Vec<String>) {
    let name = &case.name;
    let wasm = &case.directives.wasm;
    if case.kind == Kind::Fail && !wasm.is_empty() {
        problems.push(format!(
            "{name} declares `# wasm:`, which is not allowed in `tests/fail`"
        ));
    }
    if wasm.iter().any(|d| matches!(d, WasmDirective::Skip(_))) && layout::declares_extern(case) {
        problems.push(format!(
            "{name}: `# wasm: skip` never applies to a native-only case; \
             use `# wasm: error <substring>` instead"
        ));
    }
}

/// [`problems`] in a repository that has only `files`, below its directory
/// `suite`.
pub(super) fn problems_of(
    label: &str,
    suite: &str,
    files: &[(&str, &str)],
) -> std::io::Result<Vec<String>> {
    let scratch = Scratch::new(label);
    write_files(&scratch.join(suite), files)?;
    Ok(problems(scratch.path()))
}
