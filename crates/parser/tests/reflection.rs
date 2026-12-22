//! Compile-time reflection in the parser (RFC-0016 §4.2): `const match` on
//! a type or a variant, `const if`, `const for`, `const build`, the `@`
//! meta-primitives, and where each one may stand.

mod common;

use common::{module, sexpr, stype, wrap_in_main};
use typhoon_ast::{
    Block, ConstIter, ConstMatch, ConstMatchKind, Expr, ExprKind, Item, MetaExpr, ReflectExpr,
    ReflectStmt, Stmt, StmtKind, TypeExprKind, TypePattern, TypePatternKind,
};

/// The body of `fn main() { <stmts> }`, which must parse.
fn main_body(stmts: &str) -> Block {
    match module(&wrap_in_main(stmts)).items.into_iter().next() {
        Some(Item::Fn(decl)) => decl.body,
        other => panic!("expected a function, got {other:?}"),
    }
}

/// The reflection statement `stmt` is.
fn reflect_stmt(stmt: &Stmt) -> &ReflectStmt {
    match &stmt.kind {
        StmtKind::Reflect(reflect) => reflect,
        other => panic!("expected a reflection statement, got {other:?}"),
    }
}

/// The reflection expression `expr` is.
fn reflect_expr(expr: &Expr) -> &ReflectExpr {
    match &expr.kind {
        ExprKind::Reflect(reflect) => reflect,
        other => panic!("expected a reflection expression, got {other:?}"),
    }
}

/// The value of the `let` statement `stmt`.
fn let_value(stmt: &Stmt) -> &Expr {
    match &stmt.kind {
        StmtKind::Let {
            value: Some(value), ..
        } => value,
        other => panic!("expected a `let` with a value, got {other:?}"),
    }
}

/// The only statement of `fn main() { <stmts> }` as a `const match`.
fn const_match(stmts: &str) -> ConstMatch {
    let block = main_body(stmts);
    match block.stmts.as_slice() {
        [stmt] => match reflect_stmt(stmt) {
            ReflectStmt::ConstMatch(dispatch) => dispatch.clone(),
            other => panic!("expected a `const match`, got {other:?}"),
        },
        other => panic!("expected one statement, got {other:?}"),
    }
}

/// A compact rendering of a type pattern: `$E` for a binder, `P?` for
/// `P | None`.
fn spat(pattern: &TypePattern) -> String {
    match &pattern.kind {
        TypePatternKind::Wildcard => "_".to_string(),
        TypePatternKind::Struct => "struct".to_string(),
        TypePatternKind::Union => "union".to_string(),
        TypePatternKind::Enum => "enum".to_string(),
        TypePatternKind::Tuple => "tuple".to_string(),
        TypePatternKind::List(elem) => format!("list<{}>", spat(elem)),
        TypePatternKind::Set(elem) => format!("set<{}>", spat(elem)),
        TypePatternKind::Dict(key, value) => format!("dict<{},{}>", spat(key), spat(value)),
        TypePatternKind::Result(ok, err) => format!("Result<{},{}>", spat(ok), spat(err)),
        TypePatternKind::Optional(inner) => format!("{}?", spat(inner)),
        TypePatternKind::Binder(name) => format!("${}", name.name),
        TypePatternKind::Type(ty) => stype(ty),
        TypePatternKind::Error => "<error>".to_string(),
    }
}

/// The patterns of the arms of a `const match T`.
fn arm_patterns(dispatch: &ConstMatch) -> Vec<String> {
    match &dispatch.kind {
        ConstMatchKind::Type { arms, .. } => arms.iter().map(|arm| spat(&arm.pattern)).collect(),
        other => panic!("expected a type dispatch, got {other:?}"),
    }
}

