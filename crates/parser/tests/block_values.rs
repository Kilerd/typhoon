//! Block tails, open ends, and `if` expressions in the parser (RFC-0015
//! §4.5 #1, §4.6 #1, §4.8 #1), with the diagnostics of §4.10 #9, #10, #13,
//! #14, and #15.

mod common;

use common::{messages, module, module_with_diags, sexpr, wrap_in_main};
use typhoon_ast::{Block, ExprKind, Item, StmtKind};
use typhoon_diag::Diagnostic;

/// The body of the first function of `src`, which must parse.
fn body(src: &str) -> Block {
    match module(src).items.into_iter().next() {
        Some(Item::Fn(decl)) => decl.body,
        other => panic!("expected a function, got {other:?}"),
    }
}

/// The body of `fn main() { <stmts> }`.
fn main_body(stmts: &str) -> Block {
    body(&wrap_in_main(stmts))
}

/// The diagnostics of parsing `src`.
fn diags(src: &str) -> Vec<Diagnostic> {
    let (_, diags) = module_with_diags(src);
    diags.iter().cloned().collect()
}

/// The text of `src` under the primary label of `diag`.
fn primary<'a>(src: &'a str, diag: &Diagnostic) -> &'a str {
    let label = diag
        .labels
        .iter()
        .find(|l| l.primary)
        .expect("a primary label");
    &src[label.span.start as usize..label.span.end as usize]
}

#[test]
fn the_last_expression_without_a_semicolon_is_the_tail() {
    let block = main_body("let x = 1;\nx + 1");
    assert_eq!(block.stmts.len(), 1);
    assert_eq!(
        block.tail.as_deref().map(sexpr),
        Some("(+ x 1)".to_string())
    );
    assert!(!block.open_end);
    assert!(block.has_value_tail());
    let block = main_body("let x = 1;\nx + 1;");
    assert_eq!(block.stmts.len(), 2);
    assert!(block.tail.is_none());
    assert!(!block.has_value_tail());
}

#[test]
fn a_final_if_statement_opens_the_end_of_its_block() {
    let block = main_body("if c {\n    1\n} else {\n    2\n}");
    assert!(block.tail.is_none());
    assert!(matches!(block.stmts.as_slice(), [stmt] if matches!(stmt.kind, StmtKind::If { .. })));
    assert!(block.open_end);
    assert!(block.has_value_tail());
    // Without a tail in any branch, the open-ended `if` has no value tail.
    let block = main_body("if c {\n    f();\n}");
    assert!(block.open_end);
    assert!(!block.has_value_tail());
    // A `;` after it, or a statement after it, closes the end.
    assert!(!main_body("if c {\n    1\n} else {\n    2\n};").open_end);
    assert!(!main_body("if c {\n    1\n} else {\n    2\n}\nf();").open_end);
}

#[test]
fn a_value_tail_in_a_nested_else_if_branch_counts() {
    let block = main_body("if a {\n    f();\n} else if b {\n    2\n}");
    assert!(block.open_end);
    assert!(block.has_value_tail());
}

#[test]
fn loops_and_match_statements_never_open_the_end() {
    for stmt in [
        "while c {\n    1\n}",
        "for x in xs {\n    x\n}",
        "match x {\n    _ => { 1 }\n}",
    ] {
        let block = main_body(stmt);
        assert!(block.tail.is_none(), "{stmt}");
        assert!(!block.open_end, "{stmt}");
        assert_eq!(block.stmts.len(), 1, "{stmt}");
    }
}

#[test]
fn a_parenthesized_if_is_the_tail_and_a_final_if_stays_a_statement() {
    for tail in ["(if c { 1 } else { 2 })", "((if c { 1 } else { 2 }))"] {
        let block = main_body(tail);
        assert!(block.stmts.is_empty(), "{tail}");
        assert!(!block.open_end, "{tail}");
        let tail = block.tail.expect("a tail");
        assert_eq!(sexpr(&tail), "(if c {1} else {2})");
    }
    let block = main_body("if c { 1 } else { 2 }");
    assert!(block.tail.is_none());
    assert_eq!(block.stmts.len(), 1);
}

