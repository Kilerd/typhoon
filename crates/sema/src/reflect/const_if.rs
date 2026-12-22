//! `const if` / `else const if` compile-time conditional (RFC-0016 §4.5,
//! §4.14 #12).

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use crate::block_values::{
    Branch, Checked, Construct, Context, Discarded, NoValue, Outcome, Sink, into_stmt,
};
use crate::check::{Checker, ConstValue, Flow};
use crate::hir;
use crate::types::TypeId;

impl Checker<'_> {
    /// Checks `const if` in statement position.
    pub(super) fn check_const_if_stmt(
        &mut self,
        chain: &ast::ConstIf,
    ) -> (Option<hir::Stmt>, Flow) {
        let checked =
            self.check_const_if_value(chain, chain.keyword, Context::Discard(Discarded::ConstIf));
        let flow = checked.outcome.flow();
        (into_stmt(self.store(checked, Sink::Discard)), flow)
    }

    /// Checks `const if` in `ctx`.
    pub(super) fn check_const_if_value(
        &mut self,
        chain: &ast::ConstIf,
        span: Span,
        ctx: Context,
    ) -> Checked {
        if !matches!(ctx, Context::Discard(_)) && chain.else_.is_none() {
            self.report_const_if_missing_else(span, ctx);
        }
        let mut branches: Vec<(&ast::Expr, &ast::Block, &'static str)> =
            Vec::with_capacity(1 + chain.elifs.len());
        branches.push((&chain.cond, &chain.then, "`const if` branch"));
        for elif in &chain.elifs {
            branches.push((&elif.cond, &elif.body, "`else const if` branch"));
        }
        for (idx, (cond, body, kind)) in branches.iter().enumerate() {
            if self.generics.validating && self.const_expr_has_opaque(cond) {
                return self.defer_const_if(&branches[idx..], chain.else_.as_ref(), chain, ctx);
            }
            let Some(val) = self.eval_const(cond) else {
                return Checked::bare(Outcome::reported(chain.keyword));
            };
            match val {
                ConstValue::Bool(true) => {
                    return self.check_taken_const_if_branch(chain.keyword, body, kind, ctx);
                }
                ConstValue::Bool(false) => {}
                other => {
                    self.mismatch(cond.span, TypeId::BOOL, other.ty());
                    return Checked::bare(Outcome::reported(chain.keyword));
                }
            }
        }
        match &chain.else_ {
            Some(else_block) => {
                self.check_taken_const_if_branch(chain.keyword, else_block, "`else` branch", ctx)
            }
            None => {
                if !self.charge_const_step(chain.keyword) {
                    return Checked::bare(Outcome::reported(chain.keyword));
                }
                if matches!(ctx, Context::Discard(_)) {
                    Checked::bare(Outcome::NoValue(NoValue::Plain))
                } else {
                    Checked::bare(Outcome::reported(chain.keyword))
                }
            }
        }
    }

    fn check_taken_const_if_branch(
        &mut self,
        keyword: Span,
        body: &ast::Block,
        kind: &'static str,
        ctx: Context,
    ) -> Checked {
        if !self.charge_const_step(keyword) {
            return Checked::bare(Outcome::reported(keyword));
        }
        self.record_std_entered_arm(body.span);
        let Some(checked) = self.in_const_depth(keyword, |checker| {
            let entry_assigned = checker.fn_state.assigned.clone();
            let errors_before = checker.generics.errors;
            let mut checked = checker.check_block_in(body, ctx);
            if checked.outcome.flow().diverges() {
                checker.fn_state.assigned = entry_assigned;
                if matches!(ctx, Context::NoTarget) && checker.generics.errors > errors_before {
                    checked.outcome = Outcome::reported(keyword);
                }
            }
            if matches!(checked.outcome, Outcome::NoValue(_)) && !matches!(ctx, Context::Discard(_))
            {
                let branch = Branch::of(kind, body, &mut checked);
                let _ = checker.judge_branches(Construct::ConstIf, ctx, vec![branch]);
            }
            checked
        }) else {
            return Checked::bare(Outcome::reported(keyword));
        };
        checked
    }

    fn defer_const_if(
        &mut self,
        remaining: &[(&ast::Expr, &ast::Block, &'static str)],
        else_: Option<&ast::Block>,
        chain: &ast::ConstIf,
        ctx: Context,
    ) -> Checked {
        let in_value = !matches!(ctx, Context::Discard(_));
        for (_, body, _) in remaining {
            self.record_std_deferred_arm(body.span);
            self.defer_block_with(body, None, &[], in_value);
        }
        if let Some(else_block) = else_ {
            self.record_std_deferred_arm(else_block.span);
            self.defer_block_with(else_block, None, &[], in_value);
        }
        self.assume_const_if_ran(chain);
        self.deferred_value_checked(ctx, chain.keyword)
    }

    fn report_const_if_missing_else(&mut self, span: Span, ctx: Context) {
        let help = match ctx {
            Context::Target { ty, .. } if ty != TypeId::ERROR => format!(
                "add `else {{ ... }}` with a value of type `{}`",
                self.types.name(ty)
            ),
            _ => "add `else { ... }` with a value".to_string(),
        };
        self.error(
            Diagnostic::error("a `const if` used as a value must have an `else` branch")
                .with_label(span, "this `const if` has no `else`")
                .with_help(help),
        );
    }
}
