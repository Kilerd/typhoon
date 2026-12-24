//! Assignment to the targets of an unpacked tuple, `a, xs[i], (b, c) = t`
//! (DESIGN §4.2).
//!
//! A target follows the rules of an assignment to it alone, except that its
//! value, a member of the tuple, is already checked.

use typhoon_ast as ast;
use typhoon_diag::Span;

use crate::check::Checker;
use crate::hir;
use crate::types::TypeId;

/// The expression that a value being unpacked comes from.
#[derive(Clone, Copy)]
struct Origin<'a> {
    expr: &'a ast::Expr,
    /// Whether `expr` is the value itself, rather than one that has it
    /// somewhere inside.
    exact: bool,
}

impl<'a> Origin<'a> {
    /// Where the member `index` of the value comes from.
    fn member(self, index: usize) -> Origin<'a> {
        match &self.expr.kind {
            ast::ExprKind::Tuple(items) => Origin {
                expr: &items[index],
                ..self
            },
            _ => Origin {
                exact: false,
                ..self
            },
        }
    }
}

impl Checker<'_> {
    /// `a, b = t`: the right-hand side is evaluated once into a temporary and
    /// then destructured (DESIGN §4.2). Every name must already be a local in
    /// scope (RFC-0003 §4.2 #5).
    pub(super) fn check_unpack_assign(
        &mut self,
        targets: &[ast::Expr],
        value: &ast::Expr,
        span: Span,
    ) -> Option<hir::Stmt> {
        let from = Origin {
            expr: value,
            exact: true,
        };
        let value = self.check_expr(value);
        self.unpack_checked(targets, value, from, span)
    }

    /// Stores the members of an already-checked tuple, which comes from
    /// `from`, into `targets`, which `span` covers.
    fn unpack_checked(
        &mut self,
        targets: &[ast::Expr],
        value: hir::Expr,
        from: Origin,
        span: Span,
    ) -> Option<hir::Stmt> {
        let what = if from.exact {
            "this"
        } else {
            "a member of this"
        };
        let at = (from.expr.span, what);
        let Some(members) = self.tuple_members(at, value.ty, targets.len(), span) else {
            for target in targets {
                self.check_target_without_value(target);
            }
            return None;
        };

        let temp = self.declare_temp(value.ty, span);
        let temp_ty = value.ty;
        let mut stmts = vec![hir::Stmt::Assign { local: temp, value }];
        for (index, target) in targets.iter().enumerate() {
            let member = hir::Expr {
                kind: hir::ExprKind::TupleGet {
                    tuple: Box::new(hir::Expr {
                        kind: hir::ExprKind::Local(temp),
                        ty: temp_ty,
                        span: target.span,
                    }),
                    index: index as u32,
                },
                ty: members[index],
                span: target.span,
            };
            if let Some(stmt) = self.assign_checked(target, member, from.member(index)) {
                stmts.push(stmt);
            }
        }
        Some(hir::Stmt::Group(hir::Block { stmts }))
    }

    /// Checks what `target` is made of when there is no member to store into
    /// it, which is already reported. An unknown name is bound anyway, so that
    /// reading it afterwards adds no diagnostic of its own.
    fn check_target_without_value(&mut self, target: &ast::Expr) {
        if self.reject_descriptor_assign(target) {
            return;
        }
        match &target.kind {
            ast::ExprKind::Name(name) => self.declare_poisoned_local(name),
            ast::ExprKind::Tuple(items) => {
                for item in items {
                    self.check_target_without_value(item);
                }
            }
            _ => {
                let value = self.error_expr(target.span);
                let from = Origin {
                    expr: target,
                    exact: true,
                };
                self.assign_checked(target, value, from);
            }
        }
    }

    /// Stores an already-checked value, which comes from `from`, into an
    /// assignment target.
    fn assign_checked(
        &mut self,
        target: &ast::Expr,
        value: hir::Expr,
        from: Origin,
    ) -> Option<hir::Stmt> {
        if self.reject_descriptor_assign(target) {
            return None;
        }
        match &target.kind {
            ast::ExprKind::Name(name) => self.assign_checked_name(name, target.span, value),
            ast::ExprKind::Attribute { base, attr } => {
                let obj = self.check_expr(base);
                if self.reject_pure_enum_prop_assign(&obj, attr) {
                    return None;
                }
                let (class, field) = self.resolve_field(&obj, attr)?;
                let declared = self.types.class(class).fields[field as usize].ty;
                if !self.assignable(declared, value.ty) {
                    self.mismatch(value.span, declared, value.ty);
                    return None;
                }
                let value = self.coerce(value, declared);
                Some(hir::Stmt::SetField {
                    obj,
                    class,
                    field,
                    value,
                })
            }
            ast::ExprKind::Index { base, index } => {
                let list = self.check_expr(base);
                if self.types.as_dict(list.ty).is_some() {
                    let key = self.check_dict_key_of(&list, index)?;
                    return self.dict_store(list, key, value);
                }
                if list.ty == TypeId::BYTES {
                    return self.finish_bytes_index_assign(list, index, value);
                }
                let Some(elem) = self.types.as_list(list.ty) else {
                    self.reject_non_index_assign(list.ty, base.span);
                    self.check_expr(index);
                    return None;
                };
                let index = self.check_expr(index);
                let index = self.expect_ty(index, TypeId::INT);
                if !self.assignable(elem, value.ty) {
                    self.mismatch(value.span, elem, value.ty);
                    return None;
                }
                let value = self.coerce(value, elem);
                Some(hir::Stmt::SetIndex { list, index, value })
            }
            ast::ExprKind::Tuple(items) => self.unpack_checked(items, value, from, target.span),
            // The parser has already reported an invalid target.
            _ => None,
        }
    }
}
