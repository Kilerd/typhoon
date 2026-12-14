//! `typhoon-std-sources` — embedded Typhoon source standard library manifest
//! and target classification (RFC-0012 §4.1).
//!
//! This crate intentionally has zero external or workspace dependencies so
//! `typhoon-loader` and `typhoon-sema` can share [`Targets`],
//! [`StdSourceModule`], and [`StdSources`] without introducing a dependency
//! from `sema` onto `parser`.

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

/// The production embedded standard library table (sorted by `path`, unique).
pub const STD_SOURCE_MODULES: &[StdSourceModule] = &[];
