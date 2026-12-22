//! `const for` bounded structural unrolling over `@fields(T)`,
//! `@tuple_fields(T)`, `@variants(T)`, `@variant_fields(v)`, and `@members(T)`
//! (RFC-0016 §4.6 #1–#2, RFC-0018 §4.7).

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use super::ConstDescriptor;
use crate::block_values::Discarded;
use crate::check::{Checker, Flow};
use crate::hir;
use crate::types::{EnumKind, Type, TypeId, VariantShape};

/// Outcome of resolving a `const for` iterable.
enum ResolvedIter {
    /// Concrete list of descriptors to unroll.
    Descriptors(Vec<ConstDescriptor>),
    /// Deferred at definition time because the inspected type is opaque.
    Deferred,
    /// Already reported error.
    Error,
}

impl Checker<'_> {
    /// Checks and unrolls `const for` over `@fields`, `@tuple_fields`,
    /// `@variants`, `@variant_fields`, or `@members`.
    pub(super) fn check_const_for_stmt(
        &mut self,
        unrolled: &ast::ConstFor,
    ) -> (Option<hir::Stmt>, Flow) {
        let descriptors = match self.resolve_const_iter(unrolled) {
            ResolvedIter::Descriptors(list) => list,
            ResolvedIter::Deferred => {
                self.record_std_deferred_arm(unrolled.body.span);
                self.defer_block_with(&unrolled.body, &[&unrolled.var], &[], false);
                self.assume_const_for_ran(unrolled);
                return (None, Flow::Diverges);
            }
            ResolvedIter::Error => {
                self.assume_const_for_ran(unrolled);
                return (None, Flow::Diverges);
            }
        };
        if descriptors.is_empty() {
            return (Some(hir::Stmt::Group(hir::Block::default())), Flow::Falls);
        }
        self.record_std_entered_arm(unrolled.body.span);
        let bind_name = unrolled.var.as_str() != "_";
        let Some((stmts, flow)) = self.in_const_depth(unrolled.keyword, |checker| {
            checker.fn_state.reflect.const_for_depth += 1;
            let mut stmts = Vec::new();
            let mut flow = Flow::Falls;
            for desc in descriptors {
                if !checker.charge_const_step(unrolled.keyword) {
                    break;
                }
                if bind_name {
                    checker.fn_state.reflect.bindings.push(
                        unrolled.var.name.clone(),
                        desc,
                        unrolled.var.span,
                    );
                }
                let entry_assigned = checker.fn_state.assigned.clone();
                let (block, iter_flow) = checker.check_block(&unrolled.body, Discarded::ConstFor);
                if iter_flow.diverges() {
                    checker.fn_state.assigned = entry_assigned;
                }
                if bind_name {
                    checker.fn_state.reflect.bindings.pop();
                }
                if flow == Flow::Falls {
                    stmts.extend(block.stmts);
                }
                if iter_flow.diverges() {
                    flow = Flow::Diverges;
                }
            }
            checker.fn_state.reflect.const_for_depth -= 1;
            (stmts, flow)
        }) else {
            return (None, Flow::Falls);
        };
        (Some(hir::Stmt::Group(hir::Block { stmts })), flow)
    }

    fn resolve_const_iter(&mut self, unrolled: &ast::ConstFor) -> ResolvedIter {
        match &unrolled.iter {
            ast::ConstIter::Fields(ty_expr) => {
                self.resolve_fields_iter(&unrolled.var, ty_expr, unrolled.iter_span)
            }
            ast::ConstIter::TupleFields(ty_expr) => {
                self.resolve_tuple_fields_iter(&unrolled.var, ty_expr)
            }
            ast::ConstIter::Variants(ty_expr) => {
                self.resolve_variants_iter(&unrolled.var, ty_expr, unrolled.iter_span)
            }
            ast::ConstIter::VariantFields(var_ident) => {
                self.resolve_variant_fields_iter(&unrolled.var, var_ident)
            }
            ast::ConstIter::Members(ty_expr) => {
                self.resolve_members_iter(&unrolled.var, ty_expr, unrolled.iter_span)
            }
        }
    }

    fn resolve_fields_iter(
        &mut self,
        binder: &ast::Ident,
        ty_expr: &ast::TypeExpr,
        iter_span: Span,
    ) -> ResolvedIter {
        self.validate_descriptor_binder(binder);
        let ty = self.resolve_type(ty_expr);
        if self.generics.validating && self.contains_opaque_param(ty) {
            return ResolvedIter::Deferred;
        }
        if ty == TypeId::ERROR {
            return ResolvedIter::Error;
        }
        let Type::Struct(sid) = self.types.get(ty) else {
            let found = self.types.name(ty);
            self.error(
                Diagnostic::error(format!(
                    "`@fields(...)` requires a `struct` type, found `{found}`"
                ))
                .with_label(
                    ty_expr.span,
                    format!("expected a `struct`, found `{found}`"),
                ),
            );
            return ResolvedIter::Error;
        };
        if self.is_opaque(sid) {
            if self.generics.validating {
                return ResolvedIter::Deferred;
            }
            self.error(
                Diagnostic::error("`@fields(...)` requires a concrete `struct` type")
                    .with_label(ty_expr.span, "type parameter is not concrete"),
            );
            return ResolvedIter::Error;
        }
        self.check_reflect_struct_visibility(sid, iter_span);
        let count = self.types.class(sid).fields.len();
        let list = (0..count as u32)
            .map(|field_idx| ConstDescriptor::StructField {
                struct_id: sid,
                field_idx,
            })
            .collect();
        ResolvedIter::Descriptors(list)
    }

    fn resolve_tuple_fields_iter(
        &mut self,
        binder: &ast::Ident,
        ty_expr: &ast::TypeExpr,
    ) -> ResolvedIter {
        self.validate_descriptor_binder(binder);
        let ty = self.resolve_type(ty_expr);
        if self.generics.validating && self.contains_opaque_param(ty) {
            return ResolvedIter::Deferred;
        }
        if ty == TypeId::ERROR {
            return ResolvedIter::Error;
        }
        let Type::Tuple(tid) = self.types.get(ty) else {
            let found = self.types.name(ty);
            self.error(
                Diagnostic::error(format!(
                    "`@tuple_fields(...)` requires a `tuple` type, found `{found}`"
                ))
                .with_label(ty_expr.span, format!("expected a `tuple`, found `{found}`")),
            );
            return ResolvedIter::Error;
        };
        let count = self.types.tuple_members(tid).len();
        let list = (0..count as u32)
            .map(|member_idx| ConstDescriptor::TupleMember {
                tuple_id: tid,
                member_idx,
            })
            .collect();
        ResolvedIter::Descriptors(list)
    }

    fn resolve_variants_iter(
        &mut self,
        binder: &ast::Ident,
        ty_expr: &ast::TypeExpr,
        iter_span: Span,
    ) -> ResolvedIter {
        self.validate_descriptor_binder(binder);
        let ty = self.resolve_type(ty_expr);
        if self.generics.validating && self.contains_opaque_param(ty) {
            return ResolvedIter::Deferred;
        }
        if ty == TypeId::ERROR {
            return ResolvedIter::Error;
        }
        match self.types.get(ty) {
            Type::Enum(eid) if self.types.enum_info(eid).kind == EnumKind::Union => {
                self.check_reflect_enum_visibility(eid, iter_span);
                let count = self.types.enum_info(eid).variants.len();
                let list = (0..count as u32)
                    .map(|variant_idx| ConstDescriptor::EnumVariant {
                        enum_id: eid,
                        variant_idx,
                    })
                    .collect();
                ResolvedIter::Descriptors(list)
            }
            Type::Enum(_) => {
                let found = self.types.name(ty);
                self.error(
                    Diagnostic::error(format!(
                        "`@variants(...)` requires a `union` type, found `enum` `{found}`"
                    ))
                    .with_label(
                        ty_expr.span,
                        format!("expected a `union`, found pure `enum` `{found}`"),
                    )
                    .with_help(format!("use `@members({found})` for a pure `enum`")),
                );
                ResolvedIter::Error
            }
            _ => {
                let found = self.types.name(ty);
                self.error(
                    Diagnostic::error(format!(
                        "`@variants(...)` requires a `union` type, found `{found}`"
                    ))
                    .with_label(ty_expr.span, format!("expected a `union`, found `{found}`")),
                );
                ResolvedIter::Error
            }
        }
    }

    fn resolve_variant_fields_iter(
        &mut self,
        binder: &ast::Ident,
        var_ident: &ast::Ident,
    ) -> ResolvedIter {
        self.validate_descriptor_binder(binder);
        let Some((desc, _)) = self.fn_state.reflect.bindings.get(var_ident.as_str()) else {
            self.error(
                Diagnostic::error(format!(
                    "`{}` is not a union variant descriptor",
                    var_ident.as_str()
                ))
                .with_label(
                    var_ident.span,
                    "expected a variant descriptor from `@variants(...)` or \
                     `const match ... as v(payload)`",
                ),
            );
            return ResolvedIter::Error;
        };
        match desc {
            ConstDescriptor::EnumVariant {
                enum_id,
                variant_idx,
            } => {
                let count =
                    match &self.types.enum_info(enum_id).variants[variant_idx as usize].shape {
                        VariantShape::Unit => 0,
                        VariantShape::Tuple(tys) => tys.len(),
                        VariantShape::Named(fields) => fields.len(),
                    };
                let list = (0..count as u32)
                    .map(|field_idx| ConstDescriptor::VariantField {
                        enum_id,
                        variant_idx,
                        field_idx,
                    })
                    .collect();
                ResolvedIter::Descriptors(list)
            }
            ConstDescriptor::EnumMember { .. } => {
                self.error(
                    Diagnostic::error(format!(
                        "`@variant_fields(...)` requires a union variant descriptor, found pure \
                         `enum` member descriptor `{}`",
                        var_ident.as_str()
                    ))
                    .with_label(var_ident.span, "pure enum members have no payload fields"),
                );
                ResolvedIter::Error
            }
            _ => {
                self.error(
                    Diagnostic::error(format!(
                        "`@variant_fields(...)` requires a union variant descriptor, found `{}`",
                        var_ident.as_str()
                    ))
                    .with_label(var_ident.span, "not a union variant descriptor"),
                );
                ResolvedIter::Error
            }
        }
    }

    fn resolve_members_iter(
        &mut self,
        binder: &ast::Ident,
        ty_expr: &ast::TypeExpr,
        iter_span: Span,
    ) -> ResolvedIter {
        self.validate_descriptor_binder(binder);
        let ty = self.resolve_type(ty_expr);
        if self.generics.validating && self.contains_opaque_param(ty) {
            return ResolvedIter::Deferred;
        }
        if ty == TypeId::ERROR {
            return ResolvedIter::Error;
        }
        match self.types.get(ty) {
            Type::Enum(eid) if self.types.enum_info(eid).kind == EnumKind::Pure => {
                self.check_reflect_enum_visibility(eid, iter_span);
                let count = self.types.enum_info(eid).variants.len();
                let list = (0..count as u32)
                    .map(|member_idx| ConstDescriptor::EnumMember {
                        enum_id: eid,
                        member_idx,
                    })
                    .collect();
                ResolvedIter::Descriptors(list)
            }
            Type::Enum(_) => {
                let found = self.types.name(ty);
                self.error(
                    Diagnostic::error(format!(
                        "`@members(...)` requires a pure `enum` type, found `union` `{found}`"
                    ))
                    .with_label(
                        ty_expr.span,
                        format!("expected a pure `enum`, found `union` `{found}`"),
                    )
                    .with_help(format!("use `@variants({found})` for a `union`")),
                );
                ResolvedIter::Error
            }
            _ => {
                let found = self.types.name(ty);
                self.error(
                    Diagnostic::error(format!(
                        "`@members(...)` requires a pure `enum` type, found `{found}`"
                    ))
                    .with_label(
                        ty_expr.span,
                        format!("expected a pure `enum`, found `{found}`"),
                    ),
                );
                ResolvedIter::Error
            }
        }
    }
}
