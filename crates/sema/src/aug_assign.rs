//! Compound assignment (`+=`, `-=`, ...) checking and HIR lowering (RFC-0011).
//!
//! Every legal target (`Name`, `Attribute`, `Index`) is evaluated left to right
//! and exactly once before reading its old value, evaluating the right-hand
//! side, applying the binary operator, and writing the result back.

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use crate::check::{Checker, a_type};
use crate::hir;
use crate::types::{StructId, Type, TypeId};

/// Generic-checking state for compound assignment (RFC-0011 §4.5 #3).
#[derive(Default)]
pub(crate) struct AugGenerics {
    /// `true` while checking a non-definition-check instance of a bounded generic.
    pub(crate) in_checked_instance: bool,
    /// Opaque class instance currently under `check_definitions`, if any.
    pub(crate) def_check_class: Option<StructId>,
}

impl AugGenerics {
    /// Replaces `in_checked_instance` and returns its previous value.
    pub(crate) fn swap_checked(&mut self, checked: bool) -> bool {
        std::mem::replace(&mut self.in_checked_instance, checked)
    }
}

/// Shared operator context for a compound assignment statement.
#[derive(Clone, Copy)]
struct AugOp<'a> {
    op: ast::BinOp,
    op_span: Span,
    value: &'a ast::Expr,
    stmt_span: Span,
}

/// Classification of the 12 reserved `__i<op>__` method names (RFC-0011 §4.5 #2).
enum ReservedDunder {
    /// Operator that has an overloadable binary dunder (`__add__`–`__mod__`).
    WithPlain(&'static str),
    /// Operator with no overloadable binary dunder (`__ipow__`, bitwise ops).
    NoPlain,
}

/// Maps the 12 reserved `__i<op>__` method names (RFC-0011 §4.5 #2) to their
/// diagnostic classification.
fn reserved_aug_dunder(name: &str) -> Option<ReservedDunder> {
    Some(match name {
        "__iadd__" => ReservedDunder::WithPlain("__add__"),
        "__isub__" => ReservedDunder::WithPlain("__sub__"),
        "__imul__" => ReservedDunder::WithPlain("__mul__"),
        "__itruediv__" => ReservedDunder::WithPlain("__truediv__"),
        "__ifloordiv__" => ReservedDunder::WithPlain("__floordiv__"),
        "__imod__" => ReservedDunder::WithPlain("__mod__"),
        "__ipow__" | "__iand__" | "__ior__" | "__ixor__" | "__ilshift__" | "__irshift__" => {
            ReservedDunder::NoPlain
        }
        _ => return None,
    })
}

impl Checker<'_> {
    /// Rejects any of the 12 reserved `__i<op>__` method names in an `impl`
    /// block or `trait` declaration (RFC-0011 §4.5 #2). Returns `true` when
    /// reported.
    pub(crate) fn reject_reserved_aug_dunder(&mut self, name: &ast::Ident) -> bool {
        let Some(kind) = reserved_aug_dunder(name.as_str()) else {
            return false;
        };
        let help = match kind {
            ReservedDunder::WithPlain(plain) => format!(
                "implement `{plain}` instead (compound assignment dispatches to `{plain}`), or \
                 pick another method name"
            ),
            ReservedDunder::NoPlain => "pick another method name".to_string(),
        };
        self.error(
            Diagnostic::error(format!(
                "method name `{}` is reserved for future in-place compound assignment",
                name.as_str()
            ))
            .with_label(name.span, "reserved dunder name")
            .with_help(help),
        );
        true
    }

    /// Whether a newly queued monomorphized instance is a non-definition-check
    /// instantiation of a bounded generic template (RFC-0011 §4.5 #3).
    pub(crate) fn is_checked_generic_instance(
        &self,
        class: Option<StructId>,
        decl: &ast::FnDecl,
    ) -> bool {
        let has_bounds = match class {
            Some(c) => self
                .generics
                .origins
                .get(&c)
                .and_then(|(template, _)| self.generics.classes.get(template))
                .is_some_and(|t| t.decl.generics.iter().any(|g| !g.bounds.is_empty())),
            None => decl.generics.iter().any(|g| !g.bounds.is_empty()),
        };
        has_bounds && (class.is_none() || class != self.generics.aug.def_check_class)
    }

