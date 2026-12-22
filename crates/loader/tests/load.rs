//! The module graph of RFC-0005 §4.2, loaded from in-memory files.

use typhoon_ast::{ImportKind, ParsedModule};
use typhoon_diag::{Diagnostic, Diagnostics, SourceMap};
use typhoon_loader::{EntryKind, MemoryProvider, SourceProvider, load};

/// Loads `files` from the entry `main.ty`.
fn load_files(files: &[(&str, &'static str)]) -> (Vec<ParsedModule>, Vec<Diagnostic>, SourceMap) {
    let provider = MemoryProvider::with(files.iter().copied());
    let mut sources = SourceMap::new();
    let mut diags = Diagnostics::new();
    let modules = load(&provider, "main.ty".as_ref(), &mut sources, &mut diags)
        .expect("the entry file exists");
    (modules, diags.into_vec(), sources)
}

fn paths(modules: &[ParsedModule]) -> Vec<&str> {
    modules.iter().map(|m| m.path.as_str()).collect()
}

fn messages(diags: &[Diagnostic]) -> Vec<&str> {
    diags.iter().map(|d| d.message.as_str()).collect()
}

const MAIN: &str = "fn main() {}\n";

#[test]
fn modules_load_in_post_order_with_the_entry_last() {
    let (modules, diags, _) = load_files(&[
        ("main.ty", "import b;\nimport a;\n\nfn main() {}\n"),
        ("a.ty", "import c;\n"),
        ("b.ty", "import c;\nimport a;\n"),
        ("c.ty", ""),
    ]);
    assert!(diags.is_empty(), "{diags:?}");
    assert_eq!(paths(&modules), ["c", "a", "b", "main"]);
    assert!(modules.last().is_some_and(|m| m.is_entry));
    assert!(modules[..3].iter().all(|m| !m.is_entry));
}

#[test]
fn every_module_is_read_once() {
    let (modules, diags, sources) = load_files(&[
        (
            "main.ty",
            "import geo;\nimport geo.Point;\nimport geo.area as a;\n\nfn main() {}\n",
        ),
        ("geo.ty", "pub struct Point {}\npub fn area() {}\n"),
    ]);
    assert!(diags.is_empty(), "{diags:?}");
    assert_eq!(paths(&modules), ["geo", "main"]);
    assert_eq!(sources.len(), 2);
}

#[test]
fn an_import_names_a_module_or_an_item_by_the_files_present() {
    let (modules, diags, _) = load_files(&[
        (
            "main.ty",
            "import geo;\nimport geo.shapes;\nimport geo.shapes.Circle;\nimport geo.PI;\n\nfn main() {}\n",
        ),
        ("geo.ty", "pub const PI: float = 3.14;\n"),
        ("geo/shapes.ty", "pub struct Circle {}\n"),
    ]);
    assert!(diags.is_empty(), "{diags:?}");
    let main = modules.last().expect("the entry module");
    let kinds: Vec<ImportKind> = main.module.imports.iter().map(|i| i.kind).collect();
    assert_eq!(
        kinds,
        [
            ImportKind::Module,
            ImportKind::Module,
            ImportKind::Item,
            ImportKind::Item
        ]
    );
    assert_eq!(paths(&modules), ["geo", "geo.shapes", "main"]);
}

#[test]
fn a_module_needs_no_parent_file() {
    let (modules, diags, _) = load_files(&[
        ("main.ty", "import util.strings;\n\nfn main() {}\n"),
        ("util/strings.ty", ""),
    ]);
    assert!(diags.is_empty(), "{diags:?}");
    assert_eq!(paths(&modules), ["util.strings", "main"]);
}

#[test]
fn submodules_are_the_module_files_below_a_module() {
    let (modules, _, _) = load_files(&[
        ("main.ty", "import geo;\n\nfn main() {}\n"),
        ("geo.ty", ""),
        ("geo/shapes.ty", ""),
        ("geo/area.ty", ""),
        ("geo/notes.txt", ""),
        ("geo/deep/x.ty", ""),
    ]);
    assert_eq!(modules[0].submodules, ["area", "shapes"]);
}

#[test]
fn a_missing_module_is_reported_and_the_rest_still_loads() {
    let (modules, diags, _) = load_files(&[
        ("main.ty", "import nope;\nimport geo;\n\nfn main() {}\n"),
        ("geo.ty", ""),
    ]);
    assert_eq!(messages(&diags), ["cannot find module `nope`"]);
    assert_eq!(diags[0].notes, ["no file `nope.ty` exists"]);
    assert_eq!(paths(&modules), ["geo", "main"]);
    let main = modules.last().expect("the entry module");
    assert_eq!(main.module.imports[0].kind, ImportKind::Unresolved);
}

#[test]
fn a_missing_item_path_names_both_files() {
    let (_, diags, _) = load_files(&[("main.ty", "import geo.shapes.Circle;\n\nfn main() {}\n")]);
    assert_eq!(
        messages(&diags),
        ["cannot find module or item `geo.shapes.Circle`"]
    );
    assert_eq!(
        diags[0].notes,
        [
            "neither the module file `geo/shapes/Circle.ty` nor the parent module file \
          `geo/shapes.ty` exists"
        ]
    );
}

#[test]
fn module_names_are_case_sensitive() {
    let (_, diags, _) = load_files(&[("main.ty", "import Geo;\n\nfn main() {}\n"), ("geo.ty", "")]);
    assert_eq!(messages(&diags), ["cannot find module `Geo`"]);
    assert_eq!(
        diags[0].help,
        ["a file named `geo.ty` exists; module names are case-sensitive"]
    );
}

#[test]
fn a_directory_without_a_module_file_gets_a_hint() {
    let (_, diags, _) = load_files(&[
        ("main.ty", "import geo;\n\nfn main() {}\n"),
        ("geo/shapes.ty", ""),
    ]);
    assert_eq!(messages(&diags), ["cannot find module `geo`"]);
    assert_eq!(
        diags[0].help,
        ["`geo` is a directory; import a module in it, such as `import geo.shapes`"]
    );
}

#[test]
fn methods_cannot_be_imported() {
    let (_, diags, _) = load_files(&[
        ("main.ty", "import geo.Point.origin;\n\nfn main() {}\n"),
        ("geo.ty", "pub struct Point {}\n"),
    ]);
    assert_eq!(
        messages(&diags),
        ["cannot find module or item `geo.Point.origin`"]
    );
    assert_eq!(
        diags[0].help,
        [
            "methods and associated functions cannot be imported; write `import geo.Point` and \
          call `Point.origin(...)`"
        ]
    );
}

#[test]
fn variants_cannot_be_imported() {
    let (_, diags, _) = load_files(&[
        ("main.ty", "import geo.Shape.Circle;\n\nfn main() {}\n"),
        ("geo.ty", "pub union Shape {\n    Circle\n}\n"),
    ]);
    assert_eq!(
        messages(&diags),
        ["cannot find module or item `geo.Shape.Circle`"]
    );
    assert_eq!(
        diags[0].help,
        [
            "variants/members cannot be imported individually; import the union or enum with \
          `import geo.Shape` and write `Shape.Circle`"
        ]
    );
}

#[test]
fn std_paths_are_virtual_and_builtin_traits_are_no_segments() {
    let (modules, diags, _) = load_files(&[
        (
            "main.ty",
            "import std.io;\nimport std.fs.read_text;\nimport geo.Eq;\n\nfn main() {}\n",
        ),
        ("std.ty", "syntax error {{{{"),
        ("std/io.ty", "syntax error {{{{"),
        ("geo.ty", ""),
    ]);
    assert_eq!(messages(&diags), ["`Eq` cannot appear in an import path"]);
    assert_eq!(paths(&modules), ["main"]);
    let kinds: Vec<ImportKind> = modules[0].module.imports.iter().map(|i| i.kind).collect();
    assert_eq!(
        kinds,
        [ImportKind::Std, ImportKind::Std, ImportKind::Unresolved]
    );
}

#[test]
fn import_cycles_are_reported_once_with_every_edge() {
    let (modules, diags, sources) = load_files(&[
        ("main.ty", "import a;\n\nfn main() {}\n"),
        ("a.ty", "import b;\n"),
        ("b.ty", "import a;\n"),
    ]);
    assert_eq!(messages(&diags), ["import cycle: main -> a -> b -> a"]);
    let labels: Vec<(&str, bool)> = diags[0]
        .labels
        .iter()
        .map(|l| (sources.span_text(l.span).unwrap_or(""), l.primary))
        .collect();
    assert_eq!(labels, [("import a", true), ("import b", false)]);
    assert!(diags[0].notes.is_empty());
    assert_eq!(paths(&modules), ["b", "a", "main"]);
}

#[test]
fn an_item_import_adds_an_edge_to_its_module() {
    let (_, diags, _) = load_files(&[
        ("main.ty", "import a;\n\nfn main() {}\n"),
        ("a.ty", "import b.f;\n\npub fn g() {}\n"),
        ("b.ty", "import a.g;\n\npub fn f() {}\n"),
    ]);
    assert_eq!(messages(&diags), ["import cycle: main -> a -> b -> a"]);
}

#[test]
fn the_entry_module_cannot_be_imported() {
    let (_, diags, _) = load_files(&[
        (
            "main.ty",
            "import geo;\n\npub fn helper() {}\n\nfn main() {}\n",
        ),
        ("geo.ty", "import main.helper;\n"),
    ]);
    assert_eq!(messages(&diags), ["import cycle: main -> geo -> main"]);
    assert_eq!(diags[0].notes, ["the entry module cannot be imported"]);
}

#[test]
fn an_item_may_not_share_its_path_with_a_module_file() {
    let (_, diags, _) = load_files(&[
        ("main.ty", "import geo;\n\nfn main() {}\n"),
        ("geo.ty", "fn shapes() {}\n"),
        ("geo/shapes.ty", ""),
    ]);
    assert_eq!(
        messages(&diags),
        ["item `shapes` of module `geo` has the same path as the module file `geo/shapes.ty`"]
    );
    assert_eq!(diags[0].help, ["rename the item or the file"]);
}

#[test]
fn the_entry_module_obeys_the_path_rule_too() {
    let (_, diags, _) = load_files(&[
        ("main.ty", "fn util() {}\n\nfn main() {}\n"),
        ("main/util.ty", ""),
    ]);
    assert_eq!(
        messages(&diags),
        ["item `util` of module `main` has the same path as the module file `main/util.ty`"]
    );
}

#[test]
fn a_missing_entry_file_is_an_io_error() {
    let provider = MemoryProvider::new();
    let mut sources = SourceMap::new();
    let mut diags = Diagnostics::new();
    assert!(load(&provider, "main.ty".as_ref(), &mut sources, &mut diags).is_err());
}

#[test]
fn files_are_named_below_the_entry_directory() {
    let provider = MemoryProvider::with([
        ("app/main.ty", "import geo;\n\nfn main() {}\n"),
        ("app/geo.ty", MAIN),
    ]);
    let mut sources = SourceMap::new();
    let mut diags = Diagnostics::new();
    let modules = load(&provider, "app/main.ty".as_ref(), &mut sources, &mut diags)
        .expect("the entry file exists");
    assert_eq!(paths(&modules), ["geo", "main"]);
    let names: Vec<&str> = modules.iter().map(|m| sources.name(m.file)).collect();
    assert_eq!(names, ["app/geo.ty", "app/main.ty"]);
}

#[test]
fn the_memory_provider_lists_files_and_directories() {
    let provider = MemoryProvider::with([("a.ty", ""), ("d/b.ty", ""), ("d/e/c.ty", "")]);
    let mut root: Vec<(String, EntryKind)> = provider
        .list_dir("".as_ref())
        .expect("the root")
        .into_iter()
        .map(|e| (e.name, e.kind))
        .collect();
    root.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        root,
        [
            ("a.ty".to_string(), EntryKind::File),
            ("d".to_string(), EntryKind::Dir)
        ]
    );
    assert!(provider.list_dir("nope".as_ref()).is_err());
    assert_eq!(provider.read_file("./d/b.ty".as_ref()).expect("a file"), "");
}
