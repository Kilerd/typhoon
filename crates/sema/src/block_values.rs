//! Block values (RFC-0015 §4.5, §4.11 #2): every block is checked in a
//! [`Context`] and has one [`Outcome`]. Its value, the tail, is checked where
//! the block is and stored afterwards by the [`Sink`] its position chooses:
//! dropped, returned, or assigned to a local. Every sink produces HIR
//! statements that exist already (`Stmt::Expr`, `Stmt::Return`,
//! `Stmt::Assign`, `Stmt::If`); no node is added.

mod if_values;
mod reports;
mod stores;

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use crate::check::{Checker, Flow};
use crate::hir;
use crate::types::TypeId;

pub(crate) use if_values::IfParts;

/// Where the value of a block goes (RFC-0015 §4.5 #3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Context {
    /// The value is dropped, which `by` names in a diagnostic.
    Discard(Discarded),
    /// The value must be assignable to `ty`, and is coerced to it.
    /// `returns` when it is the function's result, whose mismatch is
    /// reported as that of `return`.
    Target { ty: TypeId, returns: bool },
    /// The first branch with a value fixes the type: the branches of an
    /// `if` that initializes a `let` without an annotation.
    NoTarget,
}

/// What drops the value of a block in discard context (RFC-0015 §4.10 #4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Discarded {
    /// The body of a function that returns `None`, or a branch of a
    /// `return if` in one.
    Return,
    /// A branch of an `if` statement.
    If,
    /// A `while` body.
    While,
    /// A `for` body.
    For,
    /// A `match` arm, which cannot produce a value yet (§4.7 #1).
    MatchArm,
}

/// A checked block whose value has not been stored yet.
pub(crate) struct Checked {
    /// The statements, without the store of the value.
    pub(crate) block: hir::Block,
    /// What the block produces.
    pub(crate) outcome: Outcome,
}

/// The result of a block (RFC-0015 §4.5 #2).
pub(crate) enum Outcome {
    /// It reaches its tail: a value of the type, which in a target context
    /// is the target, after coercion.
    Value(Tail, TypeId),
    /// Every path leaves it through `return`, `break`, `continue`, or a
    /// diverging call.
    Diverges,
    /// It can reach its end without a value.
    NoValue(NoValue),
}

/// What a block without a value ends in, which decides how it is reported.
pub(crate) enum NoValue {
    /// Nothing that explains it.
    Plain,
    /// The statement `e;`, which could have been the value (§4.5 #6).
    Semi(Box<SemiStmt>),
    /// A `match` whose arms end in values, already reported as unused
    /// (§4.7 #1).
    MatchArms,
}

/// The last statement `e;` of a block in a value context.
pub(crate) struct SemiStmt {
    /// The type of `e`.
    pub(crate) ty: TypeId,
    /// Whether `e` is the literal `None`.
    pub(crate) none_literal: bool,
    /// The statement, without its `;`.
    pub(crate) stmt: Span,
    /// The `;`.
    pub(crate) semi: Span,
    /// The `value is not used` or `` unused `Result` value `` of the
    /// statement, held back until the block's result tells whether the
    /// "remove this `;`" fix replaces it (§4.9 #4).
    pub(crate) unused: Option<Diagnostic>,
}

/// A value that ends a block, not stored yet.
pub(crate) enum Tail {
    /// The value of an expression.
    Expr(hir::Expr),
    /// An `if` expression, whose branches store their own values.
    If {
        cond: hir::Expr,
        then: Box<Checked>,
        else_: Box<Checked>,
        span: Span,
    },
}

/// Where the value of a block is stored (RFC-0015 §4.11 #2).
#[derive(Debug, Clone, Copy)]
pub(crate) enum Sink {
    /// Evaluated and dropped, as `e;` is.
    Discard,
    /// Returned from the function.
    Return,
    /// Assigned to the local.
    Assign(hir::LocalId),
}

impl Outcome {
    /// Whether control can leave the block at its end.
    pub(crate) fn flow(&self) -> Flow {
        match self {
            Outcome::Diverges => Flow::Diverges,
            Outcome::Value(..) | Outcome::NoValue(_) => Flow::Falls,
        }
    }

    /// A value that a diagnostic already explains.
    fn reported(span: Span) -> Outcome {
        let error = hir::Expr {
            kind: hir::ExprKind::Unit,
            ty: TypeId::ERROR,
            span,
        };
        Outcome::Value(Tail::Expr(error), TypeId::ERROR)
    }
}

impl Checked {
    /// A block with no statements, whose result is `outcome`.
    fn bare(outcome: Outcome) -> Checked {
        Checked {
            block: hir::Block::default(),
            outcome,
        }
    }

    /// The statements of the block with its value stored by `sink`.
    pub(crate) fn store(self, sink: Sink) -> hir::Block {
        let mut block = self.block;
        if let Outcome::Value(tail, _) = self.outcome {
            tail.store(sink, &mut block.stmts);
        }
        block
    }
}