    /// Checks and lowers `target op= value` (RFC-0011 §4.2–§4.6).
    pub(crate) fn check_aug_assign(
        &mut self,
        target: &ast::Expr,
        op: ast::BinOp,
        op_span: Span,
        value: &ast::Expr,
        stmt_span: Span,
    ) -> Option<hir::Stmt> {
        let aug = AugOp {
            op,
            op_span,
            value,
            stmt_span,
        };
        match &target.kind {
            ast::ExprKind::Name(name) => self.check_name_aug_assign(target.span, name, aug),
            ast::ExprKind::Attribute { base, attr } => {
                self.check_field_aug_assign(target.span, base, attr, aug)
            }
            ast::ExprKind::Index { base, index } => {
                self.check_index_aug_assign(target.span, base, index, aug)
            }
            // The parser has already reported an invalid target.
            _ => {
                self.check_expr(value);
                None
            }
        }
    }

    /// `x op= value`.
    fn check_name_aug_assign(
        &mut self,
        target_span: Span,
        name: &ast::Ident,
        aug: AugOp<'_>,
    ) -> Option<hir::Stmt> {
        let Some(id) = self.fn_state.scope.get(name.as_str()) else {
            self.check_expr(aug.value);
            self.reject_unbound_target(name, target_span);
            return None;
        };
        let declared = self.fn_state.locals[id.index()].ty;
        if declared == TypeId::ERROR {
            self.check_expr(aug.value);
            return None;
        }
        if !self.fn_state.assigned.is_definite(id) {
            let _ = self.check_name(name);
            self.check_expr(aug.value);
            return None;
        }
        let read = hir::Expr {
            kind: hir::ExprKind::Local(id),
            ty: declared,
            span: target_span,
        };
        let old = self.narrowed_read(id, read);
        let old_ty = old.ty;
        // RFC-0011 §4.2 #2: reject concrete container targets before
        // `check_rebind` so immutable parameters/locals never get a misleading
        // `mut` suggestion.
        if self.is_deferred_container_target(old_ty) {
            self.reject_container_aug_assign(old, aug);
            return None;
        }
        self.check_rebind(id, name);
        let new_val = self.eval_aug_op(old, aug);
        if !self.check_aug_result_assignable(declared, old_ty, aug, &new_val) {
            return None;
        }
        let pre_coerce_ty = new_val.ty;
        // Reference optionals (`T | None` without a tag) widen by rewriting the
        // expression's `ty` in place, which would hide the inner `list<E>` type
        // from `ListConcat` codegen. Stage the value in a hidden local first so
        // the binary expression keeps its concrete `T` type.
        if pre_coerce_ty != declared && !self.types.is_tagged_optional(declared) {
            let tmp = self.declare_hidden("aug", pre_coerce_ty, new_val.span);
            let tmp_read = hir::Expr {
                kind: hir::ExprKind::Local(tmp),
                ty: pre_coerce_ty,
                span: new_val.span,
            };
            let widened = self.coerce(tmp_read, declared);
            self.mark_assigned_ty(id, pre_coerce_ty);
            return Some(hir::Stmt::Group(hir::Block {
                stmts: vec![
                    hir::Stmt::Assign {
                        local: tmp,
                        value: new_val,
                    },
                    hir::Stmt::Assign {
                        local: id,
                        value: widened,
                    },
                ],
            }));
        }
        let new_val = self.coerce(new_val, declared);
        self.mark_assigned_ty(id, pre_coerce_ty);
        Some(hir::Stmt::Assign {
            local: id,
            value: new_val,
        })
    }

