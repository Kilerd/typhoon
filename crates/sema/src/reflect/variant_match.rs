//! `const match x as v(payload) { ... }` tagged-union variant dispatch
//! (RFC-0016 §4.7, RFC-0018 §4.7 #2, §4.8 #20).
//!
//! Evaluates `x` once into a hidden local named `const.subj.<n>` (never
//! `match.tree.`), expands the body once per variant `0..N-1` with `v` and
//! `payload` bound, joins definite assignment and narrowing across all
//! non-diverging variant arms, and lowers to a single `hir::Stmt::Switch` on
//! `hir::ExprKind::EnumTag`.

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use super::ConstDescriptor;
use crate::bindings::Assigned;
use crate::block_values::{Branch, Checked, Construct, Context, Outcome, Sink, Tail};
use crate::check::{Checker, Flow};
use crate::hir;
use crate::narrow::{self, Narrowed};
use crate::types::{EnumId, EnumKind, Type, TypeId};

/// Checked `const match x as v(payload)` waiting for its enclosing [`Sink`]
/// so each variant arm can store its tail directly into the switch cases.
pub(crate) struct ConstSwitchTail {
    subj_local: hir::LocalId,
    subject: hir::Expr,
    arms: Vec<Checked>,
    pub(crate) span: Span,
}

/// Bundled AST parts of `const match x as v(payload) { ... }`.
pub(super) struct VariantMatchParts<'a> {
    pub(super) dispatch: &'a ast::ConstMatch,
    pub(super) subject: &'a ast::Expr,
    pub(super) variant: &'a ast::Ident,
    pub(super) payload: &'a ast::Ident,
    pub(super) body: &'a ast::Block,
}

/// Resolved subject snapshot ready for per-variant expansion.
struct VariantSubject {
    enum_id: EnumId,
    local: hir::LocalId,
    expr: hir::Expr,
}

/// Incremental join of `Flow`, `Assigned`, and `Narrowed` across variant arms.
struct VariantJoin {
    flow: Flow,
    assigned: Assigned,
    narrowed: Narrowed,
    count: usize,
}

impl VariantJoin {
    fn new() -> Self {
        Self {
            flow: Flow::Diverges,
            assigned: Assigned::default(),
            narrowed: Narrowed::new(),
            count: 0,
        }
    }

    fn add(&mut self, flow: Flow, mut assigned: Assigned, mut narrowed: Narrowed, visible: usize) {
        assigned.truncate(visible);
        narrowed.retain(|id, _| id.index() < visible);
        self.assigned = Assigned::join(self.flow, &self.assigned, flow, &assigned);
        let prev = std::mem::take(&mut self.narrowed);
        self.narrowed = narrow::join(self.flow, prev, flow, narrowed);
        if !flow.diverges() {
            self.flow = Flow::Falls;
        }
        self.count += 1;
    }
}

