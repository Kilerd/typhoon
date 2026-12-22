//! RFC-0005 §4.1: `import` declarations, `pub`, and qualified paths in
//! types, bounds, `impl` headers and associated calls.

mod common;

use common::{expr, messages, module, module_with_diags, stype};
use typhoon_ast::{ImportKind, Item, StmtKind, TypeExprKind};

/// The headline of the only diagnostic `src` produces.
fn only_message(src: &str) -> String {
    let messages = messages(src);
    assert_eq!(
        messages.len(),
        1,
        "expected exactly one diagnostic, got {messages:?}"
    );
    messages[0].clone()
}

/// The help lines of the first diagnostic `src` produces.
fn first_help(src: &str) -> Vec<String> {
    let (_, diags) = module_with_diags(src);
    diags.iter().next().expect("a diagnostic").help.clone()
}

#[test]
fn imports_name_a_path_and_an_optional_alias() {
    let module = module(
        "import geo;\nimport geo.shapes as sh;\nimport geo.shapes.Circle;\n\nfn main() {}\n",
    );
    let written: Vec<(String, Option<&str>, &str)> = module
        .imports
        .iter()
        .map(|i| {
            (
                i.path.text(),
                i.alias.as_ref().map(|a| a.as_str()),
                i.binding().as_str(),
            )
        })
        .collect();
    assert_eq!(
        written,
        [
            ("geo".to_string(), None, "geo"),
            ("geo.shapes".to_string(), Some("sh"), "sh"),
            ("geo.shapes.Circle".to_string(), None, "Circle"),
        ]
    );
    assert!(
        module
            .imports
            .iter()
            .all(|i| i.kind == ImportKind::Unresolved)
    );
    assert_eq!(module.items.len(), 1);
}

#[test]
fn an_import_spans_its_whole_declaration() {
    let src = "import geo.shapes as sh;\n";
    let module = module(src);
    let span = module.imports[0].span;
    assert_eq!(
        &src[span.start as usize..span.end as usize],
        "import geo.shapes as sh"
    );
}

#[test]
fn an_import_after_a_declaration_is_reported_and_kept() {
    let src = "fn helper() {}\nimport geo;\n";
    let (module, diags) = module_with_diags(src);
    let messages: Vec<&str> = diags.iter().map(|d| d.message.as_str()).collect();
    assert_eq!(messages, ["imports must come before other declarations"]);
    assert_eq!(module.imports.len(), 1);
    assert_eq!(module.items.len(), 1);
}

#[test]
fn from_import_gets_a_migration_diagnostic() {
    let src = "from geo.shapes import Circle, area\n\nfn main() {}\n";
    assert_eq!(only_message(src), "`from ... import` is not supported");
    assert_eq!(
        first_help(src),
        ["write `import geo.shapes.Circle`, or `import geo.shapes` and use `shapes.Circle`"]
    );
    // The rest of the file still parses.
    let (module, _) = module_with_diags(src);
    assert_eq!(module.items.len(), 1);
    // Inside a function body too.
    let src = "fn main() {\n    from geo import area\n}\n";
    assert_eq!(only_message(src), "`from ... import` is not supported");
}

#[test]
fn rejected_import_forms() {
    let src = "import a, b\n";
    assert_eq!(only_message(src), "an `import` declaration takes one path");
    assert_eq!(first_help(src), ["write one `import` per line"]);

    let src = "import geo.*\n";
    assert_eq!(only_message(src), "wildcard imports are not supported");
    assert_eq!(first_help(src), ["import the module, or each item"]);

    let src = "import .geo\n";
    assert_eq!(only_message(src), "relative imports are not supported");

    let src = "fn main() {\n    import geo\n}\n";
    assert_eq!(
        only_message(src),
        "imports are only allowed at the top of a module"
    );

    let src = "import geo as\n";
    assert!(only_message(src).contains("a name after `as`"));

    let src = "import geo.if\n";
    assert!(only_message(src).contains("a name after `.`"));
}