    /// `obj.field op= value` (RFC-0011 §4.3 #2, §4.6 #1).
    fn check_field_aug_assign(
        &mut self,
        target_span: Span,
        base: &ast::Expr,
        attr: &ast::Ident,
        aug: AugOp<'_>,
    ) -> Option<hir::Stmt> {
        let obj = self.check_expr(base);
        let Some((class, field)) = self.resolve_field(&obj, attr) else {
            self.check_expr(aug.value);
            return None;
        };
        let field_ty = self.types.class(class).fields[field as usize].ty;
        let obj_local = self.declare_hidden("aug", obj.ty, base.span);
        let obj_read = hir::Expr {
            kind: hir::ExprKind::Local(obj_local),
            ty: obj.ty,
            span: base.span,
        };
        let get_field = hir::Expr {
            kind: hir::ExprKind::GetField {
                obj: Box::new(obj_read.clone()),
                class,
                field,
            },
            ty: field_ty,
            span: target_span,
        };
        let old_local = self.declare_hidden("aug", field_ty, target_span);
        let old_read = hir::Expr {
            kind: hir::ExprKind::Local(old_local),
            ty: field_ty,
            span: target_span,
        };
        if self.is_deferred_container_target(field_ty) {
            self.reject_container_aug_assign(old_read, aug);
            return None;
        }
        let new_val = self.eval_aug_op(old_read, aug);
        if !self.check_aug_result_assignable(field_ty, field_ty, aug, &new_val) {
            return None;
        }
        let new_val = self.coerce(new_val, field_ty);
        Some(hir::Stmt::Group(hir::Block {
            stmts: vec![
                hir::Stmt::Assign {
                    local: obj_local,
                    value: obj,
                },
                hir::Stmt::Assign {
                    local: old_local,
                    value: get_field,
                },
                hir::Stmt::SetField {
                    obj: obj_read,
                    class,
                    field,
                    value: new_val,
                },
            ],
        }))
    }

    /// `base[index] op= value` for `list<T>`, `bytes`, and `dict<K, V>`
    /// (RFC-0011 §4.3 #3, §4.6 #1).
    fn check_index_aug_assign(
        &mut self,
        target_span: Span,
        base: &ast::Expr,
        index: &ast::Expr,
        aug: AugOp<'_>,
    ) -> Option<hir::Stmt> {
        let container = self.check_expr(base);
        if self.types.as_dict(container.ty).is_some() {
            return self.check_dict_aug_assign(target_span, container, index, aug);
        }
        if container.ty == TypeId::BYTES {
            return self.check_bytes_aug_assign(target_span, container, index, aug);
        }
        if let Some(elem_ty) = self.types.as_list(container.ty) {
            return self.check_list_aug_assign(target_span, container, index, elem_ty, aug);
        }
        self.reject_non_index_assign(container.ty, base.span);
        self.check_expr(index);
        self.check_expr(aug.value);
        None
    }

    /// `b[i] op= value` on `bytes` (RFC-0011 §4.3 #3, §4.4, §4.7).
    fn check_bytes_aug_assign(
        &mut self,
        target_span: Span,
        container: hir::Expr,
        index: &ast::Expr,
        aug: AugOp<'_>,
    ) -> Option<hir::Stmt> {
        let idx = self.check_expr(index);
        let idx = self.expect_ty(idx, TypeId::INT);
        let base_local = self.declare_hidden("aug", TypeId::BYTES, container.span);
        let idx_local = self.declare_hidden("aug", TypeId::INT, index.span);
        let base_read = hir::Expr {
            kind: hir::ExprKind::Local(base_local),
            ty: TypeId::BYTES,
            span: container.span,
        };
        let idx_read = hir::Expr {
            kind: hir::ExprKind::Local(idx_local),
            ty: TypeId::INT,
            span: index.span,
        };
        let get_expr = hir::Expr {
            kind: hir::ExprKind::Bytes(Box::new(hir::BytesExpr::Get {
                bytes: Box::new(base_read.clone()),
                index: Box::new(idx_read.clone()),
            })),
            ty: TypeId::INT,
            span: target_span,
        };
        let old_local = self.declare_hidden("aug", TypeId::INT, target_span);
        let old_read = hir::Expr {
            kind: hir::ExprKind::Local(old_local),
            ty: TypeId::INT,
            span: target_span,
        };
        let new_val = self.eval_aug_op(old_read, aug);
        if !self.check_aug_result_assignable(TypeId::INT, TypeId::INT, aug, &new_val) {
            return None;
        }
        let new_val = self.coerce(new_val, TypeId::INT);
        Some(hir::Stmt::Group(hir::Block {
            stmts: vec![
                hir::Stmt::Assign {
                    local: base_local,
                    value: container,
                },
                hir::Stmt::Assign {
                    local: idx_local,
                    value: idx,
                },
                hir::Stmt::Assign {
                    local: old_local,
                    value: get_expr,
                },
                hir::Stmt::SetByte {
                    bytes: base_read,
                    index: idx_read,
                    value: new_val,
                },
            ],
        }))
    }

