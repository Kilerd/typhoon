//! Exact case on a case-insensitive file system (RFC-0005 §4.2 #3): every
//! directory and file name of an import path must match byte for byte, even
//! where the file system would open `Geo/shapes.ty` for `geo/shapes.ty`.

use std::io;
use std::path::{Component, Path, PathBuf};

use typhoon_ast::ParsedModule;
use typhoon_diag::{Diagnostic, Diagnostics, SourceMap};
use typhoon_loader::{DirEntry, MemoryProvider, SourceProvider, load};

/// In-memory files that, like the default file systems of macOS and
/// Windows, are found under any spelling of their path's case.
struct CaseInsensitive {
    paths: Vec<PathBuf>,
    files: MemoryProvider,
}

impl CaseInsensitive {
    fn with(files: &[(&str, &'static str)]) -> CaseInsensitive {
        CaseInsensitive {
            paths: files.iter().map(|(path, _)| PathBuf::from(path)).collect(),
            files: MemoryProvider::with(files.iter().copied()),
        }
    }

    /// The stored spelling of `path`, matched without regard to case.
    fn stored(&self, path: &Path) -> PathBuf {
        let want: Vec<String> = names(path).map(|n| n.to_lowercase()).collect();
        for file in &self.paths {
            let parts: Vec<String> = names(file).collect();
            if parts.len() >= want.len()
                && parts.iter().zip(&want).all(|(a, b)| a.to_lowercase() == *b)
            {
                return parts[..want.len()].iter().collect();
            }
        }
        path.to_path_buf()
    }
}

/// The names of the components of `path`, without `.`.
fn names(path: &Path) -> impl Iterator<Item = String> + '_ {
    path.components().filter_map(|c| match c {
        Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
        _ => None,
    })
}

impl SourceProvider for CaseInsensitive {
    fn read_file(&self, path: &Path) -> io::Result<String> {
        self.files.read_file(&self.stored(path))
    }

    fn list_dir(&self, path: &Path) -> io::Result<Vec<DirEntry>> {
        self.files.list_dir(&self.stored(path))
    }
}

fn load_files(files: &[(&str, &'static str)]) -> (Vec<ParsedModule>, Vec<Diagnostic>) {
    let provider = CaseInsensitive::with(files);
    let mut sources = SourceMap::new();
    let mut diags = Diagnostics::new();
    let modules = load(&provider, "main.ty".as_ref(), &mut sources, &mut diags)
        .expect("the entry file exists");
    (modules, diags.into_vec())
}

fn messages(diags: &[Diagnostic]) -> Vec<&str> {
    diags.iter().map(|d| d.message.as_str()).collect()
}

#[test]
fn the_test_file_system_ignores_case() {
    let provider = CaseInsensitive::with(&[("geo/shapes.ty", "x")]);
    assert_eq!(
        provider
            .read_file("GEO/Shapes.ty".as_ref())
            .expect("a file"),
        "x"
    );
    assert_eq!(
        provider
            .list_dir("Geo".as_ref())
            .expect("a directory")
            .len(),
        1
    );
}

#[test]
fn a_directory_segment_must_match_byte_for_byte() {
    let (modules, diags) = load_files(&[
        ("main.ty", "import Geo.shapes;\n\nfn main() {}\n"),
        ("geo/shapes.ty", ""),
    ]);
    assert_eq!(
        messages(&diags),
        ["cannot find module or item `Geo.shapes`"]
    );
    assert_eq!(
        diags[0].help,
        ["a directory named `geo` exists; module names are case-sensitive"]
    );
    assert_eq!(modules.len(), 1);
}

#[test]
fn a_file_name_must_match_byte_for_byte() {
    let (_, diags) = load_files(&[
        ("main.ty", "import geo.Shapes;\n\nfn main() {}\n"),
        ("geo/shapes.ty", ""),
    ]);
    assert_eq!(
        messages(&diags),
        ["cannot find module or item `geo.Shapes`"]
    );
    assert_eq!(
        diags[0].help,
        ["a file named `shapes.ty` exists; module names are case-sensitive"]
    );
}

#[test]
fn one_file_is_never_loaded_as_two_modules() {
    let (modules, diags) = load_files(&[
        (
            "main.ty",
            "import geo.shapes;\nimport Geo.shapes as s;\n\nfn main() {}\n",
        ),
        ("geo/shapes.ty", ""),
    ]);
    assert_eq!(
        messages(&diags),
        ["cannot find module or item `Geo.shapes`"]
    );
    let paths: Vec<&str> = modules.iter().map(|m| m.path.as_str()).collect();
    assert_eq!(paths, ["geo.shapes", "main"]);
}

#[test]
fn submodules_are_listed_only_under_the_exact_directory() {
    // `geo.shapes` would clash with the item `shapes` of `geo`, but the
    // directory is `Geo/`, which no path of module `geo` reaches.
    let (modules, diags) = load_files(&[
        ("main.ty", "import geo;\n\nfn main() {}\n"),
        ("geo.ty", "fn shapes() {}\n"),
        ("Geo/shapes.ty", ""),
    ]);
    assert!(diags.is_empty(), "{diags:?}");
    assert!(modules[0].submodules.is_empty());
}
