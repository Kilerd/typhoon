//! The layouts in which a golden case could silently not run (RFC-0005
//! §4.7 #2), which the manifest meta-test rejects: a subdirectory without a
//! `main.ty`, a `foo.ty` beside a `foo/` case, a directive outside a case's
//! `main.ty`, a module its `main.ty` never reaches, and an `import` in a
//! single-file case, whose root would be the shared test directory.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use typhoon_diag::{Diagnostics, SourceMap};
use typhoon_loader::FsProvider;

use super::{Directives, parse_directives};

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

/// The directives and the reach of the modules of the directory case `dir`.
fn check_case_dir(dir: &Path, case: &str, problems: &mut Vec<String>) {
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

/// A single-file case may not import: its root would be the directory every
/// other case shares.
fn check_file_case(path: &Path, prefix: &str, problems: &mut Vec<String>) {
    let source = std::fs::read_to_string(path).unwrap_or_default();
    let mut sources = SourceMap::new();
    let file = sources.add(path.to_string_lossy(), source.as_str());
    let module = typhoon_parser::parse_module(file, &source, &mut Diagnostics::new());
    if !module.imports.is_empty() {
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        problems.push(format!(
            "{prefix}/{stem}: a single-file case cannot import, since its root would be the \
             shared test directory; make it a directory case with a main.ty"
        ));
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
