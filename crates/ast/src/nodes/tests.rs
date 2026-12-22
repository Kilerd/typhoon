use super::*;
use typhoon_diag::FileId;

const F: FileId = FileId(0);

fn sp(a: u32, b: u32) -> Span {
    Span::new(F, a, b)
}

fn ident(name: &str) -> Ident {
    Ident::new(name, sp(0, name.len() as u32))
}

fn name_expr(name: &str) -> Expr {
    Expr::new(ExprKind::Name(ident(name)), sp(0, name.len() as u32))
}

fn ty(name: &str) -> TypeExpr {
    TypeExpr::new(
        TypeExprKind::Named {
            name: ident(name).into(),
            args: vec![],
        },
        sp(0, 3),
    )
}

fn body() -> Block {
    Block::new(vec![], sp(0, 0))
}

fn fn_decl(name: &str, params: Vec<Param>) -> FnDecl {
    FnDecl {
        is_pub: false,
        name: ident(name),
        generics: vec![],
        params,
        ret: None,
        body: body(),
        span: sp(0, 10),
    }
}

fn param(name: &str, is_self: bool) -> Param {
    Param {
        name: ident(name),
        ty: if is_self { None } else { Some(ty("int")) },
        default: None,
        is_self,
        mutable: false,
        span: sp(0, 1),
    }
}

#[test]
fn ident_accessors() {
    let i = ident("total");
    assert_eq!(i.as_str(), "total");
    assert_eq!(i.name, "total");
    assert_eq!(i.span, sp(0, 5));
}

#[test]
fn item_span_and_name() {
    let f = Item::Fn(fn_decl("main", vec![]));
    assert_eq!(f.name().as_str(), "main");
    assert_eq!(f.span(), sp(0, 10));

    let c = Item::Struct(StructDecl {
        derives: vec![],
        is_pub: false,
        name: ident("Point"),
        generics: vec![],
        fields: vec![],
        span: sp(3, 20),
    });
    assert_eq!(c.name().as_str(), "Point");
    assert_eq!(c.span(), sp(3, 20));

    let i = Item::Impl(ImplDecl {
        generics: vec![],
        trait_name: None,
        target_name: Ident::new("Point", sp(26, 31)).into(),
        target_args: vec![],
        methods: vec![],
        span: sp(21, 34),
    });
    assert_eq!(i.name().as_str(), "Point");
    assert_eq!(i.span(), sp(21, 34));

    let k = Item::Const(ConstDecl {
        is_pub: false,
        name: ident("PI"),
        ty: ty("float"),
        value: Expr::new(ExprKind::Float(3.0), sp(0, 3)),
        span: sp(1, 9),
    });
    assert_eq!(k.name().as_str(), "PI");
    assert_eq!(k.span(), sp(1, 9));
}

#[test]
fn impl_header_span_reaches_the_target() {
    let mut decl = ImplDecl {
        generics: vec![],
        trait_name: None,
        target_name: Ident::new("Stack", sp(8, 13)).into(),
        target_args: vec![],
        methods: vec![],
        span: sp(0, 30),
    };
    assert_eq!(decl.header_span(), sp(0, 13));
    decl.target_args.push(TypeExpr::new(
        TypeExprKind::Named {
            name: Ident::new("T", sp(14, 15)).into(),
            args: vec![],
        },
        sp(14, 15),
    ));
    assert_eq!(decl.header_span(), sp(0, 15));
}

#[test]
fn is_method_checks_the_first_param() {
    assert!(!fn_decl("free", vec![]).is_method());
    assert!(!fn_decl("free", vec![param("a", false)]).is_method());
    assert!(fn_decl("dist", vec![param("self", true)]).is_method());
    // `self` in a later position is not a receiver.
    assert!(!fn_decl("odd", vec![param("a", false), param("self", true)]).is_method());
}

#[test]
fn self_param_has_no_type() {
    let p = param("self", true);
    assert!(p.is_self);
    assert!(p.ty.is_none());
}