impl Tail {
    /// Where the value is written.
    fn span(&self) -> Span {
        match self {
            Tail::Expr(value) => value.span,
            Tail::If { span, .. } => *span,
        }
    }

    /// Appends the statements that store the value by `sink` to `out`.
    fn store(self, sink: Sink, out: &mut Vec<hir::Stmt>) {
        match self {
            Tail::Expr(value) => match sink {
                // The unit constant does nothing.
                Sink::Discard if matches!(value.kind, hir::ExprKind::Unit) => {}
                Sink::Discard => out.push(hir::Stmt::Expr(value)),
                Sink::Return => out.push(hir::Stmt::Return(Some(value))),
                Sink::Assign(local) => out.push(hir::Stmt::Assign { local, value }),
            },
            Tail::If {
                cond, then, else_, ..
            } => out.push(hir::Stmt::If {
                cond,
                then: then.store(sink),
                else_: Some(else_.store(sink)),
            }),
        }
    }
}

/// The statements of `block` as one statement, `None` when there are none.
pub(crate) fn into_stmt(mut block: hir::Block) -> Option<hir::Stmt> {
    match block.stmts.len() {
        0 => None,
        1 => block.stmts.pop(),
        _ => Some(hir::Stmt::Group(block)),
    }
}

/// The last item of a block, which decides the block's result.
enum Last<'a> {
    /// A statement like the others, or none: the block has no tail.
    Stmt,
    /// The tail expression.
    Tail(&'a ast::Expr),
    /// The last `if` of an open-ended block, when it is the block's tail
    /// (RFC-0015 §4.6 #2).
    OpenIf(IfParts<'a>),
    /// The statement `e;` in a value context (§4.5 #6).
    Semi(&'a ast::Stmt, &'a ast::Expr),
    /// A `match` statement whose arms end in values, in a value context:
    /// step 1 drops them (§4.7 #1).
    ValueMatch(&'a ast::Stmt),
}

impl<'a> Last<'a> {
    /// What ends `block`, checked in `ctx`.
    fn of(block: &'a ast::Block, ctx: Context) -> Last<'a> {
        if let Some(tail) = &block.tail {
            return Last::Tail(tail);
        }
        if matches!(ctx, Context::Discard(_)) {
            return Last::Stmt;
        }
        let Some(stmt) = block.stmts.last() else {
            return Last::Stmt;
        };
        if let Some(parts) = IfParts::of(stmt).filter(|_| block.has_value_tail()) {
            return Last::OpenIf(parts);
        }
        match &stmt.kind {
            ast::StmtKind::Expr(expr) => Last::Semi(stmt, expr),
            ast::StmtKind::Match { arms, .. }
                if stmt.semi.is_none() && arms.iter().any(|arm| arm.body.has_value_tail()) =>
            {
                Last::ValueMatch(stmt)
            }
            _ => Last::Stmt,
        }
    }

    /// Whether the item is checked apart from the statements before it.
    fn is_apart(&self) -> bool {
        matches!(self, Last::OpenIf(_) | Last::Semi(..) | Last::ValueMatch(_))
    }
}

impl Checker<'_> {
    /// Checks a block whose value `by` drops, in a scope of its own
    /// (RFC-0003 §4.2).
    pub(crate) fn check_block(&mut self, block: &ast::Block, by: Discarded) -> (hir::Block, Flow) {
        let checked = self.check_block_in(block, Context::Discard(by));
        let flow = checked.outcome.flow();
        (checked.store(Sink::Discard), flow)
    }

    /// Checks a block in `ctx`, in a scope of its own (RFC-0003 §4.2).
    pub(crate) fn check_block_in(&mut self, block: &ast::Block, ctx: Context) -> Checked {
        self.in_scope(|checker| checker.check_block_items(block, ctx))
    }

    /// The statements of a block, then its last item, in order (RFC-0015
    /// §4.5 #2). After statements that cannot fall through, the last item
    /// is still checked, but neither decides the result nor is lowered.
    fn check_block_items(&mut self, block: &ast::Block, ctx: Context) -> Checked {
        let last = Last::of(block, ctx);
        let count = block.stmts.len() - usize::from(last.is_apart());
        let mut out = hir::Block::default();
        let mut flow = Flow::Falls;
        for stmt in &block.stmts[..count] {
            let (lowered, stmt_flow) = self.check_stmt(stmt);
            // Statements after a `return` are dead but still type-checked.
            if let Some(lowered) = lowered
                && flow == Flow::Falls
            {
                out.stmts.push(lowered);
            }
            if stmt_flow.diverges() {
                flow = Flow::Diverges;
            }
        }
        let (stmts, outcome) = self.check_last(last, ctx);
        if flow.diverges() {
            if let Outcome::NoValue(NoValue::Semi(semi)) = outcome {
                self.report_unused(*semi);
            }
            return Checked {
                block: out,
                outcome: Outcome::Diverges,
            };
        }
        out.stmts.extend(stmts);
        Checked {
            block: out,
            outcome,
        }
    }

    /// Checks the last item of a block in `ctx`: the statements it lowers
    /// to, and the block's result when the statements before it fall
    /// through.
    fn check_last(&mut self, last: Last<'_>, ctx: Context) -> (Vec<hir::Stmt>, Outcome) {
        match last {
            Last::Stmt => (Vec::new(), Outcome::NoValue(NoValue::Plain)),
            Last::Tail(expr) => self.check_tail(expr, ctx),
            Last::OpenIf(parts) => {
                let checked = self.check_if_value(parts, ctx);
                (checked.block.stmts, checked.outcome)
            }
            Last::Semi(stmt, expr) => {
                let checked = self.check_expr_stmt_parts(expr);
                let stmts = checked.stmt.into_iter().collect();
                if checked.flow.diverges() {
                    return (stmts, Outcome::Diverges);
                }
                let semi = SemiStmt {
                    ty: checked.ty,
                    none_literal: matches!(expr.kind, ast::ExprKind::None),
                    stmt: stmt.span,
                    semi: stmt.semi.unwrap_or(stmt.span.shrink_to_end()),
                    unused: checked.unused,
                };
                (stmts, Outcome::NoValue(NoValue::Semi(Box::new(semi))))
            }
            Last::ValueMatch(stmt) => {
                let before = self.fn_state.unused_tails;
                let (lowered, flow) = self.check_stmt(stmt);
                let stmts = lowered.into_iter().collect();
                let outcome = if flow.diverges() {
                    Outcome::Diverges
                } else if self.fn_state.unused_tails > before {
                    Outcome::NoValue(NoValue::MatchArms)
                } else {
                    Outcome::NoValue(NoValue::Plain)
                };
                (stmts, outcome)
            }
        }
    }

    /// Checks the tail `expr` of a block in `ctx` (RFC-0015 §4.5).
    fn check_tail(&mut self, expr: &ast::Expr, ctx: Context) -> (Vec<hir::Stmt>, Outcome) {
        // §4.5 #2: a call of the built-in `panic` or of `std.process.exit`,
        // known by what its callee resolves to, diverges.
        let diverging = if let Some(args) = self.builtin_panic_args(expr) {
            Some(self.check_panic(args, expr.span).0)
        } else {
            self.std_process_exit_args(expr)
                .map(|args| self.check_process_exit(args, expr.span).0)
        };
        if let Some(stmt) = diverging {
            return (stmt.into_iter().collect(), Outcome::Diverges);
        }
        if let Some(parts) = IfParts::of_expr(expr) {
            let checked = self.check_if_value(parts, ctx);
            return (checked.block.stmts, checked.outcome);
        }
        let outcome = match ctx {
            Context::Discard(by) => {
                let value = self.check_expr(expr);
                self.check_discarded_tail(expr, &value, by);
                let ty = value.ty;
                Outcome::Value(Tail::Expr(value), ty)
            }
            Context::Target { ty, returns } => self.check_target_tail(expr, ty, returns),
            Context::NoTarget => {
                let value = self.check_expr(expr);
                let ty = value.ty;
                Outcome::Value(Tail::Expr(value), ty)
            }
        };
        (Vec::new(), outcome)
    }

    /// The tail `expr` of a block whose value must be a `target`: a
    /// `None`-typed tail is only the literal `None` where `target` is
    /// `T | None` (RFC-0015 §4.5 #5).
    fn check_target_tail(&mut self, expr: &ast::Expr, target: TypeId, returns: bool) -> Outcome {
        let value = self.check_expr_hint(expr, Some(target));
        let none_result = value.ty == TypeId::UNIT
            && self.types.as_optional(target).is_some()
            && !matches!(expr.kind, ast::ExprKind::None);
        if none_result {
            self.report_none_tail(expr, target);
            return Outcome::reported(value.span);
        }
        let span = value.span;
        let value = if returns {
            self.returned_value(expr, value, target)
        } else if self.assignable(target, value.ty) {
            Some(self.coerce(value, target))
        } else {
            self.mismatch(span, target, value.ty);
            None
        };
        match value {
            Some(value) => Outcome::Value(Tail::Expr(value), target),
            None => Outcome::reported(span),
        }
    }

    /// Whether `semi` could be the value of a block whose value must be a
    /// `target` (RFC-0015 §4.5 #6).
    fn could_be(&self, semi: &SemiStmt, target: TypeId) -> bool {
        let none_result = semi.ty == TypeId::UNIT
            && self.types.as_optional(target).is_some()
            && !semi.none_literal;
        semi.ty != TypeId::ERROR
            && target != TypeId::ERROR
            && self.assignable(target, semi.ty)
            && !none_result
    }
}
