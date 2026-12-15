//! `typhoon-std-sources` — embedded Typhoon source standard library manifest,
//! target classification, shared diagnostic texts, and import-segment rules
//! (RFC-0012 §4.1, §4.2, §4.5).
//!
//! This crate intentionally has zero external or workspace dependencies so
//! `typhoon-loader` and `typhoon-sema` can share [`Targets`],
//! [`StdSourceModule`], [`StdSources`], `<std>/...` diagnostic wording
//! ([`STD_BUG_NOTE`], [`REACHED_THROUGH_IMPORT_LABEL`],
//! [`item_file_conflict_texts`], [`std_submodule_display_path`]), and
//! [`invalid_import_segment_reason`] without introducing a dependency from
//! `sema` onto `parser`.

#![warn(missing_docs)]

/// Which compilation targets support a standard library module or item
/// (RFC-0006 §4.1 #6, RFC-0012 §4.1 #2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Targets {
    /// Supported on both the native and WebAssembly backends.
    Both,
    /// Supported only on the native backend (RFC-0006 §4.1 #6, RFC-0010 §4.5 #6, RFC-0012 §4.6).
    NativeOnly,
}

/// Metadata and embedded source text for one source-written standard library
/// module (RFC-0012 §4.1 #2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StdSourceModule {
    /// Dotted module path, e.g. `"std.textfmt"` or `"std.textfmt.wrap"`.
    pub path: &'static str,
    /// Canonical virtual path for `SourceMap`, e.g. `"<std>/textfmt.ty"`.
    pub display_name: &'static str,
    /// Embedded Typhoon source text (`include_str!`).
    pub source: &'static str,
    /// Target availability.
    pub targets: Targets,
}

/// A table of embedded source `std` modules passed to `loader` and `sema`
/// (RFC-0012 §4.1 #2, §4.9 #1).
///
/// Does not derive `Default` so production callers cannot accidentally
/// construct an empty table; use [`StdSources::production`].
#[derive(Debug, Clone, Copy)]
pub struct StdSources(pub &'static [StdSourceModule]);

impl StdSources {
    /// Returns the production embedded standard library table.
    pub const fn production() -> StdSources {
        StdSources(STD_SOURCE_MODULES)
    }

    /// Looks up the embedded module with exact dotted `path`.
    pub fn find(self, path: &str) -> Option<&'static StdSourceModule> {
        self.0.iter().find(|entry| entry.path == path)
    }

    /// Returns the first embedded module whose path lies strictly beneath
    /// `prefix` (i.e. starts with `"{prefix}."`), sorted by path when the table
    /// is sorted.
    pub fn first_with_prefix(self, prefix: &str) -> Option<&'static StdSourceModule> {
        self.0.iter().find(|entry| {
            entry
                .path
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with('.'))
        })
    }

    /// Returns the sorted, deduplicated names of direct child submodules of
    /// `parent` in this table (e.g. `["wrap"]` for `"std.textfmt"` when
    /// `"std.textfmt.wrap"` exists).
    pub fn direct_submodules(self, parent: &str) -> Vec<String> {
        let mut children: Vec<String> = self
            .0
            .iter()
            .filter_map(|entry| {
                let rest = entry.path.strip_prefix(parent)?.strip_prefix('.')?;
                (!rest.contains('.')).then(|| rest.to_string())
            })
            .collect();
        children.sort();
        children.dedup();
        children
    }
}

/// Note attached to internal diagnostics whose primary span lies inside an
/// embedded `<std>/...` source file (RFC-0012 §4.5 #4).
pub const STD_BUG_NOTE: &str = "this error occurred inside the built-in standard library; this is a bug in the Typhoon compiler";

/// Secondary label message attached to the entry module's `import` statement
/// when an internal diagnostic originates in an embedded `<std>/...` file
/// (RFC-0012 §4.5 #4).
pub const REACHED_THROUGH_IMPORT_LABEL: &str = "reached through this import";

/// Names of the built-in traits that no import path segment may match
/// (RFC-0005 §4.2 #2).
pub const BUILTIN_TRAIT_NAMES: &[&str] = &[
    "Eq", "Ord", "Hash", "Repr", "Add", "Sub", "Mul", "Div", "FloorDiv", "Mod", "Neg",
];

/// Returns why `segment` cannot appear in an import path, or `None` when it is
/// allowed (RFC-0005 §4.2 #2).
pub fn invalid_import_segment_reason(segment: &str) -> Option<&'static str> {
    if BUILTIN_TRAIT_NAMES.contains(&segment) {
        Some("the name of a builtin trait")
    } else if segment == "self" || segment == "Self" {
        Some("a keyword")
    } else {
        None
    }
}

/// Formats the canonical `<std>/<rel>/<item>.ty` virtual path for a submodule
/// colliding with an item of `module_path` (RFC-0012 §4.2 #4).
pub fn std_submodule_display_path(module_path: &str, item: &str) -> String {
    let rel = module_path
        .strip_prefix("std.")
        .unwrap_or(module_path)
        .replace('.', "/");
    format!("<std>/{rel}/{item}.ty")
}

/// Formats `(headline, label, help)` for the one-meaning-per-path error when
/// item `item` of `module_path` collides with module file `file`
/// (RFC-0005 §4.2 #5, RFC-0012 §4.2 #4).
pub fn item_file_conflict_texts(
    module_path: &str,
    item: &str,
    file: &str,
) -> (String, String, &'static str) {
    (
        format!(
            "item `{item}` of module `{module_path}` has the same path as the module file `{file}`"
        ),
        format!("`{module_path}.{item}` would also name `{file}`"),
        "rename the item or the file",
    )
}

/// The production embedded standard library table (sorted by `path`, unique).
pub const STD_SOURCE_MODULES: &[StdSourceModule] = &[
    StdSourceModule {
        path: "std.http",
        display_name: "<std>/http.ty",
        source: include_str!("../std/http.ty"),
        targets: Targets::NativeOnly,
    },
    StdSourceModule {
        path: "std.http.proto",
        display_name: "<std>/http/proto.ty",
        source: include_str!("../std/http/proto.ty"),
        targets: Targets::Both,
    },
    StdSourceModule {
        path: "std.json",
        display_name: "<std>/json.ty",
        source: include_str!("../std/json.ty"),
        targets: Targets::Both,
    },
];
