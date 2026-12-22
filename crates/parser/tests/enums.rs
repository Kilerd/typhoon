//! `enum` declarations, `match` statements and patterns (RFC-0008 §4.1).

mod common;

use common::{messages, module, module_with_diags, stype};
use typhoon_ast::{
    EnumDecl, Item, MatchArm, Pattern, PatternKind, StmtKind, VariantPatArgs, VariantPayload,
};

fn only_enum(src: &str) -> EnumDecl {
    let module = module(src);
    assert_eq!(module.items.len(), 1);
    match module.items.into_iter().next().expect("one item") {
        Item::Enum(decl) => decl,
        other => panic!("expected an enum, got {other:?}"),
    }
}

/// The variants of `decl` as `Name`, `Name(T, ...)` or `Name(f: T, ...)`.
fn variants(decl: &EnumDecl) -> Vec<String> {
    decl.variants
        .iter()
        .map(|v| match &v.payload {
            VariantPayload::Unit => v.name.name.clone(),
            VariantPayload::Tuple(types) => {
                let types: Vec<String> = types.iter().map(stype).collect();
                format!("{}({})", v.name.name, types.join(", "))
            }
            VariantPayload::Named(fields) => {
                let fields: Vec<String> = fields
                    .iter()
                    .map(|f| format!("{}: {}", f.name.name, stype(&f.ty)))
                    .collect();
                format!("{}({})", v.name.name, fields.join(", "))
            }
        })
        .collect()
}

/// The arms of the only statement of `fn main`, which is a `match`.
fn match_arms(body: &str) -> Vec<MatchArm> {
    let module = module(&format!("fn main() {{\n{body}}}\n"));
    let Item::Fn(main) = &module.items[0] else {
        panic!("expected `fn main`");
    };
    assert_eq!(main.body.stmts.len(), 1);
    match &main.body.stmts[0].kind {
        StmtKind::Match { arms, .. } => arms.clone(),
        other => panic!("expected a `match`, got {other:?}"),
    }
}

/// The patterns of a one-subject `match` over `arms`, rendered by [`spat`].
fn patterns(arms: &str) -> Vec<String> {
    match_arms(&format!("    match x {{\n{arms}    }}\n"))
        .iter()
        .map(|arm| spat(&arm.pattern))
        .collect()
}

/// A compact rendering of a pattern.
fn spat(p: &Pattern) -> String {
    let list = |items: &[Pattern]| items.iter().map(spat).collect::<Vec<_>>().join(" ");
    match &p.kind {
        PatternKind::Wildcard => "_".to_string(),
        PatternKind::Binding { name, mutable } => {
            format!("{}{}", if *mutable { "mut " } else { "" }, name.name)
        }
        PatternKind::Int(v) => v.to_string(),
        PatternKind::Bool(v) => if *v { "True" } else { "False" }.to_string(),
        PatternKind::Str(v) => format!("{v:?}"),
        PatternKind::None => "None".to_string(),
        PatternKind::Result { variant, inner } => format!("({variant} {})", spat(inner)),
        PatternKind::Tuple(items) => format!("(tuple {})", list(items)),
        PatternKind::Or(items) => format!("(| {})", list(items)),
        PatternKind::Variant {
            type_path,
            variant,
            args,
        } => {
            let head = format!("{type_path}.{}", variant.name);
            match args {
                VariantPatArgs::Unit => head,
                VariantPatArgs::Tuple(items) => format!("({head} {})", list(items)),
                VariantPatArgs::Named { fields, rest } => {
                    let mut parts: Vec<String> = fields
                        .iter()
                        .map(|(name, p)| format!("{}={}", name.name, spat(p)))
                        .collect();
                    if *rest {
                        parts.push("..".to_string());
                    }
                    format!("({head} {})", parts.join(" "))
                }
            }
        }
        PatternKind::Error => "<error>".to_string(),
    }
}

// ------------------------------------------------------------ declarations

#[test]
fn all_three_payload_shapes_in_one_enum() {
    let decl =
        only_enum("union Shape {\n    Point\n    Circle(float)\n    Rect(w: float, h: float)\n}\n");
    assert_eq!(decl.name.name, "Shape");
    assert!(!decl.is_pub);
    assert!(decl.derives.is_empty());
    assert_eq!(
        variants(&decl),
        ["Point", "Circle(float)", "Rect(w: float, h: float)"]
    );
}

