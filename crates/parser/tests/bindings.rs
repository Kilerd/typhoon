//! `let`, `let mut`, tuple patterns, `mut` parameters, `for mut` and `const`
//! (RFC-0003 §4.1), and the migration diagnostics of §4.6.

mod common;

use common::{messages, module, module_with_diags, rendered_errors, sexpr, stmts, stype};
use typhoon_ast::{Item, LetElem, LetPattern, Stmt, StmtKind};

fn only(body: &str) -> Stmt {
    let mut stmts = stmts(body);
    assert_eq!(stmts.len(), 1, "expected exactly one statement in {body:?}");
    stmts.pop().expect("one statement")
}

/// The pattern of a `let`, as `mut a, b` (a tuple in parentheses).
fn pattern(stmt: &Stmt) -> String {
    let StmtKind::Let { pattern, .. } = &stmt.kind else {
        panic!("expected a `let`, got {:?}", stmt.kind)
    };
    let elem = |e: &LetElem| {
        let mutable = if e.mutable { "mut " } else { "" };
        format!("{mutable}{}", e.name.name)
    };
    match pattern {
        LetPattern::Single(e) => elem(e),
        LetPattern::Tuple(elems) => {
            let list: Vec<String> = elems.iter().map(elem).collect();
            format!("({})", list.join(", "))
        }
    }
}

/// The type and value of a `let`, as written.
fn parts(stmt: &Stmt) -> (Option<String>, Option<String>) {
    let StmtKind::Let { ty, value, .. } = &stmt.kind else {
        panic!("expected a `let`, got {:?}", stmt.kind)
    };
    (ty.as_ref().map(stype), value.as_ref().map(sexpr))
}

/// Asserts that parsing `src` reports exactly one diagnostic containing
/// `needle`, and returns its help lines.
fn one_error(src: &str, needle: &str) -> Vec<String> {
    let (_, diags) = module_with_diags(src);
    let all: Vec<&String> = diags.iter().map(|d| &d.message).collect();
    assert_eq!(all.len(), 1, "expected exactly one diagnostic, got {all:?}");
    let diag = diags.iter().next().expect("a diagnostic");
    assert!(
        diag.message.contains(needle),
        "expected a diagnostic containing {needle:?}, got {all:?}"
    );
    diag.help.clone()
}

fn in_main(body: &str) -> String {
    common::wrap_in_main(body)
}

// ------------------------------------------------------------------ `let`

#[test]
fn the_four_single_name_forms() {
    let x = only("let x = 1;");
    assert_eq!(pattern(&x), "x");
    assert_eq!(parts(&x), (None, Some("1".to_string())));

    let x = only("let x: float = 2.0;");
    assert_eq!(
        parts(&x),
        (Some("float".to_string()), Some("2.0".to_string()))
    );

    let x = only("let mut total = 0;");
    assert_eq!(pattern(&x), "mut total");

    let x = only("let mut total: int = 0;");
    assert_eq!(pattern(&x), "mut total");
    assert_eq!(parts(&x).0.as_deref(), Some("int"));
}

#[test]
fn a_deferred_let_has_a_type_and_no_value() {
    for (src, want) in [
        ("let origin: Point;", "origin"),
        ("let mut n: int;", "mut n"),
    ] {
        let stmt = only(src);
        assert_eq!(pattern(&stmt), want);
        assert_eq!(parts(&stmt).1, None);
    }
}

#[test]
fn a_let_value_may_be_a_bare_tuple_and_continue_after_the_equals() {
    let stmt = only("let t = 1, 2;");
    assert_eq!(parts(&stmt).1.as_deref(), Some("(tuple 1 2)"));
    let stmt = only("let total =\n    1 +\n    2;");
    assert_eq!(parts(&stmt).1.as_deref(), Some("(+ 1 2)"));
    let stmt = only("let xs:\n    list<int> = [];");
    assert_eq!(parts(&stmt).0.as_deref(), Some("list<int>"));
}