#[test]
fn assign_targets() {
    assert!(name_expr("x").is_assign_target());

    let attr = Expr::new(
        ExprKind::Attribute {
            base: Box::new(name_expr("p")),
            attr: ident("x"),
        },
        sp(0, 3),
    );
    assert!(attr.is_assign_target());

    let index = Expr::new(
        ExprKind::Index {
            base: Box::new(name_expr("xs")),
            index: Box::new(Expr::new(ExprKind::Int(0), sp(3, 4))),
        },
        sp(0, 5),
    );
    assert!(index.is_assign_target());

    assert!(!Expr::new(ExprKind::Int(1), sp(0, 1)).is_assign_target());
    let call = Expr::new(
        ExprKind::Call {
            callee: Box::new(name_expr("f")),
            type_args: None,
            args: vec![],
        },
        sp(0, 3),
    );
    assert!(!call.is_assign_target());

    let tuple = Expr::new(
        ExprKind::Tuple(vec![name_expr("a"), name_expr("b")]),
        sp(0, 4),
    );
    assert!(tuple.is_assign_target());
    assert!(!tuple.is_aug_assign_target());
    assert!(name_expr("x").is_aug_assign_target());
    assert!(attr.is_aug_assign_target());
    assert!(index.is_aug_assign_target());
    assert!(!call.is_aug_assign_target());
}

#[test]
fn let_pattern_lists_its_names_in_order() {
    let elem = |name: &str, mutable| LetElem {
        name: ident(name),
        mutable,
    };
    let single = LetPattern::Single(elem("x", true));
    assert_eq!(single.elems(), &[elem("x", true)]);
    let tuple = LetPattern::Tuple(vec![elem("a", false), elem("b", true)]);
    let names: Vec<&str> = tuple.elems().iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["a", "b"]);
}

#[test]
fn nodes_are_clone_and_eq() {
    let a = fn_decl("main", vec![param("a", false)]);
    let b = a.clone();
    assert_eq!(a, b);
    let mut c = a.clone();
    c.name = ident("other");
    assert_ne!(a, c);
}

#[test]
fn a_path_spans_and_prints_its_segments() {
    let path = Path::new(vec![
        Ident::new("geo", sp(0, 3)),
        Ident::new("shapes", sp(4, 10)),
        Ident::new("Circle", sp(11, 17)),
    ]);
    assert_eq!(path.text(), "geo.shapes.Circle");
    assert_eq!(path.to_string(), "geo.shapes.Circle");
    assert_eq!(path.first().as_str(), "geo");
    assert_eq!(path.last().as_str(), "Circle");
    assert_eq!(path.span(), sp(0, 17));
    assert_eq!(path.as_ident(), None);

    let single = Path::from(ident("Point"));
    assert_eq!(single.as_ident(), Some(&ident("Point")));
    assert_eq!(single.text(), "Point");
    assert_eq!(single.span(), ident("Point").span);
}

#[test]
#[should_panic(expected = "a path has at least one segment")]
fn an_empty_path_is_rejected() {
    let _ = Path::new(Vec::new());
}

#[test]
fn an_import_binds_its_alias_or_its_last_segment() {
    let path = Path::new(vec![
        Ident::new("geo", sp(7, 10)),
        Ident::new("shapes", sp(11, 17)),
    ]);
    let mut import = ImportDecl {
        path,
        alias: None,
        kind: ImportKind::default(),
        span: sp(0, 17),
    };
    assert_eq!(import.kind, ImportKind::Unresolved);
    assert_eq!(import.binding().as_str(), "shapes");
    import.alias = Some(Ident::new("sh", sp(21, 23)));
    assert_eq!(import.binding().as_str(), "sh");
}

#[test]
#[cfg(target_pointer_width = "64")]
fn an_expression_node_stays_small() {
    // The parts of an `if` or a `match` used as a value are boxed or in a
    // `Vec`, so the rare one does not widen every expression node.
    assert_eq!(std::mem::size_of::<ExprKind>(), 56);
    assert_eq!(std::mem::size_of::<Expr>(), 72);
}

#[test]
#[cfg(target_pointer_width = "64")]
fn compile_time_reflection_widens_no_statement() {
    // RFC-0016 boxes its constructs at the start of a statement too.
    assert_eq!(std::mem::size_of::<StmtKind>(), 192);
    assert_eq!(std::mem::size_of::<Stmt>(), 224);
}
