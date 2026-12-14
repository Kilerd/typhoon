//! Single-source loading (`load_single_source`, RFC-0012 §4.2 #2, §4.7 #2).

use typhoon_ast::ImportKind;
use typhoon_diag::{Diagnostics, SourceMap};
use typhoon_loader::load_single_source;

#[test]
fn registers_entry_name_verbatim_without_path_normalization() {
    let mut sources = SourceMap::new();
    let mut diags = Diagnostics::new();
    let modules = load_single_source("a//b.ty", "fn main() {}\n", &mut sources, &mut diags);

    assert!(!diags.has_errors());
    assert_eq!(modules.len(), 1);
    let entry = &modules[0];
    assert!(entry.is_entry);
    assert_eq!(entry.path, "b");
    assert!(entry.submodules.is_empty());
    assert_eq!(sources.name(entry.file), "a//b.ty");
}

#[test]
fn classifies_std_and_leaves_non_std_unresolved_without_diagnostics() {
    let src = "\
import helper
import std
import std.io
import std.nope
import std.Eq

fn main() {}
";
    let mut sources = SourceMap::new();
    let mut diags = Diagnostics::new();
    let modules = load_single_source("main.ty", src, &mut sources, &mut diags);

    assert!(
        !diags.has_errors(),
        "expected no loader diagnostics in single-source mode, got: {:?}",
        diags.into_vec()
    );
    assert_eq!(modules.len(), 1);
    let kinds: Vec<ImportKind> = modules[0].module.imports.iter().map(|i| i.kind).collect();
    assert_eq!(
        kinds,
        [
            ImportKind::Unresolved,
            ImportKind::Std,
            ImportKind::Std,
            ImportKind::Std,
            ImportKind::Std,
        ]
    );
}
