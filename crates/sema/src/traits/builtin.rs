//! The builtin traits (DESIGN §3.11): their names, methods and signatures.

use typhoon_ast as ast;
use typhoon_diag::Span;

use super::TraitId;

/// The builtin traits (DESIGN §3.11), in the order they are registered: the
/// [`TraitId`] of a builtin is its discriminant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Builtin {
    /// `__eq__(self, other: Self) -> bool`: `==`, `!=`, `in`.
    Eq = 0,
    /// `__lt__(self, other: Self) -> bool`: `<` `<=` `>` `>=`, `min`, `max`.
    Ord,
    /// `__hash__(self) -> int`: `hash(x)`.
    Hash,
    /// `__repr__(self) -> str`: `print`, f-strings, `str`, `repr`.
    Repr,
    /// `__add__(self, other: Self) -> Self`: `+`.
    Add,
    /// `__sub__(self, other: Self) -> Self`: `-`.
    Sub,
    /// `__mul__(self, other: Self) -> Self`: `*`.
    Mul,
    /// `__truediv__(self, other: Self) -> Self`: `/`.
    Div,
    /// `__floordiv__(self, other: Self) -> Self`: `//`.
    FloorDiv,
    /// `__mod__(self, other: Self) -> Self`: `%`.
    Mod,
    /// `__neg__(self) -> Self`: unary `-`.
    Neg,
}

impl Builtin {
    /// Every builtin trait, in registration order.
    pub(crate) const ALL: [Builtin; 11] = [
        Builtin::Eq,
        Builtin::Ord,
        Builtin::Hash,
        Builtin::Repr,
        Builtin::Add,
        Builtin::Sub,
        Builtin::Mul,
        Builtin::Div,
        Builtin::FloorDiv,
        Builtin::Mod,
        Builtin::Neg,
    ];

    /// The trait's id in [`Traits`].
    pub(crate) fn id(self) -> TraitId {
        TraitId(self as usize)
    }

    /// The trait name as written in source.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Builtin::Eq => "Eq",
            Builtin::Ord => "Ord",
            Builtin::Hash => "Hash",
            Builtin::Repr => "Repr",
            Builtin::Add => "Add",
            Builtin::Sub => "Sub",
            Builtin::Mul => "Mul",
            Builtin::Div => "Div",
            Builtin::FloorDiv => "FloorDiv",
            Builtin::Mod => "Mod",
            Builtin::Neg => "Neg",
        }
    }

    /// The dunder method the trait consists of.
    pub(crate) fn method(self) -> &'static str {
        match self {
            Builtin::Eq => "__eq__",
            Builtin::Ord => "__lt__",
            Builtin::Hash => "__hash__",
            Builtin::Repr => "__repr__",
            Builtin::Add => "__add__",
            Builtin::Sub => "__sub__",
            Builtin::Mul => "__mul__",
            Builtin::Div => "__truediv__",
            Builtin::FloorDiv => "__floordiv__",
            Builtin::Mod => "__mod__",
            Builtin::Neg => "__neg__",
        }
    }

    /// The builtin trait whose method is `name`.
    pub(crate) fn from_method(name: &str) -> Option<Builtin> {
        Builtin::ALL.into_iter().find(|b| b.method() == name)
    }

    /// The trait behind an overloadable binary operator.
    pub(crate) fn of_binop(op: ast::BinOp) -> Option<Builtin> {
        Some(match op {
            ast::BinOp::Add => Builtin::Add,
            ast::BinOp::Sub => Builtin::Sub,
            ast::BinOp::Mul => Builtin::Mul,
            ast::BinOp::Div => Builtin::Div,
            ast::BinOp::FloorDiv => Builtin::FloorDiv,
            ast::BinOp::Mod => Builtin::Mod,
            _ => return None,
        })
    }

    /// Whether the method takes an `other` besides `self`.
    pub(crate) fn binary(self) -> bool {
        !matches!(self, Builtin::Hash | Builtin::Repr | Builtin::Neg)
    }

    /// The return type as written in the trait.
    pub(super) fn ret(self) -> &'static str {
        match self {
            Builtin::Eq | Builtin::Ord => "bool",
            Builtin::Hash => "int",
            Builtin::Repr => "str",
            _ => "Self",
        }
    }

    /// Whether `@derive(...)` can generate a field-wise implementation.
    pub(crate) fn derivable(self) -> bool {
        matches!(
            self,
            Builtin::Eq | Builtin::Ord | Builtin::Hash | Builtin::Repr
        )
    }

    /// Whether implementing the trait also requires implementing `Eq`.
    pub(super) fn requires_eq(self) -> bool {
        matches!(self, Builtin::Ord | Builtin::Hash)
    }

    /// The builtin trait with id `id`, if it is one.
    pub(crate) fn of_id(id: TraitId) -> Option<Builtin> {
        Builtin::ALL.get(id.0).copied()
    }
}

/// The AST of a builtin trait's method signature.
pub(super) fn builtin_decl(builtin: Builtin) -> ast::FnDecl {
    let span = Span::dummy();
    let named = |name: &str| {
        ast::TypeExpr::new(
            ast::TypeExprKind::Named {
                name: ast::Ident::new(name, span).into(),
                args: Vec::new(),
            },
            span,
        )
    };
    let mut params = vec![ast::Param {
        name: ast::Ident::new("self", span),
        ty: None,
        default: None,
        is_self: true,
        mutable: false,
        span,
    }];
    if builtin.binary() {
        params.push(ast::Param {
            name: ast::Ident::new("other", span),
            ty: Some(named("Self")),
            default: None,
            is_self: false,
            mutable: false,
            span,
        });
    }
    ast::FnDecl {
        is_pub: true,
        name: ast::Ident::new(builtin.method(), span),
        generics: Vec::new(),
        params,
        ret: Some(named(builtin.ret())),
        body: ast::Block {
            stmts: Vec::new(),
            span,
        },
        span,
    }
}