impl Checker<'_> {
    /// Checks `const match x as v(payload) { ... }` in `ctx`.
    pub(super) fn check_const_variant_match(
        &mut self,
        parts: VariantMatchParts<'_>,
        ctx: Context,
    ) -> Checked {
        let keyword = parts.dispatch.keyword;
        self.validate_variant_match_binders(parts.variant, parts.payload);
        let subj_expr = self.check_expr(parts.subject);
        if self.generics.validating && self.contains_opaque_param(subj_expr.ty) {
            self.record_std_deferred_arm(parts.body.span);
            self.defer_block_with(
                parts.body,
                &[parts.variant, parts.payload],
                &[],
                !matches!(ctx, Context::Discard(_)),
            );
            self.assume_const_match_ran(parts.dispatch);
            return self.deferred_value_checked(ctx, keyword);
        }
        let Some(enum_id) = self.validate_variant_match_subject(subj_expr.ty, parts.subject.span)
        else {
            self.assume_const_match_ran(parts.dispatch);
            let outcome = if matches!(ctx, Context::Discard(_)) {
                Outcome::Diverges
            } else {
                Outcome::reported(keyword)
            };
            return Checked::bare(outcome);
        };
        self.check_reflect_enum_visibility(enum_id, parts.subject.span);
        let local = self.declare_hidden("const.subj", subj_expr.ty, parts.subject.span);
        let subject = VariantSubject {
            enum_id,
            local,
            expr: subj_expr,
        };
        self.record_std_entered_arm(parts.body.span);
        let Some(checked) = self.in_const_depth(keyword, |checker| {
            checker.expand_variant_arms(parts, subject, ctx)
        }) else {
            return Checked::bare(Outcome::reported(keyword));
        };
        checked
    }

    fn validate_variant_match_binders(&mut self, variant: &ast::Ident, payload: &ast::Ident) {
        self.validate_descriptor_binder(variant);
        if variant.as_str() != "_" && variant.as_str() == payload.as_str() {
            let name = payload.as_str();
            self.error(
                Diagnostic::error(format!(
                    "compile-time descriptor `{name}` shadows an existing `{name}` in scope"
                ))
                .with_label(
                    payload.span,
                    "shadows the variant descriptor in the same header",
                )
                .with_secondary(variant.span, "previous descriptor bound here"),
            );
        } else {
            self.validate_descriptor_binder(payload);
        }
    }

    fn validate_variant_match_subject(&mut self, ty: TypeId, span: Span) -> Option<EnumId> {
        if ty == TypeId::ERROR {
            return None;
        }
        match self.types.get(ty) {
            Type::Enum(id) if self.types.enum_info(id).kind == EnumKind::Union => Some(id),
            Type::Enum(_) => {
                let found = self.types.name(ty);
                self.error(
                    Diagnostic::error(format!(
                        "`const match ... as v(payload)` requires a `union` value, found \
                         `enum` `{found}`"
                    ))
                    .with_label(
                        span,
                        format!("expected a `union`, found pure `enum` `{found}`"),
                    )
                    .with_help(
                        "use `match` on a pure `enum`, or iterate its members with `@members(...)`",
                    ),
                );
                None
            }
            _ => {
                let found = self.types.name(ty);
                self.error(
                    Diagnostic::error(format!(
                        "`const match ... as v(payload)` requires a `union` value, found `{found}`"
                    ))
                    .with_label(span, format!("expected a `union`, found `{found}`")),
                );
                None
            }
        }
    }

    fn expand_variant_arms(
        &mut self,
        parts: VariantMatchParts<'_>,
        subject: VariantSubject,
        ctx: Context,
    ) -> Checked {
        let keyword = parts.dispatch.keyword;
        let count = self.types.enum_info(subject.enum_id).variants.len();
        let entry_assigned = self.fn_state.assigned.clone();
        let entry_narrow = self.fn_state.narrowed.clone();
        let visible = self.fn_state.locals.len();
        let errors_before = self.generics.errors;
        let bind_v = parts.variant.as_str() != "_";
        let bind_p = parts.payload.as_str() != "_"
            && (!bind_v || parts.payload.as_str() != parts.variant.as_str());
        let mut arms = Vec::with_capacity(count);
        let mut branches = Vec::with_capacity(count);
        let mut join = VariantJoin::new();
        for idx in 0..count {
            if !self.charge_const_step(keyword) {
                self.fn_state.assigned = entry_assigned;
                self.fn_state.narrowed = entry_narrow;
                return Checked::bare(Outcome::reported(keyword));
            }
            self.fn_state.assigned = entry_assigned.clone();
            self.fn_state.narrowed = entry_narrow.clone();
            let mut checked =
                self.check_one_variant_arm(&parts, &subject, idx as u32, bind_v, bind_p, ctx);
            branches.push(Branch::of("`const match` arm", parts.body, &mut checked));
            let arm_assigned = std::mem::take(&mut self.fn_state.assigned);
            let arm_narrow = std::mem::take(&mut self.fn_state.narrowed);
            join.add(checked.outcome.flow(), arm_assigned, arm_narrow, visible);
            arms.push(checked);
        }
        if join.count == 0 {
            self.fn_state.assigned = entry_assigned;
            self.fn_state.narrowed = entry_narrow;
            return Checked::bare(Outcome::reported(keyword));
        }
        self.fn_state.assigned = join.assigned;
        self.fn_state.narrowed = join.narrowed;
        let ty = self.judge_branches(Construct::ConstMatch, ctx, branches);
        let tail = ConstSwitchTail {
            subj_local: subject.local,
            subject: subject.expr,
            arms,
            span: keyword,
        };
        self.build_variant_checked(tail, join.flow, ty, errors_before, ctx)
    }

    fn check_one_variant_arm(
        &mut self,
        parts: &VariantMatchParts<'_>,
        subject: &VariantSubject,
        variant_idx: u32,
        bind_v: bool,
        bind_p: bool,
        ctx: Context,
    ) -> Checked {
        if bind_v {
            self.fn_state.reflect.bindings.push(
                parts.variant.name.clone(),
                ConstDescriptor::EnumVariant {
                    enum_id: subject.enum_id,
                    variant_idx,
                },
                parts.variant.span,
            );
        }
        if bind_p {
            self.fn_state.reflect.bindings.push(
                parts.payload.name.clone(),
                ConstDescriptor::VariantPayload {
                    local: subject.local,
                    enum_id: subject.enum_id,
                    variant_idx,
                },
                parts.payload.span,
            );
        }
        let checked = self.check_block_in(parts.body, ctx);
        if bind_p {
            self.fn_state.reflect.bindings.pop();
        }
        if bind_v {
            self.fn_state.reflect.bindings.pop();
        }
        checked
    }

    fn build_variant_checked(
        &mut self,
        tail: ConstSwitchTail,
        flow: Flow,
        ty: TypeId,
        errors_before: usize,
        ctx: Context,
    ) -> Checked {
        let keyword = tail.span;
        match (flow, ctx) {
            (Flow::Falls, Context::Target { .. } | Context::NoTarget) => {
                Checked::bare(Outcome::Value(Tail::ConstSwitch(Box::new(tail)), ty))
            }
            _ => {
                let stmt = self.store_const_switch(tail, Sink::Discard);
                let outcome = match flow {
                    Flow::Diverges => {
                        if matches!(ctx, Context::NoTarget) && self.generics.errors > errors_before
                        {
                            Outcome::reported(keyword)
                        } else {
                            Outcome::Diverges
                        }
                    }
                    Flow::Falls => Outcome::Value(
                        Tail::Expr(hir::Expr {
                            kind: hir::ExprKind::Unit,
                            ty: TypeId::UNIT,
                            span: keyword,
                        }),
                        TypeId::UNIT,
                    ),
                };
                Checked {
                    block: hir::Block { stmts: vec![stmt] },
                    outcome,
                }
            }
        }
    }

    /// Lowers a checked `const match x as v(payload)` into `subj = x` followed
    /// by a single `Stmt::Switch` on `EnumTag(subj)` with variant `N - 1` in
    /// `default` (RFC-0016 §4.7 #2).
    pub(crate) fn store_const_switch(&mut self, tail: ConstSwitchTail, sink: Sink) -> hir::Stmt {
        let span = tail.span;
        let subj_ty = tail.subject.ty;
        let assign = hir::Stmt::Assign {
            local: tail.subj_local,
            value: tail.subject,
        };
        let mut blocks: Vec<hir::Block> = tail
            .arms
            .into_iter()
            .map(|arm| self.store(arm, sink))
            .collect();
        let default = blocks.pop().unwrap_or_default();
        let cases: Vec<(i64, hir::Block)> = blocks
            .into_iter()
            .enumerate()
            .map(|(i, b)| (i as i64, b))
            .collect();
        let scrutinee = hir::Expr {
            kind: hir::ExprKind::EnumTag(Box::new(hir::Expr {
                kind: hir::ExprKind::Local(tail.subj_local),
                ty: subj_ty,
                span,
            })),
            ty: TypeId::INT,
            span,
        };
        let switch = hir::Stmt::Switch {
            scrutinee,
            cases,
            default,
        };
        hir::Stmt::Group(hir::Block {
            stmts: vec![assign, switch],
        })
    }
}
