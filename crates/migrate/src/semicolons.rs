//! `typhoon-migrate semicolons [--check] [PATH...]` (RFC-0015 §4.13 #1):
//! adds the `;` that ends every simple statement, `import`, `const`, and
//! bodiless signature, in every Typhoon source of the given files and
//! directories, and reports what it cannot migrate.

use std::path::{Component, Path, PathBuf};

use typhoon_diag::{Diagnostics, FileId};

use crate::edits;
use crate::error::Error;
use crate::locked::{self, Found as Covered, Kind, LockedList};
use crate::sinks::Wrapper;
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
    pub(crate) kind: Kind,
    /// The fingerprint of the source, by which an entry names it.
    pub(crate) source: String,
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
        let found = migrate_file(path, &rel, *kind, opts.check)?;
        if found.inserted > 0 {
            report.edited.push((rel.clone(), found.inserted));
        }
        for finding in found.findings {
            let source = locked::fingerprint(&finding.text);
            let locked = opts.locked.covering(&Covered {
                path: &rel,
                line: finding.line,
                kind: finding.kind,
                source: &source,
            });
            report.problems.push(Problem {
                path: rel.clone(),
                line: finding.line,
                what: finding.what.to_string(),
                kind: finding.kind,
                source,
                locked,
            });
        }
    }
    report.stale = stale_entries(opts, &files, &report.problems)?;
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

/// A place in a file that the rewriter reports, and the text that
/// identifies it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Finding {
    line: usize,
    kind: Kind,
    what: &'static str,
    text: String,
}

/// What one file needs.
struct FileResult {
    inserted: usize,
    findings: Vec<Finding>,
}

/// Migrates one file, `rel` from the root, writing it unless `check`.
fn migrate_file(path: &Path, rel: &str, kind: FileKind, check: bool) -> Result<FileResult, Error> {
    let io = |source| Error::Io {
        path: path.to_path_buf(),
        source,
    };
    let text = std::fs::read_to_string(path).map_err(io)?;
    let before = units::sources(kind, rel, &text);
    let mut inserts = Vec::new();
    let mut findings: Vec<Finding> = before
        .notes
        .iter()
        .map(|note| Finding {
            line: note.line,
            kind: note.kind,
            what: note.what,
            text: note.text.clone(),
        })
        .collect();
    for unit in &before.units {
        let found = inspect(unit, &text);
        inserts.extend(found.inserts);
        findings.extend(found.findings);
    }
    findings.sort_by_key(|f| f.line);
    inserts.sort_unstable();
    inserts.dedup();
    if inserts.is_empty() {
        return Ok(FileResult {
            inserted: 0,
            findings,
        });
    }
    let mut new_text = text.clone();
    for &at in inserts.iter().rev() {
        if !new_text.is_char_boundary(at) {
            return Err(Error::Rewrite {
                path: path.to_path_buf(),
                line: units::line_of(&text, at),
                problem: "has a statement end inside a character",
            });
        }
        new_text.insert(at, ';');
    }
    verify(path, (rel, kind), &before.units, &new_text)?;
    if !check {
        std::fs::write(path, &new_text).map_err(io)?;
    }
    Ok(FileResult {
        inserted: inserts.len(),
        findings,
    })
}

/// What one source needs: file offsets of `;`, and what it reports.
#[derive(Default)]
struct Found {
    inserts: Vec<usize>,
    findings: Vec<Finding>,
}

fn parses(text: &str) -> Option<typhoon_ast::Module> {
    let mut diags = Diagnostics::new();
    let module = typhoon_parser::parse_module(FileId(0), text, &mut diags);
    (!diags.has_errors()).then_some(module)
}

/// Whether `text` parses and then needs a `;`.
fn needs_semicolon(text: &str) -> bool {
    parses(text).is_some_and(|module| !edits::scan(&module, text).inserts.is_empty())
}

/// Whether a string that is built into a program may hold part of one: it
/// looks like a program, or it parses (as a module, or as statements other
/// than one bare word or path, such as `geo/shapes.ty` or a scratch
/// directory's `memory-check`) and then needs a `;`.
fn holds_program(text: &str) -> bool {
    let (prefix, suffix) = Wrapper::Main.parts();
    let word = text
        .trim()
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | '-' | '/'));
    units::looks_like_typhoon(text)
        || needs_semicolon(text)
        || (!word && needs_semicolon(&format!("{prefix}{text}{suffix}")))
}