    /// `d[k] op= value`.
    fn check_dict_aug_assign(
        &mut self,
        target_span: Span,
        container: hir::Expr,
        index: &ast::Expr,
        aug: AugOp<'_>,
    ) -> Option<hir::Stmt> {
        let (key_ty, val_ty) = self.types.as_dict(container.ty)?;
        let Some(key) = self.check_dict_key_of(&container, index) else {
            self.check_expr(aug.value);
            return None;
        };
        let base_local = self.declare_hidden("aug", container.ty, container.span);
        let idx_local = self.declare_hidden("aug", key_ty, index.span);
        let base_read = hir::Expr {
            kind: hir::ExprKind::Local(base_local),
            ty: container.ty,
            span: container.span,
        };
        let idx_read = hir::Expr {
            kind: hir::ExprKind::Local(idx_local),
            ty: key_ty,
            span: index.span,
        };
        let get_expr = hir::Expr {
            kind: hir::ExprKind::DictGet {
                dict: Box::new(base_read.clone()),
                key: Box::new(idx_read.clone()),
            },
            ty: val_ty,
            span: target_span,
        };
        let old_local = self.declare_hidden("aug", val_ty, target_span);
        let old_read = hir::Expr {
            kind: hir::ExprKind::Local(old_local),
            ty: val_ty,
            span: target_span,
        };
        if self.is_deferred_container_target(val_ty) {
            self.reject_container_aug_assign(old_read, aug);
            return None;
        }
        let new_val = self.eval_aug_op(old_read, aug);
        if !self.check_aug_result_assignable(val_ty, val_ty, aug, &new_val) {
            return None;
        }
        let new_val = self.coerce(new_val, val_ty);
        Some(hir::Stmt::Group(hir::Block {
            stmts: vec![
                hir::Stmt::Assign {
                    local: base_local,
                    value: container,
                },
                hir::Stmt::Assign {
                    local: idx_local,
                    value: key,
                },
                hir::Stmt::Assign {
                    local: old_local,
                    value: get_expr,
                },
                hir::Stmt::DictSet {
                    dict: base_read,
                    key: idx_read,
                    value: new_val,
                },
            ],
        }))
    }

    /// `xs[i] op= value`.
    fn check_list_aug_assign(
        &mut self,
        target_span: Span,
        container: hir::Expr,
        index: &ast::Expr,
        elem_ty: TypeId,
        aug: AugOp<'_>,
    ) -> Option<hir::Stmt> {
        let idx = self.check_expr(index);
        let idx = self.expect_ty(idx, TypeId::INT);
        let base_local = self.declare_hidden("aug", container.ty, container.span);
        let idx_local = self.declare_hidden("aug", TypeId::INT, index.span);
        let base_read = hir::Expr {
            kind: hir::ExprKind::Local(base_local),
            ty: container.ty,
            span: container.span,
        };
        let idx_read = hir::Expr {
            kind: hir::ExprKind::Local(idx_local),
            ty: TypeId::INT,
            span: index.span,
        };
        let get_expr = hir::Expr {
            kind: hir::ExprKind::ListGet {
                list: Box::new(base_read.clone()),
                index: Box::new(idx_read.clone()),
            },
            ty: elem_ty,
            span: target_span,
        };
        let old_local = self.declare_hidden("aug", elem_ty, target_span);
        let old_read = hir::Expr {
            kind: hir::ExprKind::Local(old_local),
            ty: elem_ty,
            span: target_span,
        };
        if self.is_deferred_container_target(elem_ty) {
            self.reject_container_aug_assign(old_read, aug);
            return None;
        }
        let new_val = self.eval_aug_op(old_read, aug);
        if !self.check_aug_result_assignable(elem_ty, elem_ty, aug, &new_val) {
            return None;
        }
        let new_val = self.coerce(new_val, elem_ty);
        Some(hir::Stmt::Group(hir::Block {
            stmts: vec![
                hir::Stmt::Assign {
                    local: base_local,
                    value: container,
                },
                hir::Stmt::Assign {
                    local: idx_local,
                    value: idx,
                },
                hir::Stmt::Assign {
                    local: old_local,
                    value: get_expr,
                },
                hir::Stmt::SetIndex {
                    list: base_read,
                    index: idx_read,
                    value: new_val,
                },
            ],
        }))
    }

