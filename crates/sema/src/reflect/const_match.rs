//! `const match T` compile-time type dispatch (RFC-0016 §4.4, §4.14 #8–#11).
//!
//! `const match x as v(payload)` is enum reflection (PR 3) and was already
//! reported by `Qualify`; here it is treated as diverging recovery.

use typhoon_ast as ast;

use crate::block_values::{
    Branch, Checked, Construct, Context, Discarded, Outcome, Sink, into_stmt,
};
use crate::check::{Checker, Flow};
use crate::hir;
use crate::types::TypeId;

impl Checker<'_> {
    /// Checks `const match` in statement position.
    pub(super) fn check_const_match_stmt(
        &mut self,
        dispatch: &ast::ConstMatch,
    ) -> (Option<hir::Stmt>, Flow) {
        let checked =
            self.check_const_match_value(dispatch, Context::Discard(Discarded::ConstMatch));
        let flow = checked.outcome.flow();
        (into_stmt(self.store(checked, Sink::Discard)), flow)
    }

    /// Checks `const match` in `ctx` (statement discard, targeted value, or
    /// no-target value).
    pub(super) fn check_const_match_value(
        &mut self,
        dispatch: &ast::ConstMatch,
        ctx: Context,
    ) -> Checked {
        let ast::ConstMatchKind::Type { subject, arms } = &dispatch.kind else {
            // Enum variant dispatch was already reported by Qualify.
            self.assume_reflection_stmt_ran(&ast::ReflectStmt::ConstMatch(dispatch.clone()));
            return Checked::bare(Outcome::Diverges);
        };
        let subject_ty = self.resolve_type(subject);
        let resolved = self.resolve_type_patterns(arms);
        if self.generics.validating && self.contains_opaque_param(subject_ty) {
            return self.defer_const_match(dispatch, arms, ctx);
        }
        if subject_ty == TypeId::ERROR {
            return Checked::bare(Outcome::reported(dispatch.keyword));
        }
        if !self.charge_const_step(dispatch.keyword) {
            return Checked::bare(Outcome::reported(dispatch.keyword));
        }
        let matched = resolved.iter().enumerate().find_map(|(idx, pat)| {
            self.match_type_pat(pat, subject_ty)
                .map(|binds| (idx, binds))
        });
        let Some((idx, bindings)) = matched else {
            let name = self.types.name(subject_ty);
            self.error(
                typhoon_diag::Diagnostic::error(format!(
                    "`const match` on type `{name}` has no matching arm"
                ))
                .with_label(subject.span, format!("no arm matches `{name}`"))
                .with_help(format!(
                    "add an arm for `{name}` or a wildcard `_ => {{ ... }}` arm"
                )),
            );
            return Checked::bare(Outcome::reported(dispatch.keyword));
        };
        let arm = &arms[idx];
        self.record_std_entered_arm(arm.body.span);
        let Some(checked) = self.in_const_depth(dispatch.keyword, |checker| {
            let entry_assigned = checker.fn_state.assigned.clone();
            let mark = checker.generics.env.len();
            checker.generics.env.extend(bindings);
            let mut checked = checker.check_block_in(&arm.body, ctx);
            checker.generics.env.truncate(mark);
            if checked.outcome.flow().diverges() {
                checker.fn_state.assigned = entry_assigned;
            }
            if matches!(checked.outcome, Outcome::NoValue(_)) && !matches!(ctx, Context::Discard(_))
            {
                let branch = Branch::of("`const match` arm", &arm.body, &mut checked);
                let _ = checker.judge_branches(Construct::ConstMatch, ctx, vec![branch]);
            }
            checked
        }) else {
            return Checked::bare(Outcome::reported(dispatch.keyword));
        };
        checked
    }

    fn defer_const_match(
        &mut self,
        dispatch: &ast::ConstMatch,
        arms: &[ast::ConstMatchArm],
        ctx: Context,
    ) -> Checked {
        for arm in arms {
            self.record_std_deferred_arm(arm.body.span);
            self.defer_block(&arm.body);
        }
        self.assume_reflection_stmt_ran(&ast::ReflectStmt::ConstMatch(dispatch.clone()));
        self.deferred_value_checked(ctx, dispatch.keyword)
    }
}
