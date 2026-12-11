//! The syntax tree: pure data, every node carries a [`Span`].

use typhoon_diag::Span;

use crate::ops::{BinOp, BoolOp, CmpOp, UnaryOp};

/// An identifier together with the span it was written at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ident {
    /// The identifier text.
    pub name: String,
    /// Where it was written.
    pub span: Span,
}

impl Ident {
    /// Creates an identifier.
    pub fn new(name: impl Into<String>, span: Span) -> Ident {
        Ident {
            name: name.into(),
            span,
        }
    }

    /// The identifier text.
    pub fn as_str(&self) -> &str {
        &self.name
    }
}

/// A whole source file.
#[derive(Debug, Clone, PartialEq)]
pub struct Module {
    /// The top-level declarations, in source order.
    pub items: Vec<Item>,
    /// The span of the whole file.
    pub span: Span,
}

/// A top-level declaration. DESIGN 3.3: only declarations may appear at the
/// top level, never statements.
#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    /// `fn name(...) -> T { ... }`
    Fn(FnDecl),
    /// `@derive(...) struct Name { ... }` (RFC-0001)
    Struct(StructDecl),
    /// `impl Name { ... }` or `impl Trait for Name { ... }` (RFC-0001)
    Impl(ImplDecl),
    /// `const NAME: T = value` (RFC-0003)
    Const(ConstDecl),
    /// `trait Name { ... }` (DESIGN 3.11)
    Trait(TraitDecl),
}

impl Item {
    /// The span of the whole declaration.
    pub fn span(&self) -> Span {
        match self {
            Item::Fn(d) => d.span,
            Item::Struct(d) => d.span,
            Item::Impl(d) => d.span,
            Item::Const(d) => d.span,
            Item::Trait(d) => d.span,
        }
    }

    /// The declared name. An `impl` block declares no name of its own; for
    /// it this is the name of the struct it targets.
    pub fn name(&self) -> &Ident {
        match self {
            Item::Fn(d) => &d.name,
            Item::Struct(d) => &d.name,
            Item::Impl(d) => &d.target_name,
            Item::Const(d) => &d.name,
            Item::Trait(d) => &d.name,
        }
    }
}

/// One generic parameter, e.g. the `T` of `fn max<T>(...)` or the
/// `T: Eq + Hash` of `fn f<T: Eq + Hash>(...)` (DESIGN 3.9, 3.11).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenericParam {
    /// The parameter name.
    pub name: Ident,
    /// The trait bounds after `:`, empty for an unbounded parameter.
    pub bounds: Vec<Ident>,
    /// Span of the parameter, including its bounds.
    pub span: Span,
}

/// One function parameter.
///
/// `self` is represented as a `Param` with [`Param::is_self`] set and
/// [`Param::ty`] `None` (DESIGN 3.8: `self` is never annotated). A non-`self`
/// parameter with `ty == None` only occurs after a syntax error; the parser has
/// already reported it.
#[derive(Debug, Clone, PartialEq)]
pub struct Param {
    /// The parameter name.
    pub name: Ident,
    /// The declared type, `None` for `self` (or after an error).
    pub ty: Option<TypeExpr>,
    /// The default value, if any. Must be a constant expression (checked by sema).
    pub default: Option<Expr>,
    /// Whether this parameter is the `self` receiver of a method.
    pub is_self: bool,
    /// Whether it was written `mut x: T`, which lets the body assign it
    /// (RFC-0003). It is not part of the function's signature.
    pub mutable: bool,
    /// Span of the whole parameter, including type and default.
    pub span: Span,
}

/// A function or method declaration.
#[derive(Debug, Clone, PartialEq)]
pub struct FnDecl {
    /// The function name.
    pub name: Ident,
    /// Generic parameters, empty for a non-generic function.
    pub generics: Vec<GenericParam>,
    /// Parameters in declaration order.
    pub params: Vec<Param>,
    /// The declared return type; `None` means the function returns unit.
    pub ret: Option<TypeExpr>,
    /// The function body.
    pub body: Block,
    /// Span from the `fn` keyword to the end of the body.
    pub span: Span,
}

impl FnDecl {
    /// Whether the first parameter is `self`, i.e. this is a method.
    pub fn is_method(&self) -> bool {
        self.params.first().is_some_and(|p| p.is_self)
    }
}