#[test]
fn a_const_match_on_a_type_reads_every_kind_of_type_pattern() {
    let dispatch = const_match(
        "const match T {\n    struct => { 1 }\n    union => { 1 }\n    enum => { 2 }\n    tuple => { 3 }\n    \
         list<E> => { 4 }\n    set<_> => { 5 }\n    dict<str, V> => { 6 }\n    \
         Result<None, E> => { 7 }\n    U | None => { 8 }\n    int | None => { 9 }\n    \
         _ | None => { 10 }\n    tuple<int, str> => { 11 }\n    User => { 12 }\n    \
         geo.Point => { 13 }\n    list<int | None> => { 14 }\n    list<list<E>> => { 15 }\n    \
         None | None => { 16 }\n    dict<K, Pair<int, str>> => { 17 }\n    \
         tuple.Pair => { 18 }\n    _ => { 0 }\n}",
    );
    let ConstMatchKind::Type { subject, .. } = &dispatch.kind else {
        panic!("expected a type dispatch");
    };
    assert_eq!(stype(subject), "T");
    assert_eq!(
        arm_patterns(&dispatch),
        [
            "struct",
            "union",
            "enum",
            "tuple",
            "list<$E>",
            "set<_>",
            "dict<str,$V>",
            "Result<None,$E>",
            "$U?",
            "int?",
            "_?",
            "tuple<int,str>",
            "User",
            "geo.Point",
            "list<int|None>",
            "list<list<E>>",
            "None?",
            "dict<$K,Pair<int,str>>",
            "tuple.Pair",
            "_",
        ]
    );
}

#[test]
fn a_plain_name_is_a_binder_only_as_a_type_pattern_argument() {
    // Built-in types stay types; any other plain name binds, and at the top
    // of an arm only before `| None`.
    let dispatch = const_match(
        "const match T {\n    list<int> => {}\n    list<float> => {}\n    list<bool> => {}\n    \
         list<str> => {}\n    list<bytes> => {}\n    list<c_ptr> => {}\n    list<None> => {}\n    \
         list<Elem> => {}\n    list<m.Item> => {}\n    Elem => {}\n    Elem | None => {}\n}",
    );
    assert_eq!(
        arm_patterns(&dispatch),
        [
            "list<int>",
            "list<float>",
            "list<bool>",
            "list<str>",
            "list<bytes>",
            "list<c_ptr>",
            "list<None>",
            "list<$Elem>",
            "list<m.Item>",
            "Elem",
            "$Elem?",
        ]
    );
}

#[test]
fn a_constructor_pattern_before_none_is_a_concrete_optional_type() {
    // `type_pat_arg '|' 'None'` takes a `type_pat_arg`, which is a concrete
    // type here, not a pattern of its own.
    let dispatch = const_match(
        "const match T {\n    list<E> | None => {}\n    dict<str, int> | None => {}\n}",
    );
    assert_eq!(arm_patterns(&dispatch), ["list<E>?", "dict<str,int>?"]);
}

#[test]
fn an_optional_type_argument_of_a_constructor_pattern_is_concrete() {
    // Inside a constructor pattern, a plain name followed by `|` starts the
    // concrete `User | None`; the binders next to it stay binders.
    let dispatch = const_match(
        "const match T {\n    list<User | None> => {}\n    set<T | None> => {}\n    \
         dict<K, User | None> => {}\n    dict<User | None, V> => {}\n    \
         Result<User | None, E> => {}\n    Result<O, geo.Point | None> => {}\n    \
         list<User | None> | None => {}\n}",
    );
    assert_eq!(
        arm_patterns(&dispatch),
        [
            "list<User|None>",
            "set<T|None>",
            "dict<$K,User|None>",
            "dict<User|None,$V>",
            "Result<User|None,$E>",
            "Result<$O,geo.Point|None>",
            "list<User|None>?",
        ]
    );
}

#[test]
fn a_const_match_with_as_dispatches_on_a_variant() {
    let dispatch = const_match("const match x as v(payload) {\n    f(v, payload);\n}");
    let ConstMatchKind::Variant {
        subject,
        variant,
        payload,
        body,
    } = &dispatch.kind
    else {
        panic!("expected a variant dispatch");
    };
    assert_eq!(sexpr(subject), "x");
    assert_eq!((variant.as_str(), payload.as_str()), ("v", "payload"));
    assert_eq!(body.stmts.len(), 1);
}