#[test]
fn variants_separated_by_commas_newlines_or_both() {
    for src in [
        "union BinOp { Add, Sub, Mul }\n",
        "union BinOp { Add, Sub, Mul, }\n",
        "union BinOp {\n    Add\n    Sub\n    Mul\n}\n",
        "union BinOp {\n    Add,\n    Sub,\n    Mul,\n}\n",
        "union BinOp {\n    Add, Sub\n\n    Mul\n}\n",
    ] {
        assert_eq!(variants(&only_enum(src)), ["Add", "Sub", "Mul"], "{src:?}");
    }
}

#[test]
fn payloads_may_span_lines_and_end_in_a_comma() {
    let decl = only_enum(
        "union Expr {\n    Bin(\n        op: BinOp,\n        lhs: Expr,\n    )\n    Pair(int,\n        list<str>,)\n}\n",
    );
    assert_eq!(
        variants(&decl),
        ["Bin(op: BinOp, lhs: Expr)", "Pair(int, list<str>)"]
    );
}

#[test]
fn generic_pub_and_derived_enums() {
    let decl =
        only_enum("@derive(Eq, Repr)\npub union Either<L, R> {\n    Left(L)\n    Right(R)\n}\n");
    assert!(decl.is_pub);
    let derives: Vec<&str> = decl.derives.iter().map(|d| d.as_str()).collect();
    assert_eq!(derives, ["Eq", "Repr"]);
    let generics: Vec<&str> = decl.generics.iter().map(|g| g.name.as_str()).collect();
    assert_eq!(generics, ["L", "R"]);
    assert_eq!(variants(&decl), ["Left(L)", "Right(R)"]);

    let decl = only_enum("pub union Color { Red }\n");
    assert!(decl.is_pub);
    assert_eq!(variants(&decl), ["Red"]);
}

#[test]
fn generic_parameters_may_have_bounds() {
    let decl = only_enum("union Boxed<T: Repr> {\n    Full(T)\n    Empty\n}\n");
    let [param] = decl.generics.as_slice() else {
        panic!("expected one generic parameter");
    };
    assert_eq!(param.name.as_str(), "T");
    let bounds: Vec<String> = param.bounds.iter().map(|b| b.to_string()).collect();
    assert_eq!(bounds, ["Repr"]);
    assert_eq!(variants(&decl), ["Full(T)", "Empty"]);
}

#[test]
fn an_enum_span_covers_its_attribute_and_body() {
    let src = "@derive(Eq)\nunion Color { Red }\n";
    let decl = only_enum(src);
    assert_eq!(decl.span.start, 0);
    assert_eq!(decl.span.end as usize, src.len() - 1);
}

// --------------------------------------------------------------- statements

#[test]
fn a_match_has_a_subject_arms_and_the_keyword_span() {
    let src = "fn main() {\n    match f(x) {\n        _ => {}\n    }\n}\n";
    let module = module(src);
    let Item::Fn(main) = &module.items[0] else {
        panic!("expected `fn main`");
    };
    let StmtKind::Match {
        subject,
        arms,
        span,
    } = &main.body.stmts[0].kind
    else {
        panic!("expected a `match`");
    };
    assert_eq!(common::sexpr(subject), "(call f x)");
    assert_eq!(arms.len(), 1);
    assert_eq!(&src[span.start as usize..span.end as usize], "match");
}

#[test]
fn arm_bodies_are_blocks_on_one_line_or_many() {
    let arms = match_arms(
        "    match x {\n        1 => { print(1); }\n        2 => {\n            print(2);\n            print(3);\n        }\n        _ => {}\n    }\n",
    );
    let counts: Vec<usize> = arms.iter().map(|a| a.body.stmts.len()).collect();
    assert_eq!(counts, [1, 2, 0]);
}

// ----------------------------------------------------------------- patterns

#[test]
fn literal_patterns() {
    assert_eq!(
        patterns(
            "        0 => {}\n        -1 => {}\n        -9223372036854775808 => {}\n        True => {}\n        False => {}\n        \"GET\" => {}\n        None => {}\n"
        ),
        [
            "0",
            "-1",
            "-9223372036854775808",
            "True",
            "False",
            "\"GET\"",
            "None"
        ]
    );
}

#[test]
fn wildcards_and_bindings() {
    assert_eq!(
        patterns("        _ => {}\n        n => {}\n        mut total => {}\n"),
        ["_", "n", "mut total"]
    );
}

#[test]
fn result_tuple_and_grouping_patterns() {
    assert_eq!(
        patterns(
            "        Ok(0) => {}\n        Err(msg) => {}\n        (\"GET\", p) => {}\n        (a,) => {}\n        (n) => {}\n        Ok((a, _)) => {}\n"
        ),
        [
            "(Ok 0)",
            "(Err msg)",
            "(tuple \"GET\" p)",
            "(tuple a)",
            "n",
            "(Ok (tuple a _))"
        ]
    );
}