/// A struct field declaration, e.g. `x: float` or `count: int = 0`.
#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    /// The field name.
    pub name: Ident,
    /// The declared type; fields are always annotated.
    pub ty: TypeExpr,
    /// The default value used by the generated keyword constructor.
    pub default: Option<Expr>,
    /// Span of the field declaration.
    pub span: Span,
}

/// A `struct` declaration (RFC-0001, DESIGN 3.8): a named record of typed
/// fields. Its behavior lives in separate [`ImplDecl`] blocks.
#[derive(Debug, Clone, PartialEq)]
pub struct StructDecl {
    /// The traits of the `@derive(...)` line above the struct, in source
    /// order; empty when there is none. Whether each one is derivable is for
    /// sema to say.
    pub derives: Vec<Ident>,
    /// The struct name.
    pub name: Ident,
    /// Generic parameters, empty for a non-generic struct.
    pub generics: Vec<GenericParam>,
    /// Fields, in declaration order.
    pub fields: Vec<Field>,
    /// Span from the `@derive` attribute (or the `struct` keyword when there
    /// is none) to the closing `}`.
    pub span: Span,
}

/// An `impl` block (RFC-0001): `impl<T> Name<T> { ... }` adds methods and
/// associated functions to a struct, `impl<T> Trait for Name<T> { ... }`
/// implements a trait for it.
#[derive(Debug, Clone, PartialEq)]
pub struct ImplDecl {
    /// The `impl<...>` type parameters, empty when there are none.
    pub generics: Vec<GenericParam>,
    /// The trait after `impl` in `impl Trait for Name`; `None` for an
    /// inherent `impl Name`.
    pub trait_name: Option<Ident>,
    /// The struct the block is for.
    pub target_name: Ident,
    /// The type arguments written on the target, `[T]` in `impl<T> Stack<T>`.
    pub target_args: Vec<TypeExpr>,
    /// The functions of the block, in source order. One whose first parameter
    /// is `self` is a method, any other one an associated function.
    pub methods: Vec<FnDecl>,
    /// Span from the `impl` keyword to the closing `}`.
    pub span: Span,
}

impl ImplDecl {
    /// The span of the header, from `impl` to the end of the target, e.g.
    /// `impl<T> Shape for Box<T>`.
    pub fn header_span(&self) -> Span {
        let end = self
            .target_args
            .last()
            .map_or(self.target_name.span, |arg| arg.span);
        Span::new(
            self.span.file,
            self.span.start,
            end.end.max(self.span.start),
        )
    }
}

/// One method of a trait: a signature, plus a default body when one was
/// written (DESIGN 3.11).
#[derive(Debug, Clone, PartialEq)]
pub struct TraitMethod {
    /// The signature; `decl.body` is empty when there is no default body.
    pub decl: FnDecl,
    /// Whether a default body was written. A method without one is required.
    pub has_body: bool,
}

/// A `trait` declaration (DESIGN 3.11): a set of method signatures, some with
/// default bodies. Traits have no fields.
#[derive(Debug, Clone, PartialEq)]
pub struct TraitDecl {
    /// The trait name.
    pub name: Ident,
    /// The methods, in declaration order.
    pub methods: Vec<TraitMethod>,
    /// Span from the `trait` keyword to the end of the body.
    pub span: Span,
}

/// A top-level constant, e.g. `const PI: float = 3.14159` (RFC-0003).
#[derive(Debug, Clone, PartialEq)]
pub struct ConstDecl {
    /// The constant name.
    pub name: Ident,
    /// Its declared type; constants are always annotated (DESIGN 3.3).
    pub ty: TypeExpr,
    /// The initializer, which must be a constant expression (checked by sema).
    pub value: Expr,
    /// Span of the whole declaration.
    pub span: Span,
}

/// A brace-delimited block of statements.
#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    /// The statements of the block.
    pub stmts: Vec<Stmt>,
    /// Span covering the block body.
    pub span: Span,
}

/// A statement: a [`StmtKind`] plus its span.
#[derive(Debug, Clone, PartialEq)]
pub struct Stmt {
    /// What kind of statement this is.
    pub kind: StmtKind,
    /// Span of the statement, excluding the terminating newline.
    pub span: Span,
}

/// The `elif cond:` arm of an `if` statement.
#[derive(Debug, Clone, PartialEq)]
pub struct ElifBranch {
    /// The condition.
    pub cond: Expr,
    /// The body.
    pub body: Block,
    /// Span from `elif` to the end of the body.
    pub span: Span,
}

