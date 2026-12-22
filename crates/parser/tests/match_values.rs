//! `match` expressions in the parser (RFC-0015 §4.7 #2): the positions of
//! an `if` expression, a final `match` statement that opens the end of its
//! block, and the diagnostics of §4.10 #13 and #14.

mod common;

use common::{messages, module, module_with_diags, sexpr, wrap_in_main};
use typhoon_ast::{Block, ExprKind, Item, StmtKind};
use typhoon_diag::Diagnostic;

/// The body of `fn main() { <stmts> }`, which must parse.
fn main_body(stmts: &str) -> Block {
    match module(&wrap_in_main(stmts)).items.into_iter().next() {
        Some(Item::Fn(decl)) => decl.body,
        other => panic!("expected a function, got {other:?}"),
    }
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
fn a_final_match_statement_opens_the_end_of_its_block() {
    let block = main_body("match x {\n    _ => { 1 }\n}");
    assert!(block.tail.is_none());
    assert!(
        matches!(block.stmts.as_slice(), [stmt] if matches!(stmt.kind, StmtKind::Match { .. }))
    );
    assert!(block.open_end);
    assert!(block.has_value_tail());
    // Without a tail in any arm, the open-ended `match` has no value tail.
    let block = main_body("match x {\n    _ => {\n        f();\n    }\n}");
    assert!(block.open_end);
    assert!(!block.has_value_tail());
    // A value tail in any arm counts.
    let block = main_body("match x {\n    0 => { f(); }\n    _ => { 2 }\n}");
    assert!(block.has_value_tail());
    // A `;` after it, or a statement after it, closes the end.
    assert!(!main_body("match x {\n    _ => { 1 }\n};").open_end);
    assert!(!main_body("match x {\n    _ => { 1 }\n}\nf();").open_end);
}

#[test]
fn a_match_is_a_value_as_the_whole_value_of_its_statement() {
    let block = main_body(
        "let a = match x {\n    _ => { 1 }\n};\nlet (p, q): tuple<int, int> = match x {\n    _ => { (1, 2) }\n};\ny = match x {\n    0 => { 1 }\n    _ => { 2 }\n};\n(y) = match x {\n    _ => { 3 }\n};\nlet n = ((match x {\n    _ => { 4 }\n}));\nreturn match x {\n    _ => { 5 }\n};",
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
            "(match x {1})",
            "(match x {(tuple 1 2)})",
            "(match x {1} {2})",
            "(match x {3})",
            "(match x {4})",
            "(match x {5})",
        ]
    );
}

#[test]
fn a_parenthesized_match_is_the_tail() {
    for tail in [
        "(match x {\n    _ => { 1 }\n})",
        "((match x {\n    _ => { 1 }\n}))",
    ] {
        let block = main_body(tail);
        assert!(block.stmts.is_empty(), "{tail}");
        assert!(!block.open_end, "{tail}");
        let tail = block.tail.expect("a tail");
        assert_eq!(sexpr(&tail), "(match x {1})");
    }
}

#[test]
fn a_match_in_an_arm_or_a_branch_tail_is_a_value() {
    let block = main_body(
        "let v = match x {\n    _ => {\n        match y {\n            _ => { 1 }\n        }\n    }\n};",
    );
    let StmtKind::Let {
        value: Some(value), ..
    } = &block.stmts[0].kind
    else {
        panic!("expected a `let`");
    };
    let ExprKind::Match { arms, .. } = &value.kind else {
        panic!("expected a `match`");
    };
    // The inner `match` starts a statement of the arm, which is open-ended.
    let body = &arms[0].body;
    assert_eq!(body.stmts.len(), 1);
    assert!(body.open_end);
    assert!(body.has_value_tail());
    assert!(
        messages(&wrap_in_main(
            "let v = if c {\n    (match y {\n        _ => { 1 }\n    })\n} else { 2 };"
        ))
        .is_empty()
    );
}

#[test]
fn the_semicolon_after_a_match_value_ends_the_let() {
    let block = main_body("let n = match x {\n    _ => { 1 }\n};\nf();");
    assert_eq!(block.stmts.len(), 2);
    assert!(!block.open_end);
    assert!(matches!(block.stmts[0].kind, StmtKind::Let { .. }));
}

#[test]
fn a_misplaced_match_is_reported_at_its_keyword_and_the_parse_goes_on() {
    let src = wrap_in_main(
        "let a = 1 + match c {\n    _ => { 1 }\n};\nlet b = [x for x in xs if c or match d {\n    _ => { True }\n}];\nlet ok = 1;",
    );
    let found = diags(&src);
    assert_eq!(found.len(), 2, "{found:#?}");
    for diag in &found {
        assert_eq!(diag.message, "a `match` expression cannot be used here");
        assert_eq!(primary(&src, diag), "match");
    }
    assert_eq!(
        found[0].help,
        ["bind it first: `let v = match ... { ... };`"]
    );
    assert_eq!(
        found[1].help,
        ["use a `match` statement around the whole expression"]
    );
    let (parsed, _) = module_with_diags(&src);
    let Some(Item::Fn(main)) = parsed.items.first() else {
        panic!("expected `main`");
    };
    assert_eq!(main.body.stmts.len(), 3);
}

#[test]
fn a_match_is_never_a_value_of_a_compound_assignment_or_a_non_name_target() {
    for stmt in [
        "x += match c {\n    _ => { 1 }\n};",
        "p.x = match c {\n    _ => { 1 }\n};",
        "a, b = match c {\n    _ => { (1, 2) }\n};",
        "(a, b) = match c {\n    _ => { (1, 2) }\n};",
        "match (match c {\n    _ => { 1 }\n}) {\n    _ => {}\n}",
    ] {
        let found = messages(&wrap_in_main(stmt));
        assert_eq!(
            found,
            ["a `match` expression cannot be used here"],
            "{stmt}"
        );
    }
}

#[test]
fn declarations_take_no_match() {
    let src = "const K: int = match 1 {\n    _ => { 1 }\n};\n\nstruct P {\n    x: int = match 1 {\n        _ => { 1 }\n    }\n}\n\nfn f(n: int = match 1 {\n    _ => { 1 }\n}) {}\n";
    assert_eq!(
        messages(src),
        ["a `match` expression cannot be used here"; 3]
    );
}

#[test]
fn a_continued_match_statement_suggests_binding_its_value() {
    let found = diags(&wrap_in_main("match c {\n    _ => { 1 }\n} * 3;"));
    assert_eq!(
        found[0].message,
        "a `match` statement cannot be continued with `*`"
    );
    assert_eq!(
        found[0].help,
        ["to use its value, bind it first: `let v = match ... { ... };`"]
    );
}

#[test]
fn case_in_expression_position_is_still_reported() {
    let found = messages(&wrap_in_main("let n = case;"));
    assert_eq!(found, ["`case` is not used in `match`"]);
}

#[test]
fn a_match_without_arms_is_still_reported_in_a_value_position() {
    let found = messages(&wrap_in_main("let n = match x {};"));
    assert_eq!(found, ["`match` must have at least one arm"]);
}

#[test]
fn the_dump_shows_match_expressions() {
    let src = "fn f(x: int) -> int {\n    let y = match x {\n        _ => { 1 }\n    };\n    match y {\n        _ => { y }\n    }\n}\n";
    let dump = typhoon_ast::dump(&module(src));
    assert!(dump.contains("value MatchExpr @"), "{dump}");
    assert!(dump.contains("body Block (open end) @"), "{dump}");
    assert!(dump.contains("\n      Match @"), "{dump}");
}
