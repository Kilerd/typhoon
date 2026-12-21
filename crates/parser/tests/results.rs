//! The RFC-0004 error-handling syntax: `Ok(...)` / `Err(...)`, the postfix
//! `?`, the `is Ok` / `is Err` variant tests, and their diagnostics.

mod common;

use common::{expr, expr_dump, expr_with_diags, messages, module, module_with_diags, stmts};
use typhoon_ast::{ExprKind, StmtKind, Variant};

/// Asserts that parsing `src` as a module reports exactly one diagnostic,
/// whose message is `message`, and returns its help lines.
fn one_error(src: &str, message: &str) -> Vec<String> {
    let (_, diags) = module_with_diags(src);
    let all: Vec<_> = diags.iter().collect();
    assert_eq!(
        all.len(),
        1,
        "expected one diagnostic for {src:?}, got {all:?}"
    );
    assert_eq!(all[0].message, message, "while parsing {src:?}");
    all[0].help.clone()
}

#[test]
fn result_constructors() {
    let cases = [
        ("Ok(1)", "(Ok 1)"),
        ("Err(\"bad\")", "(Err \"bad\")"),
        ("Ok(None)", "(Ok None)"),
        ("Ok(a + b)", "(Ok (+ a b))"),
        ("Ok((1, 2))", "(Ok (tuple 1 2))"),
        ("Ok(Ok(1))", "(Ok (Ok 1))"),
        ("Ok(1).unwrap()", "(call (. (Ok 1) unwrap))"),
        ("Ok(\n    1,\n)", "(Ok 1)"),
    ];
    for (src, expected) in cases {
        assert_eq!(expr(src), expected, "while parsing {src:?}");
    }
}

#[test]
fn postfix_question_binds_like_call_and_attribute() {
    let cases = [
        ("f()?", "(? (call f))"),
        ("x?", "(? x)"),
        ("a.b()?.c", "(. (? (call (. a b))) c)"),
        ("xs[0]?", "(? (index xs 0))"),
        ("f()??", "(? (? (call f)))"),
        ("-x?", "(- (? x))"),
        ("not x?", "(not (? x))"),
        ("x ** y?", "(** x (? y))"),
        ("a + b?", "(+ a (? b))"),
        ("f(g()?)", "(call f (? (call g)))"),
        ("[s? for s in xs]", "(listcomp (? s) for s in xs)"),
        ("int.parse(s)? + 1", "(+ (? (call (. int parse) s)) 1)"),
        ("f(\n    x?,\n)", "(call f (? x))"),
    ];
    for (src, expected) in cases {
        assert_eq!(expr(src), expected, "while parsing {src:?}");
    }
}

#[test]
fn variant_tests() {
    let cases = [
        ("r is Ok", "(is r Ok)"),
        ("r is Err", "(is r Err)"),
        ("r is not Ok", "(is not r Ok)"),
        ("r is not Err", "(is not r Err)"),
        ("not r is Ok", "(not (is r Ok))"),
        ("f(x) is Err", "(is (call f x) Err)"),
        ("a.b is Ok and c", "(and (is (. a b) Ok) c)"),
        ("r is Ok or q is not Err", "(or (is r Ok) (is not q Err))"),
        ("(r is Ok) == flag", "(cmp (is r Ok) == flag)"),
        (
            "[r for r in rs if r is Ok]",
            "(listcomp r for r in rs if (is r Ok))",
        ),
        // `is Ok(...)` is an ordinary identity comparison that sema rejects.
        ("r is Ok(1)", "(cmp r is (Ok 1))"),
        ("r is not Err(1)", "(cmp r is not (Err 1))"),
    ];
    for (src, expected) in cases {
        assert_eq!(expr(src), expected, "while parsing {src:?}");
    }
}

#[test]
fn variant_test_spans_cover_the_keywords() {
    let dump = expr_dump("r is not Ok");
    assert!(dump.contains("IsVariant `is not` Ok"), "{dump}");
    let ExprKind::IsVariant {
        variant, negated, ..
    } = typhoon_parser::parse_expr(
        common::FILE,
        "r is not Err",
        &mut typhoon_diag::Diagnostics::new(),
    )
    .kind
    else {
        panic!("expected a variant test");
    };
    assert_eq!((variant, negated), (Variant::Err, true));
}

#[test]
fn the_dump_names_every_new_node() {
    let dump = expr_dump("Err(f()?)");
    assert!(dump.contains("ResultCtor Err"), "{dump}");
    assert!(dump.contains("Propagate"), "{dump}");
}