    /// Whether `ty` is a concrete mutable container (`list<T>` or `bytes`)
    /// whose compound assignment is deferred outside definition-checked generic
    /// instances (RFC-0011 §4.2 #2, §4.4, §4.5 #3 Option A3).
    fn is_deferred_container_target(&self, ty: TypeId) -> bool {
        !self.generics.aug.in_checked_instance
            && (self.types.as_list(ty).is_some() || ty == TypeId::BYTES)
    }

    /// Emits Option A3's targeted diagnostic for `+=` on concrete `list<T>` or
    /// `bytes`, or delegates other operators to `binary_values` (RFC-0011
    /// §4.2 #2, §4.4).
    fn reject_container_aug_assign(&mut self, old: hir::Expr, aug: AugOp<'_>) {
        let rhs = self.check_expr_hint(aug.value, Some(old.ty));
        if aug.op == ast::BinOp::Add {
            let found = self.types.name(old.ty);
            let help = if old.ty == TypeId::BYTES {
                "use `b.extend(...)` to append in place, or `b = b + c` to concatenate into a new \
                 `bytes` value"
            } else {
                "use `xs.append(item)` to add one element in place, or `xs = xs + ys` to \
                 concatenate into a new list"
            };
            self.error(
                Diagnostic::error(format!("`+=` is not defined for `{found}`"))
                    .with_label(aug.op_span, format!("`{found}` has no `+=` operator"))
                    .with_help(help),
            );
            return;
        }
        let _ = self.binary_values(aug.op, aug.op_span, old, rhs, aug.stmt_span);
    }

    /// Evaluates `old op rhs` using existing struct-dunder or builtin binary
    /// rules (RFC-0011 §4.4–§4.5).
    fn eval_aug_op(&mut self, old: hir::Expr, aug: AugOp<'_>) -> hir::Expr {
        if old.ty == TypeId::ERROR {
            self.check_expr(aug.value);
            return self.error_expr(aug.stmt_span);
        }
        if matches!(self.types.get(old.ty), Type::Struct(_)) {
            return self.class_binary(aug.op, aug.op_span, old, aug.value, aug.stmt_span);
        }
        let rhs = self.check_expr_hint(aug.value, Some(old.ty));
        self.binary_values(aug.op, aug.op_span, old, rhs, aug.stmt_span)
    }

    /// Verifies that `new_val` can be written back to both `old_ty` and
    /// `slot_ty`, with specialized help for `int /= int` (RFC-0011 §4.3 #1,
    /// §4.4).
    fn check_aug_result_assignable(
        &mut self,
        slot_ty: TypeId,
        old_ty: TypeId,
        aug: AugOp<'_>,
        new_val: &hir::Expr,
    ) -> bool {
        if new_val.ty == TypeId::ERROR {
            return false;
        }
        if aug.op == ast::BinOp::Div && old_ty == TypeId::INT && new_val.ty == TypeId::FLOAT {
            self.error(
                Diagnostic::error("mismatched types: expected `int`, found `float`")
                    .with_label(aug.op_span, "expected `int`, found `float`")
                    .with_help(
                        "`/` on `int` produces `float`; use `//=` for integer floor division or \
                         declare the target as `float`",
                    ),
            );
            return false;
        }
        if !self.assignable(old_ty, new_val.ty) {
            self.mismatch(new_val.span, old_ty, new_val.ty);
            return false;
        }
        if !self.assignable(slot_ty, new_val.ty) {
            self.mismatch(new_val.span, slot_ty, new_val.ty);
            return false;
        }
        true
    }

    /// Reports indexed assignment or compound assignment into a non-indexable
    /// container type.
    pub(crate) fn reject_non_index_assign(&mut self, ty: TypeId, base_span: Span) {
        if ty == TypeId::ERROR {
            return;
        }
        let found = self.types.name(ty);
        let mut diag = Diagnostic::error(format!("cannot assign through an index into `{found}`"))
            .with_label(base_span, format!("this is {}", a_type(&found)));
        diag = match self.types.get(ty) {
            Type::Str => {
                diag.with_help("`str` is immutable; build a new one with `+` or `replace`")
            }
            Type::Tuple(_) => diag.with_help("tuples are values and cannot be mutated"),
            Type::Set(_) => diag.with_help("use `s.add(x)` to add to a set"),
            _ => diag.with_help(
                "only a `list<T>`, `bytes`, or `dict<K, V>` supports indexed assignment",
            ),
        };
        self.error(diag);
    }
}
