use super::*;
use typhoon_diag::FileId;

fn named(name: &str, args: Vec<ast::TypeExpr>) -> ast::TypeExpr {
    let span = Span::new(FileId(0), 0, 1);
    ast::TypeExpr::new(
        ast::TypeExprKind::Named {
            name: ast::Ident::new(name, span),
            args,
        },
        span,
    )
}

fn spelled(ty: &ast::TypeExpr) -> String {
    match &ty.kind {
        ast::TypeExprKind::Named { name, args } if args.is_empty() => name.name.clone(),
        ast::TypeExprKind::Named { name, args } => {
            let args: Vec<String> = args.iter().map(spelled).collect();
            format!("{}<{}>", name.name, args.join(", "))
        }
        ast::TypeExprKind::Union(members) => {
            let members: Vec<String> = members.iter().map(spelled).collect();
            members.join(" | ")
        }
        ast::TypeExprKind::None => "None".to_string(),
        ast::TypeExprKind::Error => "?".to_string(),
    }
}

#[test]
fn replace_self_reaches_nested_and_optional_types() {
    let stack = named("Stack", vec![named("U", vec![])]);
    let ty = ast::TypeExpr::new(
        ast::TypeExprKind::Union(vec![
            named("list", vec![named("Self", vec![])]),
            ast::TypeExpr::new(ast::TypeExprKind::None, Span::new(FileId(0), 0, 1)),
        ]),
        Span::new(FileId(0), 0, 1),
    );
    assert_eq!(spelled(&replace_self(&ty, &stack)), "list<Stack<U>> | None");
    assert_eq!(spelled(&replace_self(&named("int", vec![]), &stack)), "int");
}
