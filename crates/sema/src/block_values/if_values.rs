//! `if` expressions (RFC-0015 §4.6): the branches of an `if` that is a
//! value are blocks checked in the context of its position, with the
//! narrowing and definite-assignment rules of an `if` statement, and the
//! `if` has one result for all of them.

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use super::branches::{Branch, Construct, first_value};
use super::{Checked, Context, NoValue, Outcome, Sink, Tail};
use crate::bindings::Assigned;
use crate::check::Checker;
use crate::hir;
use crate::narrow;
use crate::types::TypeId;

/// The parts of an `if` chain, from a statement or an expression.
#[derive(Clone, Copy)]
pub(crate) struct IfParts<'a> {
    pub(crate) cond: &'a ast::Expr,
    pub(crate) then: &'a ast::Block,
    pub(crate) elifs: &'a [ast::ElifBranch],
    pub(crate) else_: Option<&'a ast::Block>,
    /// From `if` to the end of the last block.
    pub(crate) span: Span,
}

impl<'a> IfParts<'a> {
    /// The parts of `stmt` when it is an `if` statement.
    pub(crate) fn of(stmt: &'a ast::Stmt) -> Option<IfParts<'a>> {
        let ast::StmtKind::If {
            cond,
            then,
            elifs,
            else_,
        } = &stmt.kind
        else {
            return None;
        };
        Some(IfParts {
            cond,
            then,
            elifs,
            else_: else_.as_ref(),
            span: stmt.span,
        })
    }

    /// The parts of `expr` when it is an `if` expression.
    pub(crate) fn of_expr(expr: &'a ast::Expr) -> Option<IfParts<'a>> {
        let ast::ExprKind::If {
            cond,
            then,
            elifs,
            else_,
        } = &expr.kind
        else {
            return None;
        };
        Some(IfParts {
            cond,
            then,
            elifs,
            else_: else_.as_deref(),
            span: expr.span,
        })
    }

    /// The `else if` arms and the `else` after the first branch, as the
    /// `if` chain they form.
    fn rest(self) -> Option<IfParts<'a>> {
        let (head, elifs) = self.elifs.split_first()?;
        Some(IfParts {
            cond: &head.cond,
            then: &head.body,
            elifs,
            else_: self.else_,
            span: head.span.merge(self.span.shrink_to_end()),
        })
    }
}

impl Checker<'_> {
    /// Checks the `if` expression `parts`, whose branches are in `ctx`
    /// (RFC-0015 §4.6): its value has the target's type in a target
    /// context, and that of its first branch with a value in the no-target
    /// one. It diverges when every branch, a required `else` included, does.
    pub(crate) fn check_if_value(&mut self, parts: IfParts<'_>, ctx: Context) -> Checked {
        let mut branches = Vec::new();
        let (cond, then, else_) = self.check_if_chain(parts, ctx, "`if` branch", &mut branches);
        if parts.else_.is_none() {
            let first = first_value(&branches).map(|(ty, _)| ty);
            self.report_missing_else(parts.span, first, ctx);
        }
        let ty = self.judge_branches(Construct::If, ctx, branches);
        self.checked_if(cond, then, else_, parts.span, ty)
    }

    /// Checks the condition and the branches of an `if` chain as
    /// `check_if` does those of a statement: the condition narrows the
    /// first branch and its negation the rest of the chain, and the
    /// branches that fall through join afterwards (RFC-0015 §4.6 #5).
    fn check_if_chain(
        &mut self,
        parts: IfParts<'_>,
        ctx: Context,
        kind: &'static str,
        branches: &mut Vec<Branch>,
    ) -> (hir::Expr, Checked, Checked) {
        let narrow = self.narrowing_of(parts.cond);
        let cond = self.check_condition(parts.cond);
        let entry = self.fn_state.assigned.clone();
        let entry_narrow = self.fn_state.narrowed.clone();

        self.apply_narrowing(narrow, true);
        let then = self.check_branch(parts.then, ctx, kind, branches);
        let then_assigned = std::mem::replace(&mut self.fn_state.assigned, entry);
        let then_narrow = std::mem::replace(&mut self.fn_state.narrowed, entry_narrow.clone());
        self.apply_narrowing(narrow, false);

        // `else if` arms nest in the `else` branch, as for a statement.
        let else_ = match (parts.rest(), parts.else_) {
            (Some(rest), _) => {
                let (cond, then, else_) =
                    self.check_if_chain(rest, ctx, "`else if` branch", branches);
                self.checked_if(cond, then, else_, rest.span, TypeId::ERROR)
            }
            (None, Some(body)) => self.check_branch(body, ctx, "`else` branch", branches),
            (None, None) => Checked::bare(Outcome::NoValue(NoValue::Plain)),
        };
        let (then_flow, else_flow) = (then.outcome.flow(), else_.outcome.flow());
        self.fn_state.assigned = Assigned::join(
            then_flow,
            &then_assigned,
            else_flow,
            &self.fn_state.assigned,
        );
        let else_narrow = std::mem::replace(&mut self.fn_state.narrowed, entry_narrow);
        self.fn_state.narrowed = narrow::join(then_flow, then_narrow, else_flow, else_narrow);
        (cond, then, else_)
    }

    /// Checks one branch in `ctx` and records what it produces.
    fn check_branch(
        &mut self,
        block: &ast::Block,
        ctx: Context,
        kind: &'static str,
        branches: &mut Vec<Branch>,
    ) -> Checked {
        let mut checked = self.check_block_in(block, ctx);
        branches.push(Branch::of(kind, block, &mut checked));
        checked
    }

    /// `` an `if` used as a value must have an `else` branch `` (RFC-0015
    /// §4.10 #5); `ty` is the type the value must have, when known.
    fn report_missing_else(&mut self, span: Span, first: Option<TypeId>, ctx: Context) {
        let ty = match ctx {
            Context::Target { ty, .. } => Some(ty),
            Context::NoTarget => first,
            Context::Discard(_) => None,
        };
        let help = match ty.filter(|ty| *ty != TypeId::ERROR) {
            Some(ty) => format!(
                "add `else {{ ... }}` with a value of type `{}`",
                self.types.name(ty)
            ),
            None => "add `else { ... }` with a value".to_string(),
        };
        self.error(
            Diagnostic::error("an `if` used as a value must have an `else` branch")
                .with_label(span, "this `if` has no `else`")
                .with_help(help),
        );
    }

    /// The checked `if` whose branches are `then` and `else_`: a tail that
    /// stores the value of each branch, or, when both diverge, a statement
    /// that keeps them (RFC-0015 §4.6 #4, §4.11 #2). A missing `else` never
    /// diverges.
    fn checked_if(
        &mut self,
        cond: hir::Expr,
        then: Checked,
        else_: Checked,
        span: Span,
        ty: TypeId,
    ) -> Checked {
        let diverges =
            matches!(then.outcome, Outcome::Diverges) && matches!(else_.outcome, Outcome::Diverges);
        if !diverges {
            let tail = Tail::If {
                cond,
                then: Box::new(then),
                else_: Box::new(else_),
                span,
            };
            return Checked::bare(Outcome::Value(tail, ty));
        }
        let then = self.store(then, Sink::Discard);
        let else_ = self.store(else_, Sink::Discard);
        let stmt = hir::Stmt::If {
            cond,
            then,
            else_: Some(else_),
        };
        Checked {
            block: hir::Block { stmts: vec![stmt] },
            outcome: Outcome::Diverges,
        }
    }
}
