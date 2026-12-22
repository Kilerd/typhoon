//! Tagged `union` and pure `enum` declarations (RFC-0008 §4.1, RFC-0018 §4.2).

use typhoon_diag::Span;

use super::{Expr, GenericParam, Ident, TypeExpr};

/// Whether an [`EnumDecl`] was declared with `union` or `enum` (RFC-0018).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnumKind {
    /// Tagged sum type declared with `union`.
    Union,
    /// Pure enumeration declared with `enum`.
    Pure,
}

impl EnumKind {
    /// `"union"` or `"enum"`, for user-facing diagnostics (RFC-0018 §4.3 #2).
    pub fn noun(self) -> &'static str {
        match self {
            EnumKind::Union => "union",
            EnumKind::Pure => "enum",
        }
    }

    /// `"a union"` or `"an enum"`, for user-facing diagnostics.
    pub fn article(self) -> &'static str {
        match self {
            EnumKind::Union => "a union",
            EnumKind::Pure => "an enum",
        }
    }

    /// `"variant"` or `"member"`, for user-facing diagnostics.
    pub fn item_noun(self) -> &'static str {
        match self {
            EnumKind::Union => "variant",
            EnumKind::Pure => "member",
        }
    }
}

/// A tagged `union` or pure `enum` declaration (RFC-0008, RFC-0018): a closed
/// set of variants or members. Its behavior lives in separate `impl` blocks, as
/// for a `struct`.
#[derive(Debug, Clone, PartialEq)]
pub struct EnumDecl {
    /// Whether this is a tagged `union` or a pure `enum`.
    pub kind: EnumKind,
    /// Whether it was declared `pub`, which exposes the type, every variant
    /// and every payload field (RFC-0008 §4.3 #2).
    pub is_pub: bool,
    /// The traits of the `@derive(...)` line above the declaration, in source
    /// order; empty when there is none.
    pub derives: Vec<Ident>,
    /// The type name.
    pub name: Ident,
    /// Generic parameters, empty for a non-generic declaration.
    pub generics: Vec<GenericParam>,
    /// Optional backing type (`: int` / `: str`) on a pure `enum` (RFC-0018 §4.2).
    pub backing: Option<TypeExpr>,
    /// Variants or members, in declaration order; their index is their tag.
    pub variants: Vec<VariantDecl>,
    /// Span from the `@derive` attribute (or `pub` / keyword when there is
    /// none) to the closing `}`.
    pub span: Span,
}

/// One variant of an [`EnumDecl`]: `Red`, `Lit(int)` or
/// `Bin(op: BinOp, lhs: Expr)`.
#[derive(Debug, Clone, PartialEq)]
pub struct VariantDecl {
    /// The variant name.
    pub name: Ident,
    /// What the variant carries.
    pub payload: VariantPayload,
    /// Optional explicit backing value (`= expr`) on a pure `enum` member (RFC-0018 §4.2).
    pub value: Option<Expr>,
    /// Span from the name to the closing `)` of its payload, if any.
    pub span: Span,
}

/// The payload of a [`VariantDecl`].
#[derive(Debug, Clone, PartialEq)]
pub enum VariantPayload {
    /// No payload: `Red`.
    Unit,
    /// Positional fields: `Lit(int)`, `Pair(int, str)`.
    Tuple(Vec<TypeExpr>),
    /// Named fields: `Bin(op: BinOp, lhs: Expr)`.
    Named(Vec<VariantField>),
}

/// One named field of a variant, `op: BinOp`.
#[derive(Debug, Clone, PartialEq)]
pub struct VariantField {
    /// The field name.
    pub name: Ident,
    /// The declared type; fields are always annotated.
    pub ty: TypeExpr,
    /// Span from the name to the end of the type.
    pub span: Span,
}