#[test]
fn an_if_is_a_value_as_the_whole_value_of_its_statement() {
    let block = main_body(
        "let a = if c { 1 } else { 2 };\nlet b: int = if c { 1 } else if d { 2 } else { 3 };\nlet (x, y): tuple<int, int> = if c { (1, 2) } else { (3, 4) };\nx = if c { 1 } else { 2 };\n(x) = if c { 1 } else { 2 };\nlet n = ((if c { 1 } else { 2 }));\nreturn if c { 1 } else { 2 };",
    );
    let values: Vec<String> = block
        .stmts
        .iter()
        .map(|stmt| match &stmt.kind {
            StmtKind::Let {
                value: Some(value), ..
            }
            | StmtKind::Assign { value, .. }
            | StmtKind::Return(Some(value)) => sexpr(value),
            other => panic!("unexpected statement {other:?}"),
        })
        .collect();
    assert_eq!(
        values,
        [
            "(if c {1} else {2})",
            "(if c {1} elif d {2} else {3})",
            "(if c {(tuple 1 2)} else {(tuple 3 4)})",
            "(if c {1} else {2})",
            "(if c {1} else {2})",
            "(if c {1} else {2})",
            "(if c {1} else {2})",
        ]
    );
}

#[test]
fn an_if_in_a_branch_tail_is_a_value() {
    let block = main_body("let x = if a { if b { 1 } else { 2 } } else { 3 };");
    let StmtKind::Let {
        value: Some(value), ..
    } = &block.stmts[0].kind
    else {
        panic!("expected a `let`");
    };
    let ExprKind::If { then, .. } = &value.kind else {
        panic!("expected an `if`");
    };
    // The inner `if` starts a statement of the branch, which is open-ended.
    assert_eq!(then.stmts.len(), 1);
    assert!(then.open_end);
    assert!(then.has_value_tail());
}

#[test]
fn a_misplaced_if_is_reported_at_its_keyword_and_the_parse_goes_on() {
    let src = wrap_in_main(
        "let a = 1 + if c { 1 } else { 2 };\nlet b = [x for x in xs if c or if d { e } else { f }];\nlet ok = 1;",
    );
    let found = diags(&src);
    assert_eq!(found.len(), 2, "{found:#?}");
    for diag in &found {
        assert_eq!(diag.message, "an `if` expression cannot be used here");
        assert_eq!(primary(&src, diag), "if");
    }
    assert_eq!(
        found[0].help,
        ["bind it first: `let v = if ... { ... } else { ... };`"]
    );
    assert_eq!(
        found[1].help,
        ["use an `if` statement around the whole expression"]
    );
    let (parsed, _) = module_with_diags(&src);
    let Some(Item::Fn(main)) = parsed.items.first() else {
        panic!("expected `main`");
    };
    assert_eq!(main.body.stmts.len(), 3);
}

#[test]
fn only_the_first_iterable_of_a_comprehension_runs_exactly_once() {
    let first = messages(&wrap_in_main(
        "let a = [x for x in (if c { xs } else { ys })];",
    ));
    let second = diags(&wrap_in_main(
        "let a = [x for x in xs for y in (if c { xs } else { ys })];",
    ));
    assert_eq!(first, ["an `if` expression cannot be used here"]);
    assert_eq!(
        second[0].help,
        ["use an `if` statement around the whole expression"]
    );
}

#[test]
fn an_if_in_the_condition_of_a_value_if_is_misplaced() {
    let found = messages(&wrap_in_main(
        "let a = if (if c { d } else { e }) { 1 } else { 2 };",
    ));
    assert_eq!(found, ["an `if` expression cannot be used here"]);
}

#[test]
fn declarations_take_no_if() {
    let src = "const K: int = if c { 1 } else { 2 };\n\nstruct P {\n    x: int = if c { 1 } else { 2 }\n}\n\nfn f(n: int = if c { 1 } else { 2 }) {}\n";
    assert_eq!(messages(src).len(), 3);
}

#[test]
fn a_bare_tuple_cannot_be_a_tail() {
    for (stmts, comma) in [("a, b", 1), ("let x = 1;\na, b, c", 16), ("a,", 1)] {
        let src = wrap_in_main(stmts);
        let found = diags(&src);
        assert_eq!(found.len(), 1, "{stmts}: {found:#?}");
        assert_eq!(
            found[0].message,
            "a tuple at the end of a block must be in parentheses"
        );
        assert_eq!(found[0].help, ["write `(a, b)`"]);
        let label = found[0].labels.iter().find(|l| l.primary).expect("a label");
        let body_start = src.find('{').expect("a body") + 6;
        assert_eq!(label.span.start as usize - body_start, comma, "{stmts}");
    }
    assert!(main_body("(a, b)").tail.is_some());
}

