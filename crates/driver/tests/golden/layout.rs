//! The layouts in which a golden case could silently not run (RFC-0005
//! §4.7 #2), which the manifest meta-test rejects: a subdirectory without a
//! `main.ty`, a `foo.ty` beside a `foo/` case, a directive outside a case's
//! `main.ty`, a module its `main.ty` never reaches, and an `import` of
//! anything but `std` in a single-file case, whose root would be the shared
//! test directory. The input directives and `# wasm: skip` have their own
//! rules (RFC-0006 §4.12 #5).

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use typhoon_diag::{Diagnostics, SourceMap};
use typhoon_loader::FsProvider;

use super::directives::wasm_directive_problem;
use super::{Case, Directives, Kind, parse_directives};

/// Adds a problem for every such layout among the cases in `dir`.
pub(crate) fn check(dir: &Path, prefix: &str, problems: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in &paths {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if path.is_dir() {
            let case = format!("{prefix}/{name}");
            if !path.join("main.ty").is_file() {
                problems.push(format!(
                    "{case}: the directory has no main.ty, so it is no case and never runs"
                ));
                continue;
            }
            if path.with_extension("ty").is_file() {
                problems.push(format!(
                    "{case}: `{name}.ty` beside the directory case `{name}/` gives two cases \
                     one name"
                ));
            }
            check_case_dir(path, &case, problems);
        } else if path.extension().is_some_and(|e| e == "ty") {
            check_file_case(path, prefix, problems);
        }
    }
}

/// The directives, symlinks, and reach of the modules of the directory case `dir`.
fn check_case_dir(dir: &Path, case: &str, problems: &mut Vec<String>) {
    check_no_symlinks(dir, dir, case, problems);
    let main = dir.join("main.ty");
    let mut files = Vec::new();
    walk(dir, &mut files);
    for file in files.iter().filter(|f| **f != main) {
        let source = std::fs::read_to_string(file).unwrap_or_default();
        if parse_directives(&source) != Ok(Directives::default()) {
            problems.push(format!(
                "{case}: {} has golden directives, which only main.ty may hold",
                relative(dir, file)
            ));
        }
    }
    let mut sources = SourceMap::new();
    let mut diags = Diagnostics::new();
    let reached: BTreeSet<PathBuf> =
        match typhoon_loader::load(&FsProvider, &main, &mut sources, &mut diags) {
            Ok(modules) => modules
                .iter()
                .map(|m| PathBuf::from(sources.name(m.file)))
                .collect(),
            Err(_) => BTreeSet::new(),
        };
    for file in files.iter().filter(|f| !reached.contains(*f)) {
        problems.push(format!(
            "{case}: {} is not reached from main.ty, so it is never compiled",
            relative(dir, file)
        ));
    }
}

/// A single-file case may only import virtual `std` modules: any other import
/// would use the shared test directory as its root (RFC-0006 §4.12 #5).
fn check_file_case(path: &Path, prefix: &str, problems: &mut Vec<String>) {
    let source = std::fs::read_to_string(path).unwrap_or_default();
    let mut sources = SourceMap::new();
    let file = sources.add(path.to_string_lossy(), source.as_str());
    let module = typhoon_parser::parse_module(file, &source, &mut Diagnostics::new());
    if module
        .imports
        .iter()
        .any(|import| import.path.first().as_str() != "std")
    {
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        problems.push(format!(
            "{prefix}/{stem}: a single-file case cannot import non-`std` modules, since its root \
             would be the shared test directory; make it a directory case with a main.ty"
        ));
    }
}

/// The rules of RFC-0006 §4.12 #1, #5 and #8 for the directives of `case`.
pub(crate) fn check_directives(case: &Case, problems: &mut Vec<String>) {
    let name = &case.name;
    let directives = &case.directives;
    for line in &directives.bad_directives {
        problems.push(format!(
            "{name}: `{line}` needs one space between the `:` and its value"
        ));
    }
    for problem in &directives.bad_env {
        problems.push(format!("{name}: {problem}"));
    }
    if case.kind == Kind::Fail && directives.has_io_directives() {
        problems.push(format!(
            "{name}: `# arg:`, `# env:`, `# stdin:`, `# stdin-file:` and `# stderr-exact:` only \
             apply to a running case"
        ));
    }
    if !directives.stderr.is_empty() && !directives.stderr_exact.is_empty() {
        problems.push(format!(
            "{name}: `# stderr:` and `# stderr-exact:` cannot be combined"
        ));
    }
    if let Some(problem) = wasm_directive_problem(&directives.wasm) {
        problems.push(format!("{name}: {problem}"));
    }
    match directives.stdin_files.as_slice() {
        [] => {}
        [file] => check_stdin_file(case, file, problems),
        _ => problems.push(format!("{name}: `# stdin-file:` may appear only once")),
    }
}

/// `# stdin-file: <file>`: only in a directory case, without `# stdin:`, and
/// naming an existing file inside the case directory.
fn check_stdin_file(case: &Case, file: &str, problems: &mut Vec<String>) {
    if let Some(problem) = stdin_file_problem(case, file) {
        problems.push(format!("{}: {problem}", case.name));
    }
}

/// What is wrong with `# stdin-file: <file>` in `case` (RFC-0006 §4.12 #1),
/// if anything. The run checks it again before reading the file, so a case
/// run on its own, without the manifest check, cannot read outside its
/// directory either.
pub(crate) fn stdin_file_problem(case: &Case, file: &str) -> Option<String> {
    let leaves_case = Path::new(file)
        .components()
        .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir));
    let path = case.path.with_file_name(file);
    Some(if !case.dir {
        "`# stdin-file:` needs a directory case".to_string()
    } else if !case.directives.stdin.is_empty() {
        "`# stdin-file:` cannot be combined with `# stdin:`".to_string()
    } else if file.is_empty() {
        "`# stdin-file:` needs a file name".to_string()
    } else if leaves_case || !resolves_inside(&path, &case.path) {
        format!("`# stdin-file: {file}` must name a file inside the case directory")
    } else if !path.is_file() {
        format!("`# stdin-file: {file}` names no file in the case directory")
    } else {
        return None;
    })
}

/// Whether `path`, with symbolic links resolved, lies in the directory of the
/// case file `case_file`. A path that does not exist resolves nowhere and is
/// reported as missing instead.
fn resolves_inside(path: &Path, case_file: &Path) -> bool {
    let (Ok(real), Some(Ok(dir))) = (
        path.canonicalize(),
        case_file.parent().map(Path::canonicalize),
    ) else {
        return true;
    };
    real.starts_with(dir)
}

/// Rejects symbolic links anywhere inside a golden case directory (RFC-0010 §4.15 #4).
fn check_no_symlinks(root: &Path, dir: &Path, case: &str, problems: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            problems.push(format!(
                "{case}: {} is a symbolic link, which golden case directories may not contain",
                relative(root, &path)
            ));
        } else if meta.is_dir() {
            check_no_symlinks(root, &path, case, problems);
        }
    }
}

/// Every `.ty` file below `dir`, recursively.
fn walk(dir: &Path, into: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            walk(&path, into);
        } else if path.extension().is_some_and(|e| e == "ty") {
            into.push(path);
        }
    }
}

/// `file` relative to the case directory `dir`, for a message.
fn relative(dir: &Path, file: &Path) -> String {
    file.strip_prefix(dir)
        .unwrap_or(file)
        .to_string_lossy()
        .into_owned()
}