/// The kinds of statement typhoon has (DESIGN 3.4, 3.5).
///
/// There is deliberately no augmented assignment (`x += 1`); the parser reports
/// a dedicated diagnostic for it.
#[derive(Debug, Clone, PartialEq)]
pub enum StmtKind {
    /// An expression evaluated for its effect, e.g. `print(x)`.
    Expr(Expr),
    /// `target = value`. `target` is a `Name`, `Attribute` or `Index`.
    Assign {
        /// The assignment target.
        target: Expr,
        /// The assigned value.
        value: Expr,
    },
    /// `let [mut] x [: T] [= value]` or `let (a, mut b) [: T] = value`
    /// (RFC-0003). A single name has a type, a value or both; a tuple pattern
    /// always has a value (both checked by the parser).
    Let {
        /// The bound name or names.
        pattern: LetPattern,
        /// The declared type, if written.
        ty: Option<TypeExpr>,
        /// The initializer; `None` for a deferred `let x: T`.
        value: Option<Expr>,
    },
    /// `return` or `return value`.
    Return(Option<Expr>),
    /// `if` / `else if` / `else`.
    If {
        /// The `if` condition.
        cond: Expr,
        /// The `if` body.
        then: Block,
        /// Zero or more `else if` arms.
        elifs: Vec<ElifBranch>,
        /// The optional `else` body.
        else_: Option<Block>,
    },
    /// `while cond { ... }`.
    While {
        /// The loop condition.
        cond: Expr,
        /// The loop body.
        body: Block,
    },
    /// `for [mut] var in iter { ... }`.
    For {
        /// The loop variable.
        var: Ident,
        /// Whether it was written `for mut var`, which lets the body assign
        /// it (RFC-0003).
        mutable: bool,
        /// The iterated expression.
        iter: Expr,
        /// The loop body.
        body: Block,
    },
    /// `break`.
    Break,
    /// `continue`.
    Continue,
}

/// One name bound by a `let`, with its own `mut` (RFC-0003).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LetElem {
    /// The bound name.
    pub name: Ident,
    /// Whether it was written `mut name`.
    pub mutable: bool,
}

/// What a `let` binds (RFC-0003 §4.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LetPattern {
    /// `let [mut] x`.
    Single(LetElem),
    /// `let (a, mut b)` or the 1-tuple `let (a,)`. Nested patterns and `_`
    /// are not part of the language.
    Tuple(Vec<LetElem>),
}

impl LetPattern {
    /// The bound names, in source order.
    pub fn elems(&self) -> &[LetElem] {
        match self {
            LetPattern::Single(elem) => std::slice::from_ref(elem),
            LetPattern::Tuple(elems) => elems,
        }
    }
}

/// One part of an f-string.
#[derive(Debug, Clone, PartialEq)]
pub enum FStringPart {
    /// Literal text between the `{...}` holes; `{{` and `}}` are already
    /// decoded into single braces.
    Literal {
        /// The literal text.
        value: String,
        /// Span of the text inside the string literal.
        span: Span,
    },
    /// A `{expr}` or `{expr:spec}` hole.
    Expr {
        /// The interpolated expression.
        expr: Box<Expr>,
        /// The raw format spec after `:`, without the colon (DESIGN 3.7).
        spec: Option<String>,
        /// Span of the format spec text, if there is one.
        spec_span: Option<Span>,
        /// Span of the whole hole, including the braces.
        span: Span,
    },
}

/// The parts of an [`ExprKind::AssocCall`], `Stack<int>.empty()`.
#[derive(Debug, Clone, PartialEq)]
pub struct AssocCall {
    /// The struct the function belongs to.
    pub target: Ident,
    /// The type arguments written on `target`; never empty.
    pub type_args: Vec<TypeExpr>,
    /// The associated function.
    pub method: Ident,
    /// The arguments, in source order.
    pub args: Vec<Arg>,
}

/// One argument at a call site.
#[derive(Debug, Clone, PartialEq)]
pub struct Arg {
    /// `Some(name)` for a keyword argument `name=value`.
    pub name: Option<Ident>,
    /// The argument expression.
    pub value: Expr,
    /// Span of the whole argument.
    pub span: Span,
}