#[test]
fn statement_level_propagation() {
    let body = stmts("validate(x)?;\nobj.m()?;\n");
    assert_eq!(body.len(), 2);
    for stmt in &body {
        let StmtKind::Expr(e) = &stmt.kind else {
            panic!("expected an expression statement, got {stmt:?}");
        };
        assert!(matches!(e.kind, ExprKind::Propagate(_)), "{e:?}");
    }
}

#[test]
fn result_is_an_ordinary_type_name() {
    module("fn f(r: Result<int, str>) -> Result<None, list<Result<int, str>>> {\n}\n");
}

#[test]
fn ok_and_err_are_reserved_keywords() {
    for src in [
        "fn main() {\n    let Ok = 1\n}\n",
        "struct Err {}\n",
        "fn Ok() {}\n",
        "fn f(Err: int) {}\n",
    ] {
        assert!(!messages(src).is_empty(), "{src:?} must be rejected");
    }
}

#[test]
fn constructors_take_exactly_one_positional_argument() {
    let message = "`Ok(...)` takes exactly one positional argument";
    for src in ["Ok()", "Ok(1, 2)", "Ok(value=1)"] {
        let (_, diags) = expr_with_diags(src);
        assert_eq!(diags, vec![message.to_string()], "while parsing {src:?}");
    }
    let help = one_error(
        "fn main() {\n    print(Err());\n}\n",
        "`Err(...)` takes exactly one positional argument",
    );
    assert_eq!(
        help,
        vec!["use `Ok(None)` for `Result<None, E>`".to_string()]
    );
}

#[test]
fn a_bare_variant_keyword_needs_parentheses() {
    let help = one_error(
        "fn main() {\n    let r = Ok;\n}\n",
        "expected `(` after `Ok`",
    );
    assert_eq!(help, vec!["to test a result, write `r is Ok`".to_string()]);
    let (_, diags) = expr_with_diags("Err + 1");
    assert_eq!(diags, vec!["expected `(` after `Err`".to_string()]);
}

#[test]
fn a_question_mark_must_stay_on_its_operands_line() {
    let message = "a `?` must be on the same line as the expression it applies to";
    // Line breaks are whitespace, but a `?` never starts a line.
    let (tree, diags) = expr_with_diags("f(\n    x\n    ?\n)");
    assert_eq!(diags, vec![message.to_string()]);
    assert_eq!(tree, "(call f (? x))");
    // Nor does it at statement level.
    one_error("fn main() {\n    let x = f()\n    ?;\n}\n", message);
    one_error("fn main() {\n    ?f();\n}\n", message);
    // A `?` after a skipped `{ ... }` on the same line starts no line.
    let found = messages("fn main() {\n    { x = 1; } ?;\n}\n");
    assert!(found.len() > 1, "{found:?}");
    assert!(!found.iter().any(|m| m == message), "{found:?}");
    // Anywhere else a stray `?` is simply not an expression.
    let (_, diags) = expr_with_diags("a + ?b");
    assert!(diags[0].starts_with("expected an expression"), "{diags:?}");
}

#[test]
fn a_variant_test_cannot_be_chained() {
    let message = "a variant test cannot be chained";
    for src in [
        "x < r is Ok",
        "r is Ok is True",
        "r is Ok == flag",
        "r is Err is not Ok",
        "a == b is not Err",
    ] {
        let (tree, diags) = expr_with_diags(src);
        assert_eq!(diags, vec![message.to_string()], "while parsing {src:?}");
        assert_eq!(tree, "<error>", "while parsing {src:?}");
    }
}

#[test]
fn exception_keywords_point_at_result() {
    let note = "typhoon handles recoverable errors with `Result<T, E>` and `?`, see RFC-0004";
    for (src, help) in [
        (
            "fn main() {\n    raise x;\n}\n",
            Some("return `Err(error)` instead"),
        ),
        ("fn main() {\n    try {\n        f();\n    }\n}\n", None),
    ] {
        let (_, diags) = module_with_diags(src);
        let diag = diags.iter().next().expect("a diagnostic");
        assert_eq!(diag.notes, vec![note.to_string()], "while parsing {src:?}");
        assert_eq!(
            diag.help,
            help.map(str::to_string).into_iter().collect::<Vec<_>>(),
            "while parsing {src:?}"
        );
    }
}
