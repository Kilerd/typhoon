//! Top-level declarations: functions, structs, `impl` blocks, traits and
//! constants (DESIGN 3.2, 3.3, 3.8, 3.9, 3.11; RFC-0001).

mod common;

use common::{messages, module, stype};
use typhoon_ast::{Item, StmtKind};

fn only_fn(src: &str) -> typhoon_ast::FnDecl {
    let module = module(src);
    assert_eq!(module.items.len(), 1);
    match module.items.into_iter().next().expect("one item") {
        Item::Fn(decl) => decl,
        other => panic!("expected a function, got {other:?}"),
    }
}

fn only_struct(src: &str) -> typhoon_ast::StructDecl {
    let module = module(src);
    assert_eq!(module.items.len(), 1);
    match module.items.into_iter().next().expect("one item") {
        Item::Struct(decl) => decl,
        other => panic!("expected a struct, got {other:?}"),
    }
}

fn only_impl(src: &str) -> typhoon_ast::ImplDecl {
    let module = module(src);
    assert_eq!(module.items.len(), 1);
    match module.items.into_iter().next().expect("one item") {
        Item::Impl(decl) => decl,
        other => panic!("expected an impl block, got {other:?}"),
    }
}

#[test]
fn minimal_function() {
    let decl = only_fn("fn main() {}\n");
    assert_eq!(decl.name.name, "main");
    assert!(decl.generics.is_empty());
    assert!(decl.params.is_empty());
    assert!(decl.ret.is_none());
    assert!(decl.body.stmts.is_empty());
    assert!(!decl.is_method());
}

#[test]
fn parameters_and_return_type() {
    let decl = only_fn("fn add(a: int, b: int) -> int {\n    return a + b;\n}\n");
    assert_eq!(decl.params.len(), 2);
    assert_eq!(decl.params[0].name.name, "a");
    assert_eq!(stype(decl.params[0].ty.as_ref().expect("type")), "int");
    assert_eq!(stype(decl.ret.as_ref().expect("return type")), "int");
}

#[test]
fn multiline_parameters_and_arrow_continuation() {
    let decl =
        only_fn("fn compute(\n    a: int,\n    b: int,\n) ->\n    int {\n    return a + b;\n}\n");
    assert_eq!(decl.params.len(), 2);
    assert_eq!(stype(decl.ret.as_ref().expect("return type")), "int");
}

#[test]
fn default_arguments() {
    let decl = only_fn("fn scale(x: float, factor: float = 1.0) -> float {\n    return x;\n}\n");
    assert!(decl.params[0].default.is_none());
    assert!(decl.params[1].default.is_some());
}

#[test]
fn trailing_comma_in_the_parameter_list() {
    let decl = only_fn("fn f(a: int, b: int,) {}\n");
    assert_eq!(decl.params.len(), 2);
}

#[test]
fn no_return_type_means_unit() {
    let decl = only_fn("fn log(message: str) {\n    print(message);\n}\n");
    assert!(decl.ret.is_none());
}

#[test]
fn an_explicit_none_return_type_parses() {
    let decl = only_fn("fn log(message: str) -> None {}\n");
    assert_eq!(stype(decl.ret.as_ref().expect("return type")), "None");
}

#[test]
fn optional_return_type() {
    let decl = only_fn("fn find(xs: list<int>) -> int | None {\n    return None;\n}\n");
    assert_eq!(stype(decl.ret.as_ref().expect("return type")), "int|None");
}

#[test]
fn generic_function() {
    let decl = only_fn("fn max<T>(a: T, b: T) -> T {\n    return a;\n}\n");
    assert_eq!(decl.generics.len(), 1);
    assert_eq!(decl.generics[0].name.name, "T");
    assert_eq!(stype(decl.params[0].ty.as_ref().expect("type")), "T");
}

#[test]
fn function_with_two_generic_parameters() {
    let decl = only_fn("fn pair<K, V>(k: K, v: V) -> dict<K, V> {\n    return {};\n}\n");
    assert_eq!(decl.generics.len(), 2);
    assert_eq!(stype(decl.ret.as_ref().expect("return type")), "dict<K,V>");
}

#[test]
fn struct_with_fields() {
    let decl = only_struct("struct Point {\n    x: float\n    y: float = 0.0\n}\n");
    assert_eq!(decl.name.name, "Point");
    assert!(decl.derives.is_empty());
    assert_eq!(decl.fields.len(), 2);
    assert_eq!(decl.fields[0].name.name, "x");
    assert_eq!(stype(&decl.fields[0].ty), "float");
    assert!(decl.fields[0].default.is_none());
    assert!(decl.fields[1].default.is_some());
}

