//! Meta-primitives: `@field` (read and struct write), `@type_name`, and
//! `@compile_error` (RFC-0016 §4.6 #3, §4.9, §4.14 #13–#14, #20).

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use super::ConstDescriptor;
use crate::check::{Checker, ConstValue};
use crate::hir;
use crate::types::{Type, TypeId};

impl Checker<'_> {
    /// Checks a meta-primitive expression (`@field`, `@type_name`,
    /// `@compile_error`, or placeholder `@union_tag`).
    pub(super) fn check_meta_expr(&mut self, meta: &ast::MetaExpr, span: Span) -> hir::Expr {
        match meta {
            ast::MetaExpr::Field { target, desc } => self.check_field_read(target, desc, span),
            ast::MetaExpr::TypeName(ty_expr) => self.check_type_name(ty_expr, span),
            ast::MetaExpr::CompileError(msg) => {
                self.check_compile_error(msg, span);
                self.error_expr(span)
            }
            // Already reported by Qualify.
            ast::MetaExpr::UnionTag(_) => self.error_expr(span),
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
                let diag = match self.types.enum_info(id).kind {
                    crate::types::EnumKind::Union => Diagnostic::error(
                        "`@field` on a union requires a payload handle from \
                         `const match ... as v(payload)`",
                    )
                    .with_label(target.span, "this is a union value, not a payload handle"),
                    crate::types::EnumKind::Pure => {
                        let name = self.types.name(obj.ty);
                        Diagnostic::error(format!(
                            "`@field` cannot be used on pure `enum` `{name}`"
                        ))
                        .with_label(target.span, "pure enums have no payload fields")
                    }
                };
                self.error(diag);
                self.error_expr(span)
            }
            _ => {
                self.report_field_mismatch(desc_ident, desc, obj.ty, span);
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

    fn report_field_mismatch(
        &mut self,
        desc_ident: &ast::Ident,
        desc: ConstDescriptor,
        found_ty: TypeId,
        span: Span,
    ) {
        let owner = match desc {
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
        };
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
