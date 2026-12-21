//! Statement parsing (DESIGN 3.4, 3.5).

mod common;

use common::{expr_dump, module, sexpr, stmts, stmts_dump, wrap_in_main};
use typhoon_ast::{Expr, ExprKind, Item, LetPattern, Stmt, StmtKind};

fn only(body: &str) -> Stmt {
    let mut stmts = stmts(body);
    assert_eq!(stmts.len(), 1, "expected exactly one statement in {body:?}");
    stmts.pop().expect("one statement")
}

fn name_of(expr: &Expr) -> &str {
    match &expr.kind {
        ExprKind::Name(name) => &name.name,
        other => panic!("expected a name, got {other:?}"),
    }
}

#[test]
fn expression_statement() {
    let stmt = only("print(1);");
    match stmt.kind {
        StmtKind::Expr(Expr {
            kind: ExprKind::Call { .. },
            ..
        }) => {}
        other => panic!("{other:?}"),
    }
}

#[test]
fn assignment_to_a_name() {
    let stmt = only("x = 1;");
    match stmt.kind {
        StmtKind::Assign { target, value } => {
            assert_eq!(name_of(&target), "x");
            assert!(matches!(value.kind, ExprKind::Int(1)));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn assignment_targets_may_be_attributes_and_indexes() {
    for (body, expected) in [
        ("p.x = 1.0;", "Attribute"),
        ("xs[0] = 1;", "Index"),
        ("self.items[i] = v;", "Index"),
    ] {
        let stmt = only(body);
        match stmt.kind {
            StmtKind::Assign { target, .. } => {
                let actual = match target.kind {
                    ExprKind::Attribute { .. } => "Attribute",
                    ExprKind::Index { .. } => "Index",
                    other => panic!("{other:?}"),
                };
                assert_eq!(actual, expected, "for {body:?}");
            }
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn annotated_let() {
    let stmt = only("let x: int = 1;");
    match stmt.kind {
        StmtKind::Let {
            pattern: LetPattern::Single(elem),
            ty,
            value,
        } => {
            assert_eq!(elem.name.name, "x");
            assert!(!elem.mutable);
            assert_eq!(common::stype(&ty.expect("a type")), "int");
            assert!(matches!(value.expect("initializer").kind, ExprKind::Int(1)));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn annotated_let_with_a_generic_type() {
    let stmt = only("let d: dict<str, list<int>> = {};");
    match stmt.kind {
        StmtKind::Let { ty: Some(ty), .. } => {
            assert_eq!(common::stype(&ty), "dict<str,list<int>>");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn annotated_let_with_an_optional_type() {
    let stmt = only("let r: int | None = None;");
    match stmt.kind {
        StmtKind::Let { ty: Some(ty), .. } => assert_eq!(common::stype(&ty), "int|None"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn return_with_and_without_a_value() {
    match only("return;").kind {
        StmtKind::Return(None) => {}
        other => panic!("{other:?}"),
    }
    match only("return 1 + 2;").kind {
        StmtKind::Return(Some(value)) => assert!(matches!(value.kind, ExprKind::Binary { .. })),
        other => panic!("{other:?}"),
    }
}

#[test]
fn return_followed_by_newline_always_ends_empty_return() {
    let list = stmts("return;\n42;");
    assert_eq!(list.len(), 2);
    assert!(matches!(list[0].kind, StmtKind::Return(None)));
    assert!(matches!(
        list[1].kind,
        StmtKind::Expr(Expr {
            kind: ExprKind::Int(42),
            ..
        })
    ));
}

#[test]
fn break_and_continue() {
    assert!(matches!(only("break;").kind, StmtKind::Break));
    assert!(matches!(only("continue;").kind, StmtKind::Continue));
}

#[test]
fn if_without_else() {
    match only("if x {}").kind {
        StmtKind::If {
            elifs, else_, then, ..
        } => {
            assert!(then.stmts.is_empty());
            assert!(elifs.is_empty());
            assert!(else_.is_none());
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn if_else_if_else_and_newline_before_else() {
    match only("if a {}\nelse if b {}\nelse if c {}\nelse {}").kind {
        StmtKind::If { elifs, else_, .. } => {
            assert_eq!(elifs.len(), 2);
            assert!(else_.is_some());
        }
        other => panic!("{other:?}"),
    }
    match only("if a { return 1; } else if b { return 2; } else { return 3; }").kind {
        StmtKind::If { elifs, else_, .. } => {
            assert_eq!(elifs.len(), 1);
            assert!(else_.is_some());
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn control_flow_headers_accept_set_and_dict_literals_directly() {
    match only("if x in {1, 2, 3} {\n    print(x);\n}").kind {
        StmtKind::If { cond, then, .. } => {
            assert_eq!(sexpr(&cond), "(cmp x in (set 1 2 3))");
            assert_eq!(then.stmts.len(), 1);
        }
        other => panic!("{other:?}"),
    }
    match only("if {\"a\": 1}[\"a\"] == 1 {\n    print(1);\n}").kind {
        StmtKind::If { cond, then, .. } => {
            assert_eq!(sexpr(&cond), "(cmp (index (dict \"a\":1) \"a\") == 1)");
            assert_eq!(then.stmts.len(), 1);
        }
        other => panic!("{other:?}"),
    }
    match only("for k in {\"a\": 1, \"b\": 2} {\n    print(k);\n}").kind {
        StmtKind::For {
            var, iter, body, ..
        } => {
            assert_eq!(var.name, "k");
            assert_eq!(sexpr(&iter), "(dict \"a\":1 \"b\":2)");
            assert_eq!(body.stmts.len(), 1);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn multiline_expressions_and_continuation_boundaries() {
    // Trailing `=` and `+`, plus multi-line dict and comprehension, plus leading `.`
    let list = stmts(
        "total =\n    a +\n    b;\n\
         d = {\n    \"a\": 1,\n    \"b\": 2,\n};\n\
         s = {\n    v * 2\n    for v in xs\n    if v > 0\n};\n\
         label = \"  hi  \"\n    .strip()\n    .lower();",
    );
    assert_eq!(list.len(), 4);

    // Leading `(` starts a new statement rather than continuing the line above.
    let two = stmts("x = f;\n(u, v) = pair;");
    assert_eq!(two.len(), 2);

    // A call's `(` must be on the line of the `>` (RFC-0015 §4.4 #5), so
    // `a<b>` followed by `(c)` on the next line is a comparison chain, inside
    // parentheses too.
    for src in ["r = a<b>\n(c);", "r = (a<b>\n(c));"] {
        let StmtKind::Assign { value, .. } = only(src).kind else {
            panic!("expected an assignment for {src:?}");
        };
        assert_eq!(sexpr(&value), "(cmp a < b > c)", "for {src:?}");
    }
    // With the `(` on the line of the `>`, the type arguments may span lines.
    for src in ["r = a<b>(c);", "r = a<\nb>(c);", "r = (a<\n    b\n>(c));"] {
        let StmtKind::Assign { value, .. } = only(src).kind else {
            panic!("expected an assignment for {src:?}");
        };
        assert_eq!(sexpr(&value), "(call a<b> c)", "for {src:?}");
    }
}

#[test]
fn while_loop() {
    match only("while i < 5 {\n    i = i + 1;\n}").kind {
        StmtKind::While { cond, body } => {
            assert!(matches!(cond.kind, ExprKind::Compare { .. }));
            assert_eq!(body.stmts.len(), 1);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn for_loop() {
    match only("for i in range(10) {\n    print(i);\n}").kind {
        StmtKind::For {
            var, iter, body, ..
        } => {
            assert_eq!(var.name, "i");
            assert!(matches!(iter.kind, ExprKind::Call { .. }));
            assert_eq!(body.stmts.len(), 1);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn nested_blocks() {
    let stmt = only(
        "for i in range(3) {\n    if i > 1 {\n        while True {\n            break;\n        }\n    }\n}",
    );
    let StmtKind::For { body, .. } = stmt.kind else {
        panic!("expected a for loop")
    };
    let StmtKind::If { then, .. } = &body.stmts[0].kind else {
        panic!("expected an if")
    };
    let StmtKind::While { body, .. } = &then.stmts[0].kind else {
        panic!("expected a while")
    };
    assert!(matches!(body.stmts[0].kind, StmtKind::Break));
}

#[test]
fn statement_after_nested_blocks() {
    let stmts = stmts("if a {\n    if b {}\n}\nx = 1;");
    assert_eq!(stmts.len(), 2);
    assert!(matches!(stmts[0].kind, StmtKind::If { .. }));
    assert!(matches!(stmts[1].kind, StmtKind::Assign { .. }));
}

#[test]
fn blank_and_comment_lines_are_ignored() {
    let stmts = stmts("x = 1;\n\n# a comment\n\ny = 2;  # trailing comment");
    assert_eq!(stmts.len(), 2);
}

#[test]
fn statement_spans_exclude_the_newline() {
    let src = wrap_in_main("x = 1;");
    let module = module(&src);
    let Item::Fn(decl) = &module.items[0] else {
        panic!("expected a function")
    };
    let stmt = &decl.body.stmts[0];
    assert_eq!(&src[stmt.span.range()], "x = 1");
}

#[test]
fn kitchen_sink_snapshot() {
    let body = "\
let mut x: int = 1;
x = x + 1;
if x < 2 {
    print(\"small\");
} else if x < 10 {
    print(\"medium\");
} else {
    print(\"large\");
}
while x > 0 {
    x = x - 1;
    if x == 3 {
        continue;
    }
    if x == 1 {
        break;
    }
}
for i in range(0, 10, 2) {
    print(f\"i={i:.2f}\");
}
return None;";
    insta::assert_snapshot!(stmts_dump(body));
}

#[test]
fn index_and_attribute_assignment_snapshot() {
    insta::assert_snapshot!(stmts_dump("self.items[i] = v;"));
}

#[test]
fn expression_spans_are_exact() {
    assert_eq!(expr_dump("1"), "Int 1 @0..1");
}

#[test]
fn calls_may_span_several_lines() {
    let stmts = stmts("print(\n    1,\n    2,\n);");
    assert_eq!(stmts.len(), 1);
    let StmtKind::Expr(expr) = &stmts[0].kind else {
        panic!("expected an expression")
    };
    assert_eq!(common::sexpr(expr), "(call print 1 2)");
}

#[test]
fn a_file_without_a_trailing_newline_parses() {
    let module = module("fn main() {}");
    assert_eq!(module.items.len(), 1);
}

#[test]
fn a_comment_may_end_the_file() {
    let module = module("fn main() {}\n# done");
    assert_eq!(module.items.len(), 1);
}

#[test]
fn tab_indentation_parses_cleanly() {
    let module = module("fn main() {\n\tx = 1;\n\tif x == 1 {\n\t\tprint(x);\n\t}\n}\n");
    assert_eq!(module.items.len(), 1);
}

#[test]
fn tuple_unpacking_parses_as_a_tuple_on_both_sides() {
    let stmt = only("a, b = 1, 2;");
    let StmtKind::Assign { target, value } = &stmt.kind else {
        panic!("expected an assignment, got {:?}", stmt.kind)
    };
    assert_eq!(common::sexpr(target), "(tuple a b)");
    assert_eq!(common::sexpr(value), "(tuple 1 2)");
}

#[test]
fn a_bare_tuple_may_be_returned() {
    let stmt = only("return a, b;");
    let StmtKind::Return(Some(value)) = &stmt.kind else {
        panic!("expected a return, got {:?}", stmt.kind)
    };
    assert_eq!(common::sexpr(value), "(tuple a b)");
}

#[test]
fn a_trailing_comma_still_makes_a_tuple() {
    let stmt = only("x = 1,;");
    let StmtKind::Assign { value, .. } = &stmt.kind else {
        panic!("expected an assignment, got {:?}", stmt.kind)
    };
    assert_eq!(common::sexpr(value), "(tuple 1)");
}

#[test]
fn an_annotated_declaration_accepts_a_bare_tuple() {
    let stmt = only("let t: tuple<int, int> = 1, 2;");
    let StmtKind::Let { value, .. } = &stmt.kind else {
        panic!("expected a declaration, got {:?}", stmt.kind)
    };
    assert_eq!(common::sexpr(value.as_ref().unwrap()), "(tuple 1 2)");
}

#[test]
fn an_unpacking_target_must_be_assignable() {
    let messages = common::messages("fn main() {\n    a, f() = 1, 2\n}\n");
    assert!(
        messages
            .iter()
            .any(|m| m.contains("invalid assignment target")),
        "{messages:?}"
    );
}

#[test]
fn boolean_conditions_keep_their_structure() {
    let stmt = only("if a and not b or c {}");
    let StmtKind::If { cond, .. } = &stmt.kind else {
        panic!("expected an if")
    };
    assert_eq!(common::sexpr(cond), "(or (and a (not b)) c)");
}

#[test]
fn deeply_nested_statements_keep_their_shape() {
    let stmts = stmts(
        "for i in range(3) {\n    for j in range(3) {\n        if i == j {\n            print(i);\n        } else {\n            continue;\n        }\n    }\n}\n",
    );
    assert_eq!(stmts.len(), 1);
    let StmtKind::For { body, .. } = &stmts[0].kind else {
        panic!("expected a for")
    };
    let StmtKind::For { body, .. } = &body.stmts[0].kind else {
        panic!("expected a for")
    };
    let StmtKind::If { else_, .. } = &body.stmts[0].kind else {
        panic!("expected an if")
    };
    assert!(else_.is_some());
}

#[test]
fn compound_assignment_parses_all_twelve_operators_and_targets() {
    let cases = [
        ("x += 1;", typhoon_ast::BinOp::Add),
        ("x -= 1;", typhoon_ast::BinOp::Sub),
        ("x *= 2;", typhoon_ast::BinOp::Mul),
        ("x /= 2.0;", typhoon_ast::BinOp::Div),
        ("x //= 2;", typhoon_ast::BinOp::FloorDiv),
        ("x %= 3;", typhoon_ast::BinOp::Mod),
        ("x **= 2;", typhoon_ast::BinOp::Pow),
        ("x &= 7;", typhoon_ast::BinOp::BitAnd),
        ("x |= 8;", typhoon_ast::BinOp::BitOr),
        ("x ^= 1;", typhoon_ast::BinOp::BitXor),
        ("x <<= 2;", typhoon_ast::BinOp::Shl),
        ("x >>= 1;", typhoon_ast::BinOp::Shr),
    ];
    for (src, expected_op) in cases {
        let stmt = only(src);
        let StmtKind::AugAssign {
            target, op, value, ..
        } = &stmt.kind
        else {
            panic!("expected AugAssign for `{src}`, got {:?}", stmt.kind);
        };
        assert_eq!(*op, expected_op, "{src}");
        assert_eq!(common::sexpr(target), "x");
        assert!(!common::sexpr(value).is_empty());
    }
    // Field, index, and line continuation after the compound operator.
    let field = only("p.x +=\n        1;");
    assert!(matches!(
        field.kind,
        StmtKind::AugAssign {
            op: typhoon_ast::BinOp::Add,
            ..
        }
    ));
    let index = only("xs[i] *= 2;");
    assert!(matches!(
        index.kind,
        StmtKind::AugAssign {
            op: typhoon_ast::BinOp::Mul,
            ..
        }
    ));
}