/// The `op rhs` tail of a comparison, e.g. the `< c` of `a < b < c`.
#[derive(Debug, Clone, PartialEq)]
pub struct CompareTail {
    /// The comparison operator.
    pub op: CmpOp,
    /// Span of the operator itself (`is not` spans both keywords).
    pub op_span: Span,
    /// The right-hand operand.
    pub rhs: Expr,
}

/// One `for` or `if` clause of a comprehension, e.g. the `for x in xs` and
/// `if x > 0` of `[x for x in xs if x > 0]` (DESIGN 3.10).
#[derive(Debug, Clone, PartialEq)]
pub enum CompClause {
    /// `for var in iter`.
    For {
        /// The comprehension variable, scoped to the comprehension.
        var: Ident,
        /// The iterated expression.
        iter: Expr,
        /// Span from `for` to the end of the iterable.
        span: Span,
    },
    /// `if cond`.
    If {
        /// The filter condition.
        cond: Expr,
        /// Span from `if` to the end of the condition.
        span: Span,
    },
}

/// An expression: an [`ExprKind`] plus its span.
#[derive(Debug, Clone, PartialEq)]
pub struct Expr {
    /// What kind of expression this is.
    pub kind: ExprKind,
    /// Span of the expression.
    pub span: Span,
}

impl Expr {
    /// Creates an expression node.
    pub fn new(kind: ExprKind, span: Span) -> Expr {
        Expr { kind, span }
    }

    /// Whether this expression is a valid assignment target
    /// (`Name`, `Attribute`, `Index`, or a non-empty tuple of those, which is
    /// the unpacking form `a, b = ...`).
    pub fn is_assign_target(&self) -> bool {
        match &self.kind {
            ExprKind::Name(_) | ExprKind::Attribute { .. } | ExprKind::Index { .. } => true,
            ExprKind::Tuple(items) => !items.is_empty() && items.iter().all(Expr::is_assign_target),
            _ => false,
        }
    }
}

/// The kinds of expression typhoon has (DESIGN 3.6, 3.7).
///
/// Parenthesized expressions do **not** get their own node: `(a + b)` parses to
/// the `Binary` node for `a + b`, with the span of `a + b` (not including the
/// parentheses). `(1, "a")` is a [`ExprKind::Tuple`].
#[derive(Debug, Clone, PartialEq)]
pub enum ExprKind {
    /// An integer literal. Out-of-range literals are reported by the lexer.
    Int(i64),
    /// A float literal.
    Float(f64),
    /// A string literal with escapes already decoded.
    Str(String),
    /// An f-string literal.
    FString(Vec<FStringPart>),
    /// `True` / `False`.
    Bool(bool),
    /// `None`.
    None,
    /// A variable or function name.
    Name(Ident),
    /// `base.attr`.
    Attribute {
        /// The receiver.
        base: Box<Expr>,
        /// The attribute name.
        attr: Ident,
    },
    /// `callee(args)` or `callee<T>(args)`.
    Call {
        /// The called expression.
        callee: Box<Expr>,
        /// Explicit type arguments, `None` when none were written (DESIGN 3.9).
        type_args: Option<Vec<TypeExpr>>,
        /// The arguments, in source order.
        args: Vec<Arg>,
    },
    /// `Name<T, ...>.method(args)`: an associated function called on an
    /// explicitly instantiated generic struct, e.g. `Stack<int>.empty()`
    /// (RFC-0001). `Point.origin()` and `Stack.empty()`, without type
    /// arguments, stay a [`ExprKind::Call`] of an [`ExprKind::Attribute`].
    /// Boxed so that the rare call does not widen every expression node.
    AssocCall(Box<AssocCall>),
    /// `base[index]`.
    Index {
        /// The indexed expression.
        base: Box<Expr>,
        /// The index expression.
        index: Box<Expr>,
    },
    /// `base[start:stop]`, either bound optional. A step (`a:b:c`) is
    /// rejected by the parser.
    Slice {
        /// The sliced expression.
        base: Box<Expr>,
        /// The first offset, `None` when omitted (`s[:b]`).
        start: Option<Box<Expr>>,
        /// The end offset, `None` when omitted (`s[a:]`).
        stop: Option<Box<Expr>>,
    },
    /// A prefix operator application.
    Unary {
        /// The operator.
        op: UnaryOp,
        /// Span of the operator token.
        op_span: Span,
        /// The operand.
        expr: Box<Expr>,
    },
    /// An arithmetic or bitwise binary operation.
    Binary {
        /// The operator.
        op: BinOp,
        /// Span of the operator token.
        op_span: Span,
        /// Left operand.
        lhs: Box<Expr>,
        /// Right operand.
        rhs: Box<Expr>,
    },
    /// `lhs and rhs` / `lhs or rhs`.
    BoolOp {
        /// The operator.
        op: BoolOp,
        /// Span of the operator token.
        op_span: Span,
        /// Left operand.
        lhs: Box<Expr>,
        /// Right operand.
        rhs: Box<Expr>,
    },
    /// A comparison, possibly chained: `a < b < c` (DESIGN 3.6).
    Compare {
        /// The left-most operand.
        left: Box<Expr>,
        /// One entry per `op rhs` pair; a chain has more than one.
        tail: Vec<CompareTail>,
    },
    /// `[a, b]`.
    List(Vec<Expr>),
    /// `[elem for x in xs if cond ...]`: a list comprehension (DESIGN 3.10).
    /// The first clause is always a `for`.
    ListComp {
        /// The element expression.
        elem: Box<Expr>,
        /// The `for` / `if` clauses, in source order.
        clauses: Vec<CompClause>,
    },
    /// `{k: v}`. An empty `{}` is a dict, not a set (DESIGN 3.7).
    Dict(Vec<(Expr, Expr)>),
    /// `{a, b}`.
    Set(Vec<Expr>),
    /// `{key: value for x in xs if cond ...}`: a dict comprehension
    /// (DESIGN 3.10). The first clause is always a `for`.
    DictComp {
        /// The key expression.
        key: Box<Expr>,
        /// The value expression.
        value: Box<Expr>,
        /// The `for` / `if` clauses, in source order.
        clauses: Vec<CompClause>,
    },
    /// `{elem for x in xs if cond ...}`: a set comprehension (DESIGN 3.10).
    /// The first clause is always a `for`.
    SetComp {
        /// The element expression.
        elem: Box<Expr>,
        /// The `for` / `if` clauses, in source order.
        clauses: Vec<CompClause>,
    },
    /// `(a, b)`.
    Tuple(Vec<Expr>),
    /// A placeholder produced by parser error recovery. A diagnostic has
    /// already been reported; later phases should ignore these nodes.
    Error,
}