#[test]
fn variant_patterns() {
    assert_eq!(
        patterns(
            "        Color.Red => {}\n        Expr.Neg(Expr.Int(n)) => {}\n        Expr.Bin(op=BinOp.Add, lhs=a, rhs=b) => {}\n        Expr.Bin(lhs=Expr.Int(n), ..) => {}\n        Expr.Bin(..) => {}\n        Self.Left(_) => {}\n        ast.BinOp.Add => {}\n        Color.Red() => {}\n"
        ),
        [
            "Color.Red",
            "(Expr.Neg (Expr.Int n))",
            "(Expr.Bin op=BinOp.Add lhs=a rhs=b)",
            "(Expr.Bin lhs=(Expr.Int n) ..)",
            "(Expr.Bin ..)",
            "(Self.Left _)",
            "ast.BinOp.Add",
            "(Color.Red )"
        ]
    );
}

#[test]
fn or_patterns_nest_and_continue_after_a_trailing_pipe() {
    assert_eq!(
        patterns(
            "        Token.Plus |\n            Token.Minus => {}\n        Ok(1 | 2) => {}\n        (Color.Red | Color.Green, _) => {}\n"
        ),
        [
            "(| Token.Plus Token.Minus)",
            "(Ok (| 1 2))",
            "(tuple (| Color.Red Color.Green) _)"
        ]
    );
}

#[test]
fn sub_patterns_may_span_lines() {
    assert_eq!(
        patterns(
            "        Expr.Bin(\n            op=o,\n            ..\n        ) => {}\n        (\n            a,\n            b,\n        ) => {}\n"
        ),
        ["(Expr.Bin op=o ..)", "(tuple a b)"]
    );
}

// ---------------------------------------------------------------- recovery

#[test]
fn enum_is_reported_once_where_a_name_is_expected() {
    for (src, needle) in [
        (
            "fn main() {\n    let enum = 1;\n}\n",
            "expected a variable name, found `enum`",
        ),
        (
            "fn f(enum: int) {}\n",
            "expected a parameter name, found `enum`",
        ),
        ("fn enum() {}\n", "expected a function name, found `enum`"),
        ("struct enum {}\n", "expected a struct name, found `enum`"),
        (
            "struct S {\n    enum: int\n}\n",
            "expected a field name, found `enum`",
        ),
        (
            "import enum;\n",
            "expected a module name after `import`, found `enum`",
        ),
        (
            "fn main() {\n    print(enum);\n}\n",
            "expected an expression, found `enum`",
        ),
        (
            "fn main() {\n    match x {\n        enum => {}\n    }\n}\n",
            "expected a pattern, found `enum`",
        ),
        (
            "fn main() {\n    match x {\n        mut enum => {}\n    }\n}\n",
            "expected a name after `mut`, found `enum`",
        ),
        (
            "union E {\n    V(enum: int)\n}\n",
            "expected a field name, found `enum`",
        ),
        (
            "fn main() {\n    match x {\n        E.V(enum=1) => {}\n    }\n}\n",
            "expected a field name, found `enum`",
        ),
    ] {
        let (_, diags) = module_with_diags(src);
        let found: Vec<_> = diags.iter().collect();
        assert_eq!(found.len(), 1, "{src:?}: {found:?}");
        assert!(found[0].message.contains(needle), "{src:?}: {found:?}");
        assert_eq!(
            found[0].notes,
            ["`enum` is a reserved keyword since RFC-0008; rename the identifier"],
            "{src:?}"
        );
    }
}

#[test]
fn union_is_reported_once_where_a_name_is_expected() {
    for (src, needle) in [
        (
            "fn main() {\n    let union = 1;\n}\n",
            "expected a variable name, found `union`",
        ),
        (
            "fn f(union: int) {}\n",
            "expected a parameter name, found `union`",
        ),
        ("fn union() {}\n", "expected a function name, found `union`"),
        ("struct union {}\n", "expected a struct name, found `union`"),
        (
            "struct S {\n    union: int\n}\n",
            "expected a field name, found `union`",
        ),
        (
            "import union;\n",
            "expected a module name after `import`, found `union`",
        ),
        (
            "fn main() {\n    print(union);\n}\n",
            "expected an expression, found `union`",
        ),
        (
            "fn main() {\n    print(s.union);\n}\n",
            "expected an attribute name, found `union`",
        ),
        (
            "fn main() {\n    match x {\n        union => {}\n    }\n}\n",
            "expected a pattern, found `union`",
        ),
        (
            "fn main() {\n    match x {\n        mut union => {}\n    }\n}\n",
            "expected a name after `mut`, found `union`",
        ),
        (
            "union E {\n    V(union: int)\n}\n",
            "expected a field name, found `union`",
        ),
        (
            "fn main() {\n    match x {\n        E.V(union=1) => {}\n    }\n}\n",
            "expected a field name, found `union`",
        ),
    ] {
        let (_, diags) = module_with_diags(src);
        let found: Vec<_> = diags.iter().collect();
        assert_eq!(found.len(), 1, "{src:?}: {found:?}");
        assert!(found[0].message.contains(needle), "{src:?}: {found:?}");
        assert_eq!(
            found[0].notes,
            ["`union` is a reserved keyword since RFC-0018; rename the identifier"],
            "{src:?}"
        );
    }
}

