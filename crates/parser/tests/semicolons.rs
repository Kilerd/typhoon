//! `;` ends every statement and bodiless declaration (RFC-0015 §4.3), line
//! breaks are whitespace except where §4.4 keeps them, and the terminator
//! diagnostics of §4.10 #1, #2, #12, and #13.

mod common;

use common::{messages, module, module_with_diags, sexpr, stmts, wrap_in_main};
use typhoon_ast::{ExprKind, Item, PatternKind, Stmt, StmtKind};
use typhoon_diag::Diagnostic;

/// A module that uses every terminator of the table in RFC-0015 §4.3 #2.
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
    }
    if x > 1 {
        print(1);
    } else {
        print(2);
    };
    while True {
        break;
    }
    for i in range(3) {
        continue;
    };
    match x {
        _ => {
            print(x);
        }
    }
    return a, b;
}
";

/// Parses `src` and returns the AST dump, asserting no diagnostics.
fn dump(src: &str) -> String {
    typhoon_ast::dump(&module(src))
}

/// The statements of the first function in `src`, which may have
/// diagnostics.
fn first_fn_stmts(src: &str) -> Vec<Stmt> {
    let (module, _) = module_with_diags(src);
    match module.items.as_slice() {
        [Item::Fn(decl), ..] => decl.body.stmts.clone(),
        other => panic!("expected a function, got {other:?}"),
    }
}

/// The only diagnostic of parsing `src`.
fn only_diag(src: &str) -> Diagnostic {
    let (_, diags) = module_with_diags(src);
    let all: Vec<&Diagnostic> = diags.iter().collect();
    assert_eq!(
        all.len(),
        1,
        "expected one diagnostic for {src:?}, got {all:#?}"
    );
    all[0].clone()
}

/// The primary label of `diag` as `(start, end, message)`.
fn label(diag: &Diagnostic) -> (usize, usize, &str) {
    let label = diag
        .labels
        .iter()
        .find(|l| l.primary)
        .expect("a primary label");
    (
        label.span.start as usize,
        label.span.end as usize,
        label.message.as_str(),
    )
}

/// The byte offset right after the last token before `needle` in `src`.
fn end_of_token_before(src: &str, needle: &str) -> usize {
    let at = src.find(needle).expect("the needle");
    src[..at].trim_end().len()
}

/// Asserts that `src` reports exactly the diagnostics `expected`, in order.
fn reports(src: &str, expected: &[&str]) {
    let found = messages(src);
    assert_eq!(found, expected, "for {src:?}");
}

#[test]
fn line_breaks_are_whitespace() {
    // A space keeps every byte offset, so the dumps (spans included) must
    // be identical with and without the line breaks.
    let one_line = WITH_SEMICOLONS.replace('\n', " ");
    assert_eq!(dump(WITH_SEMICOLONS), dump(&one_line));
}