#[test]
fn tuple_patterns() {
    assert_eq!(pattern(&only("let (a, mut b) = pair;")), "(a, mut b)");
    assert_eq!(pattern(&only("let (a, b,) = pair;")), "(a, b)");
    assert_eq!(pattern(&only("let (only,) = one;")), "(only)");
    let stmt = only("let (mut a, mut b): tuple<int, str> = (1, \"x\");");
    assert_eq!(pattern(&stmt), "(mut a, mut b)");
    assert_eq!(parts(&stmt).0.as_deref(), Some("tuple<int,str>"));
}

#[test]
fn a_tuple_pattern_may_span_lines() {
    let stmts =
        stmts("let (\n    tag,\n    mut code,\n): tuple<str, int> = (\"ok\", 200);\nprint(tag);");
    assert_eq!(stmts.len(), 2);
    assert_eq!(pattern(&stmts[0]), "(tag, mut code)");
    assert_eq!(parts(&stmts[0]).0.as_deref(), Some("tuple<str,int>"));
}

#[test]
fn simultaneous_assignment_is_still_an_assignment() {
    let stmt = only("lo, hi = hi, lo;");
    assert!(matches!(stmt.kind, StmtKind::Assign { .. }));
}

#[test]
fn let_dump_snapshot() {
    insta::assert_snapshot!(common::stmts_dump(
        "let a = 1;\nlet mut b: int = 2;\nlet c: str;\nlet (d, mut e) = (1, 2);\nlet (f,) = (3,);"
    ));
}

// ------------------------------------------------- `mut` parameters, `for`

#[test]
fn mut_parameters() {
    let module = module("fn gcd(mut a: int, b: int) -> int {\n    return a;\n}\n");
    let Item::Fn(decl) = &module.items[0] else {
        panic!("expected a function")
    };
    let flags: Vec<bool> = decl.params.iter().map(|p| p.mutable).collect();
    assert_eq!(flags, [true, false]);
}