#[test]
fn pure_enum_parses_with_commas_newlines_pub_and_derive() {
    for src in [
        "enum Color { Red, Green, Blue }\n",
        "enum Color { Red, Green, Blue, }\n",
        "enum Color {\n    Red\n    Green\n    Blue\n}\n",
        "pub enum Color { Red, Green, Blue }\n",
        "@derive(Ord)\npub enum Color {\n    Red\n    Green\n    Blue\n}\n",
    ] {
        let decl = only_enum(src);
        assert_eq!(decl.kind, typhoon_ast::EnumKind::Pure, "{src:?}");
        assert!(decl.generics.is_empty(), "{src:?}");
        assert!(decl.backing.is_none(), "{src:?}");
        assert_eq!(variants(&decl), ["Red", "Green", "Blue"], "{src:?}");
    }
}

#[test]
fn pure_enum_syntax_and_pr2_backing_diagnostics() {
    // PR 2 -> PR 3 transitional backing type diagnostic (RFC-0018 §4.3 #3).
    let (module, diags) = module_with_diags(
        "enum Status: int {\n    Success = 200\n    NotFound = 404\n}\nfn main() {}\n",
    );
    let found: Vec<_> = diags.iter().collect();
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(
        found[0].message,
        "backing types on `enum` are not supported yet"
    );
    assert_eq!(
        found[0].help,
        [
            "remove `: ...` for a pure-label `enum`; `: int` and `: str` backing types arrive in a follow-up PR"
        ]
    );
    assert_eq!(module.items.len(), 2);
    let Item::Enum(decl) = &module.items[0] else {
        panic!("expected enum");
    };
    assert_eq!(decl.kind, typhoon_ast::EnumKind::Pure);
    assert!(decl.backing.is_some());
    assert_eq!(decl.variants.len(), 2);
    assert!(decl.variants[0].value.is_some());
    assert!(decl.variants[1].value.is_some());

    // Missing backing type (`enum E: { ... }`), legacy colon header, empty, generics, payloads, pub.
    for (src, needle) in [
        (
            "enum Color: { Red }\n",
            "expected a backing type after `:` in `enum` header",
        ),
        (
            "enum Color:\n    Red\n",
            "expected `{` after the enum header, found `:`",
        ),
        (
            "enum Empty {}\n",
            "an `enum` must declare at least one member",
        ),
        (
            "enum Generic<T> { A }\n",
            "pure `enum` declarations cannot have generic parameters",
        ),
        (
            "enum Pay1 { A(int) }\n",
            "pure `enum` members cannot carry payloads",
        ),
        (
            "enum Pay2 { A(x: int) }\n",
            "pure `enum` members cannot carry payloads",
        ),
        (
            "enum Pay3 { A() }\n",
            "pure `enum` members cannot carry payloads",
        ),
        (
            "enum Pay4 { A { x: int } }\n",
            "pure `enum` members cannot carry payloads",
        ),
        (
            "enum Vis { pub A }\n",
            "members take the visibility of their enum",
        ),
    ] {
        let msgs = messages(src);
        assert_eq!(msgs.len(), 1, "{src:?}: {msgs:?}");
        assert!(msgs[0].contains(needle), "{src:?}: {msgs:?}");
    }

    let (module, diags) = module_with_diags("@derive(Ord) enum E { A }\nfn main() {}\n");
    let msgs: Vec<&str> = diags.iter().map(|d| d.message.as_str()).collect();
    assert_eq!(msgs, ["`@derive(...)` must be on a line of its own"]);
    assert_eq!(module.items.len(), 2);
}