fn inspect(unit: &Unit, file_text: &str) -> Found {
    let mut found = Found::default();
    let mut report = |kind, what| {
        found.findings.push(Finding {
            line: unit.line,
            kind,
            what,
            text: unit.own().to_string(),
        });
    };
    let own = unit.own();
    match unit.origin {
        Origin::Piece if holds_program(own) => {
            report(Kind::Piece, "a piece of a program built at run time");
        }
        Origin::Shared if holds_program(own) => report(
            Kind::Piece,
            "a string used both as a program and as a piece of one, or as two kinds of source",
        ),
        Origin::Unknown if needs_semicolon(own) => report(
            Kind::Untraced,
            "a string that parses as a module is not passed to a known source helper",
        ),
        Origin::Unknown if parses(own).is_none() && units::looks_like_typhoon(own) => report(
            Kind::Untraced,
            "a string that looks like a program is not passed to a known source helper",
        ),
        Origin::Source | Origin::Named => return rewrite(unit, file_text),
        Origin::Piece | Origin::Shared | Origin::Unknown => {}
    }
    found
}

/// The edits of a source that must parse, or of a named string when it
/// parses.
fn rewrite(unit: &Unit, file_text: &str) -> Found {
    let mut found = Found::default();
    let Some(module) = parses(&unit.text) else {
        if unit.origin == Origin::Source || units::looks_like_typhoon(unit.own()) {
            found.findings.push(Finding {
                line: unit.line,
                kind: Kind::SyntaxError,
                what: "the source does not parse",
                text: unit.own().to_string(),
            });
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
        let line = units::line_of(file_text, at);
        // The item is its line without any `;`, so that the `;` the
        // rewriter adds to it leaves its entry in force until it is
        // migrated by hand.
        let text = file_text.lines().nth(line - 1).unwrap_or_default();
        found.findings.push(Finding {
            line,
            kind: Kind::Hand,
            what: item.what,
            text: text.trim().replace(';', ""),
        });
    }
    found
}

/// Checks that every source of `path` (`rel` from the root, of `kind`)
/// that parsed before the edits keeps its role, still parses, and needs no
/// further `;`, so that a second run changes nothing.
fn verify(
    path: &Path,
    (rel, kind): (&str, FileKind),
    before: &[Unit],
    new_text: &str,
) -> Result<(), Error> {
    let after = units::sources(kind, rel, new_text).units;
    let fail = |line, problem| Error::Rewrite {
        path: path.to_path_buf(),
        line,
        problem,
    };
    if after.len() != before.len() {
        return Err(fail(1, "holds a different number of sources"));
    }
    for (old, new) in before.iter().zip(&after) {
        if old.origin != new.origin {
            return Err(fail(new.line, "is used differently"));
        }
        if !matches!(old.origin, Origin::Source | Origin::Named) || parses(&old.text).is_none() {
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
/// exists, an embedded program whose anchor is gone, an entry that covers
/// no problem of a file the run read, and, when the whole repository is
/// read, an entry for a file the rewriter does not read.
fn stale_entries(
    opts: &Options,
    files: &[(PathBuf, FileKind)],
    problems: &[Problem],
) -> Result<Vec<(usize, &'static str)>, Error> {
    let read: Vec<String> = files.iter().map(|(p, _)| relative(&opts.root, p)).collect();
    let mut stale = Vec::new();
    for (index, entry) in opts.locked.entries.iter().enumerate() {
        let file = opts.root.join(&entry.path);
        if !file.is_file() {
            stale.push((index, "the file no longer exists"));
        } else if entry.kind == Kind::Embedded {
            let text = std::fs::read_to_string(&file).map_err(|source| Error::Io {
                path: file.clone(),
                source,
            })?;
            let anchor = entry.anchor.as_deref().unwrap_or_default();
            if anchor.is_empty() || text.matches(anchor).count() != 1 {
                stale.push((index, "the file does not hold the anchor exactly once"));
            }
        } else if read.contains(&entry.path) {
            if !problems.iter().any(|p| p.locked == Some(index)) {
                stale.push((index, "the entry covers no source the rewriter reports"));
            }
        } else if opts.paths.is_empty() {
            stale.push((index, "the rewriter does not read the file"));
        }
    }
    Ok(stale)
}

#[cfg(test)]
#[path = "semicolons_tests.rs"]
mod tests;
