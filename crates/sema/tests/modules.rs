//! Programs of several modules (RFC-0005): what `check_program` accepts,
//! the symbols it gives every item, and the diagnostics it reports.

use typhoon_diag::{Diagnostics, Label, SourceMap, render_all};
use typhoon_loader::{MemoryProvider, load};
use typhoon_sema::{check_module, check_program, hir};

/// Loads `files` from the entry `main.ty` and checks them as one program,
/// returning the program or the rendered diagnostics.
fn check(files: &[(&str, &'static str)]) -> Result<hir::Program, String> {
    let provider = MemoryProvider::with(files.iter().copied());
    let mut sources = SourceMap::new();
    let mut diags = Diagnostics::new();
    let modules = load(&provider, "main.ty".as_ref(), &mut sources, &mut diags)
        .expect("the entry file exists");
    assert!(
        !diags.has_errors(),
        "the test program must load:\n{}",
        render_all(&diags, &sources, false)
    );
    check_program(&modules, &mut diags).ok_or_else(|| render_all(&diags, &sources, false))
}

fn ok(files: &[(&str, &'static str)]) -> hir::Program {
    check(files).unwrap_or_else(|err| panic!("expected the program to check:\n{err}"))
}

fn err(files: &[(&str, &'static str)]) -> String {
    match check(files) {
        Ok(_) => panic!("expected the program to be rejected"),
        Err(rendered) => rendered,
    }
}

/// The diagnostics of the rejected program `files`: the message of each, and
/// its labels as `file:start..end`, by the byte offsets, the primary one first.
fn labels(files: &[(&str, &'static str)]) -> Vec<(String, Vec<String>)> {
    let provider = MemoryProvider::with(files.iter().copied());
    let mut sources = SourceMap::new();
    let mut diags = Diagnostics::new();
    let modules = load(&provider, "main.ty".as_ref(), &mut sources, &mut diags)
        .expect("the entry file exists");
    assert!(check_program(&modules, &mut diags).is_none());
    let place = |label: &Label| {
        let file = sources.name(label.span.file);
        format!("{file}:{}..{}", label.span.start, label.span.end)
    };
    diags
        .iter()
        .map(|diag| {
            let (primary, others): (Vec<_>, Vec<_>) = diag.labels.iter().partition(|l| l.primary);
            assert_eq!(primary.len(), 1, "{}", diag.message);
            let places = primary.into_iter().chain(others).map(place).collect();
            (diag.message.clone(), places)
        })
        .collect()
}

fn symbols(program: &hir::Program) -> Vec<&str> {
    program
        .functions
        .iter()
        .map(|f| f.symbol.as_str())
        .collect()
}

#[test]
fn entry_items_keep_bare_symbols_and_others_are_qualified_with_dollars() {
    let program = ok(&[
        (
            "main.ty",
            "import geo.shapes;\n\nfn area() -> float { return 1.0; }\n\nfn main() {\n    \
             print(area(), shapes.area(shapes.Circle(r=1.0)));\n}\n",
        ),
        (
            "geo/shapes.ty",
            "pub struct Circle { r: float }\n\nimpl Circle {\n    pub fn grow(self) {}\n}\n\n\
             pub fn area(c: Circle) -> float { return c.r; }\n",
        ),
    ]);
    let symbols = symbols(&program);
    for want in [
        "ty_user_main",
        "ty_user_area",
        "ty_user_geo$shapes$area",
        "ty_method_geo$shapes$Circle.grow",
    ] {
        assert!(symbols.contains(&want), "{want} missing from {symbols:?}");
    }
    assert_eq!(program.function(program.main).symbol, "ty_user_main");
}

#[test]
fn instance_and_helper_symbols_qualify_their_type_arguments() {
    let program = ok(&[
        (
            "main.ty",
            "import geo;\n\nfn first<T>(xs: list<T>) -> T { return xs[0]; }\n\nfn main() {\n    \
             let p = first([geo.Point(x=1)]);\n    let d = {p: 1};\n    print(len(d));\n}\n",
        ),
        ("geo.ty", "@derive(Eq, Hash)\npub struct Point { x: int }\n"),
    ]);
    let symbols = symbols(&program);
    for want in [
        "ty_user_first.Lgeo$Point.G",
        "ty_method_geo$Point.__hash__",
        "ty_method_geo$Point.__eq__",
        "ty_builtin_probe.Lgeo$Point.G",
    ] {
        assert!(symbols.contains(&want), "{want} missing from {symbols:?}");
    }
}

#[test]
fn structs_of_the_same_name_in_two_modules_are_distinct_types() {
    let rendered = err(&[
        (
            "main.ty",
            "import geo;\n\nstruct Point { x: int }\n\nfn main() {\n    \
             let p: Point = geo.Point(x=1);\n}\n",
        ),
        ("geo.ty", "pub struct Point { x: int }\n"),
    ]);
    assert!(
        rendered.contains("mismatched types: expected `Point`, found `geo.Point`"),
        "{rendered}"
    );
}

#[test]
fn every_symbol_of_two_same_named_structs_is_distinct() {
    let program = ok(&[
        (
            "main.ty",
            "import geo;\n\n@derive(Eq, Repr)\nstruct Point { x: int }\n\nimpl Point {\n    \
             fn get(self) -> int { return self.x; }\n}\n\nfn main() {\n    \
             print(Point(x=1), geo.Point(x=2), Point(x=1).get() + geo.Point(x=2).get());\n}\n",
        ),
        (
            "geo.ty",
            "@derive(Eq, Repr)\npub struct Point { x: int }\n\nimpl Point {\n    \
             pub fn get(self) -> int { return self.x; }\n}\n",
        ),
    ]);
    let symbols = symbols(&program);
    let mut unique = symbols.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), symbols.len(), "{symbols:?}");
    assert!(symbols.contains(&"ty_method_Point.get"), "{symbols:?}");
    assert!(symbols.contains(&"ty_method_geo$Point.get"), "{symbols:?}");
}

#[test]
fn diagnostics_name_structs_relative_to_their_module() {
    let rendered = err(&[
        (
            "main.ty",
            "import geo;\n\nfn main() {\n    print(geo.make());\n}\n",
        ),
        (
            "geo.ty",
            "pub struct Point { x: int }\n\npub fn make() -> Point {\n    \
             let p: Point = 1;\n    return p;\n}\n",
        ),
    ]);
    assert!(
        rendered.contains("mismatched types: expected `Point`, found `int`"),
        "{rendered}"
    );
}

#[test]
fn a_generic_instance_used_from_two_modules_is_emitted_once() {
    let program = ok(&[
        (
            "main.ty",
            "import util;\nimport stats;\n\nfn main() {\n    \
             print(util.twice<int>(1), stats.run());\n}\n",
        ),
        (
            "util.ty",
            "pub fn twice<T>(x: T) -> list<T> { return [x, x]; }\n",
        ),
        (
            "stats.ty",
            "import util;\n\npub fn run() -> int { return len(util.twice<int>(2)); }\n",
        ),
    ]);
    let count = symbols(&program)
        .iter()
        .filter(|s| **s == "ty_user_util$twice.Lint.G")
        .count();
    assert_eq!(count, 1);
}

#[test]
fn main_of_another_module_is_an_ordinary_function() {
    let program = ok(&[
        (
            "main.ty",
            "import tool;\n\nfn main() {\n    print(tool.main(2), tool.pick<str>(\"a\"));\n}\n",
        ),
        (
            "tool.ty",
            "pub fn main(n: int) -> int { return n; }\n\npub fn pick<T>(x: T) -> T { return x; }\n",
        ),
    ]);
    assert_eq!(program.function(program.main).symbol, "ty_user_main");
    assert!(symbols(&program).contains(&"ty_user_tool$main"));
}

#[test]
fn the_entry_point_is_only_looked_up_in_the_entry_module() {
    let rendered = err(&[
        ("main.ty", "import tool;\n\nfn helper() {}\n"),
        ("tool.ty", "pub fn main() {}\n"),
    ]);
    assert!(
        rendered.contains("this program has no `main` function"),
        "{rendered}"
    );
    assert!(rendered.contains("main.ty"), "{rendered}");
}

#[test]
fn a_single_file_with_an_import_reports_that_no_module_is_loaded() {
    let src = "import geo;\n\nfn main() {\n    print(geo.area());\n}\n";
    let mut sources = SourceMap::new();
    let file = sources.add("main.ty", src);
    let mut diags = Diagnostics::new();
    let module = typhoon_parser::parse_module(file, src, &mut diags);
    assert!(check_module(&module, file, &mut diags).is_none());
    let messages: Vec<&str> = diags.iter().map(|d| d.message.as_str()).collect();
    assert_eq!(messages, ["cannot find module `geo`"]);
    assert_eq!(
        diags.iter().next().map(|d| d.help.clone()),
        Some(vec![
            "compile the entry file by path to load its imports".to_string()
        ])
    );
}

#[test]
fn constants_of_imported_modules_fold_into_constants() {
    let program = ok(&[
        (
            "main.ty",
            "import geo;\nimport geo.PI;\n\nconst TAU: float = 2.0 * geo.PI;\nconst HALF: float = PI / 2.0;\n\n\
             fn main() {\n    print(TAU, HALF);\n}\n",
        ),
        ("geo.ty", "pub const PI: float = 3.0;\n"),
    ]);
    assert_eq!(program.function(program.main).symbol, "ty_user_main");
}

#[test]
fn locals_shadow_imported_items_but_not_module_aliases() {
    ok(&[
        (
            "main.ty",
            "import geo.scale;\n\nfn main() {\n    let scale = 2;\n    print(scale);\n}\n",
        ),
        ("geo.ty", "pub fn scale(x: int) -> int { return x; }\n"),
    ]);
    let rendered = err(&[
        (
            "main.ty",
            "import geo;\n\nfn f(geo: int) -> int { return geo; }\n\nfn main() {}\n",
        ),
        ("geo.ty", "pub fn scale(x: int) -> int { return x; }\n"),
    ]);
    assert!(
        rendered.contains("the name `geo` already refers to the module `geo`"),
        "{rendered}"
    );
}

#[test]
fn builtin_type_names_resolve_before_a_module_alias() {
    let program = ok(&[
        (
            "main.ty",
            "import str;\n\nfn main() {\n    let s: str = str.shout(\"a\");\n    \
             let xs: list<str> = [s];\n    print(xs);\n}\n",
        ),
        (
            "str.ty",
            "pub fn shout(s: str) -> str { return s + \"!\"; }\n",
        ),
    ]);
    assert!(symbols(&program).contains(&"ty_user_str$shout"));
}

#[test]
fn inferred_type_arguments_do_not_open_a_private_associated_function() {
    let shapes = "pub struct Box<T> { x: T }\n\nimpl<T> Box<T> {\n    fn quiet(x: T) {}\n    \
                  pub fn shown(x: T) { Box.quiet(x); }\n}\n\npub union Opt<T> { No, Yes(T) }\n\n\
                  impl<T> Opt<T> {\n    fn quiet(x: T) {}\n    \
                  pub fn shown(x: T) { Opt.quiet(x); }\n}\n";
    for (ty, inferred, written) in [
        (
            "Box",
            "import shapes;\n\nfn main() { shapes.Box.quiet(1); }\n",
            "import shapes;\n\nfn main() { shapes.Box<int>.quiet(1); }\n",
        ),
        (
            "Opt",
            "import shapes;\n\nfn main() { shapes.Opt.quiet(1); }\n",
            "import shapes;\n\nfn main() { shapes.Opt<int>.quiet(1); }\n",
        ),
    ] {
        // Both forms report the name where it is called, and where that
        // function is declared.
        let declared = shapes.find(&format!("impl<T> {ty}<T>")).expect("its impl");
        let declared = declared + shapes[declared..].find("quiet").expect("its function");
        for main in [inferred, written] {
            let called = main.find("quiet").expect("the call");
            let found = labels(&[("main.ty", main), ("shapes.ty", shapes)]);
            let expected = (
                format!("associated function `quiet` of `shapes.{ty}` is private"),
                vec![
                    format!("main.ty:{called}..{}", called + 5),
                    format!("shapes.ty:{declared}..{}", declared + 5),
                ],
            );
            assert_eq!(found, [expected], "{main}");
        }
    }
    ok(&[
        (
            "main.ty",
            "import shapes;\n\nfn main() {\n    shapes.Box.shown(1);\n    shapes.Opt.shown(1);\n}\n",
        ),
        ("shapes.ty", shapes),
    ]);
}

#[test]
fn an_instance_reports_the_private_members_its_definition_came_across() {
    let shapes = "pub struct P { n: int }\n\nimpl P {\n    fn hidden(self) {}\n}\n\n\
                  pub fn make() -> P { P(n=1) }\n";
    let main = "import shapes;\n\nfn show<T>(x: T) { shapes.make().hidden(); }\n\n\
                struct Box<T> { x: T }\n\nimpl<T> Box<T> {\n    \
                fn show(self) { shapes.make().hidden(); }\n}\n\nfn main() {\n    \
                show(1);\n    show(\"s\");\n    Box(x=1).show();\n}\n";
    let rendered = err(&[("main.ty", main), ("shapes.ty", shapes)]);
    // Once for each place, not for each instance.
    let message = "error: method `hidden` of `shapes.P` is private";
    assert_eq!(rendered.matches(message).count(), 2, "{rendered}");
    assert_eq!(rendered.matches("error: ").count(), 2, "{rendered}");
    for instance in ["show<int>", "Box<int>.show"] {
        let note = format!("in instantiation of `{instance}`");
        assert!(rendered.contains(&note), "{rendered}");
    }
    // Without an instance there is nothing to report.
    ok(&[
        (
            "main.ty",
            "import shapes;\n\nfn show<T>(x: T) { shapes.make().hidden(); }\n\nfn main() {}\n",
        ),
        ("shapes.ty", shapes),
    ]);
}

#[test]
fn std_extern_diagnostic_points_at_extern_keyword_with_pub_and_link() {
    use typhoon_loader::load_with_std_sources;
    use typhoon_sema::check_program_with_std_sources;
    use typhoon_std_sources::{StdSourceModule, StdSources, Targets};

    static BAD_STD: &[StdSourceModule] = &[StdSourceModule {
        path: "std.badext",
        display_name: "<std>/badext.ty",
        source: "@link(\"m\")\npub extern libm {\n    fn sin(x: float) -> float;\n}\n",
        targets: Targets::Both,
    }];
    let std_sources = StdSources(BAD_STD);
    let provider = MemoryProvider::with([("main.ty", "import std.badext;\n\nfn main() {}\n")]);
    let mut sources = SourceMap::new();
    let mut diags = Diagnostics::new();
    let modules = load_with_std_sources(
        &provider,
        "main.ty".as_ref(),
        std_sources,
        &mut sources,
        &mut diags,
    )
    .expect("load entry");
    assert!(!diags.has_errors());
    assert!(check_program_with_std_sources(&modules, std_sources, &mut diags).is_none());
    let diag = diags
        .iter()
        .find(|d| d.message.contains("`extern` blocks are not allowed"))
        .expect("extern diagnostic");
    let primary = diag.span().expect("primary span");
    let text = sources.text(primary.file);
    assert_eq!(&text[primary.range()], "extern");
}
