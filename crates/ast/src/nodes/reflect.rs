//! Compile-time reflection (RFC-0016 §4.2): `const match`, `const if`,
//! `const for`, `const build`, and the `@` meta-primitives.
//!
//! `f.Type` is no node of its own: it stays an ordinary two-segment
//! [`Path`](super::Path) inside a [`TypeExpr`], which sema tells apart from
//! a qualified `alias.Item` (RFC-0016 §4.2 #2).

use typhoon_diag::Span;

use super::{Block, ElifBranch, Expr, Ident, TypeExpr};

/// Compile-time reflection at the start of a statement, the payload of
/// [`StmtKind::Reflect`](super::StmtKind::Reflect).
#[derive(Debug, Clone, PartialEq)]
pub enum ReflectStmt {
    /// `const match ...`, which takes at most one `;` after its `}`.
    ConstMatch(ConstMatch),
    /// `const if ...`, which takes at most one `;` after its `}`.
    ConstIf(ConstIf),
    /// `const for ...`, never a value.
    ConstFor(ConstFor),
}

impl ReflectStmt {
    /// Whether the statement, at the open end of a block, gives the block a
    /// value tail (RFC-0015 §4.6 #2): a `const for` never does.
    pub fn has_value_tail(&self) -> bool {
        match self {
            ReflectStmt::ConstMatch(dispatch) => dispatch.has_value_tail(),
            ReflectStmt::ConstIf(chain) => chain.has_value_tail(),
            ReflectStmt::ConstFor(_) => false,
        }
    }
}

/// Compile-time reflection in expression position, the payload of
/// [`ExprKind::Reflect`](super::ExprKind::Reflect). Only `@` meta-primitives
/// may stand anywhere in an expression; the others are values only as the
/// whole initializer of a `let`, the value assigned to a name, the operand
/// of `return`, or a block's tail (RFC-0016 §4.2 #2).
#[derive(Debug, Clone, PartialEq)]
pub enum ReflectExpr {
    /// `const match ...` used as a value.
    ConstMatch(ConstMatch),
    /// `const if ...` used as a value.
    ConstIf(ConstIf),
    /// `const build ...`.
    ConstBuild(ConstBuild),
    /// `@field(...)`, `@type_name(...)`, `@union_tag(...)` or
    /// `@compile_error(...)`.
    Meta(MetaExpr),
}

/// `const match T { ... }` or `const match x as v(payload) { ... }`, a
/// statement or a value (RFC-0016 §4.4, §4.7).
#[derive(Debug, Clone, PartialEq)]
pub struct ConstMatch {
    /// Which of the two forms this is.
    pub kind: ConstMatchKind,
    /// Span of `const match`, where errors about the whole construct point.
    pub keyword: Span,
}

impl ConstMatch {
    /// Whether an arm, or the body of a variant dispatch, has a value tail
    /// (RFC-0015 §4.6 #2).
    pub fn has_value_tail(&self) -> bool {
        match &self.kind {
            ConstMatchKind::Type { arms, .. } => arms.iter().any(|arm| arm.body.has_value_tail()),
            ConstMatchKind::Variant { body, .. } => body.has_value_tail(),
        }
    }
}

/// The two forms of a [`ConstMatch`], told apart by an `as` before the
/// header's `{` (RFC-0016 §4.2 #2).
#[derive(Debug, Clone, PartialEq)]
pub enum ConstMatchKind {
    /// `const match T { pattern => { ... } ... }`: dispatch on a type.
    Type {
        /// The inspected type.
        subject: TypeExpr,
        /// The arms, tested in source order; possibly none.
        arms: Vec<ConstMatchArm>,
    },
    /// `const match x as v(payload) { ... }`: the body once per variant of
    /// the enum value `x`, with `v` and `payload` bound to the active one.
    Variant {
        /// The dispatched enum value, evaluated once.
        subject: Expr,
        /// The variant descriptor, `v`.
        variant: Ident,
        /// The payload handle, `payload`.
        payload: Ident,
        /// The body.
        body: Block,
    },
}

/// One `pattern => { ... }` arm of a `const match T`.
#[derive(Debug, Clone, PartialEq)]
pub struct ConstMatchArm {
    /// The type pattern.
    pub pattern: TypePattern,
    /// The body, the only one checked when the pattern is the first to match.
    pub body: Block,
    /// Span from the pattern to the closing `}` of the body.
    pub span: Span,
}

/// A type pattern of a `const match T` arm: a [`TypePatternKind`] plus its
/// span (RFC-0016 §4.2 #2, §4.4 #2).
#[derive(Debug, Clone, PartialEq)]
pub struct TypePattern {
    /// What kind of pattern this is.
    pub kind: TypePatternKind,
    /// Span of the pattern.
    pub span: Span,
}

impl TypePattern {
    /// Creates a type pattern node.
    pub fn new(kind: TypePatternKind, span: Span) -> TypePattern {
        TypePattern { kind, span }
    }
}

