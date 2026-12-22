//! `const build` safe compile-time construction for `struct` and `tuple`
//! (RFC-0016 §4.8, §4.14 #17).
//!
//! Fields are evaluated strictly in declaration order `0..N-1` into hidden
//! locals named `const.field.<n>` (never `match.tree.`), and the constructor
//! (`New` / `TupleNew`) runs only after every field succeeds, guaranteeing
//! zero uninitialized memory under early `?` / `return` / `panic` exits.

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use super::ConstDescriptor;
use crate::block_values::{Branch, Checked, Construct, Context, Outcome, Sink, Tail};
use crate::check::{Checker, Flow};
use crate::hir;
use crate::types::{StructId, Type, TypeId};

/// Concrete target of `const build T for f { ... }`.
enum BuildTarget {
    Struct(StructId),
    Tuple,
}

/// Resolution outcome for a `const build` target.
enum ResolvedBuild {
    Ready {
        target: BuildTarget,
        ty: TypeId,
        fields: Vec<(ConstDescriptor, TypeId)>,
    },
    Deferred,
    Error,
}

impl Checker<'_> {
    /// Checks and lowers `const build T for f { ... }` in `ctx`.
    pub(super) fn check_const_build(
        &mut self,
        expr: &ast::Expr,
        build: &ast::ConstBuild,
        ctx: Context,
    ) -> Checked {
        self.fn_state.reflect.last_build_ty = None;
        let span = expr.span;
        let Some(fields_ast) = &build.fields else {
            // `const build v {}` was already reported by Qualify.
            return Checked::bare(Outcome::reported(build.keyword));
        };
        let (target, target_ty, fields) = match self.resolve_build_target(build, fields_ast) {
            ResolvedBuild::Ready { target, ty, fields } => (target, ty, fields),
            ResolvedBuild::Deferred => {
                self.record_std_deferred_arm(fields_ast.body.span);
                self.defer_block_with(&fields_ast.body, Some(&fields_ast.var), &[], true);
                self.assume_const_build_ran(build);
                return self.deferred_value_checked(ctx, build.keyword);
            }
            ResolvedBuild::Error => {
                self.assume_const_build_ran(build);
                return Checked::bare(Outcome::reported(build.keyword));
            }
        };
        if fields.is_empty() {
            let ctor = build_ctor_expr(target, target_ty, Vec::new(), span);
            let outcome = self.adapt_build_outcome(expr, ctor, ctx);
            return Checked::bare(outcome);
        }
        self.record_std_entered_arm(fields_ast.body.span);
        let bind_name = fields_ast.var.as_str() != "_";
        let Some(built) = self.in_const_depth(build.keyword, |checker| {
            checker.eval_build_fields(build, fields_ast, fields, bind_name, span)
        }) else {
            return Checked::bare(Outcome::reported(build.keyword));
        };
        let Some((stmts, args, flow)) = built else {
            return Checked::bare(Outcome::reported(build.keyword));
        };
        if flow.diverges() {
            self.fn_state.reflect.last_build_ty = Some(target_ty);
            return Checked {
                block: hir::Block { stmts },
                outcome: Outcome::Diverges,
            };
        }
        let ctor = build_ctor_expr(target, target_ty, args, span);
        let outcome = self.adapt_build_outcome(expr, ctor, ctx);
        Checked {
            block: hir::Block { stmts },
            outcome,
        }
    }

    fn eval_build_fields(
        &mut self,
        build: &ast::ConstBuild,
        fields_ast: &ast::BuildFields,
        fields: Vec<(ConstDescriptor, TypeId)>,
        bind_name: bool,
        span: Span,
    ) -> Option<(Vec<hir::Stmt>, Vec<hir::Expr>, Flow)> {
        let mut stmts = Vec::new();
        let mut args = Vec::with_capacity(fields.len());
        let mut flow = Flow::Falls;
        for (desc, field_ty) in fields {
            if !self.charge_const_step(build.keyword) {
                return None;
            }
            let tmp = self.declare_hidden("const.field", field_ty, fields_ast.body.span);
            if bind_name {
                self.fn_state.reflect.bindings.push(
                    fields_ast.var.name.clone(),
                    desc,
                    fields_ast.var.span,
                );
            }
            let field_ctx = Context::Target {
                ty: field_ty,
                returns: false,
            };
            let entry_assigned = self.fn_state.assigned.clone();
            let mut checked = self.check_block_in(&fields_ast.body, field_ctx);
            if bind_name {
                self.fn_state.reflect.bindings.pop();
            }
            if checked.outcome.flow().diverges() {
                self.fn_state.assigned = entry_assigned;
            }
            if matches!(checked.outcome, Outcome::NoValue(_)) {
                let branch = Branch::of("`const build` body", &fields_ast.body, &mut checked);
                let _ = self.judge_branches(Construct::ConstBuild, field_ctx, vec![branch]);
            }
            let field_flow = checked.outcome.flow();
            if flow == Flow::Falls {
                let sink = if field_flow.diverges() {
                    Sink::Discard
                } else {
                    Sink::Assign(tmp)
                };
                stmts.extend(self.store(checked, sink).stmts);
            }
            if field_flow.diverges() {
                flow = Flow::Diverges;
            }
            args.push(hir::Expr {
                kind: hir::ExprKind::Local(tmp),
                ty: field_ty,
                span,
            });
        }
        Some((stmts, args, flow))
    }

    fn resolve_build_target(
        &mut self,
        build: &ast::ConstBuild,
        fields_ast: &ast::BuildFields,
    ) -> ResolvedBuild {
        self.validate_descriptor_binder(&fields_ast.var);
        let ty = self.resolve_type(&build.target);
        if self.generics.validating && self.contains_opaque_param(ty) {
            return ResolvedBuild::Deferred;
        }
        if ty == TypeId::ERROR {
            return ResolvedBuild::Error;
        }
        match self.types.get(ty) {
            Type::Struct(sid) if !self.is_opaque(sid) => {
                self.check_reflect_struct_visibility(sid, build.target.span);
                let fields = self
                    .types
                    .class(sid)
                    .fields
                    .iter()
                    .enumerate()
                    .map(|(i, f)| {
                        (
                            ConstDescriptor::StructField {
                                struct_id: sid,
                                field_idx: i as u32,
                            },
                            f.ty,
                        )
                    })
                    .collect();
                ResolvedBuild::Ready {
                    target: BuildTarget::Struct(sid),
                    ty,
                    fields,
                }
            }
            Type::Tuple(tid) => {
                let fields = self
                    .types
                    .tuple_members(tid)
                    .iter()
                    .enumerate()
                    .map(|(i, &m)| {
                        (
                            ConstDescriptor::TupleMember {
                                tuple_id: tid,
                                member_idx: i as u32,
                            },
                            m,
                        )
                    })
                    .collect();
                ResolvedBuild::Ready {
                    target: BuildTarget::Tuple,
                    ty,
                    fields,
                }
            }
            _ => {
                let found = self.types.name(ty);
                self.error(
                    Diagnostic::error(format!(
                        "`const build` requires a `struct`, `tuple`, union variant, or enum \
                         member descriptor, found `{found}`"
                    ))
                    .with_label(
                        build.target.span,
                        format!("cannot construct `{found}` with `const build`"),
                    ),
                );
                ResolvedBuild::Error
            }
        }
    }

    fn adapt_build_outcome(&mut self, expr: &ast::Expr, ctor: hir::Expr, ctx: Context) -> Outcome {
        match ctx {
            Context::Discard(by) => {
                self.check_discarded_tail(expr, &ctor, by);
                let ty = ctor.ty;
                Outcome::Value(Tail::Expr(ctor), ty)
            }
            Context::NoTarget => {
                let ty = ctor.ty;
                Outcome::Value(Tail::Expr(ctor), ty)
            }
            Context::Target { ty, .. } => {
                if self.assignable(ty, ctor.ty) {
                    let coerced = self.coerce(ctor, ty);
                    Outcome::Value(Tail::Expr(coerced), ty)
                } else {
                    let span = ctor.span;
                    self.mismatch(span, ty, ctor.ty);
                    Outcome::reported(span)
                }
            }
        }
    }
}

fn build_ctor_expr(target: BuildTarget, ty: TypeId, args: Vec<hir::Expr>, span: Span) -> hir::Expr {
    let kind = match target {
        BuildTarget::Struct(class) => {
            let eval_order = (0..args.len() as u32).collect();
            hir::ExprKind::New {
                class,
                fields: args,
                eval_order,
            }
        }
        BuildTarget::Tuple => hir::ExprKind::TupleNew(args),
    };
    hir::Expr { kind, ty, span }
}