#[test]
fn the_as_lookahead_reads_past_comparisons_brackets_and_line_breaks() {
    let subject = |src: &str| match const_match(src).kind {
        ConstMatchKind::Variant { subject, .. } => sexpr(&subject),
        other => panic!("expected a variant dispatch for {src:?}, got {other:?}"),
    };
    assert_eq!(
        subject("const match pick(a < b) as v(p) {}"),
        "(call pick (cmp a < b))"
    );
    assert_eq!(
        subject("const match exprs[i > j] as v(p) {}"),
        "(index exprs (cmp i > j))"
    );
    assert_eq!(
        subject("const match f({1: 2}) as v(p) {}"),
        "(call f (dict 1:2))"
    );
    // A multi-line header: neither the `(` nor the line breaks end the scan.
    assert_eq!(
        subject("const match pick(\n    a < b,\n    c,\n)\n    as v(p) {\n    g();\n}"),
        "(call pick (cmp a < b) c)"
    );
    // Without `as`, `<` and `>` are a type's.
    let dispatch = const_match("const match dict<\n    str,\n    list<int>,\n> {\n    _ => {}\n}");
    let ConstMatchKind::Type { subject, .. } = &dispatch.kind else {
        panic!("expected a type dispatch");
    };
    assert_eq!(stype(subject), "dict<str,list<int>>");
}

#[test]
fn a_const_if_chain_takes_else_const_if_and_else() {
    let block = main_body(
        "const if T == int {\n    1\n} else const if f.index > 0 {\n    2\n} else {\n    3\n}",
    );
    let [stmt] = block.stmts.as_slice() else {
        panic!("expected one statement");
    };
    let ReflectStmt::ConstIf(chain) = reflect_stmt(stmt) else {
        panic!("expected a `const if`");
    };
    assert_eq!(sexpr(&chain.cond), "(cmp T == int)");
    assert_eq!(chain.elifs.len(), 1);
    assert_eq!(sexpr(&chain.elifs[0].cond), "(cmp (. f index) > 0)");
    assert!(chain.else_.is_some());
    // `else` may start the line after the `}` (RFC-0015 §4.3 #3).
    let block = main_body(
        "const if a {\n    f();\n}\nelse const if b {\n    g();\n}\nelse {\n    h();\n}\nk();",
    );
    let ReflectStmt::ConstIf(chain) = reflect_stmt(&block.stmts[0]) else {
        panic!("expected a `const if`");
    };
    assert_eq!((chain.elifs.len(), chain.else_.is_some()), (1, true));
    assert_eq!(block.stmts.len(), 2);
    // On one line, too.
    let block = main_body("const if a { f(); } else { g(); }");
    assert_eq!(block.stmts.len(), 1);
}

#[test]
fn a_const_for_iterates_over_each_compile_time_iterable() {
    let block = main_body(
        "const for f in @fields(T) {\n    g(f.name);\n}\nconst for m in @tuple_fields(tuple<int, str>) {}\n\
         const for v in @variants(geo.Shape) {}\nconst for f in @variant_fields(v) {}\n\
         const for m in @members(Color) {}\nconst for _ in @tuple_fields(T) {}",
    );
    let iters: Vec<String> = block
        .stmts
        .iter()
        .map(|stmt| match reflect_stmt(stmt) {
            ReflectStmt::ConstFor(unrolled) => {
                let iter = match &unrolled.iter {
                    ConstIter::Fields(ty) => format!("fields {}", stype(ty)),
                    ConstIter::TupleFields(ty) => format!("tuple_fields {}", stype(ty)),
                    ConstIter::Variants(ty) => format!("variants {}", stype(ty)),
                    ConstIter::VariantFields(v) => format!("variant_fields {}", v.name),
                    ConstIter::Members(ty) => format!("members {}", stype(ty)),
                };
                format!("{} in {iter}", unrolled.var.name)
            }
            other => panic!("expected a `const for`, got {other:?}"),
        })
        .collect();
    assert_eq!(
        iters,
        [
            "f in fields T",
            "m in tuple_fields tuple<int,str>",
            "v in variants geo.Shape",
            "f in variant_fields v",
            "m in members Color",
            "_ in tuple_fields T",
        ]
    );
}

