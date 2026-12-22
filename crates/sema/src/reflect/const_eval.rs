//! Extended constant evaluation for compile-time reflection (RFC-0016 §4.5 #1):
//!
//! * simple type equality/inequality (`T1 == T2`, `T1 != T2`);
//! * scalar descriptor properties (`f.name`, `f.index`, `f.has_default`,
//!   `m.index`);
//! * `@type_name(T)` folding to `ConstValue::Str`;
//! * opaque-dependency detection for definition-time deferral of `const if`.

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use super::ConstDescriptor;
use crate::check::{Checker, ConstValue};
use crate::types::TypeId;

/// One operand of a `const_expr` comparison that may involve simple types.
enum ConstOperand {
    Type(TypeId),
    Value(ConstValue),
    /// The literal `None`, which serves as `TypeId::UNIT` when compared with a
    /// type operand.
    None,
}

impl Checker<'_> {
    /// Evaluates reflection-specific constant expressions: `@type_name(T)` and
    /// scalar descriptor properties. Returns `None` when `expr` is not one of
    /// these forms (the caller then handles it or reports non-constant).
    pub(crate) fn try_eval_reflect_const(
        &mut self,
        expr: &ast::Expr,
    ) -> Option<Option<ConstValue>> {
        match &expr.kind {
            ast::ExprKind::Reflect(reflect) => match reflect.as_ref() {
                ast::ReflectExpr::Meta(ast::MetaExpr::TypeName(ty_expr)) => {
                    let ty = self.resolve_type(ty_expr);
                    if ty == TypeId::ERROR {
                        return Some(None);
                    }
                    Some(Some(ConstValue::Str(self.bare_type_name(ty))))
                }
                _ => {
                    self.error(
                        Diagnostic::error("expected a constant expression")
                            .with_label(expr.span, "this reflection form is not a constant value"),
                    );
                    Some(None)
                }
            },
            ast::ExprKind::Attribute { base, attr } => {
                let ast::ExprKind::Name(desc_ident) = &base.kind else {
                    return None;
                };
                let (desc, _) = self.fn_state.reflect.bindings.get(desc_ident.as_str())?;
                Some(self.eval_descriptor_scalar_prop(desc_ident.as_str(), desc, attr, expr.span))
            }
            _ => None,
        }
    }

    /// Evaluates a comparison chain when at least one operand is a simple type
    /// expression (`T1 == T2`, `T1 != T2`, RFC-0016 §4.5 #1). Returns `None`
    /// when no operand is a type, letting `consts.rs` run its ordinary value
    /// comparison.
    pub(crate) fn try_eval_type_compare(
        &mut self,
        left: &ast::Expr,
        tail: &[ast::CompareTail],
        span: Span,
    ) -> Option<Option<ConstValue>> {
        let has_type = self.is_const_type_operand(left)
            || tail
                .iter()
                .any(|link| self.is_const_type_operand(&link.rhs));
        if !has_type {
            return None;
        }
        Some(self.eval_type_compare_chain(left, tail, span))
    }

    fn eval_type_compare_chain(
        &mut self,
        left: &ast::Expr,
        tail: &[ast::CompareTail],
        span: Span,
    ) -> Option<ConstValue> {
        let mut lhs = self.eval_const_operand(left)?;
        let mut holds = true;
        for link in tail {
            let rhs = self.eval_const_operand(&link.rhs)?;
            let eq = match (&lhs, &rhs) {
                (ConstOperand::Type(a), ConstOperand::Type(b)) => *a == *b,
                (ConstOperand::Type(a), ConstOperand::None)
                | (ConstOperand::None, ConstOperand::Type(a)) => *a == TypeId::UNIT,
                (ConstOperand::None, ConstOperand::None) => true,
                (ConstOperand::Type(ty), ConstOperand::Value(val))
                | (ConstOperand::Value(val), ConstOperand::Type(ty)) => {
                    let ty_name = self.types.name(*ty);
                    let val_ty = self.types.name(val.ty());
                    self.error(
                        Diagnostic::error(format!(
                            "cannot compare type `{ty_name}` with value of type `{val_ty}`"
                        ))
                        .with_label(span, "mismatched type and value comparison"),
                    );
                    return None;
                }
                (ConstOperand::Value(_), ConstOperand::Value(_))
                | (ConstOperand::Value(_), ConstOperand::None)
                | (ConstOperand::None, ConstOperand::Value(_)) => {
                    self.error(
                        Diagnostic::error("cannot mix value and type comparisons in a chain")
                            .with_label(span, "invalid constant comparison"),
                    );
                    return None;
                }
            };
            let link_holds = match link.op {
                ast::CmpOp::Eq => eq,
                ast::CmpOp::Ne => !eq,
                op => {
                    self.error(
                        Diagnostic::error(format!("`{}` cannot be applied to types", op.as_str()))
                            .with_label(span, "types only support `==` and `!=`"),
                    );
                    return None;
                }
            };
            holds = holds && link_holds;
            lhs = rhs;
        }
        Some(ConstValue::Bool(holds))
    }

    fn eval_const_operand(&mut self, expr: &ast::Expr) -> Option<ConstOperand> {
        if matches!(expr.kind, ast::ExprKind::None) {
            return Some(ConstOperand::None);
        }
        if let Some(ty) = self.resolve_const_type_operand(expr) {
            if ty == TypeId::ERROR {
                return None;
            }
            return Some(ConstOperand::Type(ty));
        }
        self.eval_const(expr).map(ConstOperand::Value)
    }

    /// Whether `expr` resolves as a simple type expression in `const_expr`
    /// position (without mutating the type table or emitting diagnostics).
    fn is_const_type_operand(&self, expr: &ast::Expr) -> bool {
        match &expr.kind {
            ast::ExprKind::Name(ident) => {
                if self.fn_state.reflect.bindings.contains(ident.as_str()) {
                    return false;
                }
                if self.type_param(ident.as_str()).is_some() {
                    return true;
                }
                if self.consts.contains_key(&self.key_of(ident)) {
                    return false;
                }
                matches!(
                    ident.as_str(),
                    "int" | "float" | "bool" | "str" | "bytes" | "c_ptr"
                ) || self.nominal_by_key(&self.key_of(ident)).is_some()
                    || crate::stdlib::lookup_type(&self.key_of(ident)).is_some()
            }
            ast::ExprKind::Attribute { base, attr } => {
                let ast::ExprKind::Name(desc) = &base.kind else {
                    return false;
                };
                let Some((desc_val, _)) = self.fn_state.reflect.bindings.get(desc.as_str()) else {
                    return false;
                };
                matches!(
                    (desc_val, attr.as_str()),
                    (
                        ConstDescriptor::StructField { .. }
                            | ConstDescriptor::TupleMember { .. }
                            | ConstDescriptor::VariantField { .. },
                        "Type",
                    ) | (ConstDescriptor::EnumMember { .. }, "ValueType")
                )
            }
            _ => false,
        }
    }

    /// Resolves a simple type operand in `const_expr` (`int`, `K`, `User`,
    /// `mod.User`, `IoError`, `f.Type`, `m.ValueType`).
    fn resolve_const_type_operand(&mut self, expr: &ast::Expr) -> Option<TypeId> {
        self.resolve_const_type_operand_inner(expr, true)
    }

    fn resolve_const_type_operand_inner(
        &mut self,
        expr: &ast::Expr,
        report_unbacked: bool,
    ) -> Option<TypeId> {
        match &expr.kind {
            ast::ExprKind::Name(ident) => {
                if self.fn_state.reflect.bindings.contains(ident.as_str()) {
                    return None;
                }
                if let Some(ty) = self.type_param(ident.as_str()) {
                    return Some(ty);
                }
                let key = self.key_of(ident);
                if self.consts.contains_key(&key) {
                    return None;
                }
                match ident.as_str() {
                    "int" => Some(TypeId::INT),
                    "float" => Some(TypeId::FLOAT),
                    "bool" => Some(TypeId::BOOL),
                    "str" => Some(TypeId::STR),
                    "bytes" => Some(TypeId::BYTES),
                    "c_ptr" => Some(self.types.c_ptr()),
                    _ => self
                        .nominal_by_key(&key)
                        .map(|nom| self.types.nominal_ty(nom))
                        .or_else(|| {
                            crate::stdlib::lookup_type(&key).map(|kind| self.types.opaque_ty(kind))
                        }),
                }
            }
            ast::ExprKind::Attribute { base, attr } => {
                let ast::ExprKind::Name(desc_ident) = &base.kind else {
                    return None;
                };
                let (desc, _) = self.fn_state.reflect.bindings.get(desc_ident.as_str())?;
                match (desc, attr.as_str()) {
                    (
                        ConstDescriptor::StructField { .. }
                        | ConstDescriptor::TupleMember { .. }
                        | ConstDescriptor::VariantField { .. },
                        "Type",
                    ) => Some(self.descriptor_ty(desc)),
                    (ConstDescriptor::EnumMember { enum_id, .. }, "ValueType") => {
                        match self.enum_member_value_type(enum_id) {
                            Some(ty) => Some(ty),
                            None => {
                                if report_unbacked {
                                    self.report_unbacked_enum_member_prop(
                                        enum_id,
                                        desc_ident.as_str(),
                                        "ValueType",
                                        attr.span,
                                    );
                                }
                                Some(TypeId::ERROR)
                            }
                        }
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Whether evaluating `expr` as a constant depends on an opaque
    /// definition-check type parameter (RFC-0016 §4.11 #2).
    pub(super) fn const_expr_has_opaque(&mut self, expr: &ast::Expr) -> bool {
        if let Some(ty) = self.resolve_const_type_operand_inner(expr, false) {
            return self.contains_opaque_param(ty);
        }
        match &expr.kind {
            ast::ExprKind::Reflect(reflect) => match reflect.as_ref() {
                ast::ReflectExpr::Meta(ast::MetaExpr::TypeName(ty_expr)) => {
                    let ty = self.resolve_type(ty_expr);
                    self.contains_opaque_param(ty)
                }
                _ => false,
            },
            ast::ExprKind::Unary { expr: inner, .. } => self.const_expr_has_opaque(inner),
            ast::ExprKind::Binary { lhs, rhs, .. } | ast::ExprKind::BoolOp { lhs, rhs, .. } => {
                self.const_expr_has_opaque(lhs) || self.const_expr_has_opaque(rhs)
            }
            ast::ExprKind::Compare { left, tail } => {
                self.const_expr_has_opaque(left)
                    || tail
                        .iter()
                        .any(|link| self.const_expr_has_opaque(&link.rhs))
            }
            _ => false,
        }
    }
}
