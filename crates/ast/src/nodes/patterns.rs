//! `match` arms and patterns (RFC-0008 §4.1, §4.4).

use typhoon_diag::Span;

use super::{Block, Ident, Path};
use crate::ops::Variant;

/// One `pattern => { ... }` arm of a `match` statement.
#[derive(Debug, Clone, PartialEq)]
pub struct MatchArm {
    /// The pattern; `p1 | p2` at the top is a [`PatternKind::Or`].
    pub pattern: Pattern,
    /// The body, run when the pattern is the first one to match.
    pub body: Block,
    /// Span from the pattern to the closing `}` of the body.
    pub span: Span,
}

/// A pattern: a [`PatternKind`] plus its span.
#[derive(Debug, Clone, PartialEq)]
pub struct Pattern {
    /// What kind of pattern this is.
    pub kind: PatternKind,
    /// Span of the pattern.
    pub span: Span,
}

impl Pattern {
    /// Creates a pattern node.
    pub fn new(kind: PatternKind, span: Span) -> Pattern {
        Pattern { kind, span }
    }
}

/// The kinds of pattern (RFC-0008 §4.1 #2, §4.4 #2).
#[derive(Debug, Clone, PartialEq)]
pub enum PatternKind {
    /// `_`, which matches anything and binds nothing.
    Wildcard,
    /// `x` or `mut x`, which matches anything and binds it.
    Binding {
        /// The bound name.
        name: Ident,
        /// Whether it was written `mut x`.
        mutable: bool,
    },
    /// An `int` literal, possibly negative: `0`, `-1`.
    Int(i64),
    /// `True` or `False`.
    Bool(bool),
    /// A plain string literal, escapes decoded.
    Str(String),
    /// `None`, the absent state of a `T | None`.
    None,
    /// `Ok(p)` or `Err(p)`.
    Result {
        /// Which constructor.
        variant: Variant,
        /// The pattern for its payload.
        inner: Box<Pattern>,
    },
    /// `(p1, p2)` or the 1-tuple `(p1,)`; `(p)` is only grouping.
    Tuple(Vec<Pattern>),
    /// `Enum.Variant`, `Enum.Variant(...)`, `Self.Variant(...)` or
    /// `mod.Enum.Variant(...)`.
    Variant {
        /// Everything before the variant name: `Enum`, `Self` or
        /// `mod.Enum`.
        type_path: Path,
        /// The variant name.
        variant: Ident,
        /// The parenthesized sub-patterns, if any.
        args: VariantPatArgs,
    },
    /// `p1 | p2 | ...`, at the top of an arm or nested.
    Or(Vec<Pattern>),
    /// A placeholder produced by parser error recovery. A diagnostic has
    /// already been reported; later phases never see it.
    Error,
}

/// The sub-patterns of a [`PatternKind::Variant`].
#[derive(Debug, Clone, PartialEq)]
pub enum VariantPatArgs {
    /// No parentheses: `Color.Red`.
    Unit,
    /// Positional sub-patterns: `Expr.Int(n)`; `Color.Red()` is an empty
    /// list.
    Tuple(Vec<Pattern>),
    /// Named sub-patterns, `Expr.Bin(op=o, lhs=l, ..)`; `Expr.Bin(..)` has
    /// no fields and `rest` set.
    Named {
        /// `name=pattern` pairs, in source order.
        fields: Vec<(Ident, Pattern)>,
        /// Whether the list ends in `..`, which ignores the other fields.
        rest: bool,
    },
}
