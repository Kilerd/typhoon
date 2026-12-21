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
import helper;
import std;
import std.io;
import std.nope;
import std.Eq;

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

#[test]
fn loads_embedded_source_std_modules_in_post_order_without_filesystem() {
    use typhoon_std_sources::{StdSourceModule, StdSources, Targets};

    static TABLE: &[StdSourceModule] = &[
        StdSourceModule {
            path: "std.demo",
            display_name: "<std>/demo.ty",
            source: "import std.demo.sub;\n\npub fn f() {}\n",
            targets: Targets::Both,
        },
        StdSourceModule {
            path: "std.demo.sub",
            display_name: "<std>/demo/sub.ty",
            source: "pub fn g() {}\n",
            targets: Targets::NativeOnly,
        },
    ];

    let mut sources = SourceMap::new();
    let mut diags = Diagnostics::new();
    let modules = typhoon_loader::load_single_source_with_std_sources(
        "main.ty",
        "import std.demo;\nimport helper;\n\nfn main() {}\n",
        StdSources(TABLE),
        &mut sources,
        &mut diags,
    );

    assert!(!diags.has_errors(), "{:?}", diags.into_vec());
    let paths: Vec<&str> = modules.iter().map(|m| m.path.as_str()).collect();
    assert_eq!(paths, ["std.demo.sub", "std.demo", "main"]);
    assert!(modules[0].is_std && modules[0].native_only);
    assert!(modules[1].is_std && !modules[1].native_only);
    assert_eq!(modules[1].submodules, ["sub"]);
    assert!(!modules[2].is_std && modules[2].is_entry);
    assert_eq!(sources.name(modules[0].file), "<std>/demo/sub.ty");
    assert_eq!(sources.name(modules[1].file), "<std>/demo.ty");
    assert_eq!(modules[2].module.imports[0].kind, ImportKind::Module);
    assert_eq!(modules[2].module.imports[1].kind, ImportKind::Unresolved);
}
