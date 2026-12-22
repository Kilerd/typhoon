//! `const match T` compile-time type dispatch (RFC-0016 §4.4, §4.14 #8–#11).
//!
//! `const match x as v(payload)` dispatches to [`super::variant_match`].

use typhoon_ast as ast;

use super::variant_match::VariantMatchParts;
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
        let (subject, arms) = match &dispatch.kind {
            ast::ConstMatchKind::Type { subject, arms } => (subject, arms),
            ast::ConstMatchKind::Variant {
                subject,
                variant,
                payload,
                body,
            } => {
                let parts = VariantMatchParts {
                    dispatch,
                    subject,
                    variant,
                    payload,
                    body,
                };
                return self.check_const_variant_match(parts, ctx);
            }
        };
        self.check_const_type_match(dispatch, subject, arms, ctx)
    }

    fn check_const_type_match(
        &mut self,
        dispatch: &ast::ConstMatch,
        subject: &ast::TypeExpr,
        arms: &[ast::ConstMatchArm],
        ctx: Context,
    ) -> Checked {
        let subject_ty = self.resolve_type(subject);
        let resolved = self.resolve_type_patterns(dispatch.keyword, arms);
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
            let errors_before = checker.generics.errors;
            let mark = checker.generics.env.len();
            checker.generics.env.extend(bindings);
            let mut checked = checker.check_block_in(&arm.body, ctx);
            checker.generics.env.truncate(mark);
            if checked.outcome.flow().diverges() {
                checker.fn_state.assigned = entry_assigned;
                if matches!(ctx, Context::NoTarget) && checker.generics.errors > errors_before {
                    checked.outcome = Outcome::reported(dispatch.keyword);
                }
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
        let in_value = !matches!(ctx, Context::Discard(_));
        for arm in arms {
            let mut binders = Vec::new();
            collect_pat_binders(&arm.pattern, &mut binders);
            self.record_std_deferred_arm(arm.body.span);
            self.defer_block_with(&arm.body, &[], &binders, in_value);
        }
        self.assume_const_match_ran(dispatch);
        self.deferred_value_checked(ctx, dispatch.keyword)
    }
}

fn collect_pat_binders(pat: &ast::TypePattern, out: &mut Vec<String>) {
    match &pat.kind {
        ast::TypePatternKind::Binder(ident) => out.push(ident.name.clone()),
        ast::TypePatternKind::List(inner)
        | ast::TypePatternKind::Set(inner)
        | ast::TypePatternKind::Optional(inner) => collect_pat_binders(inner, out),
        ast::TypePatternKind::Dict(a, b) | ast::TypePatternKind::Result(a, b) => {
            collect_pat_binders(a, out);
            collect_pat_binders(b, out);
        }
        _ => {}
    }
}
