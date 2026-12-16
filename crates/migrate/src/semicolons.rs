//! `typhoon-migrate semicolons [--check] [PATH...]` (RFC-0015 §4.13 #1):
//! adds the `;` that ends every simple statement, `import`, `const`, and
//! bodiless signature, in every Typhoon source of the given files and
//! directories, and reports what it cannot migrate.

use std::path::{Component, Path, PathBuf};

use typhoon_diag::{Diagnostics, FileId};

use crate::edits;
use crate::error::Error;
use crate::locked::LockedList;
use crate::units::{self, FileKind, Origin, Unit};

/// Directories the walk never enters. `crates/migrate` holds the tool's own
/// test inputs, which keep the old syntax on purpose.
const SKIPPED_DIRS: &[&str] = &[".git", "target", "node_modules", "crates/migrate"];

/// The Markdown files whose `typhoon` blocks are migrated.
const MARKDOWN_FILES: &[&str] = &["README.md", "docs/DESIGN.md"];

/// What a command line asks for.
#[derive(Debug, Clone)]
pub(crate) struct Options {
    /// The repository root, against which paths are reported.
    pub(crate) root: PathBuf,
    /// The files and directories to migrate; the whole repository if empty.
    pub(crate) paths: Vec<PathBuf>,
    /// Report what would change instead of changing it.
    pub(crate) check: bool,
    /// The locked list.
    pub(crate) locked: LockedList,
}

/// A source the rewriter does not migrate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Problem {
    /// The file, relative to the root.
    pub(crate) path: String,
    /// The line the source or the hand item starts on.
    pub(crate) line: usize,
    pub(crate) what: String,
    /// The locked-list entry that covers it.
    pub(crate) locked: Option<usize>,
}