#[test]
fn a_broken_arm_does_not_hide_the_next_one() {
    let (module, diags) = module_with_diags(
        "fn main() {\n    match x {\n        _ { print(1) }\n        1 => {}\n    }\n}\n",
    );
    assert_eq!(diags.iter().count(), 1);
    let Item::Fn(main) = &module.items[0] else {
        panic!("expected `fn main`");
    };
    let StmtKind::Match { arms, .. } = &main.body.stmts[0].kind else {
        panic!("expected a `match`");
    };
    assert_eq!(arms.len(), 1);
}

#[test]
fn match_and_case_are_no_longer_unsupported_keywords() {
    for src in [
        "fn main() {\n    match x {\n        _ => {}\n    }\n}\n",
        "fn main() {\n    case x\n}\n",
        "case x\n",
    ] {
        let messages = messages(src);
        assert!(
            messages.iter().all(|m| !m.contains("is not supported yet")),
            "{src:?}: {messages:?}"
        );
    }
}

#[test]
fn brace_variant_help_fits_what_was_written() {
    for (src, help, variant) in [
        (
            "union E {\n    Empty {}\n}\n",
            "write `Empty` without `{}`",
            "Empty",
        ),
        (
            "union E {\n    Bin { op: Op, lhs: Expr }\n}\n",
            "use parentheses for named fields: `Bin(op: Op, lhs: Expr)`",
            "Bin(op: Op, lhs: Expr)",
        ),
        (
            "union E {\n    V { int }\n}\n",
            "use parentheses for named fields: `V(field: T)`",
            "V()",
        ),
    ] {
        let (module, diags) = module_with_diags(src);
        let found: Vec<_> = diags.iter().collect();
        assert_eq!(found.len(), 1, "{src:?}: {found:?}");
        assert_eq!(
            found[0].message, "brace-style union variants are not supported",
            "{src:?}"
        );
        assert_eq!(found[0].help, [help], "{src:?}");
        let Item::Enum(decl) = &module.items[0] else {
            panic!("expected a union");
        };
        assert_eq!(variants(decl), [variant], "{src:?}");
    }
}

#[test]
fn recovery_after_a_broken_item_resumes_at_enum() {
    let (module, diags) = module_with_diags("union 1 { A }\nunion E { B }\n");
    let found: Vec<_> = diags.iter().collect();
    assert_eq!(found.len(), 1, "{found:?}");
    let [Item::Enum(decl)] = module.items.as_slice() else {
        panic!("expected only `union E`, got {:?}", module.items);
    };
    assert_eq!(decl.name.name, "E");
    assert_eq!(variants(decl), ["B"]);
}

#[test]
fn layout_and_placement_errors_are_reported_once() {
    for (src, needle) in [
        (
            "union E\n{\n    A\n}\n",
            "opening `{` must be on the same line as the header",
        ),
        (
            "fn main() {\n    match x\n    {\n        _ => {}\n    }\n}\n",
            "opening `{` must be on the same line as the header",
        ),
        (
            "pub @derive(Eq)\nunion E { A }\n",
            "attributes come before `pub`",
        ),
        (
            "fn main() {\n    match x {\n        E.V(a=1, .., b=2) => {}\n    }\n}\n",
            "expected `)` to close the variant pattern, found `b`",
        ),
        (
            "fn main() {\n    match x {\n        E.V(a=1 b=2) => {}\n    }\n}\n",
            "expected `)` to close the variant pattern, found `b`",
        ),
        // RFC-0008 §4.1 #1: `..` only ends a list of named fields.
        (
            "fn main() {\n    match x {\n        (a, ..) => {}\n    }\n}\n",
            "expected a pattern, found `..`",
        ),
        (
            "fn main() {\n    match x {\n        Ok(..) => {}\n    }\n}\n",
            "expected a pattern, found `..`",
        ),
        (
            "fn main() {\n    match x {\n        .. => {}\n    }\n}\n",
            "expected a pattern, found `..`",
        ),
    ] {
        let messages = messages(src);
        assert_eq!(messages.len(), 1, "{src:?}: {messages:?}");
        assert!(messages[0].contains(needle), "{src:?}: {messages:?}");
    }
}

#[test]
fn enum_and_match_snapshot() {
    insta::assert_snapshot!(typhoon_ast::dump(&module(
        "@derive(Eq, Repr)\npub union Expr<T> {\n    Int(int)\n    Bin(op: BinOp, lhs: Expr<T>)\n    Empty\n}\n\nfn eval(e: Expr<int>) -> int {\n    match e {\n        Expr.Int(mut n) | Expr.Empty => { return 0; }\n        Expr.Bin(op=BinOp.Add, ..) => {}\n        _ => {}\n    }\n    return 1;\n}\n"
    )));
}