/// A type as written in the source, e.g. `int`, `list<int>`, `int | None`.
#[derive(Debug, Clone, PartialEq)]
pub struct TypeExpr {
    /// What kind of type expression this is.
    pub kind: TypeExprKind,
    /// Span of the type expression.
    pub span: Span,
}

impl TypeExpr {
    /// Creates a type expression node.
    pub fn new(kind: TypeExprKind, span: Span) -> TypeExpr {
        TypeExpr { kind, span }
    }
}

/// The kinds of type expression (DESIGN 3.9, 3.10, 4.1).
#[derive(Debug, Clone, PartialEq)]
pub enum TypeExprKind {
    /// A named type with optional type arguments: `int`, `list<int>`,
    /// `dict<str, list<int>>`, `Stack<T>`.
    Named {
        /// The type name.
        name: Ident,
        /// Type arguments, empty when none were written.
        args: Vec<TypeExpr>,
    },
    /// `A | B | ...`, in practice `T | None` (DESIGN 3.10, M3).
    Union(Vec<TypeExpr>),
    /// The unit type, written `None`.
    None,
    /// A placeholder produced by parser error recovery.
    Error,
}

#[cfg(test)]
mod tests {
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
                name: ident(name),
                args: vec![],
            },
            sp(0, 3),
        )
    }

    fn body() -> Block {
        Block {
            stmts: vec![],
            span: sp(0, 0),
        }
    }

    fn fn_decl(name: &str, params: Vec<Param>) -> FnDecl {
        FnDecl {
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
            target_name: Ident::new("Point", sp(26, 31)),
            target_args: vec![],
            methods: vec![],
            span: sp(21, 34),
        });
        assert_eq!(i.name().as_str(), "Point");
        assert_eq!(i.span(), sp(21, 34));

        let k = Item::Const(ConstDecl {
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
            target_name: Ident::new("Stack", sp(8, 13)),
            target_args: vec![],
            methods: vec![],
            span: sp(0, 30),
        };
        assert_eq!(decl.header_span(), sp(0, 13));
        decl.target_args.push(TypeExpr::new(
            TypeExprKind::Named {
                name: Ident::new("T", sp(14, 15)),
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
}
