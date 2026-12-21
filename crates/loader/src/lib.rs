//! `typhoon-loader` — finds, reads and parses the modules of a program
//! (RFC-0005 §4.2, §4.6 #1).
//!
//! Starting at the entry file, [`load`] reads and parses exactly once every
//! module an `import` names or takes an item from, records whether each
//! import names a module or an item of one, rejects import cycles, and
//! returns the modules in load order: a depth-first post-order from the entry
//! module that visits imports in source order, so dependencies come first
//! and the entry module last.
//!
//! The root is the directory of the entry file; module `a.b.c` is the file
//! `<root>/a/b/c.ty`. Files are found only through the
//! [`SourceProvider`]'s directory listings, compared byte for byte.
//!
//! ```
//! use typhoon_diag::{Diagnostics, SourceMap};
//! use typhoon_loader::{MemoryProvider, load};
//!
//! let files = MemoryProvider::with([
//!     ("main.ty", "import geo;\n\nfn main() {\n    print(geo.area(2.0));\n}\n"),
//!     ("geo.ty", "pub fn area(r: float) -> float {\n    return r * r;\n}\n"),
//! ]);
//! let mut sources = SourceMap::new();
//! let mut diags = Diagnostics::new();
//! let modules = load(&files, "main.ty".as_ref(), &mut sources, &mut diags).unwrap();
//!
//! assert!(!diags.has_errors());
//! let paths: Vec<&str> = modules.iter().map(|m| m.path.as_str()).collect();
//! assert_eq!(paths, ["geo", "main"]);
//! ```

#![warn(missing_docs)]

mod graph;
mod provider;
mod resolve;

use std::io;
use std::path::Path;

use typhoon_ast::ParsedModule;
use typhoon_diag::{Diagnostics, SourceMap};
use typhoon_std_sources::StdSources;

pub use provider::{DirEntry, EntryKind, FsProvider, MemoryProvider, SourceProvider};

/// Loads the program whose entry file is `entry`, adding every file it
/// reads to `sources` and every problem it finds to `diags`.
///
/// Returns the modules in load order, the entry module last. A module that
/// has errors is still returned, as are the modules around an import that
/// could not be resolved, so that later phases can report what else is
/// wrong.
///
/// # Errors
///
/// The error reading the entry file; every other problem is a diagnostic.
pub fn load(
    provider: &dyn SourceProvider,
    entry: &Path,
    sources: &mut SourceMap,
    diags: &mut Diagnostics,
) -> io::Result<Vec<ParsedModule>> {
    load_with_std_sources(provider, entry, StdSources::production(), sources, diags)
}

/// Like [`load`], resolving source-written `std` modules against an explicit
/// [`StdSources`] table (RFC-0012 §4.9 #1).
///
/// # Errors
///
/// The error reading the entry file; every other problem is a diagnostic.
pub fn load_with_std_sources(
    provider: &dyn SourceProvider,
    entry: &Path,
    std_sources: StdSources,
    sources: &mut SourceMap,
    diags: &mut Diagnostics,
) -> io::Result<Vec<ParsedModule>> {
    graph::Loader::new(provider, entry, std_sources, sources, diags).run()
}

/// Loads one in-memory Typhoon source file without touching the file system
/// (RFC-0012 §4.7 #2).
///
/// Registers `source` in `sources` under `name` verbatim, resolves embedded
/// source `std` modules from [`StdSources::production`], classifies remaining
/// `std.*` imports (including bare `std` and invalid-segment `std.*`) as
/// [`typhoon_ast::ImportKind::Std`] without emitting diagnostics, and leaves
/// non-`std` imports as [`typhoon_ast::ImportKind::Unresolved`] without
/// emitting diagnostics.
pub fn load_single_source(
    name: &str,
    source: &str,
    sources: &mut SourceMap,
    diags: &mut Diagnostics,
) -> Vec<ParsedModule> {
    load_single_source_with_std_sources(name, source, StdSources::production(), sources, diags)
}

/// Like [`load_single_source`], resolving source-written `std` modules against
/// an explicit [`StdSources`] table (RFC-0012 §4.9 #1).
pub fn load_single_source_with_std_sources(
    name: &str,
    source: &str,
    std_sources: StdSources,
    sources: &mut SourceMap,
    diags: &mut Diagnostics,
) -> Vec<ParsedModule> {
    let provider = MemoryProvider::new();
    graph::Loader::new_single_source(&provider, name, std_sources, sources, diags)
        .run_single_source(source)
}
