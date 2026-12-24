//! Block values (RFC-0015 §4.5, §4.11 #2): every block is checked in a
//! [`Context`] and has one [`Outcome`]. Its value, the tail, is checked where
//! the block is and stored afterwards by the [`Sink`] its position chooses:
//! dropped, returned, or assigned to a local. Every sink produces HIR
//! statements that exist already (`Stmt::Expr`, `Stmt::Return`,
//! `Stmt::Assign`, `Stmt::If`, and the decision trees of a `match`); no node
//! is added.

mod branches;
mod if_values;
mod reports;
mod stores;

use typhoon_ast as ast;
use typhoon_diag::Span;

use crate::check::{Checker, Flow};
use crate::hir;
use crate::matching::MatchTail;
use crate::must_use::Unused;
use crate::reflect::ConstSwitchTail;
use crate::types::TypeId;

pub(crate) use branches::{Branch, Branching, Construct};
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
    /// `if`, or the arms of a `match`, that initializes a `let` without an
    /// annotation.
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
    /// An arm of a `match` statement.
    MatchArm,
    /// An arm of a `const match` statement.
    ConstMatch,
    /// A branch of a `const if` statement.
    ConstIf,
    /// A `const for` body.
    ConstFor,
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
    pub(crate) unused: Option<Unused>,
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
    /// A `match` expression, whose arms store their own values; its
    /// decision tree is built once the store is known (§4.7 #4).
    Match(Box<MatchTail>),
    /// A `const match x as v(payload)` expression, whose per-variant arms
    /// store their own values into a single `Stmt::Switch` (RFC-0016 §4.7).
    ConstSwitch(Box<ConstSwitchTail>),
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
    pub(crate) fn reported(span: Span) -> Outcome {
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
    pub(crate) fn bare(outcome: Outcome) -> Checked {
        Checked {
            block: hir::Block::default(),
            outcome,
        }
    }
}

impl Tail {
    /// Where the value is written.
    fn span(&self) -> Span {
        match self {
            Tail::Expr(value) => value.span,
            Tail::If { span, .. } => *span,
            Tail::Match(tail) => tail.span,
            Tail::ConstSwitch(tail) => tail.span,
        }
    }
}

impl Checker<'_> {
    /// The statements of `checked` with its value stored by `sink`.
    pub(crate) fn store(&mut self, checked: Checked, sink: Sink) -> hir::Block {
        let mut block = checked.block;
        if let Outcome::Value(tail, _) = checked.outcome {
            self.store_tail(tail, sink, &mut block.stmts);
        }
        block
    }

    /// Appends the statements that store the value `tail` by `sink` to
    /// `out`.
    fn store_tail(&mut self, tail: Tail, sink: Sink, out: &mut Vec<hir::Stmt>) {
        match tail {
            Tail::Expr(value) => match sink {
                // The unit constant does nothing.
                Sink::Discard if matches!(value.kind, hir::ExprKind::Unit) => {}
                Sink::Discard => out.push(hir::Stmt::Expr(value)),
                Sink::Return => out.push(hir::Stmt::Return(Some(value))),
                Sink::Assign(local) => out.push(hir::Stmt::Assign { local, value }),
            },
            Tail::If {
                cond, then, else_, ..
            } => {
                let then = self.store(*then, sink);
                let else_ = self.store(*else_, sink);
                out.push(hir::Stmt::If {
                    cond,
                    then,
                    else_: Some(else_),
                });
            }
            Tail::Match(tail) => out.push(self.store_match(*tail, sink)),
            Tail::ConstSwitch(tail) => out.push(self.store_const_switch(*tail, sink)),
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
    /// The last `if` or `match` of an open-ended block, when it is the
    /// block's tail (RFC-0015 §4.6 #2, §4.7 #2).
    Open(Branching<'a>),
    /// The statement `e;` in a value context (§4.5 #6).
    Semi(&'a ast::Stmt, &'a ast::Expr),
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
        if let Some(parts) = Branching::of(stmt).filter(|_| block.has_value_tail()) {
            return Last::Open(parts);
        }
        match &stmt.kind {
            ast::StmtKind::Expr(expr) => Last::Semi(stmt, expr),
            _ => Last::Stmt,
        }
    }

    /// Whether the item is checked apart from the statements before it.
    fn is_apart(&self) -> bool {
        matches!(self, Last::Open(_) | Last::Semi(..))
    }
}

impl Checker<'_> {
    /// Checks a block whose value `by` drops, in a scope of its own
    /// (RFC-0003 §4.2).
    pub(crate) fn check_block(&mut self, block: &ast::Block, by: Discarded) -> (hir::Block, Flow) {
        let checked = self.check_block_in(block, Context::Discard(by));
        let flow = checked.outcome.flow();
        (self.store(checked, Sink::Discard), flow)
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
            Last::Open(parts) => {
                let checked = self.check_branching(parts, ctx);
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
        }
    }

    /// Checks the tail `expr` of a block in `ctx` (RFC-0015 §4.5).
    fn check_tail(&mut self, expr: &ast::Expr, ctx: Context) -> (Vec<hir::Stmt>, Outcome) {
        // §4.5 #2: a call of the built-in `panic` or of `std.process.exit`,
        // known by what its callee resolves to, diverges; so does
        // `@compile_error(...)` (RFC-0016 §4.9 #3).
        if let Some(msg) = self.compile_error_arg(expr) {
            self.check_compile_error(msg, expr.span);
            return (Vec::new(), Outcome::Diverges);
        }
        let diverging = if let Some(args) = self.builtin_panic_args(expr) {
            Some(self.check_panic(args, expr.span).0)
        } else {
            self.std_process_exit_args(expr)
                .map(|args| self.check_process_exit(args, expr.span).0)
        };
        if let Some(stmt) = diverging {
            return (stmt.into_iter().collect(), Outcome::Diverges);
        }
        if let Some(parts) = Branching::of_expr(expr) {
            let checked = self.check_branching(parts, ctx);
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