/// The kinds of type pattern (RFC-0016 §4.4 #2).
#[derive(Debug, Clone, PartialEq)]
pub enum TypePatternKind {
    /// `_`, which matches every type.
    Wildcard,
    /// `struct`, which matches every struct type.
    Struct,
    /// `union`, which matches every tagged union type.
    Union,
    /// `enum`, which matches every pure enum type.
    Enum,
    /// `tuple`, which matches every tuple type.
    Tuple,
    /// `list<P>`.
    List(Box<TypePattern>),
    /// `set<P>`.
    Set(Box<TypePattern>),
    /// `dict<P1, P2>`.
    Dict(Box<TypePattern>, Box<TypePattern>),
    /// `Result<P1, P2>`.
    Result(Box<TypePattern>, Box<TypePattern>),
    /// `P | None`.
    Optional(Box<TypePattern>),
    /// A fresh type binder, `E` in `list<E>`: a plain name, other than a
    /// built-in type, as the argument of a constructor pattern or before
    /// `| None`.
    Binder(Ident),
    /// A concrete type, matched exactly: `int`, `User`, `list<int>` inside
    /// `dict<str, list<int>>`, ...
    Type(TypeExpr),
    /// A placeholder produced by parser error recovery. A diagnostic has
    /// already been reported; later phases never see it.
    Error,
}

/// `const if c { ... } else const if d { ... } else { ... }`, a statement or
/// a value (RFC-0016 §4.5).
#[derive(Debug, Clone, PartialEq)]
pub struct ConstIf {
    /// The compile-time condition.
    pub cond: Expr,
    /// The body taken when `cond` holds.
    pub then: Block,
    /// Zero or more `else const if` branches.
    pub elifs: Vec<ElifBranch>,
    /// The `else` body, which a value needs.
    pub else_: Option<Block>,
    /// Span of `const if`, where errors about the whole construct point.
    pub keyword: Span,
}

impl ConstIf {
    /// Whether a branch has a value tail (RFC-0015 §4.6 #2).
    pub fn has_value_tail(&self) -> bool {
        self.then.has_value_tail()
            || self.elifs.iter().any(|elif| elif.body.has_value_tail())
            || self.else_.as_ref().is_some_and(Block::has_value_tail)
    }
}

/// `const for d in @fields(T) { ... }`, always a statement (RFC-0016 §4.6).
#[derive(Debug, Clone, PartialEq)]
pub struct ConstFor {
    /// The descriptor bound in each unrolled copy of the body; `_` binds
    /// nothing.
    pub var: Ident,
    /// What is iterated.
    pub iter: ConstIter,
    /// Span of the iterable, from `@` to its `)`.
    pub iter_span: Span,
    /// The body.
    pub body: Block,
    /// Span of `const for`, where errors about the whole construct point.
    pub keyword: Span,
}

/// The iterable of a [`ConstFor`] (RFC-0016 §4.6 #1).
#[derive(Debug, Clone, PartialEq)]
pub enum ConstIter {
    /// `@fields(T)`: the fields of a struct.
    Fields(TypeExpr),
    /// `@tuple_fields(T)`: the members of a tuple.
    TupleFields(TypeExpr),
    /// `@variants(T)`: the variants of a tagged union.
    Variants(TypeExpr),
    /// `@variant_fields(v)`: the payload fields of the variant descriptor `v`.
    VariantFields(Ident),
    /// `@members(T)`: the members of a pure enum.
    Members(TypeExpr),
}

/// `const build T for f { ... }`, `const build v for f { ... }`, or `const
/// build v {}`, which is always a value (RFC-0016 §4.8).
#[derive(Debug, Clone, PartialEq)]
pub struct ConstBuild {
    /// What is built: a struct or tuple type, or, written as a plain name, a
    /// variant descriptor; sema tells the two apart (RFC-0016 §4.2 #2).
    pub target: TypeExpr,
    /// `for f { ... }`; `None` for `const build v {}`.
    pub fields: Option<BuildFields>,
    /// Span of `const build`, where errors about the whole construct point.
    pub keyword: Span,
}

/// The `for f { ... }` of a [`ConstBuild`]: the body is the value of every
/// field in turn.
#[derive(Debug, Clone, PartialEq)]
pub struct BuildFields {
    /// The field descriptor.
    pub var: Ident,
    /// The body, whose value is the field's.
    pub body: Block,
}

/// The `@` meta-primitives that are expressions (RFC-0016 §4.6 #3, §4.9).
#[derive(Debug, Clone, PartialEq)]
pub enum MetaExpr {
    /// `@field(target, f)`: the field `f` of `target`.
    Field {
        /// The struct, tuple, or payload handle read.
        target: Expr,
        /// The field descriptor.
        desc: Ident,
    },
    /// `@type_name(T)`: the name of a type, as a `str`.
    TypeName(TypeExpr),
    /// `@union_tag(x)`: the tag of a tagged union value, as an `int`.
    UnionTag(Expr),
    /// `@compile_error(msg)`: a compile error with the constant message.
    CompileError(Expr),
}
