//! `if` expressions (RFC-0015 §4.6): the branches of an `if` that is a
//! value are blocks checked in the context of its position, with the
//! narrowing and definite-assignment rules of an `if` statement, and the
//! `if` has one result for all of them.

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use super::{Checked, Context, NoValue, Outcome, SemiStmt, Sink, Tail};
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

/// One branch of an `if` expression, as its diagnostics see it.
struct Branch {
    /// `` `if` ``, `` `else if` `` or `` `else` ``.
    kind: &'static str,
    /// The `}` that ends it.
    close: Span,
    result: BranchResult,
}

/// What a branch produces.
enum BranchResult {
    /// A value of the type, written at the span.
    Value(TypeId, Span),
    Diverges,
    NoValue(NoValue),
}

impl Checker<'_> {
    /// Checks the `if` expression `parts`, whose branches are in `ctx`
    /// (RFC-0015 §4.6): its value has the target's type in a target
    /// context, and that of its first branch with a value in the no-target
    /// one. It diverges when every branch, a required `else` included, does.
    pub(crate) fn check_if_value(&mut self, parts: IfParts<'_>, ctx: Context) -> Checked {
        let mut branches = Vec::new();
        let (cond, then, else_) = self.check_if_chain(parts, ctx, "`if`", &mut branches);
        let ty = self.judge_branches(parts, ctx, branches);
        checked_if(cond, then, else_, parts.span, ty)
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
                let (cond, then, else_) = self.check_if_chain(rest, ctx, "`else if`", branches);
                checked_if(cond, then, else_, rest.span, TypeId::ERROR)
            }
            (None, Some(body)) => self.check_branch(body, ctx, "`else`", branches),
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
        let result = match &mut checked.outcome {
            Outcome::Value(tail, ty) => BranchResult::Value(*ty, tail.span()),
            Outcome::Diverges => BranchResult::Diverges,
            Outcome::NoValue(missing) => {
                BranchResult::NoValue(std::mem::replace(missing, NoValue::Plain))
            }
        };
        let end = block.span.end;
        let close = Span::new(
            block.span.file,
            end.saturating_sub(1).max(block.span.start),
            end,
        );
        branches.push(Branch {
            kind,
            close,
            result,
        });
        checked
    }

    /// Reports what is wrong with the branches of `parts` together, and
    /// returns the type of the `if`: a missing `else` (§4.10 #5), branch
    /// types that differ without a target (#6), and branches without a
    /// value (#7).
    fn judge_branches(
        &mut self,
        parts: IfParts<'_>,
        ctx: Context,
        branches: Vec<Branch>,
    ) -> TypeId {
        let first = branches.iter().find_map(|branch| match branch.result {
            BranchResult::Value(ty, span) => Some((ty, span)),
            _ => None,
        });
        let values: Vec<TypeId> = branches
            .iter()
            .filter_map(|branch| match branch.result {
                BranchResult::Value(ty, _) => Some(ty),
                _ => None,
            })
            .collect();
        let no_value = branches
            .iter()
            .any(|branch| matches!(branch.result, BranchResult::NoValue(_)));
        let ty = match (ctx, first) {
            (Context::Target { ty, .. }, _) => ty,
            (Context::Discard(_), _) => TypeId::UNIT,
            // #7 already says that a variable cannot hold `None`.
            (Context::NoTarget, Some((TypeId::UNIT, _))) if no_value => TypeId::ERROR,
            (Context::NoTarget, Some((first, _))) if values.iter().all(|ty| *ty == first) => first,
            (Context::NoTarget, _) => TypeId::ERROR,
        };
        if parts.else_.is_none() {
            self.report_missing_else(parts.span, first.map(|(ty, _)| ty), ctx);
        }
        for branch in branches {
            match branch.result {
                BranchResult::Value(found, span) => {
                    if let (Context::NoTarget, Some((first_ty, first_span))) = (ctx, first)
                        && span != first_span
                    {
                        self.report_branch_types(first_ty, first_span, found, span);
                    }
                }
                BranchResult::NoValue(missing) => {
                    self.report_branch_without_value(
                        branch.kind,
                        branch.close,
                        missing,
                        ctx,
                        &values,
                    );
                }
                BranchResult::Diverges => {}
            }
        }
        ty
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

    /// `` `if` and `else` have incompatible types `` (RFC-0015 §4.10 #6),
    /// without an expected type.
    fn report_branch_types(&mut self, first: TypeId, first_span: Span, found: TypeId, span: Span) {
        if first == found || first == TypeId::ERROR || found == TypeId::ERROR {
            return;
        }
        let (want, got) = (self.types.name(first), self.types.name(found));
        let mut diag = Diagnostic::error("`if` and `else` have incompatible types")
            .with_label(span, format!("expected `{want}`, found `{got}`"))
            .with_secondary(first_span, format!("this branch is `{want}`"));
        let value = match (first, found) {
            (TypeId::UNIT, value) | (value, TypeId::UNIT) => Some(self.types.name(value)),
            _ => None,
        };
        if let Some(value) = value {
            diag = diag.with_help(format!(
                "annotate the type, e.g. `let x: {value} | None = if ...`"
            ));
        }
        self.error(diag);
    }

    /// `` this `else` branch has no value `` (RFC-0015 §4.10 #7). In a
    /// target context the branch could end in a value of the target; in
    /// the no-target one, in a value of the type every other branch with a
    /// value has (`values`).
    fn report_branch_without_value(
        &mut self,
        kind: &str,
        close: Span,
        missing: NoValue,
        ctx: Context,
        values: &[TypeId],
    ) {
        let semi = match missing {
            NoValue::MatchArms => return,
            NoValue::Semi(semi) => Some(*semi),
            NoValue::Plain => None,
        };
        let target = match ctx {
            Context::Discard(_) => {
                if let Some(semi) = semi {
                    self.report_unused(semi);
                }
                return;
            }
            // The target is unknown after an error.
            Context::Target {
                ty: TypeId::ERROR, ..
            } => {
                if let Some(semi) = semi {
                    self.report_unused(semi);
                }
                return;
            }
            Context::Target { ty, .. } => Some(ty),
            Context::NoTarget => None,
        };
        let diag = Diagnostic::error(format!("this {kind} branch has no value"))
            .with_label(close, "the branch can reach its end without a value");
        match semi {
            Some(semi) if self.fits_branch(&semi, target, values) => {
                let diag = diag.with_secondary(semi.semi, "help: remove this `;`");
                self.report_replacing(diag, &semi);
                return;
            }
            Some(semi) => self.report_unused(semi),
            None => {}
        }
        let help = match (target, values.first()) {
            (Some(target), _) if self.types.as_optional(target).is_some() => {
                "end the branch with `None`".to_string()
            }
            (Some(ty), _) | (None, Some(&ty)) if ty != TypeId::UNIT && ty != TypeId::ERROR => {
                format!(
                    "end the branch with an expression of type `{}`",
                    self.types.name(ty)
                )
            }
            _ => "give the branches a value of one type that a variable can hold, or use an \
                  `if` statement"
                .to_string(),
        };
        self.error(diag.with_help(help));
    }

    /// Whether `semi` could be the value of a branch (RFC-0015 §4.5 #6):
    /// with a `target`, it could be assigned to it; without one, a variable
    /// can hold its type, and every branch with a value has exactly that
    /// type (`values`).
    fn fits_branch(&self, semi: &SemiStmt, target: Option<TypeId>, values: &[TypeId]) -> bool {
        match target {
            Some(target) => self.could_be(semi, target),
            None => {
                semi.ty != TypeId::UNIT
                    && semi.ty != TypeId::ERROR
                    && values.iter().all(|ty| *ty == semi.ty)
            }
        }
    }

    /// An `if` expression where no value position takes it, which only
    /// error recovery reaches: its branches are still checked, and it
    /// stands for an error.
    pub(crate) fn check_misplaced_if(&mut self, expr: &ast::Expr) -> hir::Expr {
        if let Some(parts) = IfParts::of_expr(expr) {
            let unknown = Context::Target {
                ty: TypeId::ERROR,
                returns: false,
            };
            self.check_if_value(parts, unknown);
        }
        self.error_expr(expr.span)
    }

    /// `` cannot infer the type of this `if`: every branch exits ``
    /// (RFC-0015 §4.10 #8), for an `if` that initializes a `let` without a
    /// type.
    pub(crate) fn report_uninferred_if(&mut self, span: Span) {
        self.error(
            Diagnostic::error("cannot infer the type of this `if`: every branch exits")
                .with_label(span, "no branch of this `if` produces a value")
                .with_help("use an `if` statement, or annotate the type"),
        );
    }
}

/// The checked `if` whose branches are `then` and `else_`: a tail that
/// stores the value of each branch, or, when both diverge, a statement that
/// keeps them (RFC-0015 §4.6 #4, §4.11 #2). A missing `else` never
/// diverges.
fn checked_if(cond: hir::Expr, then: Checked, else_: Checked, span: Span, ty: TypeId) -> Checked {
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
    let stmt = hir::Stmt::If {
        cond,
        then: then.store(Sink::Discard),
        else_: Some(else_.store(Sink::Discard)),
    };
    Checked {
        block: hir::Block { stmts: vec![stmt] },
        outcome: Outcome::Diverges,
    }
}
