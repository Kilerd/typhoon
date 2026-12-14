//! What an import path names (RFC-0005 §4.2 #2–#4).

use typhoon_ast::{Ident, Path};
use typhoon_diag::Diagnostic;

use crate::graph::{LoadMode, Loader};
use crate::provider::EntryKind;

/// The names of the builtin traits, which no path segment may be
/// (RFC-0005 §4.2 #2).
const BUILTIN_TRAITS: [&str; 11] = [
    "Eq", "Ord", "Hash", "Repr", "Add", "Sub", "Mul", "Div", "FloorDiv", "Mod", "Neg",
];

/// What an import path names.
pub(crate) enum Target {
    /// The module at this path.
    Module(String),
    /// An item of the module at this path.
    Item(String),
    /// A virtual standard library path (`std`, `std.io`, `std.io.IoError`, ...).
    Std,
}

impl Loader<'_> {
    /// The module or the item of a module `path` names, or `None` after
    /// reporting why it names neither.
    pub(crate) fn resolve(&mut self, path: &Path) -> Option<Target> {
        if self.mode == LoadMode::SingleSource {
            return self.resolve_single_source(path);
        }
        if !self.valid_segments(path) {
            return None;
        }
        // RFC-0006 §4.1 #1, §4.7 #1: `std` paths are virtual and never touch
        // the `SourceProvider`.
        if path.first().as_str() == "std" {
            return Some(Target::Std);
        }
        let segments: Vec<&str> = path.segments.iter().map(|s| s.as_str()).collect();
        let module_file = format!("{}.ty", segments.join("/"));
        if self.has_file(&module_file) {
            return Some(Target::Module(segments.join(".")));
        }
        if let [parent @ .., _] = segments.as_slice()
            && !parent.is_empty()
            && self.has_file(&format!("{}.ty", parent.join("/")))
        {
            return Some(Target::Item(parent.join(".")));
        }
        self.not_found(path, &segments);
        None
    }

    /// Resolution in single-source mode (RFC-0012 §4.2 #2, §4.7 #2):
    /// `std.*` paths (including bare `std` and invalid-segment `std.*`) are
    /// handed to `sema` as [`Target::Std`] without diagnostics, and non-`std`
    /// paths stay `ImportKind::Unresolved` without touching `SourceProvider`.
    fn resolve_single_source(&self, path: &Path) -> Option<Target> {
        (path.first().as_str() == "std").then_some(Target::Std)
    }

    /// Whether every segment of `path` may name a module or an item,
    /// reporting the first that may not.
    fn valid_segments(&mut self, path: &Path) -> bool {
        let Some((segment, why)) = first_invalid_segment(path) else {
            return true;
        };
        let text = segment.as_str();
        self.diags.push(
            Diagnostic::error(format!("`{text}` cannot appear in an import path"))
                .with_label(segment.span, format!("`{text}` is {why}")),
        );
        false
    }

    /// Reports a path that names no module and no item of one (§4.2 #4).
    fn not_found(&mut self, path: &Path, segments: &[&str]) {
        let text = path.text();
        let module_file = format!("{}.ty", segments.join("/"));
        let mut diag = if let [parent @ .., _] = segments
            && !parent.is_empty()
        {
            let parent_file = format!("{}.ty", parent.join("/"));
            let mut diag = Diagnostic::error(format!("cannot find module or item `{text}`"))
                .with_label(path.span(), "no module or item at this path")
                .with_note(format!(
                    "neither the module file `{module_file}` nor the parent module file \
                     `{parent_file}` exists"
                ));
            if let Some(help) = self.case_help(&parent_file) {
                diag = diag.with_help(help);
            }
            diag
        } else {
            Diagnostic::error(format!("cannot find module `{text}`"))
                .with_label(path.span(), "no module at this path")
                .with_note(format!("no file `{module_file}` exists"))
        };
        if let Some(help) = self.case_help(&module_file) {
            diag = diag.with_help(help);
        }
        if let Some(help) = self.directory_help(segments) {
            diag = diag.with_help(help);
        }
        if let [owner @ .., ty, member] = segments
            && !owner.is_empty()
            && self.has_file(&format!("{}.ty", owner.join("/")))
        {
            let owner = owner.join(".");
            diag = diag.with_help(format!(
                "methods and associated functions cannot be imported; write \
                 `import {owner}.{ty}` and call `{ty}.{member}(...)`"
            ));
        }
        self.diags.push(diag);
    }

    /// The help for a file `rel` whose first directory or file name that is
    /// missing exists in another case (§4.2 #3).
    fn case_help(&mut self, rel: &str) -> Option<String> {
        let segments: Vec<&str> = rel.split('/').collect();
        for (at, name) in segments.iter().enumerate() {
            let (kind, noun) = if at + 1 == segments.len() {
                (EntryKind::File, "file")
            } else {
                (EntryKind::Dir, "directory")
            };
            let entries = self.listing(&segments[..at].join("/"))?;
            if entries.iter().any(|e| e.kind == kind && e.name == *name) {
                continue;
            }
            let other = entries
                .iter()
                .find(|e| e.kind == kind && e.name.eq_ignore_ascii_case(name))?;
            return Some(format!(
                "a {noun} named `{}` exists; module names are case-sensitive",
                other.name
            ));
        }
        None
    }

    /// The help for a path that names a directory without a module file:
    /// the modules inside it.
    fn directory_help(&mut self, segments: &[&str]) -> Option<String> {
        let dir = segments.join("/");
        let module = self
            .listing(&dir)?
            .iter()
            .filter(|e| e.kind == EntryKind::File)
            .filter_map(|e| e.name.strip_suffix(".ty"))
            .min()?
            .to_string();
        Some(format!(
            "`{dir}` is a directory; import a module in it, such as `import {}.{module}`",
            segments.join(".")
        ))
    }
}

/// Returns the first disallowed segment of `path` (`self`, `Self`, or a builtin
/// trait name) together with the reason string for diagnostics (RFC-0005 §4.2 #2).
fn first_invalid_segment(path: &Path) -> Option<(&Ident, &'static str)> {
    for segment in &path.segments {
        let text = segment.as_str();
        if BUILTIN_TRAITS.contains(&text) {
            return Some((segment, "the name of a builtin trait"));
        }
        if text == "self" || text == "Self" {
            return Some((segment, "a keyword"));
        }
    }
    None
}
