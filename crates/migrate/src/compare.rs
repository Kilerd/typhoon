//! `typhoon-migrate compare BASE HEAD --exceptions FILE` (RFC-0015 §4.12):
//! every difference between two manifests must be listed, with a reason, in
//! the PR's comparison exceptions, and every listed exception must still
//! match a difference.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

use serde::Deserialize;

use crate::error::Error;
use crate::manifest::Manifest;

/// The pseudo-entry under which the runtimes' hashes are compared.
const RUNTIME_ENTRY: &str = "runtime";

/// How an entry or an artifact differs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Change {
    Added,
    Removed,
    Changed,
}

impl Change {
    fn as_str(self) -> &'static str {
        match self {
            Change::Added => "added",
            Change::Removed => "removed",
            Change::Changed => "changed",
        }
    }
}

/// One difference between the base and the head.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Difference {
    pub(crate) entry: String,
    /// The artifact; `None` when the whole entry was added or removed.
    pub(crate) artifact: Option<String>,
    pub(crate) change: Change,
    /// The first differing line of a changed artifact.
    pub(crate) detail: String,
}

/// One listed exception: the difference it allows, and why.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Exception {
    pub(crate) entry: String,
    /// The artifact; absent for a whole entry that was added or removed.
    pub(crate) artifact: Option<String>,
    pub(crate) change: Change,
    pub(crate) reason: String,
}

impl Exception {
    /// Whether the exception allows `diff`: the same entry, change, and
    /// artifact, so that an exception for a whole entry never allows a
    /// change to one of its artifacts.
    fn allows(&self, diff: &Difference) -> bool {
        self.entry == diff.entry && self.change == diff.change && self.artifact == diff.artifact
    }

    /// What is wrong with the exception, if anything.
    fn problem(&self) -> Option<&'static str> {
        if self.reason.trim().is_empty() {
            Some("has no reason")
        } else if self.artifact.is_none() && self.change == Change::Changed {
            Some("a whole entry is only `added` or `removed`; name the changed artifact")
        } else {
            None
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExceptionFile {
    #[serde(default)]
    difference: Vec<Exception>,
}

/// Reads the comparison exceptions at `path`.
pub(crate) fn read_exceptions(path: &Path) -> Result<Vec<Exception>, Error> {
    let text = std::fs::read_to_string(path).map_err(|source| Error::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let file: ExceptionFile = toml::from_str(&text).map_err(|source| Error::Toml {
        path: path.to_path_buf(),
        source: Box::new(source),
    })?;
    for (index, exception) in file.difference.iter().enumerate() {
        if let Some(problem) = exception.problem() {
            return Err(Error::Manifest {
                what: format!("{}: difference {}", path.display(), index + 1),
                problem: problem.to_string(),
            });
        }
    }
    Ok(file.difference)
}

/// Every difference between `base` and `head`, sorted.
pub(crate) fn differences(base: &Manifest, head: &Manifest) -> Vec<Difference> {
    let mut out = Vec::new();
    diff_artifacts(RUNTIME_ENTRY, &base.runtimes, &head.runtimes, &mut out);
    let names: BTreeSet<&String> = base.entries.keys().chain(head.entries.keys()).collect();
    for name in names {
        match (base.entries.get(name), head.entries.get(name)) {
            (Some(old), Some(new)) => diff_artifacts(name, old, new, &mut out),
            (old, _) => out.push(Difference {
                entry: name.clone(),
                artifact: None,
                change: if old.is_some() {
                    Change::Removed
                } else {
                    Change::Added
                },
                detail: String::new(),
            }),
        }
    }
    out.sort();
    out
}

fn diff_artifacts(
    entry: &str,
    old: &BTreeMap<String, String>,
    new: &BTreeMap<String, String>,
    out: &mut Vec<Difference>,
) {
    let keys: BTreeSet<&String> = old.keys().chain(new.keys()).collect();
    for key in keys {
        let (change, detail) = match (old.get(key), new.get(key)) {
            (Some(a), Some(b)) if a == b => continue,
            (Some(a), Some(b)) => (Change::Changed, first_difference(a, b)),
            (Some(_), None) => (Change::Removed, String::new()),
            (None, _) => (Change::Added, String::new()),
        };
        out.push(Difference {
            entry: entry.to_string(),
            artifact: Some(key.clone()),
            change,
            detail,
        });
    }
}

/// `line N: <base> | <head>` for the first line where `a` and `b` differ.
fn first_difference(a: &str, b: &str) -> String {
    let mut old = a.lines();
    let mut new = b.lines();
    let mut line = 1;
    loop {
        match (old.next(), new.next()) {
            (Some(x), Some(y)) if x == y => line += 1,
            (x, y) => {
                let clip = |s: Option<&str>| {
                    let s = s.unwrap_or("<end>");
                    s.chars().take(120).collect::<String>()
                };
                return format!("line {line}: `{}` became `{}`", clip(x), clip(y));
            }
        }
    }
}

/// The comparison's verdict.
#[derive(Debug, Clone, Default)]
pub(crate) struct Outcome {
    /// Each difference with the index of the exception that allows it.
    pub(crate) differences: Vec<(Difference, Option<usize>)>,
    /// Exceptions that match no difference.
    pub(crate) stale: Vec<usize>,
}

impl Outcome {
    pub(crate) fn is_clean(&self) -> bool {
        self.stale.is_empty() && self.differences.iter().all(|(_, e)| e.is_some())
    }
}

/// Matches every difference against `exceptions`.
pub(crate) fn judge(differences: Vec<Difference>, exceptions: &[Exception]) -> Outcome {
    let differences: Vec<(Difference, Option<usize>)> = differences
        .into_iter()
        .map(|diff| {
            let allowed = exceptions.iter().position(|e| e.allows(&diff));
            (diff, allowed)
        })
        .collect();
    let stale = (0..exceptions.len())
        .filter(|&i| !differences.iter().any(|(_, e)| *e == Some(i)))
        .collect();
    Outcome { differences, stale }
}

/// A Markdown report of `outcome`, for the terminal and the CI summary.
pub(crate) fn report(outcome: &Outcome, exceptions: &[Exception], entries: usize) -> String {
    let unexpected = outcome.differences.iter().filter(|(_, e)| e.is_none());
    let mut out = format!(
        "### Manifest comparison\n\n{entries} entries; {} differences, {} unexpected; {} stale exceptions\n",
        outcome.differences.len(),
        unexpected.count(),
        outcome.stale.len()
    );
    if !outcome.differences.is_empty() {
        out.push_str("\n| entry | artifact | change | verdict |\n|---|---|---|---|\n");
    }
    for (diff, allowed) in &outcome.differences {
        let verdict = match allowed.and_then(|i| exceptions.get(i)) {
            Some(exception) => format!("listed: {}", exception.reason),
            None => format!("**unexpected** {}", diff.detail),
        };
        let _ = writeln!(
            out,
            "| `{}` | {} | {} | {} |",
            diff.entry,
            diff.artifact
                .as_deref()
                .map_or("(entry)".to_string(), |a| format!("`{a}`")),
            diff.change.as_str(),
            verdict.replace('|', "\\|")
        );
    }
    for &index in &outcome.stale {
        if let Some(exception) = exceptions.get(index) {
            let _ = writeln!(
                out,
                "\nstale exception: `{}` {} matches no difference",
                exception.entry,
                exception.change.as_str()
            );
        }
    }
    out
}

#[cfg(test)]
#[path = "compare_tests.rs"]
mod tests;