#[test]
fn the_semicolon_after_a_block_statement_is_optional() {
    let src = wrap_in_main(
        "if c {} else {};\nwhile c {};\nfor x in xs {};\nmatch x {\n    _ => {}\n};\nif c {}",
    );
    assert_eq!(dump(&src), dump(&src.replace("};", "} ")));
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
fn leading_operators_and_dots_continue_a_statement() {
    let list = stmts(
        "x = a\n    + b\n    * c;\nok = p\n    and q\n    or r;\nn = xs\n    .pop()\n    .abs();",
    );
    let values: Vec<String> = list
        .iter()
        .map(|stmt| match &stmt.kind {
            StmtKind::Assign { value, .. } => sexpr(value),
            other => panic!("expected an assignment, got {other:?}"),
        })
        .collect();
    assert_eq!(
        values,
        [
            "(+ a (* b c))",
            "(or (and p q) r)",
            "(call (. (call (. xs pop)) abs))",
        ]
    );
}

#[test]
fn a_bare_tuple_ends_at_a_comma_that_ends_its_line() {
    // Each `,` is trailing, so `let` and `return` are missing their `;` and
    // the next line starts the next statement.
    let src = wrap_in_main("let t = 1,\n    xs.pop();\nreturn a, b,\n    log(x);");
    let list = first_fn_stmts(&src);
    let kinds: Vec<&str> = list
        .iter()
        .map(|stmt| match &stmt.kind {
            StmtKind::Let { .. } => "let",
            StmtKind::Expr(_) => "expr",
            StmtKind::Return(_) => "return",
            _ => "other",
        })
        .collect();
    assert_eq!(kinds, ["let", "expr", "return", "expr"]);
    let StmtKind::Let {
        value: Some(value), ..
    } = &list[0].kind
    else {
        panic!("expected an initialized `let`");
    };
    assert_eq!(sexpr(value), "(tuple 1)");
    assert_eq!(
        messages(&src),
        [
            "expected `;` after a `let` declaration, found `xs`",
            "expected `;` after `return`, found `log`",
        ]
    );
}

#[test]
fn a_missing_semicolon_names_what_it_ends() {
    for (body, what) in [
        ("let x = 1\nprint(x);", "a `let` declaration"),
        ("let x: int\nprint(x);", "a `let` declaration"),
        ("let (a, b) = t\nprint(a);", "a `let` declaration"),
        ("x = 1\nprint(x);", "an assignment"),
        ("a, b = t\nprint(a);", "an assignment"),
        ("x += 1\nprint(x);", "an assignment"),
        ("f()\nprint(x);", "an expression statement"),
        ("return 1\nprint(x);", "`return`"),
        ("while c {\n    break\n    print(x);\n}", "`break`"),
        ("while c {\n    continue\n    print(x);\n}", "`continue`"),
    ] {
        let src = wrap_in_main(body);
        let diag = only_diag(&src);
        assert_eq!(
            diag.message,
            format!("expected `;` after {what}, found `print`"),
            "for {body:?}"
        );
        // The label sits where the `;` belongs.
        let at = end_of_token_before(&src, "print");
        assert_eq!(label(&diag), (at, at, "add `;` here"), "for {body:?}");
        assert!(
            diag.help.is_empty() && diag.notes.is_empty(),
            "for {body:?}"
        );
    }
    // The next line is still parsed as the next statement.
    let list = first_fn_stmts(&wrap_in_main("x = 1\nprint(x);"));
    assert_eq!(list.len(), 2);
    assert!(matches!(list[1].kind, StmtKind::Expr(_)));
}

#[test]
fn a_missing_semicolon_after_a_declaration_names_it() {
    for (src, what, found) in [
        (
            "import geo\nfn main() {}\n",
            "an `import` declaration",
            "`fn`",
        ),
        (
            "const N: int = 1\nfn main() {}\n",
            "a constant declaration",
            "`fn`",
        ),
        (
            "trait T {\n    fn f(self)\n    fn g(self);\n}\n",
            "a required method signature",
            "`fn`",
        ),
        (
            "extern libc {\n    fn abs(n: c_int) -> c_int\n}\n",
            "an extern function signature",
            "`}`",
        ),
    ] {
        let diag = only_diag(src);
        assert_eq!(
            diag.message,
            format!("expected `;` after {what}, found {found}"),
            "for {src:?}"
        );
        // Only statements that always need `;` get the help before `}`.
        assert!(diag.help.is_empty(), "for {src:?}");
    }
    let (module, _) = module_with_diags("const N: int = 1\nfn main() {}\n");
    assert_eq!(module.items.len(), 2);
}

#[test]
fn a_missing_semicolon_before_a_closing_brace_explains_which_statements_need_one() {
    let help = ["assignments, `let`, `return`, `break` and `continue` always end with `;`"];
    for (body, what) in [
        ("let x = 1", "a `let` declaration"),
        ("x = 1", "an assignment"),
        ("x -= 1", "an assignment"),
        ("return x", "`return`"),
        ("while c {\n    break\n}", "`break`"),
        ("while c {\n    continue\n}", "`continue`"),
    ] {
        let diag = only_diag(&wrap_in_main(body));
        assert_eq!(
            diag.message,
            format!("expected `;` after {what}, found `}}`"),
            "for {body:?}"
        );
        assert_eq!(diag.help, help, "for {body:?}");
    }
    // An expression is not in that list: before `}`, it is the block's
    // value (RFC-0015 §4.5 #1).
    let (module, diags) = module_with_diags(&wrap_in_main("f()"));
    assert!(diags.is_empty(), "{diags:?}");
    let [Item::Fn(decl)] = module.items.as_slice() else {
        panic!("expected one function, got {:?}", module.items);
    };
    assert!(decl.body.stmts.is_empty());
    assert_eq!(
        decl.body.tail.as_deref().map(sexpr),
        Some("(call f)".to_string())
    );
    // On the same line, the label is on the `}` itself.
    let src = "fn main() { x = 1 }\n";
    let diag = only_diag(src);
    let at = src.rfind('}').expect("a `}`");
    assert_eq!(label(&diag), (at, at + 1, "expected `;`"));
    assert_eq!(diag.help, help);
}

#[test]
fn a_missing_semicolon_on_the_same_line_skips_to_the_next_one() {
    let src = wrap_in_main("x = 1 f(a; b) y = 2; print(x);");
    let diag = only_diag(&src);
    assert_eq!(diag.message, "expected `;` after an assignment, found `f`");
    let at = src.find("f(a").expect("the call");
    assert_eq!(label(&diag), (at, at + 1, "expected `;`"));
    // `f(a; b) y = 2;` is skipped up to its `;` at depth 0.
    let list = first_fn_stmts(&src);
    assert_eq!(list.len(), 2);
    assert!(matches!(list[1].kind, StmtKind::Expr(_)));
    // An `else` after a skipped block goes with it, even on a new line.
    let src = wrap_in_main("x = 1 if c {}\nelse {}\nprint(x);");
    assert_eq!(
        messages(&src),
        ["expected `;` after an assignment, found `if`"]
    );
    assert_eq!(first_fn_stmts(&src).len(), 2);
}

#[test]
fn a_line_break_before_a_call_or_index_ends_the_statement() {
    let note = "a call's `(` and an index's `[` must be on the line of the expression they \
                apply to";
    for (body, found) in [("let y = f\n(x);", "`(`"), ("y = xs\n[0];", "`[`")] {
        let diag = only_diag(&wrap_in_main(body));
        assert!(
            diag.message.ends_with(&format!(", found {found}")),
            "for {body:?}: {}",
            diag.message
        );
        assert_eq!(diag.notes, [note], "for {body:?}");
    }
}

#[test]
fn a_bare_tuple_without_its_semicolon_points_at_the_line_break() {
    let note = "a tuple without parentheses ends at the end of its line; write `(...)` for a \
                multi-line tuple";
    for (body, what) in [
        ("let t = 1,\nxs.pop();", "a `let` declaration"),
        ("a, b = 1, 2,\nlog(a);", "an assignment"),
        // A `(` after the `,` could not continue the tuple anyway.
        ("let t = 1,\n(2, 3);", "a `let` declaration"),
        // Nor does speculation on type arguments cross that `,`, at any
        // depth: this is not the call `a<b<c, d>>(e)`.
        ("let t = a < b < c,\nd >> (e);", "a `let` declaration"),
        ("let t = a < b,\nc > (d);", "a `let` declaration"),
    ] {
        let src = wrap_in_main(body);
        let diag = only_diag(&src);
        assert!(
            diag.message
                .starts_with(&format!("expected `;` after {what}, found")),
            "for {body:?}: {}",
            diag.message
        );
        assert_eq!(diag.notes, [note], "for {body:?}");
        assert_eq!(first_fn_stmts(&src).len(), 2, "for {body:?}");
    }
}

#[test]
fn the_value_of_return_starts_on_its_line() {
    let src = "fn f() {\n    return\n    log(x);\n}\n";
    let diag = only_diag(src);
    assert_eq!(diag.message, "expected `;` after `return`, found `log`");
    let at = end_of_token_before(src, "log");
    assert_eq!(label(&diag), (at, at, "add `;` here"));
    assert_eq!(
        diag.notes,
        ["the value of `return` must start on the same line as `return`"]
    );
    let list = first_fn_stmts(src);
    assert_eq!(list.len(), 2);
    assert!(matches!(list[0].kind, StmtKind::Return(None)));
    assert!(matches!(list[1].kind, StmtKind::Expr(_)));
    // That note explains a `(` on the next line too.
    let diag = only_diag("fn f() {\n    return\n    (1);\n}\n");
    assert_eq!(
        diag.notes,
        ["the value of `return` must start on the same line as `return`"]
    );
}

#[test]
fn type_arguments_may_span_lines_inside_parentheses_of_a_bare_tuple() {
    let list = stmts("let t = (f<dict<str,\n    int>>(x)), 1;");
    let StmtKind::Let {
        value: Some(value), ..
    } = &list[0].kind
    else {
        panic!("expected an initialized `let`");
    };
    let ExprKind::Tuple(items) = &value.kind else {
        panic!("expected a tuple, got {:?}", value.kind);
    };
    assert!(matches!(
        &items[0].kind,
        ExprKind::Call {
            type_args: Some(_),
            ..
        }
    ));
}

#[test]
fn a_semicolon_that_ends_no_statement_is_unnecessary() {
    for src in [
        wrap_in_main("x = 1;;"),
        wrap_in_main("; x = 1;"),
        wrap_in_main("if c {};;"),
        ";\nfn main() {}\n".to_string(),
        "import geo;;\n".to_string(),
        "fn main() {};\n".to_string(),
        "struct S {\n    x: int\n};\n".to_string(),
        "union E {\n    A\n};\n".to_string(),
        "struct S {}\nimpl S {};\n".to_string(),
        "struct S {}\nimpl S {\n    fn f(self) {};\n}\n".to_string(),
        "trait T {\n    fn f(self) {};\n}\n".to_string(),
        "trait T {\n    fn f(self) -> int;\n};\n".to_string(),
        "extern libc {\n    fn abs(n: c_int) -> c_int;\n};\n".to_string(),
        // Between the members of an `impl`, `trait`, or `extern` block.
        "struct S {}\nimpl S {\n    fn f(self) {}\n    ;\n}\n".to_string(),
        "trait T {\n    fn f(self);;\n}\n".to_string(),
        "extern libc {\n    fn abs(n: c_int) -> c_int;;\n}\n".to_string(),
    ] {
        let diag = only_diag(&src);
        assert_eq!(diag.message, "unnecessary `;`", "for {src:?}");
        let (start, end, message) = label(&diag);
        assert_eq!(&src[start..end], ";", "for {src:?}");
        assert_eq!(message, "this `;` does not end a statement", "for {src:?}");
        assert_eq!(diag.help, ["remove it"], "for {src:?}");
    }
}

#[test]
fn a_semicolon_between_fields_variants_or_arms_is_rejected() {
    for (src, between) in [
        ("struct S {\n    x: int;\n}\n", "fields"),
        ("struct S {\n    x: int, y: int;\n}\n", "fields"),
        ("union E {\n    A;\n}\n", "variants"),
        ("union E {\n    A(int);\n    B\n}\n", "variants"),
    ] {
        reports(
            src,
            &[&format!(
                "expected `,` or a line break between {between}, found `;`"
            )],
        );
    }
    reports(
        "fn main() {\n    match x {\n        _ => {};\n    }\n}\n",
        &["expected a line break between match arms, found `;`"],
    );
}

#[test]
fn a_block_statement_cannot_be_continued() {
    for (body, statement, token) in [
        ("if c {} * 2;", "an `if`", "`*`"),
        ("if c {} else {}.len();", "an `if`", "`.`"),
        ("if c {}?;", "an `if`", "`?`"),
        ("while c {} == 1;", "a `while`", "`==`"),
        ("for x in xs {} = 1;", "a `for`", "`=`"),
        ("match x {\n    _ => {}\n} += 1;", "a `match`", "`+=`"),
        ("if c {}\nand d;", "an `if`", "`and`"),
    ] {
        let src = wrap_in_main(&format!("{body}\nprint(x);"));
        let diag = only_diag(&src);
        assert_eq!(
            diag.message,
            format!("{statement} statement cannot be continued with {token}"),
            "for {body:?}"
        );
        let keyword = statement.split(' ').nth(1).expect("a keyword");
        assert_eq!(
            label(&diag).2,
            format!("the {keyword} statement ended at the `}}` before this"),
            "for {body:?}"
        );
        // The statement is kept, and the rest of it skipped.
        assert_eq!(first_fn_stmts(&src).len(), 2, "for {body:?}");
    }
}

#[test]
fn a_prefix_operator_after_a_block_statement_starts_the_next_statement() {
    let list = stmts("if c {}\n-x;\nwhile c {} +y;\nfor v in xs {} ~z;");
    assert_eq!(list.len(), 6);
    let values: Vec<String> = list
        .iter()
        .filter_map(|stmt| match &stmt.kind {
            StmtKind::Expr(e) => Some(sexpr(e)),
            _ => None,
        })
        .collect();
    assert_eq!(values, ["(- x)", "(+ y)", "(~ z)"]);
    // `not` too, so `} not in xs` is not a membership test.
    assert!(!messages(&wrap_in_main("if c {} not in xs;")).is_empty());
}

#[test]
fn int_min_folds_after_a_block_statement() {
    // The lexer leaves `-` and the magnitude apart after a `}` (RFC-0015
    // §4.2 #5); as a prefix operator the parser folds them as the lexer does
    // elsewhere, including the binding of `**`.
    for value in ["-9223372036854775808", "-9223372036854775808 ** 2"] {
        let list = stmts(&format!("x = {value};"));
        let StmtKind::Assign { value: folded, .. } = &list[0].kind else {
            panic!("expected an assignment");
        };
        let expected = sexpr(folded);
        for body in [
            format!("if c {{}}\n{value};"),
            format!("while c {{}} {value};"),
        ] {
            let list = stmts(&body);
            assert_eq!(list.len(), 2, "for {body:?}");
            let StmtKind::Expr(e) = &list[1].kind else {
                panic!("expected an expression statement for {body:?}");
            };
            assert_eq!(sexpr(e), expected, "for {body:?}");
        }
    }
    let list = stmts("if c {}\n-9223372036854775808;");
    let StmtKind::Expr(e) = &list[1].kind else {
        panic!("expected an expression statement");
    };
    assert!(matches!(e.kind, ExprKind::Int(i64::MIN)));
    assert_eq!(e.span.end - e.span.start, 20);
}

#[test]
fn a_line_break_inside_int_min_marks_nothing_after_it() {
    // The `{` stays on the line of the header, and the `?` on the line of
    // its operand (RFC-0015 §4.2 #2, §4.4 #4, #5).
    let list = stmts("match -\n    9223372036854775808 {\n    _ => {}\n}");
    let StmtKind::Match { subject, .. } = &list[0].kind else {
        panic!("expected a match");
    };
    assert!(matches!(subject.kind, ExprKind::Int(i64::MIN)));
    let list = stmts("x = -\n    0x8000000000000000?;");
    let StmtKind::Assign { value, .. } = &list[0].kind else {
        panic!("expected an assignment");
    };
    assert_eq!(sexpr(value), "(? -9223372036854775808)");
}

#[test]
fn int_min_folds_in_a_pattern_after_an_arm() {
    let list = stmts("match x {\n    0 => {}\n    -9223372036854775808 => {}\n}");
    let StmtKind::Match { arms, .. } = &list[0].kind else {
        panic!("expected a match");
    };
    assert!(matches!(arms[1].pattern.kind, PatternKind::Int(i64::MIN)));
}

#[test]
fn the_magnitude_of_int_min_after_a_binary_minus_is_too_large() {
    let too_large = ["integer literal is too large for `int`"];
    // After `}` the parser reports it; after `)` the lexer does, as before.
    reports(&wrap_in_main("x = {} - 9223372036854775808;"), &too_large);
    reports(&wrap_in_main("x = f() - 9223372036854775808;"), &too_large);
    // A folded magnitude and a postfix `?` end an operand too.
    let src = wrap_in_main("if c {}\n-9223372036854775808 - 9223372036854775808;");
    reports(&src, &too_large);
    let list = first_fn_stmts(&src);
    let StmtKind::Expr(e) = &list[1].kind else {
        panic!("expected an expression statement");
    };
    assert!(
        sexpr(e).starts_with("(- -9223372036854775808 "),
        "{}",
        sexpr(e)
    );
    reports(&wrap_in_main("x = f()? - 9223372036854775808;"), &too_large);
}

#[test]
fn a_semicolon_keeps_the_diagnostic_of_its_statement() {
    // The legacy declaration and the tuple compound assignment report what
    // they reported before `;` was required.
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
fn the_retired_pass_keeps_its_diagnostic() {
    let unknown = ["unknown keyword `pass`"];
    for body in ["pass", "pass;"] {
        reports(&wrap_in_main(body), &unknown);
        reports(&format!("struct S {{\n    {body}\n}}\n"), &unknown);
        reports(
            &format!("struct S {{}}\nimpl S {{\n    {body}\n}}\n"),
            &unknown,
        );
        reports(&format!("trait T {{\n    {body}\n}}\n"), &unknown);
    }
}