#[test]
fn braces_with_a_statement_are_a_block_expression() {
    let src = wrap_in_main("let x = { let y = 1; y };\nlet z = 2;");
    let found = diags(&src);
    assert_eq!(found.len(), 1, "{found:#?}");
    assert_eq!(found[0].message, "block expressions are not supported");
    assert_eq!(primary(&src, &found[0]), "{");
    let (parsed, _) = module_with_diags(&src);
    let Some(Item::Fn(main)) = parsed.items.first() else {
        panic!("expected `main`");
    };
    assert_eq!(main.body.stmts.len(), 2);
    // A malformed literal without a statement keeps its own diagnostics.
    let found = messages(&wrap_in_main("let d = {\"k\": };"));
    assert!(!found.is_empty());
    assert!(
        found
            .iter()
            .all(|m| m != "block expressions are not supported"),
        "{found:?}"
    );
    // Valid literals are untouched.
    module(&wrap_in_main(
        "let a = {};\nlet b = {1, 2};\nlet c = {\"k\": f()};",
    ));
}

#[test]
fn a_continued_if_statement_suggests_binding_its_value() {
    let found = diags(&wrap_in_main("if c { 1 } else { 2 } * 3;"));
    assert_eq!(
        found[0].message,
        "an `if` statement cannot be continued with `*`"
    );
    assert_eq!(
        found[0].help,
        ["to use its value, bind it first: `let v = if ... { ... } else { ... };`"]
    );
    let found = diags(&wrap_in_main("while c {} * 3;"));
    assert!(found[0].help.is_empty(), "{:?}", found[0].help);
}

#[test]
fn a_match_expression_names_the_workaround() {
    let found = diags(&wrap_in_main("let n = match x {\n    _ => { 1 }\n};"));
    assert_eq!(
        found[0].message,
        "`match` is a statement and cannot be used as an expression"
    );
    assert_eq!(
        found[0].help,
        [
            "declare `let x: T` before the `match` and assign it in each arm; `match` expressions are not supported yet"
        ]
    );
}

#[test]
fn a_negative_literal_after_a_block_statement_is_the_tail() {
    let block = main_body("if c {\n    f();\n}\n-9223372036854775808");
    assert_eq!(block.stmts.len(), 1);
    assert!(!block.open_end);
    let tail = block.tail.expect("a tail");
    assert!(matches!(tail.kind, ExprKind::Int(i64::MIN)), "{tail:?}");
}

#[test]
fn every_statement_records_its_semicolon() {
    let src = wrap_in_main("let x = 1 ;\nif c {}\nwhile c {};\nx");
    let block = body(&src);
    let semis: Vec<Option<&str>> = block
        .stmts
        .iter()
        .map(|stmt| {
            stmt.semi
                .map(|semi| &src[semi.start as usize..semi.end as usize])
        })
        .collect();
    assert_eq!(semis, [Some(";"), None, Some(";")]);
    let let_stmt = &block.stmts[0];
    let semi = let_stmt.semi.expect("a `;`");
    assert_eq!(
        &src[let_stmt.span.start as usize..semi.start as usize],
        "let x = 1 "
    );
}

#[test]
fn the_dump_shows_tails_open_ends_and_if_expressions() {
    let src = "fn f(c: bool) -> int {\n    let x = if c { 1 } else { 2 };\n    if c {\n        x\n    } else {\n        2\n    }\n}\n\nfn g() -> int {\n    1\n}\n\nfn h() {}\n";
    insta::assert_snapshot!(typhoon_ast::dump(&module(src)));
}

#[test]
fn a_malformed_literal_keeps_its_own_diagnostics() {
    for stmts in [
        "let x = { (1 };\nlet y = 2;",
        "let d = {\"k\": f(1 };\nlet y = 2;",
        "let s = {x for x in };",
        "let d = {k: v for k in xs if };",
    ] {
        let found = messages(&wrap_in_main(stmts));
        assert!(!found.is_empty(), "{stmts}");
        assert!(
            found
                .iter()
                .all(|m| m != "block expressions are not supported"),
            "{stmts}: {found:?}"
        );
    }
}

#[test]
fn a_statement_keyword_where_a_statement_starts_makes_a_block_expression() {
    for stmts in [
        "let x = { if c { 1 } else { 2 } 3 };",
        "let x = { while c {} for y in ys {} };",
        "let x = { f() };\nlet y = { g(); };",
    ] {
        let found = messages(&wrap_in_main(stmts));
        assert!(
            found
                .iter()
                .any(|m| m == "block expressions are not supported"),
            "{stmts}: {found:?}"
        );
    }
}
