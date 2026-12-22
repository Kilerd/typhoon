//! Blocks and their value tails (RFC-0015 §4.5, §4.6).

use typhoon_diag::Span;

use super::{Expr, Stmt, StmtKind};

/// A brace-delimited block of statements, possibly ending in a tail
/// expression that is its value (RFC-0015 §4.5 #1).
#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    /// The statements of the block.
    pub stmts: Vec<Stmt>,
    /// The last expression of the block when no `;` follows it: the block's
    /// value.
    pub tail: Option<Box<Expr>>,
    /// Whether the block ends in an `if`, `match`, `const if` or `const
    /// match` statement without a `;` after it, which stays the last
    /// element of `stmts`; whether that statement is the block's value is
    /// for sema to say (RFC-0015 §4.6 #2, §4.7 #2; RFC-0016 §4.2 #2).
    pub open_end: bool,
    /// Span covering the block body.
    pub span: Span,
}

impl Block {
    /// A block of `stmts` without a tail.
    pub fn new(stmts: Vec<Stmt>, span: Span) -> Block {
        Block {
            stmts,
            tail: None,
            open_end: false,
            span,
        }
    }

    /// Whether the block has a value tail, decided from the syntax alone
    /// (RFC-0015 §4.6 #2): a tail expression, or an open end whose last `if`
    /// or `const if` has a branch, or whose last `match` or `const match` an
    /// arm, with a value tail.
    pub fn has_value_tail(&self) -> bool {
        if self.tail.is_some() {
            return true;
        }
        match self.stmts.last().filter(|_| self.open_end).map(|s| &s.kind) {
            Some(StmtKind::If {
                then, elifs, else_, ..
            }) => {
                then.has_value_tail()
                    || elifs.iter().any(|elif| elif.body.has_value_tail())
                    || else_.as_ref().is_some_and(Block::has_value_tail)
            }
            Some(StmtKind::Match { arms, .. }) => arms.iter().any(|arm| arm.body.has_value_tail()),
            Some(StmtKind::Reflect(stmt)) => stmt.has_value_tail(),
            _ => false,
        }
    }
}
