//! The layouts in which a golden case could silently not run (RFC-0005
//! §4.7 #2), which the manifest check rejects: a subdirectory without a
//! `main.ty`, a `foo.ty` beside a `foo/` case, a directive outside a case's
//! `main.ty`, a module its `main.ty` never reaches, a symbolic link in a case
//! directory, and an `import` of anything but `std` in a single-file case,
//! whose root would be the shared test directory. The input directives have
//! their own rules (RFC-0006 §4.12 #5).

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use super::case::{Case, Kind, is_source, sorted_entries};
use super::directives::{Directives, parse_directives, wasm_directive_problem};
use super::imports::imports;

/// Adds a problem for every such layout among the cases in `dir`.
pub(super) fn check(dir: &Path, prefix: &str, problems: &mut Vec<String>) {
    for path in sorted_entries(dir) {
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
            // Not `with_extension`: `a.b/` is the case `a.b`, like `a.b.ty`.
            if dir.join(format!("{name}.ty")).is_file() {
                problems.push(format!(
                    "{case}: `{name}.ty` beside the directory case `{name}/` gives two cases \
                     one name"
                ));
            }
            check_case_dir(&path, &case, problems);
        } else if is_source(&path) {
            check_file_case(&path, prefix, problems);
        }
    }
}

/// The directives, symlinks, and reach of the modules of the directory case `dir`.
fn check_case_dir(dir: &Path, case: &str, problems: &mut Vec<String>) {
    let (files, links) = files_below(dir);
    // RFC-0010 §4.15 #4.
    for link in &links {
        problems.push(format!(
            "{case}: {} is a symbolic link, which golden case directories may not contain",
            relative(dir, link)
        ));
    }
    let main = dir.join("main.ty");
    for file in files.iter().filter(|file| **file != main) {
        let source = std::fs::read_to_string(file).unwrap_or_default();
        if parse_directives(&source) != Directives::default() {
            problems.push(format!(
                "{case}: {} has golden directives, which only main.ty may hold",
                relative(dir, file)
            ));
        }
    }
    let reached = reached(dir, &files);
    for file in files.difference(&reached) {
        problems.push(format!(
            "{case}: {} is not reached from main.ty, so it is never compiled",
            relative(dir, file)
        ));
    }
}

/// What no segment of an import path may be, besides a keyword (RFC-0005
/// §4.2 #2): `self`, `Self` and the builtin traits.
const RESERVED_SEGMENTS: [&str; 13] = [
    "self", "Self", "Eq", "Ord", "Hash", "Repr", "Add", "Sub", "Mul", "Div", "FloorDiv", "Mod",
    "Neg",
];

/// The ones of `files`, all the source files below `dir`, that a compiler
/// reads for the program `dir/main.ty` (RFC-0005 §4.2 #2, #3): the import path
/// `a.b.c` names the module `a/b/c.ty`, or else an item of `a/b.ty`, unless a
/// segment is one of [`RESERVED_SEGMENTS`]. Names are compared byte for byte,
/// whatever the file system does.
fn reached(dir: &Path, files: &BTreeSet<PathBuf>) -> BTreeSet<PathBuf> {
    let mut reached = BTreeSet::new();
    let mut pending = vec![dir.join("main.ty")];
    while let Some(file) = pending.pop() {
        if !files.contains(&file) || reached.contains(&file) {
            continue;
        }
        let Ok(source) = std::fs::read_to_string(&file) else {
            continue;
        };
        reached.insert(file);
        for path in imports(&source) {
            let refused = |segment: &String| RESERVED_SEGMENTS.contains(&segment.as_str());
            if path[0] == "std" || path.iter().any(refused) {
                continue;
            }
            let module = |segments: &[String]| dir.join(segments.join("/") + ".ty");
            let whole = module(&path);
            if files.contains(&whole) {
                pending.push(whole);
            } else if let [parent @ .., _] = path.as_slice()
                && !parent.is_empty()
            {
                pending.push(module(parent));
            }
        }
    }
    reached
}

/// A single-file case may only import `std` modules: any other import would
/// use the shared test directory as its root (RFC-0006 §4.12 #5).
fn check_file_case(path: &Path, prefix: &str, problems: &mut Vec<String>) {
    let source = std::fs::read_to_string(path).unwrap_or_default();
    if imports(&source).iter().any(|path| path[0] != "std") {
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
pub(super) fn check_directives(case: &Case, problems: &mut Vec<String>) {
    let name = &case.name;
    let directives = &case.directives;
    for problem in &directives.malformed {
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
    if case.kind == Kind::Fail && !directives.wasm.is_empty() {
        problems.push(format!(
            "{name} declares `# wasm:`, which is not allowed in `tests/fail`"
        ));
    }
    if let Some(problem) = wasm_directive_problem(&directives.wasm) {
        problems.push(format!("{name}: {problem}"));
    }
    match directives.stdin_files.as_slice() {
        [] => {}
        [file] => {
            if let Some(problem) = stdin_file_problem(case, file) {
                problems.push(format!("{name}: {problem}"));
            }
        }
        _ => problems.push(format!("{name}: `# stdin-file:` may appear only once")),
    }
}

/// What is wrong with `# stdin-file: <file>` in `case` (RFC-0006 §4.12 #1),
/// if anything: it is only for a directory case without `# stdin:`, and names
/// an existing file inside the case directory. The run checks it again before
/// reading the file, so a case run on its own, without the manifest check,
/// cannot read outside its directory either.
pub(super) fn stdin_file_problem(case: &Case, file: &str) -> Option<String> {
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

/// Every `.ty` file below the directory `root`, and every symbolic link, none
/// of which is followed.
fn files_below(root: &Path) -> (BTreeSet<PathBuf>, Vec<PathBuf>) {
    let (mut files, mut links) = (BTreeSet::new(), Vec::new());
    let mut pending = sorted_entries(root);
    while let Some(path) = pending.pop() {
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            pending.extend(sorted_entries(&path));
        } else if meta.is_symlink() {
            links.push(path);
        } else if is_source(&path) {
            files.insert(path);
        }
    }
    (files, links)
}

/// `file` relative to the case directory `dir`, for a message.
fn relative(dir: &Path, file: &Path) -> String {
    file.strip_prefix(dir)
        .unwrap_or(file)
        .to_string_lossy()
        .into_owned()
}