/// What a run found.
#[derive(Debug, Clone, Default)]
pub(crate) struct Report {
    /// The files that get a `;`, with how many.
    pub(crate) edited: Vec<(String, usize)>,
    pub(crate) problems: Vec<Problem>,
    /// Locked-list entries that cover nothing, with why.
    pub(crate) stale: Vec<(usize, &'static str)>,
}

impl Report {
    /// Whether `--check` passes: no edit to make, no problem off the
    /// locked list, and no stale entry.
    pub(crate) fn is_clean(&self) -> bool {
        self.edited.is_empty()
            && self.problems.iter().all(|p| p.locked.is_some())
            && self.stale.is_empty()
    }
}

/// Migrates (or with `check`, inspects) every source under `opts.paths`.
pub(crate) fn run(opts: &Options) -> Result<Report, Error> {
    let mut files = Vec::new();
    let roots = if opts.paths.is_empty() {
        vec![opts.root.clone()]
    } else {
        opts.paths.clone()
    };
    for path in &roots {
        collect(&opts.root, path, true, &mut files)?;
    }
    files.sort();
    files.dedup();
    let mut report = Report::default();
    for (path, kind) in &files {
        let rel = relative(&opts.root, path);
        let found = migrate_file(path, *kind, opts.check)?;
        if found.inserted > 0 {
            report.edited.push((rel.clone(), found.inserted));
        }
        for (line, what) in found.problems {
            let locked = opts.locked.covering(&rel, line);
            report.problems.push(Problem {
                path: rel.clone(),
                line,
                what,
                locked,
            });
        }
    }
    report.stale = stale_entries(opts, &files, &report.problems);
    Ok(report)
}

/// Adds `path` to `files`, or every source file below it. An explicit file
/// is read whatever its name; a walk reads `.ty` and `.rs` files and the
/// two Markdown files.
fn collect(
    root: &Path,
    path: &Path,
    explicit: bool,
    files: &mut Vec<(PathBuf, FileKind)>,
) -> Result<(), Error> {
    let io = |source| Error::Io {
        path: path.to_path_buf(),
        source,
    };
    let meta = std::fs::symlink_metadata(path).map_err(io)?;
    let rel = relative(root, path);
    if meta.is_dir() {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
        if SKIPPED_DIRS
            .iter()
            .any(|d| *d == rel || name.as_deref() == Some(d))
        {
            return Ok(());
        }
        for entry in std::fs::read_dir(path).map_err(io)? {
            collect(root, &entry.map_err(io)?.path(), false, files)?;
        }
        return Ok(());
    }
    if !meta.is_file() {
        return Ok(());
    }
    let kind = match path.extension().and_then(|e| e.to_str()) {
        Some("ty") => FileKind::Typhoon,
        Some("rs") => FileKind::Rust,
        Some("md") if explicit || MARKDOWN_FILES.contains(&rel.as_str()) => FileKind::Markdown,
        _ => return Ok(()),
    };
    files.push((path.to_path_buf(), kind));
    Ok(())
}

/// `path` relative to `root`, with `/` separators and without `.`
/// components, as the locked list spells it.
fn relative(root: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    let parts: Vec<String> = rel
        .components()
        .filter(|c| *c != Component::CurDir)
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    parts.join("/")
}

/// What one file needs.
struct FileResult {
    inserted: usize,
    problems: Vec<(usize, String)>,
}

/// Migrates one file, writing it unless `check`.
fn migrate_file(path: &Path, kind: FileKind, check: bool) -> Result<FileResult, Error> {
    let io = |source| Error::Io {
        path: path.to_path_buf(),
        source,
    };
    let text = std::fs::read_to_string(path).map_err(io)?;
    let before = units::units(kind, &text);
    let mut inserts = Vec::new();
    let mut problems = Vec::new();
    for unit in &before {
        let found = inspect(unit, &text);
        inserts.extend(found.inserts);
        problems.extend(found.problems);
    }
    inserts.sort_unstable();
    inserts.dedup();
    if inserts.is_empty() {
        return Ok(FileResult {
            inserted: 0,
            problems,
        });
    }
    let mut new_text = text.clone();
    for &at in inserts.iter().rev() {
        if !new_text.is_char_boundary(at) {
            return Err(Error::Rewrite {
                path: path.to_path_buf(),
                line: 1,
                problem: "has a statement end inside a character",
            });
        }
        new_text.insert(at, ';');
    }
    verify(path, kind, &before, &new_text)?;
    if !check {
        std::fs::write(path, &new_text).map_err(io)?;
    }
    Ok(FileResult {
        inserted: inserts.len(),
        problems,
    })
}

/// What one source needs: file offsets of `;`, and problems by line.
struct Found {
    inserts: Vec<usize>,
    problems: Vec<(usize, String)>,
}

fn parses(text: &str) -> Option<typhoon_ast::Module> {
    let mut diags = Diagnostics::new();
    let module = typhoon_parser::parse_module(FileId(0), text, &mut diags);
    (!diags.has_errors()).then_some(module)
}

fn inspect(unit: &Unit, file_text: &str) -> Found {
    let mut found = Found {
        inserts: Vec::new(),
        problems: Vec::new(),
    };
    let problem = |what: &str| (unit.line, what.to_string());
    match unit.origin {
        Origin::FormatTemplate => {
            found
                .problems
                .push(problem("a format template holds a program"));
            return found;
        }
        Origin::Concatenated => {
            found
                .problems
                .push(problem("a program is split over several literals"));
            return found;
        }
        _ => {}
    }
    let Some(module) = parses(&unit.text) else {
        if unit.origin != Origin::RustString || units::looks_like_typhoon(&unit.text) {
            found.problems.push(problem("the source does not parse"));
        }
        return found;
    };
    let scan = edits::scan(&module, &unit.text);
    found
        .inserts
        .extend(scan.inserts.iter().filter_map(|&at| unit.file_offset(at)));
    for item in scan.hand {
        let at = unit
            .file_offset(item.at + 1)
            .map_or(0, |end| end.saturating_sub(1));
        let line = file_text.as_bytes()[..at.min(file_text.len())]
            .iter()
            .filter(|&&b| b == b'\n')
            .count()
            + 1;
        found.problems.push((line, item.what.to_string()));
    }
    found
}

/// Checks that every source that parsed before the edits still parses and
/// needs no further `;`, so that a second run changes nothing.
fn verify(path: &Path, kind: FileKind, before: &[Unit], new_text: &str) -> Result<(), Error> {
    let after = units::units(kind, new_text);
    let fail = |line, problem| Error::Rewrite {
        path: path.to_path_buf(),
        line,
        problem,
    };
    if after.len() != before.len() {
        return Err(fail(1, "holds a different number of sources"));
    }
    for (old, new) in before.iter().zip(&after) {
        if matches!(old.origin, Origin::FormatTemplate | Origin::Concatenated) {
            continue;
        }
        if parses(&old.text).is_none() {
            continue;
        }
        let Some(module) = parses(&new.text) else {
            return Err(fail(new.line, "does not parse"));
        };
        if !edits::scan(&module, &new.text).inserts.is_empty() {
            return Err(fail(new.line, "still lacks a `;`"));
        }
    }
    Ok(())
}

/// The locked-list entries that cover nothing: a file that no longer
/// exists, or a file the run read in which the entry covers no problem.
fn stale_entries(
    opts: &Options,
    files: &[(PathBuf, FileKind)],
    problems: &[Problem],
) -> Vec<(usize, &'static str)> {
    let read: Vec<String> = files.iter().map(|(p, _)| relative(&opts.root, p)).collect();
    let mut stale = Vec::new();
    for (index, entry) in opts.locked.entries.iter().enumerate() {
        if !opts.root.join(&entry.path).exists() {
            stale.push((index, "the file no longer exists"));
        } else if read.contains(&entry.path) && !problems.iter().any(|p| p.locked == Some(index)) {
            stale.push((index, "the entry covers no source the rewriter reports"));
        }
    }
    stale
}

#[cfg(test)]
#[path = "semicolons_tests.rs"]
mod tests;
