//! The locked list, `crates/migrate/exceptions.toml` (RFC-0015 §4.13 #1):
//! every source the rewriter does not handle, each with a kind and a reason.
//! `--check` accepts a source that does not parse, a format template, or a
//! hand item only when an entry covers it, and fails on an entry that no
//! longer covers anything.

use std::path::Path;

use serde::Deserialize;

use crate::error::Error;

/// Why a source is on the locked list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Kind {
    /// A deliberate syntax error, as in many `tests/fail` cases.
    SyntaxError,
    /// A Rust format template, filled in at run time.
    FormatTemplate,
    /// A program assembled from several Rust literals.
    Concatenated,
    /// A program in a file the rewriter does not read, such as JavaScript.
    Embedded,
    /// A place §4.4 #5 changes, migrated by hand.
    Hand,
}

/// One entry: a whole file, or the source starting on one line of it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    /// The file, relative to the repository root, with `/` separators.
    pub(crate) path: String,
    /// The line of the source or hand item; the whole file when absent.
    pub(crate) line: Option<usize>,
    pub(crate) kind: Kind,
    pub(crate) reason: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    source: Vec<Entry>,
}

/// The locked list.
#[derive(Debug, Clone, Default)]
pub(crate) struct LockedList {
    pub(crate) entries: Vec<Entry>,
}

impl LockedList {
    /// Reads the list at `path`.
    pub(crate) fn read(path: &Path) -> Result<LockedList, Error> {
        let text = std::fs::read_to_string(path).map_err(|source| Error::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let file: File = toml::from_str(&text).map_err(|source| Error::Toml {
            path: path.to_path_buf(),
            source: Box::new(source),
        })?;
        Ok(LockedList {
            entries: file.source,
        })
    }

    /// The index of the entry that covers a problem at `line` of `path`: an
    /// entry for that line, or else one for the whole file.
    pub(crate) fn covering(&self, path: &str, line: usize) -> Option<usize> {
        let on_path = |e: &&Entry| e.path == path;
        let exact = self
            .entries
            .iter()
            .position(|e| on_path(&e) && e.line == Some(line));
        exact.or_else(|| {
            self.entries
                .iter()
                .position(|e| on_path(&e) && e.line.is_none())
        })
    }
}