#[test]
fn a_const_build_is_a_value_in_every_whole_value_position() {
    let block = main_body(
        "let p: T = const build T for f {\n    f.default\n};\nlet u = const build v {};\n\
         x = const build Pair<int, str> for m { 0 };\n(y) = const build f.Type for g { 1 };\n\
         let n = ((const build v {}));\nreturn const build v for f {\n    g(f)?\n};",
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
            "(const-build T)",
            "(const-build v)",
            "(const-build Pair<int,str>)",
            "(const-build f.Type)",
            "(const-build v)",
            "(const-build v)",
        ]
    );
    let ReflectExpr::ConstBuild(build) = reflect_expr(let_value(&block.stmts[0])) else {
        panic!("expected a `const build`");
    };
    let fields = build.fields.as_ref().expect("a `for f` body");
    assert_eq!(fields.var.as_str(), "f");
    assert_eq!(
        fields.body.tail.as_deref().map(sexpr).as_deref(),
        Some("(. f default)")
    );
    let ReflectExpr::ConstBuild(build) = reflect_expr(let_value(&block.stmts[1])) else {
        panic!("expected a `const build`");
    };
    assert!(build.fields.is_none());
}

#[test]
fn a_const_build_may_be_the_tail_of_a_block() {
    let block = main_body("let a = 1;\nconst build T for f {\n    a\n}");
    assert_eq!(block.stmts.len(), 1);
    let tail = block.tail.as_deref().expect("a tail");
    assert_eq!(sexpr(tail), "(const-build T)");
    let block = main_body("const build v {}");
    assert_eq!(
        block.tail.as_deref().map(sexpr).as_deref(),
        Some("(const-build v)")
    );
}

#[test]
fn const_match_and_const_if_are_values_where_an_if_is() {
    let block = main_body(
        "let a = const if c { 1 } else { 2 };\nlet (p, q) = const match T {\n    _ => { (1, 2) }\n};\n\
         y = const match x as v(pl) { 1 };\n(y) = const if c { 1 } else { 2 };\n\
         return (const match T {\n    _ => { 3 }\n});",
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
            "(const-if c {1})",
            "(const-match)",
            "(const-match)",
            "(const-if c {1})",
            "(const-match)",
        ]
    );
    // Parenthesized, either is a block's tail.
    let block = main_body("(const if c { 1 } else { 2 })");
    assert_eq!(
        block.tail.as_deref().map(sexpr).as_deref(),
        Some("(const-if c {1})")
    );
}

#[test]
fn a_final_const_match_or_const_if_opens_the_end_of_its_block() {
    let block = main_body("const match T {\n    int => { 1 }\n    _ => { 2 }\n}");
    assert!(block.tail.is_none() && block.open_end && block.has_value_tail());
    let block = main_body("const if c {\n    1\n} else {\n    2\n}");
    assert!(block.open_end && block.has_value_tail());
    let block = main_body("const match x as v(p) {\n    1\n}");
    assert!(block.open_end && block.has_value_tail());
    // Without a value tail in any arm or branch, there is none.
    let block = main_body("const if c {\n    f();\n}");
    assert!(block.open_end && !block.has_value_tail());
    // A `;` after it, or a statement after it, closes the end.
    assert!(!main_body("const if c {\n    1\n} else {\n    2\n};").open_end);
    assert!(!main_body("const match T {\n    _ => { 1 }\n}\nf();").open_end);
    // A `const for` never opens it.
    let block = main_body("const for f in @fields(T) {\n    g();\n}");
    assert!(!block.open_end && !block.has_value_tail());
}

#[test]
fn a_const_statement_takes_one_optional_semicolon() {
    let block = main_body(
        "const if c {\n    f();\n};\nconst match T {\n    _ => {}\n};\n\
         const for f in @fields(T) {};\ng();",
    );
    assert_eq!(block.stmts.len(), 4);
    assert!(block.stmts[..3].iter().all(|stmt| stmt.semi.is_some()));
}

