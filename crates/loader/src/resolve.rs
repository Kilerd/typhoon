//! What an import path names (RFC-0005 §4.2 #2–#4).

use typhoon_ast::{Ident, Item, Path};
use typhoon_diag::{Diagnostic, Diagnostics, SourceMap};
use typhoon_std_sources::{StdSourceModule, invalid_import_segment_reason};

use crate::graph::{LoadMode, Loader};
use crate::provider::EntryKind;

/// What an import path names.
pub(crate) enum Target {
    /// The user module at this path.
    Module(String),
    /// An item of the user module at this path.
    Item(String),
    /// An embedded source `std` module (RFC-0012 §4.2 #2).
    StdSourceModule(&'static StdSourceModule),
    /// An item of an embedded source `std` module (RFC-0012 §4.2 #2).
    StdSourceItem(&'static StdSourceModule),
    /// A virtual or unknown `std` path (`std`, `std.io`, `std.io.IoError`, ...).
    Std,
}

impl Loader<'_> {
    /// The module or the item of a module `path` names, or `None` after
    /// reporting why it names neither.
    pub(crate) fn resolve(
        &mut self,
        path: &Path,
        current_module: &str,
        current_is_std: bool,
    ) -> Option<Target> {
        if current_is_std && path.first().as_str() != "std" {
            let target = path.text();
            self.diags.push(
                Diagnostic::error(format!(
                    "standard library module `{current_module}` cannot import non-`std` module `{target}`"
                ))
                .with_label(
                    path.span(),
                    "standard library modules may only import `std` modules",
                ),
            );
            return None;
        }
        if self.mode == LoadMode::SingleSource {
            return self.resolve_single_source(path);
        }
        if !self.valid_segments(path) {
            return None;
        }
        // RFC-0006 §4.1 #1, RFC-0012 §4.2 #1–#2: `std` paths resolve strictly
        // against the embedded source table then the virtual table, never
        // touching `SourceProvider`.
        if path.first().as_str() == "std" {
            return self.resolve_std_source(path);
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
    /// invalid-segment `std.*` paths are handed to `sema` as [`Target::Std`]
    /// without diagnostics, valid `std.*` paths check [`StdSources`] first, and
    /// non-`std` paths stay `ImportKind::Unresolved` without touching
    /// `SourceProvider`.
    fn resolve_single_source(&mut self, path: &Path) -> Option<Target> {
        if path.first().as_str() != "std" {
            return None;
        }
        if first_invalid_segment(path).is_some() {
            return Some(Target::Std);
        }
        self.resolve_std_source(path)
    }

    /// Module-first lookup of a valid-segment `std.*` path against
    /// `self.std_sources` (RFC-0012 §4.2 #2).
    fn resolve_std_source(&mut self, path: &Path) -> Option<Target> {
        let segments: Vec<&str> = path.segments.iter().map(|s| s.as_str()).collect();
        if segments.len() == 1 {
            return Some(Target::Std);
        }
        let full = segments.join(".");
        if let Some(entry) = self.std_sources.find(&full) {
            return Some(Target::StdSourceModule(entry));
        }
        if segments.len() >= 3 {
            let parent = segments[..segments.len() - 1].join(".");
            if let Some(entry) = self.std_sources.find(&parent) {
                return Some(Target::StdSourceItem(entry));
            }
        }
        if segments.len() >= 4 {
            let grand = segments[..segments.len() - 2].join(".");
            if self.std_sources.find(&grand).is_some() {
                let ty = segments[segments.len() - 2];
                let member = segments[segments.len() - 1];
                self.diags.push(
                    Diagnostic::error(format!("cannot find module or item `{full}`"))
                        .with_label(path.span(), "no module or item at this path")
                        .with_help(method_import_help(&grand, ty, member)),
                );
                return None;
            }
        }
        Some(Target::Std)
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
            let owner_file = format!("{}.ty", owner.join("/"));
            let owner = owner.join(".");
            diag = diag.with_help(if self.declares_variant(&owner_file, ty, member) {
                variant_import_help(&owner, ty, member)
            } else {
                method_import_help(&owner, ty, member)
            });
        }
        self.diags.push(diag);
    }

    /// Whether the module file `rel` declares an enum named `name` with a
    /// variant named `member`, so that `name.member` names that variant
    /// rather than a method or an associated function. The file is parsed on
    /// its own here, on an error path only; its diagnostics are reported when
    /// it is loaded.
    fn declares_variant(&self, rel: &str, name: &str, member: &str) -> bool {
        let Ok(text) = self.provider.read_file(&self.root.join(rel)) else {
            return false;
        };
        let mut sources = SourceMap::new();
        let file = sources.add(rel, text);
        let mut diags = Diagnostics::new();
        let module = typhoon_parser::parse_module(file, sources.text(file), &mut diags);
        module.items.iter().any(|item| {
            matches!(item, Item::Enum(decl) if decl.name.as_str() == name
                    && decl.variants.iter().any(|v| v.name.as_str() == member))
        })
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

/// Formats the help line for importing an enum variant directly (RFC-0008
/// §4.3 #2).
fn variant_import_help(owner: &str, ty: &str, variant: &str) -> String {
    format!(
        "variants/members cannot be imported individually; import the union or enum with \
         `import {owner}.{ty}` and write `{ty}.{variant}`"
    )
}

/// Formats the help line for importing a method or associated function directly.
fn method_import_help(owner: &str, ty: &str, member: &str) -> String {
    format!(
        "methods and associated functions cannot be imported; write \
         `import {owner}.{ty}` and call `{ty}.{member}(...)`"
    )
}

/// Returns the first disallowed segment of `path` (`self`, `Self`, or a builtin
/// trait name) together with the reason string for diagnostics (RFC-0005 §4.2 #2).
fn first_invalid_segment(path: &Path) -> Option<(&Ident, &'static str)> {
    path.segments
        .iter()
        .find_map(|segment| invalid_import_segment_reason(segment.as_str()).map(|w| (segment, w)))
}