#[test]
fn for_mut_loops() {
    match only("for mut v in xs {\n    v = v * 2;\n}").kind {
        StmtKind::For { var, mutable, .. } => {
            assert_eq!(var.name, "v");
            assert!(mutable);
        }
        other => panic!("{other:?}"),
    }
    match only("for v in xs {}").kind {
        StmtKind::For { mutable, .. } => assert!(!mutable),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_for_mut_header_may_iterate_a_dict_literal() {
    match only("for mut k in {\"a\": 1} {\n    print(k);\n}").kind {
        StmtKind::For { mutable, iter, .. } => {
            assert!(mutable);
            assert_eq!(sexpr(&iter), "(dict \"a\":1)");
        }
        other => panic!("{other:?}"),
    }
}

// ----------------------------------------------------------------- `const`

#[test]
fn const_declarations() {
    let module = module("const TAX_RATE: float = 0.1;\nconst MAX_STEPS: int = 3;\n");
    assert_eq!(module.items.len(), 2);
    let Item::Const(decl) = &module.items[0] else {
        panic!("expected a constant")
    };
    assert_eq!(decl.name.name, "TAX_RATE");
    assert_eq!(stype(&decl.ty), "float");
    // The declaration starts at `const`.
    assert_eq!(decl.span.start, 0);
}

#[test]
fn a_const_value_may_continue_on_the_next_line() {
    let module = module("const LIMIT: int =\n    10;\n\nfn main() {}\n");
    assert_eq!(module.items.len(), 2);
}

// ------------------------------------------------------ §4.6 diagnostics

#[test]
fn a_legacy_local_declaration_asks_for_let() {
    let help = one_error(
        &in_main("x: int = 1;"),
        "expected `let` to declare local variable `x`",
    );
    assert_eq!(help, ["write `let x: T = ...` or `let mut x: T = ...`"]);
    // It recovers as a `let mut`, so that assigning it again is not a
    // second mistake.
    let (module, _) = module_with_diags(&in_main("x: int = 1;"));
    let Item::Fn(decl) = &module.items[0] else {
        panic!("expected a function")
    };
    assert_eq!(pattern(&decl.body.stmts[0]), "mut x");
}

#[test]
fn unparenthesized_destructuring_asks_for_parentheses() {
    let help = one_error(
        &in_main("let a, b = pair;"),
        "tuple destructuring requires parentheses",
    );
    assert_eq!(help, ["write `let (a, b) = ...`"]);
}

#[test]
fn mut_before_a_tuple_pattern_belongs_inside_it() {
    let help = one_error(
        &in_main("let mut (a, b) = pair;"),
        "`mut` applies to individual bindings inside the tuple",
    );
    assert_eq!(help, ["write `let (mut a, mut b) = ...`"]);
}

#[test]
fn a_single_name_in_parentheses_needs_a_comma() {
    let help = one_error(
        &in_main("let (a) = x;"),
        "expected `,` in tuple destructuring pattern",
    );
    assert_eq!(
        help,
        ["write `let a = ...`, or `let (a,) = ...` for a 1-tuple"]
    );
}

#[test]
fn a_bare_let_needs_a_type_or_a_value() {
    one_error(
        &in_main("let x;"),
        "expected `:` or `=` in `let` declaration",
    );
    one_error(
        &in_main("let mut x;"),
        "expected `:` or `=` in `let` declaration",
    );
}

#[test]
fn a_tuple_pattern_needs_a_value() {
    one_error(
        &in_main("let (a, b): tuple<int, int>;"),
        "a tuple destructuring `let` needs a value",
    );
}

#[test]
fn a_malformed_tuple_pattern_recovers_at_the_end_of_the_statement() {
    let (module, diags) = module_with_diags(&in_main("let (a, 1) = pair;\nprint(a);"));
    assert_eq!(diags.len(), 1, "{:?}", diags.iter().collect::<Vec<_>>());
    let Item::Fn(decl) = &module.items[0] else {
        panic!("expected a function")
    };
    assert_eq!(decl.body.stmts.len(), 1, "only `print(a)` survives");
}

#[test]
fn top_level_let_is_rejected_once_per_declaration() {
    let src = "let x = 1;\nlet mut y = 2;\n\nfn main() {}\n";
    let all = messages(src);
    assert_eq!(
        all,
        [
            "top-level `let` declarations are not allowed",
            "top-level `let` declarations are not allowed",
        ]
    );
    let (module, _) = module_with_diags(src);
    assert_eq!(module.items.len(), 1);
}

#[test]
fn a_legacy_top_level_constant_asks_for_const() {
    let help = one_error(
        "PI: float = 3.14159;\n\nfn main() {}\n",
        "expected `const` before top-level constant `PI`",
    );
    assert_eq!(help, ["write `const PI: T = ...`"]);
    // ... and is still a constant.
    let (module, _) = module_with_diags("PI: float = 3.14159;\n");
    assert!(matches!(module.items[0], Item::Const(_)));
}

#[test]
fn const_inside_a_function_is_rejected() {
    let help = one_error(
        &in_main("const LIMIT: int = 3;\nprint(1);"),
        "`const` declarations are only allowed at top level",
    );
    assert_eq!(
        help,
        ["use `let` for an immutable local variable or move `const` to top level"]
    );
}

#[test]
fn a_comprehension_variable_cannot_be_mut() {
    one_error(
        &in_main("let ys = [x for mut x in xs];"),
        "a comprehension variable cannot be `mut`",
    );
}

#[test]
fn self_cannot_be_mut() {
    let src = "struct P {\n    x: int\n}\n\nimpl P {\n    fn f(mut self) {}\n}\n";
    let help = one_error(src, "`self` cannot be marked `mut`");
    assert!(help[0].contains("let mut cur = self"), "{help:?}");
}

#[test]
fn a_required_trait_method_takes_no_mut_parameter() {
    let src = "trait Shape {\n    fn scale(self, mut k: float) -> float;\n    fn grow(self, mut k: float) {\n        k = k * 2.0;\n    }\n}\n";
    let help = one_error(
        src,
        "the parameter `k` of a required method cannot be `mut`",
    );
    assert!(help[0].contains("implementations may mark"), "{help:?}");
}

#[test]
fn rendered_let_diagnostics_snapshot() {
    insta::assert_snapshot!(rendered_errors(
        "PI: float = 3.0;\nlet g = 1;\n\nfn main() {\n    x: int = 1;\n    let a, b = pair;\n    let (c) = d;\n}\n"
    ));
}
