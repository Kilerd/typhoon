//! `;` at the end of a statement (RFC-0015 §4.13 #2.1): accepted at every
//! statement end and after a bodiless declaration, optional after the four
//! block statements and the retired `pass`, and still rejected after a
//! declaration body, a field, a variant, or a match arm.

mod common;

use common::{messages, module, module_with_diags, stmts, wrap_in_main};
use typhoon_ast::{ExprKind, Item, StmtKind};

/// A module that ends every statement and bodiless declaration with `;`.
const WITH_SEMICOLONS: &str = "\
import geo.shapes as sh;
const LIMIT: int = 10;

trait Shape {
    fn area(self) -> float;
    fn name(self) -> str {
        return \"shape\";
    }
}

extern libc {
    fn abs(n: c_int) -> c_int;
}

fn main() {
    let x = 1;
    let y: int;
    let (a, b) = 1, 2;
    let t = 1,;
    y = 2;
    a, b = b, a;
    x += 1;
    print(x);
    if x > 0 {
        return;
    };
    if x > 1 {
        print(1);
    } else {
        print(2);
    };
    while True {
        break;
    };
    for i in range(3) {
        continue;
    };
    match x {
        _ => {
            print(x);
        }
    };
    return a, b;
}
";

/// Parses `src` and returns the AST dump, asserting no diagnostics.
fn dump(src: &str) -> String {
    typhoon_ast::dump(&module(src))
}

#[test]
fn every_accepted_semicolon_leaves_the_ast_unchanged() {
    // A space keeps every byte offset, so the dumps (spans included) must
    // be identical with and without the `;`.
    let without = WITH_SEMICOLONS.replace(';', " ");
    assert_eq!(dump(WITH_SEMICOLONS), dump(&without));
}

#[test]
fn return_followed_by_a_semicolon_has_no_value() {
    let list = stmts("return;");
    assert_eq!(list.len(), 1);
    assert!(matches!(list[0].kind, StmtKind::Return(None)));
}

#[test]
fn a_semicolon_ends_a_bare_tuple() {
    let list = stmts("return a,;");
    let StmtKind::Return(Some(value)) = &list[0].kind else {
        panic!("expected `return` with a value, got {:?}", list[0].kind);
    };
    let ExprKind::Tuple(items) = &value.kind else {
        panic!("expected a tuple, got {:?}", value.kind);
    };
    assert_eq!(items.len(), 1);

    let list = stmts("x = 1, 2,;");
    let StmtKind::Assign { value, .. } = &list[0].kind else {
        panic!("expected an assignment, got {:?}", list[0].kind);
    };
    assert!(matches!(&value.kind, ExprKind::Tuple(items) if items.len() == 2));
}

#[test]
fn a_semicolon_does_not_enter_a_statement_span() {
    let src = wrap_in_main("x = 1;");
    let module = module(&src);
    let Item::Fn(decl) = &module.items[0] else {
        panic!("expected a function");
    };
    let span = decl.body.stmts[0].span;
    assert_eq!(&src[span.start as usize..span.end as usize], "x = 1");
}

#[test]
fn each_statement_accepts_a_semicolon() {
    for body in [
        "let x = 1;",
        "let x: int;",
        "let (a, b) = t;",
        "x = 1;",
        "a, b = t;",
        "xs[0] = 1;",
        "p.x = 1;",
        "x += 1;",
        "f();",
        "return;",
        "return 1;",
        "return a, b;",
        "while True {\n    break;\n}",
        "for x in xs {\n    continue;\n}",
        "if c {};",
        "if c {} else if d {} else {};",
        "while c {};",
        "for x in xs {};",
        "match x {\n    _ => {}\n};",
        "f()  ;",
    ] {
        let src = wrap_in_main(body);
        let found = messages(&src);
        assert!(found.is_empty(), "{body:?} reported {found:?}");
    }
}

#[test]
fn each_bodiless_declaration_accepts_a_semicolon() {
    for src in [
        "import geo;\n",
        "import geo.shapes as sh;\n",
        "const N: int = 1;\n",
        "trait T {\n    fn f(self) -> int;\n}\n",
        "extern libc {\n    fn abs(n: c_int) -> c_int;\n}\n",
    ] {
        let found = messages(src);
        assert!(found.is_empty(), "{src:?} reported {found:?}");
    }
}

/// Asserts that `src` reports exactly the diagnostics `expected`, in order.
fn reports(src: &str, expected: &[&str]) {
    let found = messages(src);
    assert_eq!(found, expected, "for {src:?}");
}

#[test]
fn a_semicolon_keeps_the_diagnostic_of_its_statement() {
    // The legacy declaration and the tuple compound assignment report what
    // they reported without `;`.
    reports(
        &wrap_in_main("x: int = 1;"),
        &["expected `let` to declare local variable `x`"],
    );
    reports(
        &wrap_in_main("a, b += 1;"),
        &["cannot use compound assignment with tuple unpacking"],
    );
    reports(
        "extern libc {\n    fn f() {};\n}\n",
        &["a function in an `extern` block has no body"],
    );
}

#[test]
fn a_semicolon_after_the_retired_pass_keeps_its_diagnostic() {
    let unknown = ["unknown keyword `pass`"];
    reports(&wrap_in_main("pass;"), &unknown);
    reports("struct S {\n    pass;\n}\n", &unknown);
    reports("struct S {}\nimpl S {\n    pass;\n}\n", &unknown);
    reports("trait T {\n    pass;\n}\n", &unknown);
}

#[test]
fn a_semicolon_after_a_body_field_variant_or_arm_is_rejected() {
    let rejected = ["semicolons are not used in typhoon"];
    for src in [
        "fn main() {};\n",
        "struct S {\n    x: int\n};\n",
        "struct S {\n    x: int;\n}\n",
        "struct S {\n    x: int, y: int;\n}\n",
        "enum E {\n    A\n};\n",
        "enum E {\n    A;\n}\n",
        "struct S {}\nimpl S {\n    fn f(self) {};\n}\n",
        "struct S {}\nimpl S {};\n",
        "trait T {\n    fn f(self) {};\n}\n",
        "trait T {\n    fn f(self) -> int;\n};\n",
        "extern libc {\n    fn abs(n: c_int) -> c_int;\n};\n",
        "fn main() {\n    match x {\n        _ => {};\n    }\n}\n",
    ] {
        reports(src, &rejected);
    }
}

#[test]
fn only_one_semicolon_ends_a_statement() {
    reports(
        &wrap_in_main("x = 1;;"),
        &["semicolons are not used in typhoon"],
    );
}

#[test]
fn a_statement_after_a_semicolon_still_needs_its_own_line() {
    let (module, diags) = module_with_diags(&wrap_in_main("x = 1; y = 2"));
    let found: Vec<&str> = diags.iter().map(|d| d.message.as_str()).collect();
    assert_eq!(
        found,
        ["expected end of line after an assignment, found `y`"]
    );
    let Item::Fn(decl) = &module.items[0] else {
        panic!("expected a function");
    };
    assert_eq!(decl.body.stmts.len(), 1);
}