#[test]
fn meta_primitives_are_expressions() {
    let block = main_body(
        "let a = @field(x, f);\nlet b = @type_name(list<int>);\nlet c = @union_tag(shape);\n\
         @compile_error(\"no \" + @type_name(T));\nprint(@type_name(f.Type), @field(p, g).x);\n\
         let s = f\"{@field(x, f)}\";",
    );
    let rendered: Vec<String> = block
        .stmts
        .iter()
        .map(|stmt| match &stmt.kind {
            StmtKind::Let {
                value: Some(value), ..
            }
            | StmtKind::Expr(value) => sexpr(value),
            other => panic!("unexpected statement {other:?}"),
        })
        .collect();
    assert_eq!(
        rendered,
        [
            "(@field x f)",
            "(@type_name list<int>)",
            "(@union_tag shape)",
            "(@compile_error (+ \"no \" (@type_name T)))",
            "(call print (@type_name f.Type) (. (@field p g) x))",
            "(fstr {(@field x f)})",
        ]
    );
}

#[test]
fn a_field_meta_primitive_may_be_assigned_to() {
    let block = main_body("@field(x, f) = @field(y, f);");
    let [stmt] = block.stmts.as_slice() else {
        panic!("expected one statement");
    };
    let StmtKind::Assign { target, value } = &stmt.kind else {
        panic!("expected an assignment, got {stmt:?}");
    };
    assert!(matches!(
        reflect_expr(target),
        ReflectExpr::Meta(MetaExpr::Field { .. })
    ));
    assert_eq!(sexpr(value), "(@field y f)");
}

#[test]
fn a_descriptor_type_stays_an_ordinary_two_segment_path() {
    // `f.Type` is not told apart from a qualified `alias.Item` by the
    // parser: `ast.Type` and `types.Type` mean what they did.
    let block = main_body(
        "let tmp: f.Type = @field(x, f);\nlet t: ast.Type = make();\nlet u: types.Type = g<types.Type>();\n\
         encode_into<f.Type>(w, @field(x, f))?;",
    );
    let types: Vec<(Vec<String>, usize)> = block.stmts[..3]
        .iter()
        .map(|stmt| match &stmt.kind {
            StmtKind::Let { ty: Some(ty), .. } => match &ty.kind {
                TypeExprKind::Named { name, args } => (
                    name.segments.iter().map(|s| s.name.clone()).collect(),
                    args.len(),
                ),
                other => panic!("expected a named type, got {other:?}"),
            },
            other => panic!("expected an annotated `let`, got {other:?}"),
        })
        .collect();
    assert_eq!(
        types,
        [
            (vec!["f".to_string(), "Type".to_string()], 0),
            (vec!["ast".to_string(), "Type".to_string()], 0),
            (vec!["types".to_string(), "Type".to_string()], 0),
        ]
    );
    let StmtKind::Expr(call) = &block.stmts[3].kind else {
        panic!("expected an expression statement");
    };
    assert_eq!(sexpr(call), "(? (call encode_into<f.Type> w (@field x f)))");
    let dispatch = const_match("const match f.Type {\n    int => {}\n}");
    let ConstMatchKind::Type { subject, .. } = &dispatch.kind else {
        panic!("expected a type dispatch");
    };
    assert!(
        matches!(&subject.kind, TypeExprKind::Named { name, args } if name.segments.len() == 2 && args.is_empty())
    );
}

#[test]
fn build_is_an_ordinary_identifier_outside_const() {
    let module = module(
        "const build: int = 1;\n\nstruct S {\n    build: int\n}\n\nfn build() -> int {\n    \
         let build = 1;\n    build = build + 1;\n    let s = S(build=build);\n    s.build\n}\n",
    );
    let names: Vec<&str> = module
        .items
        .iter()
        .map(|item| item.name().as_str())
        .collect();
    assert_eq!(names, ["build", "S", "build"]);
    let Item::Struct(decl) = &module.items[1] else {
        panic!("expected a struct");
    };
    assert_eq!(decl.fields[0].name.as_str(), "build");
}
