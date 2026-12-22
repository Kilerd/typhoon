//! The syntax diagnostics of compile-time reflection (RFC-0016 §4.14 #1–#3)
//! and its recovery, and the diagnostics that stay as they were: a nested
//! attribute and a nested constant.

mod common;

use common::{messages, module_with_diags, wrap_in_main};
use typhoon_ast::{Item, StmtKind};
use typhoon_diag::Diagnostic;

/// The diagnostics of parsing `fn main() { <stmts> }`.
fn body_diags(stmts: &str) -> (String, Vec<Diagnostic>) {
    let src = wrap_in_main(stmts);
    let (_, diags) = module_with_diags(&src);
    let diags = diags.iter().cloned().collect();
    (src, diags)
}

/// The messages of parsing `fn main() { <stmts> }`.
fn body_messages(stmts: &str) -> Vec<String> {
    messages(&wrap_in_main(stmts))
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

/// Whether `diag` has the help line `help`.
fn has_help(diag: &Diagnostic, help: &str) -> bool {
    diag.help.iter().any(|h| h == help)
}

/// The statement kinds of the body of `fn main() { <stmts> }`, parsed
/// with whatever diagnostics.
fn body_kinds(stmts: &str) -> Vec<String> {
    let (module, _) = module_with_diags(&wrap_in_main(stmts));
    let Some(Item::Fn(decl)) = module.items.first() else {
        panic!("expected a function");
    };
    decl.body
        .stmts
        .iter()
        .map(|stmt| match &stmt.kind {
            StmtKind::Let { .. } => "let".to_string(),
            StmtKind::Expr(_) => "expr".to_string(),
            StmtKind::Reflect(_) => "reflect".to_string(),
            other => format!("{other:?}"),
        })
        .collect()
}

#[test]
fn else_if_after_const_if_is_reported_and_read_as_else_const_if() {
    let (src, diags) = body_diags(
        "const if a {\n    f();\n} else if b {\n    g();\n} else {\n    h();\n}\nlet y = 1;",
    );
    assert_eq!(diags.len(), 1, "{diags:#?}");
    assert_eq!(
        diags[0].message,
        "expected `{` or `const if` after `else` in `const if`, found `if`"
    );
    assert_eq!(primary(&src, &diags[0]), "if");
    assert!(has_help(
        &diags[0],
        "write `else const if` for a compile-time branch, or `else { if ... { ... } }` for a \
         runtime branch"
    ));
    // The branch, the `else`, and what follows are still parsed.
    assert_eq!(
        body_kinds("const if a {} else if b {} else {}\nlet y = 1;"),
        ["reflect", "let"]
    );
    // A runtime `if` inside the `else` block is no compile-time branch.
    assert!(body_messages("const if a {\n} else {\n    if b {\n    }\n}").is_empty());
}

#[test]
fn anything_but_a_block_or_const_if_after_else_is_reported() {
    for (stmts, found) in [
        ("const if a {} else const match T {}", "`const`"),
        ("const if a {} else b {}", "`b`"),
        ("const if a {} else;", "`;`"),
    ] {
        let found_msg =
            format!("expected `{{` or `const if` after `else` in `const if`, found {found}");
        assert_eq!(body_messages(stmts), [found_msg], "{stmts}");
    }
    assert_eq!(
        body_kinds("const if a {} else b {}\nlet y = 1;"),
        ["reflect", "let"]
    );
}

#[test]
fn a_misplaced_const_value_is_reported_once_and_parsed() {
    let cases = [
        ("print(const if c { 1 } else { 2 });", "a `const if`"),
        (
            "let x = 1 + const match T {\n    _ => { 1 }\n};",
            "a `const match`",
        ),
        ("return Ok(const build v {});", "a `const build`"),
        ("let t = (1, const build T for f { 0 });", "a `const build`"),
        ("xs[0] = const if c { 1 } else { 2 };", "a `const if`"),
        (
            "let n = (const match x as v(p) { 1 }).y;",
            "a `const match`",
        ),
        (
            "while const if c { True } else { False } {}",
            "a `const if`",
        ),
        ("let s = f\"{const build v {}}\";", "a `const build`"),
    ];
    for (stmts, what) in cases {
        let (src, diags) = body_diags(stmts);
        assert_eq!(diags.len(), 1, "{stmts}: {diags:#?}");
        assert_eq!(
            diags[0].message,
            format!("{what} expression cannot be used here"),
            "{stmts}"
        );
        let keyword = what.trim_start_matches("a ").trim_matches('`');
        assert_eq!(primary(&src, &diags[0]), keyword, "{stmts}");
    }
}

#[test]
fn a_misplaced_const_value_suggests_how_to_keep_it() {
    let (_, diags) = body_diags("f(const build v {});");
    assert!(has_help(
        &diags[0],
        "bind it first: `let v = const build ...;`"
    ));
    let (_, diags) = body_diags("f(const match T {\n    _ => { 1 }\n});");
    assert!(has_help(
        &diags[0],
        "bind it first: `let v = const match ... { ... };`"
    ));
    let (_, diags) = body_diags("f(const if c { 1 } else { 2 });");
    assert!(has_help(
        &diags[0],
        "bind it first: `let v = const if ... { ... } else { ... };`"
    ));
    // Evaluated only on some paths: binding it first would change that.
    let (_, diags) = body_diags("let x = a or const if c { True } else { False };");
    assert!(has_help(
        &diags[0],
        "use a `const if` statement around the whole expression"
    ));
    // A `const build` has no statement form.
    let (_, diags) = body_diags("let x = a or const build v {};");
    assert!(has_help(
        &diags[0],
        "bind it first: `let v = const build ...;`"
    ));
}

#[test]
fn a_discarded_const_build_is_reported_without_a_missing_semicolon() {
    let message = "`const build` produces a value and cannot be used as a statement";
    for stmts in [
        "const build v {};",
        "const build T for f {\n    1\n};",
        "const build v {}\nf();",
        "(const build v {});",
    ] {
        let (src, diags) = body_diags(stmts);
        assert_eq!(diags.len(), 1, "{stmts}: {diags:#?}");
        assert_eq!(diags[0].message, message, "{stmts}");
        assert!(
            primary(&src, &diags[0]).starts_with("const build"),
            "{stmts}"
        );
    }
    assert_eq!(body_kinds("const build v {}\nf();"), ["expr", "expr"]);
}

#[test]
fn const_build_with_a_colon_or_an_equals_sign_is_a_nested_constant() {
    for stmts in [
        "const build: int = 1;",
        "const build = 1;",
        "const X: int = 1;",
    ] {
        assert_eq!(
            body_messages(stmts),
            ["`const` declarations are only allowed at top level"],
            "{stmts}"
        );
    }
}

#[test]
fn nested_attributes_keep_their_diagnostic() {
    for stmts in [
        "@derive(Eq)\nstruct P {}",
        "@link(\"m\")\nlet x = 1;",
        "@ 1;",
    ] {
        let messages = body_messages(stmts);
        assert_eq!(
            messages[0], "attributes are only allowed on top-level structs, unions and enums",
            "{stmts}"
        );
    }
}

#[test]
fn an_iterable_outside_const_for_is_reported() {
    let cases = [
        ("let fs = @fields(T);", "fields"),
        ("@variants(T);", "variants"),
        ("for f in @tuple_fields(T) {}", "tuple_fields"),
        ("print(@variant_fields(v));", "variant_fields"),
        ("@members(T);", "members"),
    ];
    for (stmts, name) in cases {
        let (src, diags) = body_diags(stmts);
        assert_eq!(diags.len(), 1, "{stmts}: {diags:#?}");
        assert_eq!(
            diags[0].message,
            format!("`@{name}(...)` can only be used as the iterable of `const for`")
        );
        assert!(primary(&src, &diags[0]).starts_with(&format!("@{name}(")));
    }
}

#[test]
fn a_const_for_needs_a_compile_time_iterable() {
    for (stmts, found) in [
        ("const for f in xs {}", "`xs`"),
        ("const for f in @type_name(T) {}", "`@`"),
        ("const for f in {}", "`{`"),
    ] {
        assert_eq!(
            body_messages(stmts),
            [format!("expected a compile-time iterable, found {found}")],
            "{stmts}"
        );
    }
    assert_eq!(
        body_kinds("const for f in xs {\n    g();\n}\nlet y = 1;"),
        ["let"]
    );
    assert_eq!(
        body_messages("const for f in @fields(T {}"),
        ["expected `)`, found `{`"]
    );
}

#[test]
fn a_const_for_is_no_value() {
    let (src, diags) = body_diags("let x = const for f in @fields(T) {};");
    assert_eq!(diags.len(), 1, "{diags:#?}");
    assert_eq!(
        diags[0].message,
        "a `const for` loop cannot be used as a value"
    );
    assert_eq!(primary(&src, &diags[0]), "const for f in @fields(T) {}");
}

#[test]
fn an_unknown_meta_primitive_is_reported() {
    let (src, diags) = body_diags("@foo(1, 2);\nlet x = @sizeof(int) + 1;");
    let found: Vec<&str> = diags.iter().map(|d| d.message.as_str()).collect();
    assert_eq!(
        found,
        [
            "unknown compile-time primitive `@foo`",
            "unknown compile-time primitive `@sizeof`"
        ]
    );
    assert_eq!(primary(&src, &diags[0]), "@foo");
    assert_eq!(primary(&src, &diags[1]), "@sizeof");
    // Above a declaration, `pub` or not, it says where attributes go.
    for stmts in ["@repr(C)\nstruct S {}", "@repr(C)\npub struct S {}"] {
        let (_, diags) = body_diags(stmts);
        assert_eq!(diags[0].message, "unknown compile-time primitive `@repr`");
        assert!(
            has_help(
                &diags[0],
                "attributes are only allowed at the top level, on the line above a `struct`, a \
                 `union`, an `enum` or an `extern` block"
            ),
            "{stmts}"
        );
        assert_eq!(
            diags.last().map(|d| d.message.as_str()),
            Some("nested structs are not supported")
        );
    }
}

#[test]
fn a_broken_meta_primitive_is_reported_once() {
    for (stmts, message) in [
        (
            "let a = @field(x);",
            "expected `,` after the `@field` target, found `)`",
        ),
        (
            "let a = @field(x, 1);",
            "expected a field descriptor name, found `1`",
        ),
        (
            "let a = @type_name;",
            "expected `(` after `@type_name`, found `;`",
        ),
        ("let a = @union_tag(x y);", "expected `)`, found `y`"),
    ] {
        assert_eq!(body_messages(stmts), [message], "{stmts}");
    }
}

#[test]
fn broken_const_match_headers_and_arms_are_reported_once() {
    for (stmts, message) in [
        (
            "const match {\n    _ => {}\n}",
            "expected a type, found `{`",
        ),
        (
            "const match T {\n    1 => {}\n}",
            "expected a type pattern, found `1`",
        ),
        (
            "const match T {\n    int | str => {}\n}",
            "expected `None` after `|` in a type pattern, found `str`",
        ),
        (
            "const match T {\n    list<int => {}\n}",
            "expected `>` to close the type pattern, found `=>`",
        ),
        (
            "const match T {\n    dict<K> => {}\n}",
            "expected `,` between the type arguments, found `>`",
        ),
        (
            "const match T {\n    list<1> => {}\n}",
            "expected a type pattern, found `1`",
        ),
        (
            "const match T {\n    dict<1, V> => {}\n}",
            "expected a type pattern, found `1`",
        ),
        (
            "const match T {\n    struct {}\n}",
            "expected `=>` after the pattern, found `{`",
        ),
        (
            "const match T {\n    struct => {} enum => {}\n}",
            "expected end of line after the match arm, found `enum`",
        ),
        (
            "const match x as v {\n}",
            "expected `(` after the variant descriptor, found `{`",
        ),
        (
            "const match x as (p) {\n}",
            "expected a variant descriptor name, found `(`",
        ),
        (
            "const match x as v(p {\n}",
            "expected `)` after the payload name, found `{`",
        ),
    ] {
        assert_eq!(body_messages(stmts), [message], "{stmts}");
    }
    // What follows a broken one is still parsed.
    assert_eq!(
        body_kinds("const match T {\n    1 => {}\n}\nlet y = 1;"),
        ["reflect", "let"]
    );
    assert_eq!(body_kinds("const match x as v {\n}\nlet y = 1;"), ["let"]);
}

#[test]
fn a_type_pattern_argument_is_one_level_deep() {
    // `_ | None` is no `type_pat_arg` (RFC-0016 §4.4 #2). It is reported
    // once, and what follows it is still parsed.
    for (pattern, message) in [
        (
            "list<_ | None>",
            "expected `>` to close the type pattern, found `|`",
        ),
        (
            "dict<_ | None, V>",
            "expected `,` between the type arguments, found `|`",
        ),
        (
            "Result<O, _ | None>",
            "expected `>` to close the type pattern, found `|`",
        ),
    ] {
        let stmts =
            format!("const match T {{\n    {pattern} => {{}}\n    _ => {{}}\n}}\nlet y = 1;");
        let (_, diags) = body_diags(&stmts);
        assert_eq!(diags.len(), 1, "{stmts}: {diags:#?}");
        assert_eq!(diags[0].message, message, "{stmts}");
        assert!(
            has_help(
                &diags[0],
                "a type pattern is one level deep: bind the type argument, as in `list<E>`, and \
                 match it with a nested `const match E { ... }`"
            ),
            "{stmts}"
        );
        assert_eq!(body_kinds(&stmts), ["reflect", "let"]);
    }
}

#[test]
fn broken_const_builds_are_reported_once() {
    for (stmts, message) in [
        (
            "let a = const build T;",
            "expected `for` or `{}` after the `const build` target, found `;`",
        ),
        (
            "let a = const build list<int> {};",
            "expected `for` after the `const build` type, found `{`",
        ),
        ("let a = const build v { 1 };", "expected `}`, found `1`"),
        (
            "let a = const build T for {};",
            "expected a field descriptor name, found `{`",
        ),
        ("let a = const build {};", "expected a type, found `{`"),
    ] {
        assert_eq!(body_messages(stmts), [message], "{stmts}");
    }
}

#[test]
fn a_const_statement_continued_by_an_operator_is_reported() {
    for (stmts, what) in [
        ("const if c {\n    1\n} else {\n    2\n} * 3;", "`const if`"),
        ("const match T {\n    _ => { 1 }\n}.x;", "`const match`"),
        ("const for f in @fields(T) {} == 1;", "`const for`"),
    ] {
        let (_, diags) = body_diags(stmts);
        assert_eq!(diags.len(), 1, "{stmts}: {diags:#?}");
        assert!(
            diags[0]
                .message
                .starts_with(&format!("a {what} statement cannot be continued with")),
            "{stmts}: {}",
            diags[0].message
        );
    }
}

#[test]
fn a_const_header_follows_the_brace_layout_rules() {
    // `{` on the line of the header (RFC-0015 §4.4 #4).
    for stmts in [
        "const if c\n{\n}",
        "const for f in @fields(T)\n{\n}",
        "const match x as v(p)\n{\n}",
        "const match T\n{\n}",
        "let a = const build T for f\n{\n    0\n};",
        "let a = const build v\n{};",
    ] {
        assert_eq!(
            body_messages(stmts),
            ["opening `{` must be on the same line as the header"],
            "{stmts}"
        );
    }
}

#[test]
fn braces_around_a_const_statement_are_a_block_expression() {
    // A `const` where a statement starts inside `{ ... }` makes it a block
    // (RFC-0015 §4.8 #1). A `const if` that parses as the element of a set
    // literal is a misplaced value instead.
    assert_eq!(
        body_messages("let x = { const for f in @fields(T) {} };\nlet z = 2;"),
        ["block expressions are not supported"]
    );
    assert_eq!(
        body_messages("let x = { const if c { 1 } else { 2 } };"),
        ["a `const if` expression cannot be used here"]
    );
}

#[test]
fn deeply_nested_const_ifs_are_rejected_instead_of_overflowing_the_stack() {
    let depth = 2000;
    let src = format!("{}{}", "const if c {\n".repeat(depth), "}\n".repeat(depth));
    let found = body_messages(&src);
    assert_eq!(found, ["this input is nested too deeply"]);
}