#[test]
fn pub_marks_top_level_items() {
    let module = module(
        "pub fn f() {}\npub const N: int = 1;\n@derive(Repr)\npub struct P {\n    x: int\n}\npub trait T {\n    fn m(self);\n}\nfn g() {}\nstruct Q {}\n@derive(Eq)\npub union E { A }\nunion F { B }\n",
    );
    let flags: Vec<(String, bool)> = module
        .items
        .iter()
        .map(|item| {
            let is_pub = match item {
                Item::Fn(d) => d.is_pub,
                Item::Const(d) => d.is_pub,
                Item::Struct(d) => d.is_pub,
                Item::Enum(d) => d.is_pub,
                Item::Trait(d) => d.is_pub,
                Item::Extern(d) => d.is_pub,
                Item::Impl(_) => false,
            };
            (item.name().name.clone(), is_pub)
        })
        .collect();
    assert_eq!(
        flags,
        [
            ("f".to_string(), true),
            ("N".to_string(), true),
            ("P".to_string(), true),
            ("T".to_string(), true),
            ("g".to_string(), false),
            ("Q".to_string(), false),
            ("E".to_string(), true),
            ("F".to_string(), false),
        ]
    );
    let Item::Struct(decl) = &module.items[2] else {
        panic!("a struct")
    };
    assert_eq!(decl.derives.len(), 1, "the attribute precedes `pub`");
    let Item::Enum(decl) = &module.items[6] else {
        panic!("an enum")
    };
    assert_eq!(decl.derives.len(), 1, "the attribute precedes `pub`");
}

#[test]
fn inherent_methods_take_pub_one_by_one() {
    let module = module("impl P {\n    pub fn open() -> Self {}\n    fn audit(self) {}\n}\n");
    let Item::Impl(decl) = &module.items[0] else {
        panic!("an impl")
    };
    let flags: Vec<bool> = decl.methods.iter().map(|m| m.is_pub).collect();
    assert_eq!(flags, [true, false]);
}

#[test]
fn misplaced_pub_gets_a_dedicated_diagnostic() {
    let cases = [
        ("pub impl P {}\n", "an `impl` block has no visibility"),
        (
            "impl T for P {\n    pub fn m(self) {}\n}\n",
            "trait methods take the visibility of their trait",
        ),
        (
            "trait T {\n    pub fn m(self);\n}\n",
            "trait methods take the visibility of their trait",
        ),
        (
            "struct P {\n    pub x: float\n}\n",
            "fields take the visibility of their struct",
        ),
        (
            "pub @derive(Repr)\nstruct P {}\n",
            "attributes come before `pub`",
        ),
        ("pub import geo;\n", "re-exports are not supported"),
        (
            "fn main() {\n    pub let x = 1;\n}\n",
            "`pub` cannot be used inside a function body",
        ),
    ];
    for (src, want) in cases {
        assert_eq!(only_message(src), want, "for {src:?}");
    }
    assert_eq!(
        first_help("pub impl P {}\n"),
        ["mark individual methods `pub`"]
    );
    assert_eq!(
        first_help("struct P {\n    pub x: float\n}\n"),
        ["remove `pub`; every field of a `pub struct` is public"]
    );
    // The declarations still parse.
    let (module, _) = module_with_diags("pub impl P {\n    fn f() {}\n}\n");
    assert!(matches!(&module.items[0], Item::Impl(d) if d.methods.len() == 1));
    let (module, _) = module_with_diags("struct P {\n    pub x: float\n}\n");
    assert!(matches!(&module.items[0], Item::Struct(d) if d.fields.len() == 1));
}

#[test]
fn pub_before_something_that_is_not_an_item() {
    let message = only_message("pub x = 1\n\nfn main() {}\n");
    assert!(
        message.contains("`fn`, `struct`, `union`, `enum`, `trait` or `const` after `pub`"),
        "{message}"
    );
}

