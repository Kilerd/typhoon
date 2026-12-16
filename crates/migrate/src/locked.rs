//! The locked list, `crates/migrate/exceptions.toml` (RFC-0015 §4.13 #1):
//! every source the rewriter does not handle, each with a kind and a reason.
//! `--check` accepts a source the rewriter reports only when an entry of the
//! same kind covers exactly that source, and fails on an entry that no
//! longer covers anything.
//!
//! An entry names a file and, but for a `.ty` file with a deliberate syntax
//! error, the line and the fingerprint of the source it covers, which the
//! rewriter prints with each report; each entry covers one report. A
//! program in a file the rewriter does not read is named by an anchor, a
//! text the file must hold exactly once, and only one entry may name it.

use std::path::Path;

use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::error::Error;

/// Why a source is on the locked list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Kind {
    /// A deliberate syntax error, as in many `tests/fail` cases.
    SyntaxError,
    /// A Rust format template that holds a program, filled in at run time.
    FormatTemplate,
    /// A program assembled by `concat!`.
    Concatenated,
    /// A piece of a program assembled at run time.
    Piece,
    /// A Rust string that may reach a sink, but other than as an argument
    /// of a call that surely names it: through a binding, a table, an
    /// index, a closure, a file, or a call the rewriter cannot confirm.
    /// Migrated by hand.
    Indirect,
    /// A Rust string that looks like a program but reaches no sink the
    /// rewriter knows: test data, or a program whose way to the compiler
    /// it does not follow, migrated by hand.
    Untraced,
    /// A program in a file the rewriter does not read, such as JavaScript.
    Embedded,
    /// A place §4.4 #5 changes, migrated by hand.
    Hand,
}

impl Kind {
    /// The name the list spells the kind with.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Kind::SyntaxError => "syntax-error",
            Kind::FormatTemplate => "format-template",
            Kind::Concatenated => "concatenated",
            Kind::Piece => "piece",
            Kind::Indirect => "indirect",
            Kind::Untraced => "untraced",
            Kind::Embedded => "embedded",
            Kind::Hand => "hand",
        }
    }
}

/// One entry.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    /// The file, relative to the repository root, with `/` separators.
    pub(crate) path: String,
    /// The line of the source or hand item; absent only for a `.ty` file's
    /// syntax error, which covers the whole file.
    pub(crate) line: Option<usize>,
    pub(crate) kind: Kind,
    /// The fingerprint of the source, required with a line.
    pub(crate) source: Option<String>,
    /// For an embedded program: a text the file holds exactly once.
    pub(crate) anchor: Option<String>,
    pub(crate) reason: String,
}

impl Entry {
    /// What is wrong with the entry, if anything.
    fn problem(&self) -> Option<&'static str> {
        let filled = |s: &Option<String>| s.as_deref().is_some_and(|s| !s.trim().is_empty());
        if self.reason.trim().is_empty() {
            return Some("has no reason");
        }
        if self.kind == Kind::Embedded {
            return match (self.line, &self.source, filled(&self.anchor)) {
                (None, None, true) => None,
                _ => Some("an embedded program needs an anchor, and no line or source"),
            };
        }
        if self.anchor.is_some() {
            return Some("only an embedded program has an anchor");
        }
        match (self.line, filled(&self.source)) {
            (Some(_), true) => None,
            (None, false) if self.source.is_none() && self.whole_file() => None,
            (None, _) => Some("only a `.ty` file's syntax error may cover the whole file"),
            (Some(_), false) => Some("an entry with a line needs the source's fingerprint"),
        }
    }

    fn whole_file(&self) -> bool {
        self.kind == Kind::SyntaxError && self.path.ends_with(".ty")
    }

    /// Whether the entry covers a reported source.
    fn covers(&self, found: &Found<'_>) -> bool {
        if self.path != found.path || self.kind != found.kind {
            return false;
        }
        match (self.line, &self.source) {
            (None, None) => self.whole_file(),
            (Some(line), Some(source)) => line == found.line && source == found.source,
            _ => false,
        }
    }
}

/// A source the rewriter reports, as an entry would name it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Found<'a> {
    pub(crate) path: &'a str,
    pub(crate) line: usize,
    pub(crate) kind: Kind,
    pub(crate) source: &'a str,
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
    /// Reads the list at `path`, rejecting an entry with no reason or with
    /// fields that do not fit its kind.
    pub(crate) fn read(path: &Path) -> Result<LockedList, Error> {
        let text = std::fs::read_to_string(path).map_err(|source| Error::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let file: File = toml::from_str(&text).map_err(|source| Error::Toml {
            path: path.to_path_buf(),
            source: Box::new(source),
        })?;
        let list = LockedList {
            entries: file.source,
        };
        list.validate().map_err(|(entry, problem)| Error::Locked {
            path: path.to_path_buf(),
            entry,
            problem,
        })?;
        Ok(list)
    }

    /// The first entry that is not well formed, with what is wrong with it.
    pub(crate) fn validate(&self) -> Result<(), (usize, &'static str)> {
        let named_before = |i: usize, e: &Entry| {
            self.entries.iter().take(i).any(|other| {
                other.path == e.path && other.anchor.is_some() && other.anchor == e.anchor
            })
        };
        let problem = |(i, e): (usize, &Entry)| {
            if let Some(problem) = e.problem() {
                return Some((i, problem));
            }
            named_before(i, e).then_some((i, "another entry names the same embedded program"))
        };
        match self.entries.iter().enumerate().find_map(problem) {
            Some(bad) => Err(bad),
            None => Ok(()),
        }
    }

    /// The index of the first entry not yet `taken` that covers `found`.
    pub(crate) fn covering(&self, found: &Found<'_>, taken: &[bool]) -> Option<usize> {
        self.entries
            .iter()
            .enumerate()
            .position(|(i, e)| !taken.get(i).copied().unwrap_or(false) && e.covers(found))
    }
}

/// The fingerprint by which an entry names a source: the first 16 hex
/// digits of the SHA-256 of its text.
pub(crate) fn fingerprint(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[cfg(test)]
#[path = "locked_tests.rs"]
mod tests;