#[test]
fn impl_with_methods_and_associated_functions() {
    let decl = only_impl(
        "impl Point {\n    fn origin() -> Self {\n        return Self(x=0.0, y=0.0);\n    }\n\n    fn scale(self, factor: float) {\n        self.x = self.x * factor;\n    }\n}\n",
    );
    assert_eq!(decl.target_name.text(), "Point");
    assert!(decl.trait_name.is_none());
    assert!(decl.generics.is_empty() && decl.target_args.is_empty());
    assert_eq!(decl.methods.len(), 2);
    assert!(
        !decl.methods[0].is_method(),
        "`origin` is an associated function"
    );
    assert_eq!(
        stype(decl.methods[0].ret.as_ref().expect("return type")),
        "Self"
    );
    assert!(decl.methods[1].is_method());
    assert!(decl.methods[1].params[0].is_self);
    assert!(decl.methods[1].params[0].ty.is_none());
    assert!(!decl.methods[1].params[1].is_self);
}

#[test]
fn struct_fields_separated_by_commas_or_newlines() {
    let compact = only_struct("struct Point { x: float, y: float }\n");
    assert_eq!(compact.fields.len(), 2);

    let trailing = only_struct("struct Point { x: float, y: float, }\n");
    assert_eq!(trailing.fields.len(), 2);

    let multiline = only_struct("struct Point {\n    x: float,\n    y: float,\n}\n");
    assert_eq!(multiline.fields.len(), 2);

    // A method after a comma is a method inside a struct body.
    let errs = messages("struct P { x: int, fn f(self) {} }\n");
    assert!(
        errs.iter()
            .any(|e| e.contains("methods cannot be declared inside a `struct` body")),
        "{errs:?}"
    );
}

#[test]
fn generic_struct_and_impl() {
    let module = module(
        "struct Stack<T> {\n    items: list<T>\n}\n\nimpl<T> Stack<T> {\n    fn push(self, value: T) {\n        self.items.append(value);\n    }\n}\n",
    );
    assert_eq!(module.items.len(), 2);
    let Item::Struct(decl) = &module.items[0] else {
        panic!("expected a struct")
    };
    assert_eq!(decl.generics.len(), 1);
    assert_eq!(stype(&decl.fields[0].ty), "list<T>");
    let Item::Impl(block) = &module.items[1] else {
        panic!("expected an impl block")
    };
    assert_eq!(block.generics[0].name.name, "T");
    let args: Vec<String> = block.target_args.iter().map(stype).collect();
    assert_eq!(args, ["T"]);
    assert_eq!(block.methods.len(), 1);
}

#[test]
fn trait_impl_for_a_generic_target() {
    let decl = only_impl(
        "impl<T: Shape> Describe for Box<T> {\n    fn describe(self) -> str {\n        return \"box\";\n    }\n}\n",
    );
    assert_eq!(
        decl.trait_name.as_ref().map(|t| t.text()).as_deref(),
        Some("Describe")
    );
    assert_eq!(decl.target_name.text(), "Box");
    let bounds: Vec<String> = decl.generics[0].bounds.iter().map(|b| b.text()).collect();
    assert_eq!(bounds, ["Shape"]);
    assert_eq!(decl.methods.len(), 1);
}

#[test]
fn empty_struct_and_impl_bodies() {
    let decl = only_struct("struct Marker {}\n");
    assert!(decl.fields.is_empty());
    let decl = only_impl("impl Printable for Label {}\n");
    assert_eq!(
        decl.trait_name.as_ref().map(|t| t.text()).as_deref(),
        Some("Printable")
    );
    assert!(decl.methods.is_empty());
}

#[test]
fn derive_attribute_lists_traits() {
    let src = "@derive(Eq, Hash, Repr,)\nstruct Coord {\n    x: int\n}\n";
    let decl = only_struct(src);
    let derives: Vec<&str> = decl.derives.iter().map(|t| t.as_str()).collect();
    assert_eq!(derives, ["Eq", "Hash", "Repr"]);
    // The struct's span starts at the attribute.
    assert_eq!(decl.span.start, 0);
}

#[test]
fn derive_list_may_span_lines() {
    let decl = only_struct("@derive(\n    Eq,\n    Ord,\n)\nstruct Rank {\n    n: int\n}\n");
    assert_eq!(decl.derives.len(), 2);
}