#[test]
fn types_may_be_qualified() {
    let module = module(
        "fn f(p: geo.Point, xs: list<geo.Point>, s: collections.Stack<int>) -> geo.Point | None {}\n",
    );
    let Item::Fn(decl) = &module.items[0] else {
        panic!("a fn")
    };
    let params: Vec<String> = decl
        .params
        .iter()
        .map(|p| stype(p.ty.as_ref().expect("annotated")))
        .collect();
    assert_eq!(
        params,
        ["geo.Point", "list<geo.Point>", "collections.Stack<int>"]
    );
    let ret = decl.ret.as_ref().expect("a return type");
    assert!(matches!(&ret.kind, TypeExprKind::Union(m) if m.len() == 2));
}

#[test]
fn bounds_and_impl_headers_may_be_qualified() {
    let module = module(
        "fn largest<T: geo.Shape + Repr>(xs: list<T>) {}\nimpl geo.Shape for Square {}\nimpl Perimeter for geo.Circle {}\nimpl<T> Describe for collections.Stack<T> {}\n",
    );
    let Item::Fn(decl) = &module.items[0] else {
        panic!("a fn")
    };
    let bounds: Vec<String> = decl.generics[0].bounds.iter().map(|b| b.text()).collect();
    assert_eq!(bounds, ["geo.Shape", "Repr"]);
    let headers: Vec<(Option<String>, String, usize)> = module.items[1..]
        .iter()
        .map(|item| match item {
            Item::Impl(d) => (
                d.trait_name.as_ref().map(|t| t.text()),
                d.target_name.text(),
                d.target_args.len(),
            ),
            _ => panic!("an impl"),
        })
        .collect();
    assert_eq!(
        headers,
        [
            (Some("geo.Shape".to_string()), "Square".to_string(), 0),
            (Some("Perimeter".to_string()), "geo.Circle".to_string(), 0),
            (
                Some("Describe".to_string()),
                "collections.Stack".to_string(),
                1
            ),
        ]
    );
}

#[test]
fn a_generic_trait_in_a_qualified_impl_header_is_still_rejected() {
    assert_eq!(
        only_message("impl geo.Into<T> for P {}\n"),
        "generic traits are not supported"
    );
}

#[test]
fn associated_calls_on_qualified_structs() {
    assert_eq!(
        expr("collections.Stack<int>.empty()"),
        "(assoc collections.Stack<int>.empty)"
    );
    assert_eq!(
        expr("collections.Stack.empty()"),
        "(call (. (. collections Stack) empty))"
    );
    assert_eq!(
        expr("geo.Point(x=3.0, y=4.0)"),
        "(call (. geo Point) x=3.0 y=4.0)"
    );
    assert_eq!(
        expr("geo.Point.origin()"),
        "(call (. (. geo Point) origin))"
    );
    assert_eq!(expr("geo.max_of<int>(xs)"), "(call (. geo max_of)<int> xs)");
}

#[test]
fn a_qualified_annotation_in_a_let() {
    let module = module(
        "fn main() {\n    let s: collections.Stack<int> = collections.Stack<int>.empty();\n}\n",
    );
    let Item::Fn(decl) = &module.items[0] else {
        panic!("a fn")
    };
    let StmtKind::Let { ty, .. } = &decl.body.stmts[0].kind else {
        panic!("a let")
    };
    assert_eq!(
        stype(ty.as_ref().expect("annotated")),
        "collections.Stack<int>"
    );
}

#[test]
fn recovery_stops_at_pub_and_import() {
    // A broken item header recovers at the next `pub` or `import` line.
    let (module, diags) = module_with_diags("fn\npub fn f() {}\n");
    assert!(diags.has_errors());
    assert!(matches!(&module.items[..], [Item::Fn(d)] if d.is_pub));
    let (module, diags) = module_with_diags("fn\nimport geo\n");
    assert!(diags.has_errors());
    assert_eq!(module.imports.len(), 1);
}
