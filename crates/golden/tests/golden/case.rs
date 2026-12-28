//! The golden cases of the repository: where they are, and what each program
//! gets to run with.

use std::path::{Path, PathBuf};

use libtest_mimic::Failed;

use super::directives::{Directives, parse_directives};
use super::layout;
use super::scratch::Scratch;

/// What a `.ty` file asserts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    /// Must compile, run and print the `# expect:` lines.
    Run,
    /// Must fail to compile with diagnostics matching the `# error:` lines.
    Fail,
}

/// Every directory of cases, below the repository root, with the prefix of the
/// names of its cases.
pub(super) const SUITES: [(&str, &str, Kind); 3] = [
    ("tests/run", "run", Kind::Run),
    ("examples", "examples", Kind::Run),
    ("tests/fail", "fail", Kind::Fail),
];

/// One collected `.ty` file, or directory of modules.
#[derive(Debug, Clone)]
pub(super) struct Case {
    pub(super) name: String,
    /// The file, or the `main.ty` of a directory case.
    pub(super) path: PathBuf,
    pub(super) kind: Kind,
    pub(super) directives: Directives,
    /// Whether this is a directory case, compiled from its entry file with
    /// the modules around it.
    pub(super) dir: bool,
}

impl Case {
    /// The case that the directives in `source`, the text of `path`, describe.
    pub(super) fn new(name: String, path: PathBuf, kind: Kind, dir: bool, source: &str) -> Case {
        Case {
            name,
            path,
            kind,
            directives: parse_directives(source),
            dir,
        }
    }

    /// Reads the case whose entry file is `path`. A file that cannot be read
    /// makes a case that fails with the reason, rather than none at all.
    fn read(name: String, path: PathBuf, kind: Kind, dir: bool) -> Case {
        let source = std::fs::read_to_string(&path);
        let text = source.as_deref().unwrap_or_default();
        let mut case = Case::new(name, path, kind, dir, text);
        if let Err(err) = source {
            case.directives
                .malformed
                .push(format!("cannot read {}: {err}", case.path.display()));
        }
        case
    }

    /// Where the program runs (RFC-0010 §4.15 #3): always a fresh temporary
    /// directory under `scratch`. For a directory case, holds a copy of every
    /// file in the case's directory (`.ty` sources included); for a single-file
    /// case, empty. Build outputs are never placed inside it.
    pub(super) fn working_dir(&self, scratch: &Scratch) -> std::io::Result<PathBuf> {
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
    pub(super) fn stdin(&self) -> Result<Vec<u8>, Failed> {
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

/// Every golden case below the repository root `root`.
pub(super) fn collect(root: &Path) -> Vec<Case> {
    SUITES
        .iter()
        .flat_map(|&(dir, prefix, kind)| collect_dir(&root.join(dir), prefix, kind))
        .collect()
}

/// Collects every `.ty` file in `dir`, naming the cases `<prefix>/<stem>`,
/// and every subdirectory holding a `main.ty`, naming it `<prefix>/<dir>`.
/// A subdirectory without one is no case; [`layout::check`] reports it.
pub(super) fn collect_dir(dir: &Path, prefix: &str, kind: Kind) -> Vec<Case> {
    let mut cases = Vec::new();
    for path in sorted_entries(dir) {
        let is_dir = path.is_dir();
        let (entry, name) = if is_dir {
            (path.join("main.ty"), path.file_name())
        } else if is_source(&path) {
            (path.clone(), path.file_stem())
        } else {
            continue;
        };
        if entry.is_file()
            && let Some(name) = name
        {
            let name = format!("{prefix}/{}", name.to_string_lossy());
            cases.push(Case::read(name, entry, kind, is_dir));
        }
    }
    cases
}

/// Whether `path` is named like a Typhoon source file.
pub(super) fn is_source(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "ty")
}

/// The entries of the directory `dir`, sorted by name; none when it cannot be
/// listed, which the manifest check reports for the directories of [`SUITES`].
pub(super) fn sorted_entries(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    paths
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
