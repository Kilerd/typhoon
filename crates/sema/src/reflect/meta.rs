//! Meta-primitives: `@field` (read and struct write), `@type_name`,
//! `@union_tag`, and `@compile_error` (RFC-0016 §4.6 #3, §4.9, §4.14 #13–#14,
//! #20, RFC-0018 §4.7 #2, §4.8 #20).

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use super::ConstDescriptor;
use crate::check::{Checker, ConstValue};
use crate::hir;
use crate::types::{EnumId, EnumKind, Type, TypeId};

impl Checker<'_> {
    /// Checks a meta-primitive expression (`@field`, `@type_name`,
    /// `@union_tag`, `@compile_error`).
    pub(super) fn check_meta_expr(&mut self, meta: &ast::MetaExpr, span: Span) -> hir::Expr {
        match meta {
            ast::MetaExpr::Field { target, desc } => self.check_field_read(target, desc, span),
            ast::MetaExpr::TypeName(ty_expr) => self.check_type_name(ty_expr, span),
            ast::MetaExpr::CompileError(msg) => {
                self.check_compile_error(msg, span);
                self.error_expr(span)
            }
            ast::MetaExpr::UnionTag(target) => self.check_union_tag(target, span),
        }
    }

    /// `@union_tag(x)` -> `hir::ExprKind::EnumTag` (`TypeId::INT`, RFC-0018
    /// §4.7 #2, §4.8 #20).
    fn check_union_tag(&mut self, target: &ast::Expr, span: Span) -> hir::Expr {
        let obj = self.check_expr(target);
        if self.generics.validating && self.contains_opaque_param(obj.ty) {
            return hir::Expr {
                kind: hir::ExprKind::Int(0),
                ty: TypeId::INT,
                span,
            };
        }
        if obj.ty == TypeId::ERROR {
            return self.error_expr(span);
        }
        match self.types.get(obj.ty) {
            Type::Enum(eid) if self.types.enum_info(eid).kind == EnumKind::Union => {
                self.check_reflect_enum_visibility(eid, span);
                hir::Expr {
                    kind: hir::ExprKind::EnumTag(Box::new(obj)),
                    ty: TypeId::INT,
                    span,
                }
            }
            Type::Enum(_) => {
                let found = self.types.name(obj.ty);
                let recv = match &target.kind {
                    ast::ExprKind::Name(id) => id.as_str(),
                    _ => "x",
                };
                self.error(
                    Diagnostic::error(format!(
                        "`@union_tag(...)` requires a `union` value, found `enum` `{found}`"
                    ))
                    .with_label(
                        target.span,
                        format!("expected a `union`, found pure `enum` `{found}`"),
                    )
                    .with_help(format!("use `{recv}.ordinal` on a pure `enum`")),
                );
                self.error_expr(span)
            }
            _ => {
                let found = self.types.name(obj.ty);
                self.error(
                    Diagnostic::error(format!(
                        "`@union_tag(...)` requires a `union` value, found `{found}`"
                    ))
                    .with_label(target.span, format!("expected a `union`, found `{found}`")),
                );
                self.error_expr(span)
            }
        }
    }

    /// `@type_name(T)` -> canonical bare `str` literal (RFC-0016 §4.9 #1).
    fn check_type_name(&mut self, ty_expr: &ast::TypeExpr, span: Span) -> hir::Expr {
        let ty = self.resolve_type(ty_expr);
        if ty == TypeId::ERROR {
            return self.error_expr(span);
        }
        let text = if self.generics.validating && self.contains_opaque_param(ty) {
            String::new()
        } else {
            self.bare_type_name(ty)
        };
        hir::Expr {
            kind: hir::ExprKind::Str(text),
            ty: TypeId::STR,
            span,
        }
    }

    /// `@compile_error(msg)` -> compile-time error with `Flow::Diverges`
    /// (RFC-0016 §4.9 #3, §4.14 #20).
    pub(crate) fn check_compile_error(&mut self, msg_expr: &ast::Expr, span: Span) {
        let Some(value) = self.eval_const(msg_expr) else {
            return;
        };
        match value {
            ConstValue::Str(msg) => {
                self.error(
                    Diagnostic::error(msg).with_label(span, "compile-time error triggered here"),
                );
            }
            other => {
                self.mismatch(msg_expr.span, TypeId::STR, other.ty());
            }
        }
    }

    /// Returns the argument of `expr` when `expr` is `@compile_error(msg)`,
    /// which diverges like `panic(...)`.
    pub(crate) fn compile_error_arg<'a>(&self, expr: &'a ast::Expr) -> Option<&'a ast::Expr> {
        let ast::ExprKind::Reflect(reflect) = &expr.kind else {
            return None;
        };
        match reflect.as_ref() {
            ast::ReflectExpr::Meta(ast::MetaExpr::CompileError(msg)) => Some(msg),
            _ => None,
        }
    }

    /// `@field(target, desc)` read (RFC-0016 §4.6 #3, §4.14 #13).
    fn check_field_read(
        &mut self,
        target: &ast::Expr,
        desc_ident: &ast::Ident,
        span: Span,
    ) -> hir::Expr {
        if let Some((local, enum_id, variant_idx)) = self.payload_handle_of(target) {
            return self.check_payload_field_read(
                (local, enum_id, variant_idx),
                target.span,
                desc_ident,
                span,
            );
        }
        let obj = self.check_expr(target);
        let Some((desc, _)) = self.fn_state.reflect.bindings.get(desc_ident.as_str()) else {
            self.report_not_a_descriptor(desc_ident);
            return self.error_expr(span);
        };
        if obj.ty == TypeId::ERROR {
            return self.error_expr(span);
        }
        match (self.types.get(obj.ty), desc) {
            (
                Type::Struct(sid),
                ConstDescriptor::StructField {
                    struct_id,
                    field_idx,
                },
            ) if sid == struct_id => {
                self.check_reflect_struct_visibility(sid, span);
                let ty = self.types.class(sid).fields[field_idx as usize].ty;
                hir::Expr {
                    kind: hir::ExprKind::GetField {
                        obj: Box::new(obj),
                        class: sid,
                        field: field_idx,
                    },
                    ty,
                    span,
                }
            }
            (
                Type::Tuple(tid),
                ConstDescriptor::TupleMember {
                    tuple_id,
                    member_idx,
                },
            ) if tid == tuple_id => {
                let ty = self.types.tuple_members(tid)[member_idx as usize];
                hir::Expr {
                    kind: hir::ExprKind::TupleGet {
                        tuple: Box::new(obj),
                        index: member_idx,
                    },
                    ty,
                    span,
                }
            }
            (Type::Enum(id), _) => {
                self.report_enum_field_read(id, obj.ty, target.span);
                self.error_expr(span)
            }
            _ => {
                self.report_field_mismatch(desc_ident, desc, obj.ty, span);
                self.error_expr(span)
            }
        }
    }

    fn report_enum_field_read(&mut self, id: EnumId, ty: TypeId, target_span: Span) {
        let diag = match self.types.enum_info(id).kind {
            EnumKind::Union => Diagnostic::error(
                "`@field` on a union requires a payload handle from \
                 `const match ... as v(payload)`",
            )
            .with_label(target_span, "this is a union value, not a payload handle"),
            EnumKind::Pure => {
                let name = self.types.name(ty);
                Diagnostic::error(format!("`@field` cannot be used on pure `enum` `{name}`"))
                    .with_label(target_span, "pure enums have no payload fields")
            }
        };
        self.error(diag);
    }

    fn payload_handle_of(&self, target: &ast::Expr) -> Option<(hir::LocalId, EnumId, u32)> {
        let ast::ExprKind::Name(ident) = &target.kind else {
            return None;
        };
        match self.fn_state.reflect.bindings.get(ident.as_str()) {
            Some((
                ConstDescriptor::VariantPayload {
                    local,
                    enum_id,
                    variant_idx,
                },
                _,
            )) => Some((local, enum_id, variant_idx)),
            _ => None,
        }
    }

    fn check_payload_field_read(
        &mut self,
        (local, enum_id, variant_idx): (hir::LocalId, EnumId, u32),
        target_span: Span,
        desc_ident: &ast::Ident,
        span: Span,
    ) -> hir::Expr {
        let Some((desc, _)) = self.fn_state.reflect.bindings.get(desc_ident.as_str()) else {
            self.report_not_a_descriptor(desc_ident);
            return self.error_expr(span);
        };
        match desc {
            ConstDescriptor::VariantField {
                enum_id: f_eid,
                variant_idx: f_vidx,
                field_idx,
            } if f_eid == enum_id && f_vidx == variant_idx => {
                let subj_ty = self.types.enum_ty(enum_id);
                let field_ty = self.descriptor_ty(desc);
                hir::Expr {
                    kind: hir::ExprKind::EnumField {
                        value: Box::new(hir::Expr {
                            kind: hir::ExprKind::Local(local),
                            ty: subj_ty,
                            span: target_span,
                        }),
                        enum_id,
                        variant_idx,
                        field_idx,
                    },
                    ty: field_ty,
                    span,
                }
            }
            ConstDescriptor::VariantField {
                enum_id: f_eid,
                variant_idx: f_vidx,
                ..
            } => {
                let f_var = self.variant_display(f_eid, f_vidx);
                let p_var = self.variant_display(enum_id, variant_idx);
                self.error(
                    Diagnostic::error(format!(
                        "`@field` descriptor `{}` belongs to variant `{f_var}`, not active \
                         variant `{p_var}`",
                        desc_ident.as_str()
                    ))
                    .with_label(span, format!("active payload belongs to `{p_var}`")),
                );
                self.error_expr(span)
            }
            ConstDescriptor::EnumVariant { .. }
            | ConstDescriptor::VariantPayload { .. }
            | ConstDescriptor::EnumMember { .. } => {
                self.report_non_field_descriptor(desc_ident, desc);
                self.error_expr(span)
            }
            _ => {
                let active = self.variant_display(enum_id, variant_idx);
                let owner = self.descriptor_owner_display(desc);
                self.error(
                    Diagnostic::error(format!(
                        "`@field` descriptor `{}` belongs to `{owner}`, not active variant \
                         `{active}`",
                        desc_ident.as_str()
                    ))
                    .with_label(span, format!("active payload belongs to `{active}`")),
                );
                self.error_expr(span)
            }
        }
    }

    /// `@field(target, desc) = rhs;` struct field write (RFC-0016 §4.6 #3,
    /// §4.14 #13–#14).
    pub(crate) fn check_reflect_assign(
        &mut self,
        reflect: &ast::ReflectExpr,
        target_span: Span,
        value: &ast::Expr,
    ) -> Option<hir::Stmt> {
        let ast::ReflectExpr::Meta(ast::MetaExpr::Field { target, desc }) = reflect else {
            self.check_expr(value);
            return None;
        };
        if self.payload_handle_of(target).is_some() {
            self.error(
                Diagnostic::error("cannot assign to a union variant payload field via `@field`")
                    .with_label(target_span, "union variant payloads are immutable"),
            );
            self.check_expr(value);
            return None;
        }
        let obj = self.check_expr(target);
        let Some((desc_val, _)) = self.fn_state.reflect.bindings.get(desc.as_str()) else {
            self.report_not_a_descriptor(desc);
            self.check_expr(value);
            return None;
        };
        if obj.ty == TypeId::ERROR {
            self.check_expr(value);
            return None;
        }
        match (self.types.get(obj.ty), desc_val) {
            (Type::Tuple(_), _) => {
                self.error(
                    Diagnostic::error("cannot assign to a tuple member via `@field`")
                        .with_label(target_span, "tuple members are immutable"),
                );
                self.check_expr(value);
                None
            }
            (Type::Enum(id), _) => {
                self.report_enum_field_write(id, obj.ty, target_span);
                self.check_expr(value);
                None
            }
            (
                Type::Struct(sid),
                ConstDescriptor::StructField {
                    struct_id,
                    field_idx,
                },
            ) if sid == struct_id => {
                self.check_reflect_struct_visibility(sid, target_span);
                let declared = self.types.class(sid).fields[field_idx as usize].ty;
                let rhs = self.check_expr_hint(value, Some(declared));
                if !self.assignable(declared, rhs.ty) {
                    self.mismatch(rhs.span, declared, rhs.ty);
                    return None;
                }
                let rhs = self.coerce(rhs, declared);
                Some(hir::Stmt::SetField {
                    obj,
                    class: sid,
                    field: field_idx,
                    value: rhs,
                })
            }
            _ => {
                self.report_field_mismatch(desc, desc_val, obj.ty, target_span);
                self.check_expr(value);
                None
            }
        }
    }

    fn variant_display(&self, enum_id: EnumId, variant_idx: u32) -> String {
        let info = self.types.enum_info(enum_id);
        format!("{}.{}", info.name, info.variants[variant_idx as usize].name)
    }

    fn descriptor_owner_display(&self, desc: ConstDescriptor) -> String {
        match desc {
            ConstDescriptor::StructField { struct_id, .. } => self.types.struct_name(struct_id),
            ConstDescriptor::TupleMember { tuple_id, .. } => {
                let members: Vec<String> = self
                    .types
                    .tuple_members(tuple_id)
                    .iter()
                    .map(|&m| self.types.name(m))
                    .collect();
                format!("tuple<{}>", members.join(", "))
            }
            ConstDescriptor::EnumVariant {
                enum_id,
                variant_idx,
            }
            | ConstDescriptor::VariantField {
                enum_id,
                variant_idx,
                ..
            }
            | ConstDescriptor::VariantPayload {
                enum_id,
                variant_idx,
                ..
            } => self.variant_display(enum_id, variant_idx),
            ConstDescriptor::EnumMember {
                enum_id,
                member_idx,
            } => self.variant_display(enum_id, member_idx),
        }
    }

    fn report_not_a_descriptor(&mut self, ident: &ast::Ident) {
        self.error(
            Diagnostic::error(format!(
                "`{}` is not a compile-time field descriptor",
                ident.as_str()
            ))
            .with_label(
                ident.span,
                "expected a field descriptor from `const for` or `const build`",
            ),
        );
    }

    fn report_enum_field_write(&mut self, id: EnumId, ty: TypeId, target_span: Span) {
        let diag = match self.types.enum_info(id).kind {
            EnumKind::Union => {
                Diagnostic::error("cannot assign to a union variant payload field via `@field`")
                    .with_label(target_span, "union variant payloads are immutable")
            }
            EnumKind::Pure => {
                let name = self.types.name(ty);
                Diagnostic::error(format!("`@field` cannot be used on pure `enum` `{name}`"))
                    .with_label(target_span, "pure enums have no payload fields")
            }
        };
        self.error(diag);
    }

    fn report_non_field_descriptor(&mut self, ident: &ast::Ident, desc: ConstDescriptor) {
        let kind = match desc {
            ConstDescriptor::EnumVariant { .. } => "a union variant descriptor",
            ConstDescriptor::VariantPayload { .. } => "a variant payload handle",
            ConstDescriptor::EnumMember { .. } => "a pure `enum` member descriptor",
            _ => "not a field descriptor",
        };
        self.error(
            Diagnostic::error(format!(
                "`{}` is {kind}, not a field descriptor",
                ident.as_str()
            ))
            .with_label(
                ident.span,
                "expected a field descriptor from `@fields(...)`, `@tuple_fields(...)`, \
                 `@variant_fields(...)`, or `const build`",
            ),
        );
    }

    fn report_field_mismatch(
        &mut self,
        desc_ident: &ast::Ident,
        desc: ConstDescriptor,
        found_ty: TypeId,
        span: Span,
    ) {
        if matches!(
            desc,
            ConstDescriptor::EnumVariant { .. }
                | ConstDescriptor::VariantPayload { .. }
                | ConstDescriptor::EnumMember { .. }
        ) {
            self.report_non_field_descriptor(desc_ident, desc);
            return;
        }
        let owner = self.descriptor_owner_display(desc);
        let found = self.types.name(found_ty);
        self.error(
            Diagnostic::error(format!(
                "`@field` descriptor `{}` belongs to `{owner}`, not `{found}`",
                desc_ident.as_str()
            ))
            .with_label(span, format!("target has type `{found}`")),
        );
    }
}