#[test]
fn constant_declaration() {
    let module = module("const PI: float = 3.14159;\n");
    assert_eq!(module.items.len(), 1);
    match &module.items[0] {
        Item::Const(decl) => {
            assert_eq!(decl.name.name, "PI");
            assert_eq!(stype(&decl.ty), "float");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn several_items_in_one_file() {
    let module = module(
        "const PI: float = 3.0;\n\nstruct Point {\n    x: float\n}\n\nimpl Point {}\n\nfn area(r: float) -> float {\n    return PI * r;\n}\n\nfn main() {\n    print(area(2.0));\n}\n",
    );
    assert_eq!(module.items.len(), 5);
    assert!(matches!(module.items[0], Item::Const(_)));
    assert!(matches!(module.items[1], Item::Struct(_)));
    assert!(matches!(module.items[2], Item::Impl(_)));
    assert_eq!(module.items[2].name().name, "Point");
    assert!(matches!(module.items[3], Item::Fn(_)));
    assert_eq!(module.items[4].name().name, "main");
}

#[test]
fn item_spans_cover_the_declaration() {
    let src = "fn main() {}\n";
    let module = module(src);
    assert_eq!(&src[module.items[0].span().range()], "fn main() {}");
}

#[test]
fn module_span_covers_the_file() {
    let src = "fn main() {}\n";
    let module = module(src);
    assert_eq!(module.span.start, 0);
    assert_eq!(module.span.end as usize, src.len());
}

#[test]
fn a_method_body_sees_self() {
    let decl = only_impl("impl C {\n    fn get(self) -> int {\n        return self.x;\n    }\n}\n");
    let StmtKind::Return(Some(expr)) = &decl.methods[0].body.stmts[0].kind else {
        panic!("expected a return");
    };
    assert_eq!(common::sexpr(expr), "(. self x)");
}

#[test]
fn struct_and_impl_snapshot() {
    insta::assert_snapshot!(typhoon_ast::dump(&module(
        "@derive(Repr)\nstruct Stack<T> {\n    items: list<T>\n    count: int = 0\n}\n\nimpl<T> Stack<T> {\n    fn empty() -> Self {\n        return Self(items=[]);\n    }\n\n    fn push(self, value: T) {\n        self.items.append(value);\n    }\n}\n\nimpl<T> Sized for Stack<T> {\n    fn size(self) -> int {\n        return len(self.items);\n    }\n}\n"
    )));
}

#[test]
fn function_snapshot() {
    insta::assert_snapshot!(typhoon_ast::dump(&module(
        "fn scale<T>(x: T, factor: float = 1.0, name: str = \"x\") -> T {\n    return x;\n}\n"
    )));
}

#[test]
fn an_impl_block_may_precede_its_struct() {
    let module = module("impl C {\n    fn m(self) {}\n}\n\nstruct C {\n    x: int\n}\n");
    assert!(matches!(module.items[0], Item::Impl(_)));
    assert!(matches!(module.items[1], Item::Struct(_)));
}

#[test]
fn self_is_only_special_as_the_first_parameter_of_a_method() {
    let decl = only_fn("fn f(self) {}\n");
    assert!(decl.params[0].is_self);
    assert!(decl.is_method());
}

#[test]
fn a_method_may_have_defaults_and_generics() {
    let decl = only_impl(
        "impl<T> Box<T> {\n    fn put<U>(self, value: U, times: int = 1) -> T {\n        return value;\n    }\n}\n",
    );
    let method = &decl.methods[0];
    assert_eq!(method.generics.len(), 1);
    assert_eq!(method.params.len(), 3);
    assert!(method.params[0].is_self);
    assert!(method.params[2].default.is_some());
}

#[test]
fn constant_of_a_generic_type() {
    let module = module("const EMPTY: list<int> = [];\n");
    match &module.items[0] {
        Item::Const(decl) => assert_eq!(stype(&decl.ty), "list<int>"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn several_functions_in_a_row_without_blank_lines() {
    let module = module("fn a() {}\nfn b() {}\nfn c() {}\n");
    assert_eq!(module.items.len(), 3);
}

#[test]
fn class_stays_an_ordinary_name() {
    // RFC-0001 unreserves `class`: only `class Name` is a retired declaration.
    let module =
        module("const class: int = 1;\n\nfn main() {\n    let class = 2;\n    print(class);\n}\n");
    assert_eq!(module.items.len(), 2);
    assert_eq!(module.items[0].name().name, "class");
}

#[test]
fn a_trait_has_required_and_default_methods() {
    let module = module(
        "trait Shape {\n    fn area(self) -> float;\n    fn twice(self) -> float {\n        return 2.0 * self.area();\n    }\n}\n",
    );
    match &module.items[0] {
        Item::Trait(decl) => {
            assert_eq!(decl.name.as_str(), "Shape");
            assert_eq!(decl.methods.len(), 2);
            assert!(!decl.methods[0].has_body);
            assert!(decl.methods[1].has_body);
            assert_eq!(decl.methods[1].decl.body.stmts.len(), 1);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn empty_trait_parses() {
    let module = module("trait Marker {}\n");
    match &module.items[0] {
        Item::Trait(decl) => {
            assert_eq!(decl.name.as_str(), "Marker");
            assert!(decl.methods.is_empty());
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn generic_parameters_take_bounds() {
    let module = module("fn f<T: Eq + Hash, U>(a: T, b: U) {}\n");
    match &module.items[0] {
        Item::Fn(decl) => {
            let bounds: Vec<String> = decl.generics[0].bounds.iter().map(|b| b.text()).collect();
            assert_eq!(bounds, ["Eq", "Hash"]);
            assert!(decl.generics[1].bounds.is_empty());
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn extern_block_records_keyword_span() {
    for src in [
        "extern libc {\n    fn abs(x: int) -> int;\n}\n",
        "pub extern libc {\n    fn abs(x: int) -> int;\n}\n",
        "@link(\"m\")\npub extern libm {\n    fn sin(x: float) -> float;\n}\n",
    ] {
        let m = module(src);
        let Item::Extern(decl) = &m.items[0] else {
            panic!("expected extern block in {src:?}");
        };
        assert_eq!(&src[decl.keyword_span.range()], "extern");
    }
}
