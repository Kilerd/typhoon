//! `const build` safe compile-time construction for `struct`, `tuple`, tagged
//! `union` variants, and pure `enum` members (RFC-0016 §4.8, §4.14 #16–#17,
//! RFC-0018 §4.7 #3, §4.8 #22).
//!
//! Fields are evaluated strictly in declaration order `0..N-1` into hidden
//! locals named `const.field.<n>` (never `match.tree.`), and the constructor
//! (`New` / `TupleNew` / `EnumCtor`) runs only after every field succeeds,
//! guaranteeing zero uninitialized memory under early `?` / `return` / `panic`
//! exits.

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use super::ConstDescriptor;
use crate::block_values::{Branch, Checked, Construct, Context, Outcome, Sink, Tail};
use crate::check::{Checker, Flow};
use crate::hir;
use crate::types::{EnumId, Nominal, StructId, Type, TypeId, VariantShape};

/// Concrete target of `const build T for f { ... }` or `const build v for f`.
enum BuildTarget {
    Struct(StructId),
    Tuple,
    EnumVariant { enum_id: EnumId, variant_idx: u32 },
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
            return self.check_unit_const_build(expr, build, ctx);
        };
        let (target, target_ty, fields) = match self.resolve_build_target(build, fields_ast) {
            ResolvedBuild::Ready { target, ty, fields } => (target, ty, fields),
            ResolvedBuild::Deferred => {
                self.record_std_deferred_arm(fields_ast.body.span);
                self.defer_block_with(&fields_ast.body, &[&fields_ast.var], &[], true);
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

    /// Checks and lowers `const build v {}` (unit union variant) or
    /// `const build m {}` (pure enum member).
    fn check_unit_const_build(
        &mut self,
        expr: &ast::Expr,
        build: &ast::ConstBuild,
        ctx: Context,
    ) -> Checked {
        let Some(ident) = bare_target_ident(&build.target) else {
            return Checked::bare(Outcome::reported(build.keyword));
        };
        let Some((desc, _)) = self.fn_state.reflect.bindings.get(ident.as_str()) else {
            self.report_invalid_unit_build(ident.as_str(), build.target.span);
            return Checked::bare(Outcome::reported(build.keyword));
        };
        match desc {
            ConstDescriptor::EnumVariant {
                enum_id,
                variant_idx,
            } => self.check_unit_variant_build(expr, build, ident, enum_id, variant_idx, ctx),
            ConstDescriptor::EnumMember {
                enum_id,
                member_idx,
            } => {
                self.check_reflect_enum_visibility(enum_id, build.target.span);
                self.finish_unit_enum_ctor(expr, build.keyword, enum_id, member_idx, ctx)
            }
            _ => {
                self.report_invalid_unit_build(ident.as_str(), build.target.span);
                Checked::bare(Outcome::reported(build.keyword))
            }
        }
    }

    fn check_unit_variant_build(
        &mut self,
        expr: &ast::Expr,
        build: &ast::ConstBuild,
        ident: &ast::Ident,
        enum_id: EnumId,
        variant_idx: u32,
        ctx: Context,
    ) -> Checked {
        self.check_reflect_enum_visibility(enum_id, build.target.span);
        let info = self.types.enum_info(enum_id);
        let variant = &info.variants[variant_idx as usize];
        if !matches!(variant.shape, VariantShape::Unit) {
            let enum_name = info.name.clone();
            let var_name = variant.name.clone();
            let d = ident.as_str();
            self.error(
                Diagnostic::error(format!(
                    "variant `{enum_name}.{var_name}` carries payload fields; use \
                     `const build {d} for f {{ ... }}`"
                ))
                .with_label(build.target.span, "this variant has payload fields")
                .with_help(format!(
                    "use `const build {d} for f {{ ... }}` to supply payload fields"
                )),
            );
            return Checked::bare(Outcome::reported(build.keyword));
        }
        self.finish_unit_enum_ctor(expr, build.keyword, enum_id, variant_idx, ctx)
    }

    fn report_invalid_unit_build(&mut self, name: &str, span: Span) {
        self.error(
            Diagnostic::error(
                "`const build` with `{}` requires a unit union variant or pure enum member \
                 descriptor",
            )
            .with_label(
                span,
                format!("`{name}` is not a unit variant or pure enum member descriptor"),
            )
            .with_help(
                "use `const build v {}` with a descriptor from `@variants(T)` or \
                 `const build m {}` with `@members(T)`",
            ),
        );
    }

    fn finish_unit_enum_ctor(
        &mut self,
        expr: &ast::Expr,
        keyword: Span,
        enum_id: EnumId,
        variant_idx: u32,
        ctx: Context,
    ) -> Checked {
        if !self.charge_const_step(keyword) {
            return Checked::bare(Outcome::reported(keyword));
        }
        let ty = self.types.enum_ty(enum_id);
        let ctor = hir::Expr {
            kind: hir::ExprKind::EnumCtor {
                enum_id,
                variant_idx,
                args: Vec::new(),
                eval_order: Vec::new(),
            },
            ty,
            span: expr.span,
        };
        Checked::bare(self.adapt_build_outcome(expr, ctor, ctx))
    }

    fn resolve_build_target(
        &mut self,
        build: &ast::ConstBuild,
        fields_ast: &ast::BuildFields,
    ) -> ResolvedBuild {
        self.validate_descriptor_binder(&fields_ast.var);
        if let Some(ident) = bare_target_ident(&build.target)
            && let Some((desc, _)) = self.fn_state.reflect.bindings.get(ident.as_str())
        {
            return self.resolve_descriptor_build_target(ident, desc, build.target.span);
        }
        let ty = self.resolve_type(&build.target);
        if self.generics.validating && self.contains_opaque_param(ty) {
            return ResolvedBuild::Deferred;
        }
        if ty == TypeId::ERROR {
            return ResolvedBuild::Error;
        }
        self.resolve_type_build_target(ty, build.target.span)
    }

    fn resolve_type_build_target(&mut self, ty: TypeId, span: Span) -> ResolvedBuild {
        match self.types.get(ty) {
            Type::Struct(sid) if !self.is_opaque(sid) => {
                self.check_reflect_struct_visibility(sid, span);
                self.complete_instance(Nominal::Struct(sid));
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
                        span,
                        format!("cannot construct `{found}` with `const build`"),
                    ),
                );
                ResolvedBuild::Error
            }
        }
    }

    fn resolve_descriptor_build_target(
        &mut self,
        ident: &ast::Ident,
        desc: ConstDescriptor,
        span: Span,
    ) -> ResolvedBuild {
        match desc {
            ConstDescriptor::EnumVariant {
                enum_id,
                variant_idx,
            } => self.resolve_variant_build_target(ident, enum_id, variant_idx, span),
            ConstDescriptor::EnumMember {
                enum_id,
                member_idx,
            } => {
                let info = self.types.enum_info(enum_id);
                let enum_name = info.name.clone();
                let mem_name = info.variants[member_idx as usize].name.clone();
                let d = ident.as_str();
                self.error(
                    Diagnostic::error(format!(
                        "pure `enum` member `{enum_name}.{mem_name}` has no payload fields; use \
                         `const build {d} {{}}`"
                    ))
                    .with_label(span, "pure enum members have no payload fields")
                    .with_help(format!("use `const build {d} {{}}`")),
                );
                ResolvedBuild::Error
            }
            _ => {
                self.error(
                    Diagnostic::error(format!(
                        "`const build` requires a `struct`, `tuple`, union variant, or enum \
                         member descriptor, found `{}`",
                        ident.as_str()
                    ))
                    .with_label(
                        span,
                        format!("cannot construct `{}` with `const build`", ident.as_str()),
                    ),
                );
                ResolvedBuild::Error
            }
        }
    }

    fn resolve_variant_build_target(
        &mut self,
        ident: &ast::Ident,
        enum_id: EnumId,
        variant_idx: u32,
        span: Span,
    ) -> ResolvedBuild {
        self.check_reflect_enum_visibility(enum_id, span);
        self.complete_instance(Nominal::Enum(enum_id));
        let info = self.types.enum_info(enum_id);
        let variant = &info.variants[variant_idx as usize];
        if matches!(variant.shape, VariantShape::Unit) {
            let enum_name = info.name.clone();
            let var_name = variant.name.clone();
            let d = ident.as_str();
            self.error(
                Diagnostic::error(format!(
                    "variant `{enum_name}.{var_name}` has no payload fields; use \
                     `const build {d} {{}}`"
                ))
                .with_label(span, "this variant has no payload fields")
                .with_help(format!("use `const build {d} {{}}` for a unit variant")),
            );
            return ResolvedBuild::Error;
        }
        let field_tys = variant.shape.field_types();
        let ty = self.types.enum_ty(enum_id);
        let fields = field_tys
            .into_iter()
            .enumerate()
            .map(|(i, field_ty)| {
                (
                    ConstDescriptor::VariantField {
                        enum_id,
                        variant_idx,
                        field_idx: i as u32,
                    },
                    field_ty,
                )
            })
            .collect();
        ResolvedBuild::Ready {
            target: BuildTarget::EnumVariant {
                enum_id,
                variant_idx,
            },
            ty,
            fields,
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

fn bare_target_ident(target: &ast::TypeExpr) -> Option<&ast::Ident> {
    match &target.kind {
        ast::TypeExprKind::Named { name, args } if args.is_empty() => name.as_ident(),
        _ => None,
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
        BuildTarget::EnumVariant {
            enum_id,
            variant_idx,
        } => {
            let eval_order = (0..args.len() as u32).collect();
            hir::ExprKind::EnumCtor {
                enum_id,
                variant_idx,
                args,
                eval_order,
            }
        }
    };
    hir::Expr { kind, ty, span }
}
