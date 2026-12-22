//! The typhoon abstract syntax tree.
//!
//! Pure data: every node derives `Debug + Clone + PartialEq` and carries a
//! [`Span`](typhoon_diag::Span). The tree covers the whole surface syntax of
//! DESIGN.md section 3, including constructs that are only scheduled for later
//! milestones (`T | None`, generics, f-strings, keyword arguments, defaults):
//! the parser accepts them today so that sema can reject them with a proper
//! diagnostic instead of a syntax error.
//!
//! [`dump`] renders a tree in a compact, deterministic form for snapshot tests.
//!
//! ```
//! use typhoon_ast::{Expr, ExprKind, dump_expr};
//! use typhoon_diag::{FileId, Span};
//!
//! let span = Span::new(FileId(0), 0, 2);
//! assert_eq!(dump_expr(&Expr::new(ExprKind::Int(42), span)), "Int 42 @0..2");
//! ```

#![warn(missing_docs)]

mod dump;
mod nodes;
mod ops;

pub use dump::{dump, dump_expr, dump_stmt, dump_type};
pub use nodes::{
    Arg, AssocCall, AssocValue, Block, BuildFields, CompClause, CompareTail, ConstBuild, ConstDecl,
    ConstFor, ConstIf, ConstIter, ConstMatch, ConstMatchArm, ConstMatchKind, ElifBranch, EnumDecl,
    EnumKind, Expr, ExprKind, ExternDecl, ExternFn, FStringPart, Field, FnDecl, GenericParam,
    Ident, ImplDecl, ImportDecl, ImportKind, Item, LetElem, LetPattern, LinkAttr, MatchArm,
    MetaExpr, Module, Param, ParsedModule, Path, Pattern, PatternKind, ReflectExpr, ReflectStmt,
    Stmt, StmtKind, StructDecl, TraitDecl, TraitMethod, TypeExpr, TypeExprKind, TypePattern,
    TypePatternKind, VariantDecl, VariantField, VariantPatArgs, VariantPayload,
};
pub use ops::{BinOp, BoolOp, CmpOp, UnaryOp, Variant};
