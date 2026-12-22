//! Comparisons and their chains, identity tests (`is`), and membership
//! tests (`in`).

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use super::is_effect_free;
use crate::check::{Checker, a_type};
use crate::hir;
use crate::traits::Builtin;
use crate::types::{StructId, Type, TypeId};

impl Checker<'_> {
    pub(crate) fn check_compare(
        &mut self,
        left: &ast::Expr,
        tail: &[ast::CompareTail],
        span: Span,
    ) -> hir::Expr {
        if tail.len() > 1 {
            return self.check_compare_chain(left, tail, span);
        }
        let entry = &tail[0];
        if matches!(entry.op, ast::CmpOp::Eq | ast::CmpOp::Ne)
            && (matches!(left.kind, ast::ExprKind::None)
                || matches!(entry.rhs.kind, ast::ExprKind::None))
        {
            return self.compare_with_none(left, entry, span);
        }
        let op = match entry.op {
            ast::CmpOp::Eq => hir::CmpOp::Eq,
            ast::CmpOp::Ne => hir::CmpOp::Ne,
            ast::CmpOp::Lt => hir::CmpOp::Lt,
            ast::CmpOp::Le => hir::CmpOp::Le,
            ast::CmpOp::Gt => hir::CmpOp::Gt,
            ast::CmpOp::Ge => hir::CmpOp::Ge,
            ast::CmpOp::Is => return self.check_is(left, &entry.rhs, false, entry.op_span, span),
            ast::CmpOp::IsNot => return self.check_is(left, &entry.rhs, true, entry.op_span, span),
            ast::CmpOp::In => return self.check_in(left, &entry.rhs, false, entry.op_span, span),
            ast::CmpOp::NotIn => return self.check_in(left, &entry.rhs, true, entry.op_span, span),
        };

        // `Ok(1) == r` and `Either.Left(1) == x` check the right operand first
        // (RFC-0004 §4.2 #2, RFC-0008 §4.2 #2).
        let (lhs, mut rhs) = match self.ctor_first_operands(left, &entry.rhs) {
            Some((lhs, rhs)) => (lhs, Some(rhs)),
            None => (self.check_expr(left), None),
        };
        // DESIGN §3.11: on a class or enum a comparison calls `__eq__` or
        // `__lt__`.
        if self.types.nominal_of(lhs.ty).is_some() {
            match rhs.take() {
                None => {
                    return self.class_compare(entry.op, op, entry.op_span, lhs, &entry.rhs, span);
                }
                Some(r) if self.types.as_optional(r.ty).is_none() => {
                    return self.class_compare_checked(entry.op, op, entry.op_span, lhs, r, span);
                }
                Some(r) => rhs = Some(r),
            }
        }
        let rhs = match rhs {
            Some(rhs) => rhs,
            None => self.check_expr_hint(&entry.rhs, Some(lhs.ty)),
        };
        if lhs.ty == TypeId::ERROR || rhs.ty == TypeId::ERROR {
            return self.error_expr(span);
        }
        // `3 > p` is `p < 3`.
        if matches!(op, hir::CmpOp::Gt | hir::CmpOp::Le) && self.types.nominal_of(rhs.ty).is_some()
        {
            return self.reversed_compare(entry.op, op, entry.op_span, lhs, rhs, span);
        }
        let ordered = !matches!(op, hir::CmpOp::Eq | hir::CmpOp::Ne);
        // `==` between a `T | None` and a `T` widens the `T`, as in Python;
        // ordering a possibly-`None` value needs narrowing first.
        let (lhs, rhs) = if ordered {
            if self.reject_optional_operand(&lhs) || self.reject_optional_operand(&rhs) {
                return self.error_expr(span);
            }
            (lhs, rhs)
        } else {
            self.widen_to_optional(lhs, rhs)
        };
        if lhs.ty != rhs.ty {
            return self.report_operand_mismatch(&lhs, &rhs, false, span);
        }

        self.lower_compare(entry, op, ordered, lhs, rhs, span)
    }

    /// Lowers a comparison whose operands have the same type, or reports that
    /// the type lacks it. `ordered` is false for `==` and `!=`.
    fn lower_compare(
        &mut self,
        entry: &ast::CompareTail,
        op: hir::CmpOp,
        ordered: bool,
        lhs: hir::Expr,
        rhs: hir::Expr,
        span: Span,
    ) -> hir::Expr {
        let kind = match self.types.get(lhs.ty) {
            crate::types::Type::Int => hir::ExprKind::IntCmp {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            },
            crate::types::Type::Float => hir::ExprKind::FloatCmp {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            },
            // `False < True`, as in Python (DESIGN §3.11: `bool` is `Ord`).
            crate::types::Type::Bool => hir::ExprKind::BoolCmp {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            },
            // `str` compares byte-wise, which for UTF-8 is code point order.
            crate::types::Type::Str => hir::ExprKind::StrCmp {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            },
            crate::types::Type::Bytes if !ordered => Self::bytes_eq_kind(op, lhs, rhs),
            // Tuples order lexicographically (DESIGN §3.11).
            crate::types::Type::Tuple(_) if ordered && self.ensure_ord(lhs.ty, entry.op_span) => {
                return self.tuple_ordering(op, lhs, rhs, span);
            }
            crate::types::Type::List(_)
            | crate::types::Type::Tuple(_)
            | crate::types::Type::Result(..)
                if !ordered =>
            {
                return self.check_struct_eq(entry, op, lhs, rhs, span);
            }
            // `T | None` compares as `None == None`, else the payloads.
            crate::types::Type::Optional(_)
                if !ordered && self.ensure_eq(lhs.ty, entry.op_span) =>
            {
                hir::ExprKind::StructEq {
                    op,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                }
            }
            other => return self.compare_rejected(entry, &lhs, other, span),
        };
        hir::Expr {
            kind,
            ty: TypeId::BOOL,
            span,
        }
    }

    /// `==` or `!=` on two lists, tuples or results, defined when the values
    /// they hold have `==` (DESIGN §3.11).
    fn check_struct_eq(
        &mut self,
        entry: &ast::CompareTail,
        op: hir::CmpOp,
        lhs: hir::Expr,
        rhs: hir::Expr,
        span: Span,
    ) -> hir::Expr {
        if !self.ensure_eq(lhs.ty, entry.op_span) {
            if self.derive_failed_in(lhs.ty, &[Builtin::Eq]) {
                return self.error_expr(span);
            }
            let name = self.types.name(lhs.ty);
            self.error(
                Diagnostic::error(format!("`{name}` values cannot be compared"))
                    .with_label(entry.op_span, "no `==` for this type")
                    .with_help(
                        "a struct element needs `__eq__(self, other: S) -> bool` \
                         (derive or implement `Eq`), see DESIGN.md section 3.11",
                    ),
            );
            return self.error_expr(span);
        }
        hir::Expr {
            kind: hir::ExprKind::StructEq {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            },
            ty: TypeId::BOOL,
            span,
        }
    }

    /// The error for a comparison the operands' type does not have: dicts and
    /// sets, struct instances and `T | None` values here, any other type
    /// through `compare_unsupported`.
    fn compare_rejected(
        &mut self,
        entry: &ast::CompareTail,
        lhs: &hir::Expr,
        other: Type,
        span: Span,
    ) -> hir::Expr {
        match other {
            crate::types::Type::Dict(..) | crate::types::Type::Set(_) => {
                let name = self.types.name(lhs.ty);
                self.error(
                    Diagnostic::error(format!(
                        "`{name}` values cannot be compared with `{}`",
                        entry.op.as_str()
                    ))
                    .with_label(entry.op_span, "no comparison for dicts and sets yet")
                    .with_help("compare `len(...)` and the keys explicitly"),
                );
                self.error_expr(span)
            }
            crate::types::Type::Enum(id) => {
                let name = self.types.name(lhs.ty);
                let kind = self.types.enum_info(id).kind_noun();
                self.error(
                    Diagnostic::error(format!(
                        "`{name}` values cannot be compared with `{}`",
                        entry.op.as_str()
                    ))
                    .with_label(entry.op_span, format!("no equality for {kind} values"))
                    .with_help(format!("derive or implement `Eq` for the {kind}"))
                    .with_note("see DESIGN.md section 3.11"),
                );
                self.error_expr(span)
            }
            crate::types::Type::Struct(_) | crate::types::Type::Optional(_) => {
                let name = self.types.name(lhs.ty);
                self.error(
                    Diagnostic::error(format!(
                        "`{name}` values cannot be compared with `{}`",
                        entry.op.as_str()
                    ))
                    .with_label(entry.op_span, "no equality for struct instances")
                    .with_help(
                        "derive or implement `Eq` for the struct, or use `is` to compare \
                         identity",
                    )
                    .with_note("see DESIGN.md section 3.11"),
                );
                self.error_expr(span)
            }
            other => self.compare_unsupported(entry, lhs.ty, other, span),
        }
    }

    /// A comparison that `ty` does not support: an ordering of a type that has
    /// only `==`, or any comparison of an opaque standard type, which has
    /// neither `Eq` nor `Ord` (RFC-0006 §4.5 #3).
    fn compare_unsupported(
        &mut self,
        entry: &ast::CompareTail,
        ty: TypeId,
        other: Type,
        span: Span,
    ) -> hir::Expr {
        let op = entry.op.as_str();
        let diag = if let Type::Opaque(kind) = other {
            self.opaque_compare_error(kind, op, entry.op_span)
        } else if other == Type::CPtr {
            Diagnostic::error(format!("`c_ptr` values cannot be compared with `{op}`"))
                .with_label(entry.op_span, "`c_ptr` implements neither `Eq` nor `Ord`")
        } else {
            let name = crate::types::type_name(other).to_string();
            let name = if name == "list" || name == "tuple" {
                self.types.name(ty)
            } else {
                name
            };
            Diagnostic::error(format!("`{op}` cannot be applied to `{name}` and `{name}`"))
                .with_label(entry.op_span, format!("`{name}` values cannot be ordered"))
                .with_help("only `==` and `!=` are defined for this type")
        };
        self.error(diag);
        self.error_expr(span)
    }

    /// `a is b` / `a is not b`: reference identity, and the `is None` test that
    /// narrows a `C | None` (DESIGN §3.8).
    fn check_is(
        &mut self,
        left: &ast::Expr,
        right: &ast::Expr,
        negated: bool,
        op_span: Span,
        span: Span,
    ) -> hir::Expr {
        if let Some(rejected) = self.reject_is_ctor(left, right, op_span, span) {
            return rejected;
        }
        let left_is_none = matches!(left.kind, ast::ExprKind::None);
        let right_is_none = matches!(right.kind, ast::ExprKind::None);
        if left_is_none && right_is_none {
            self.check_expr(left);
            self.check_expr(right);
            return hir::Expr {
                kind: hir::ExprKind::Bool(!negated),
                ty: TypeId::BOOL,
                span,
            };
        }
        if left_is_none || right_is_none {
            let value = if left_is_none {
                self.check_expr(right)
            } else {
                self.check_expr(left)
            };
            if value.ty == TypeId::ERROR {
                return self.error_expr(span);
            }
            // Testing a local the flow has already narrowed tests the local
            // itself, not its narrowed reading.
            let narrowed = self.narrowed_local(&value);
            let value = self.unnarrowed(value);
            // A type parameter may stand for `int`: only `T | None` may be
            // absent (DESIGN §3.11).
            if let Type::Struct(class) = self.types.get(value.ty)
                && self.is_opaque(class)
            {
                let found = self.types.name(value.ty);
                self.error(
                    Diagnostic::error(format!("`{found}` can never be `None`"))
                        .with_label(value.span, format!("`{found}` is a type parameter"))
                        .with_help(format!("declare it `{found} | None` if it may be absent")),
                );
                return self.error_expr(span);
            }
            if !matches!(
                self.types.get(value.ty),
                Type::Optional(_) | Type::Struct(_)
            ) {
                let found = self.types.name(value.ty);
                let help = match narrowed {
                    Some(id) => self.inner_layer_help(id),
                    None => "only a value whose type is written `T | None` may be absent".into(),
                };
                self.error(
                    Diagnostic::error(format!("`{found}` can never be `None`"))
                        .with_label(value.span, format!("this is {}", a_type(&found)))
                        .with_help(help),
                );
                return self.error_expr(span);
            }
            return hir::Expr {
                kind: hir::ExprKind::IsNone {
                    value: Box::new(value),
                    negated,
                },
                ty: TypeId::BOOL,
                span,
            };
        }

        let lhs = self.check_expr(left);
        let rhs = self.check_expr(right);
        if lhs.ty == TypeId::ERROR || rhs.ty == TypeId::ERROR {
            return self.error_expr(span);
        }
        if self.is_bytes_or_opt(lhs.ty) && self.is_bytes_or_opt(rhs.ty) {
            return self.ref_eq(lhs, rhs, negated, span);
        }
        match (self.types.class_of(lhs.ty), self.types.class_of(rhs.ty)) {
            // A type parameter may stand for a value type, which has no
            // identity (DESIGN §3.11).
            (Some(a), _) | (_, Some(a)) if self.is_opaque(a) => {
                self.is_on_type_param(a, op_span);
                self.error_expr(span)
            }
            (Some(a), Some(b)) if a == b => self.ref_eq(lhs, rhs, negated, span),
            // RFC-0008 §4.2 #1: a tier is not an identity.
            _ if self
                .types
                .enum_of(lhs.ty)
                .or(self.types.enum_of(rhs.ty))
                .is_some() =>
            {
                if let Some(id) = self.types.enum_of(lhs.ty).or(self.types.enum_of(rhs.ty)) {
                    self.is_on_enums(id, op_span);
                }
                self.error_expr(span)
            }
            _ => {
                let (l, r) = (self.types.name(lhs.ty), self.types.name(rhs.ty));
                self.error(
                    Diagnostic::error(format!("`is` cannot compare `{l}` and `{r}`"))
                        .with_label(op_span, "`is` compares struct and `bytes` references")
                        .with_help("use `==` to compare values")
                        .with_note("see DESIGN.md section 3.6"),
                );
                self.error_expr(span)
            }
        }
    }

    /// Reports `is` on a value of the type parameter behind the pseudo-class
    /// `param`, which may stand for a value type (DESIGN §3.11).
    fn is_on_type_param(&mut self, param: StructId, op_span: Span) {
        let name = self.types.class(param).name.clone();
        self.error(
            Diagnostic::error(format!(
                "`is` cannot compare values of the type parameter `{name}`"
            ))
            .with_label(op_span, "`is` compares struct and `bytes` references")
            .with_help(format!(
                "`{name}` may stand for a value type such as `int`; compare with `==` \
                 and the bound `{name}: Eq`"
            ))
            .with_note("see DESIGN.md section 3.11"),
        );
    }

    /// `v in xs` / `v in s` and their `not in` forms (DESIGN §3.6).
    fn check_in(
        &mut self,
        left: &ast::Expr,
        right: &ast::Expr,
        negated: bool,
        op_span: Span,
        span: Span,
    ) -> hir::Expr {
        let test = self.check_in_operands(left, right, negated, op_span, span);
        self.needle_first(test)
    }

    /// Makes a membership test evaluate its needle before its haystack, as
    /// Python does. The checker needs the haystack first (its element type is
    /// the needle's expected type), so when both operands may have an effect
    /// the needle is run first, into a hidden temporary.
    fn needle_first(&mut self, mut test: hir::Expr) -> hir::Expr {
        let (haystack, needle) = match &mut test.kind {
            hir::ExprKind::Contains {
                haystack, needle, ..
            } => (haystack, needle),
            hir::ExprKind::HashContains { table, key, .. } => (table, key),
            _ => return test,
        };
        if is_effect_free(haystack) || is_effect_free(needle) {
            return test;
        }
        let (ty, span) = (needle.ty, needle.span);
        let temp = self.declare_hidden("needle", ty, span);
        let read = hir::Expr {
            kind: hir::ExprKind::Local(temp),
            ty,
            span,
        };
        let value = std::mem::replace(&mut **needle, read);
        let span = test.span;
        hir::Expr {
            kind: hir::ExprKind::Seq {
                stmts: hir::Block {
                    stmts: vec![hir::Stmt::Assign { local: temp, value }],
                },
                value: Box::new(test),
            },
            ty: TypeId::BOOL,
            span,
        }
    }

    fn check_in_operands(
        &mut self,
        left: &ast::Expr,
        right: &ast::Expr,
        negated: bool,
        op_span: Span,
        span: Span,
    ) -> hir::Expr {
        let haystack = self.check_expr(right);
        match self.types.get(haystack.ty) {
            crate::types::Type::Error => {
                self.check_expr(left);
                self.error_expr(span)
            }
            crate::types::Type::List(elem) => {
                let needle = self.check_expr_hint(left, Some(elem));
                if needle.ty == TypeId::ERROR {
                    return self.error_expr(span);
                }
                // Any element with `==` (DESIGN §3.11): a class through its
                // `__eq__`.
                if !self.ensure_eq(elem, op_span) {
                    if self.derive_failed_in(elem, &[Builtin::Eq]) {
                        return self.error_expr(span);
                    }
                    let name = self.types.name(haystack.ty);
                    self.error(
                        Diagnostic::error(format!("`in` is not defined for `{name}`"))
                            .with_label(op_span, "no membership test for this element type")
                            .with_help(
                                "`in` over a list needs `int`, `float`, `bool` or `str` elements, \
                                 or elements with `__eq__`",
                            )
                            .with_note("see DESIGN.md section 3.11"),
                    );
                    return self.error_expr(span);
                }
                if !self.assignable(elem, needle.ty) {
                    self.mismatch(needle.span, elem, needle.ty);
                    return self.error_expr(span);
                }
                // `v in xs` over a `list<T | None>` looks for the widened `v`.
                let needle = self.coerce(needle, elem);
                hir::Expr {
                    kind: hir::ExprKind::Contains {
                        haystack: Box::new(haystack),
                        needle: Box::new(needle),
                        negated,
                    },
                    ty: TypeId::BOOL,
                    span,
                }
            }
            crate::types::Type::Dict(key, _) | crate::types::Type::Set(key) => {
                self.check_hash_in(haystack, key, left, negated, span)
            }
            crate::types::Type::Str => {
                let needle = self.check_expr(left);
                if needle.ty == TypeId::ERROR {
                    return self.error_expr(span);
                }
                if needle.ty != TypeId::STR {
                    let found = self.types.name(needle.ty);
                    self.error(
                        Diagnostic::error(format!(
                            "`in` on a `str` tests for a substring, found `{found}`"
                        ))
                        .with_label(needle.span, format!("this is {}", a_type(&found))),
                    );
                    return self.error_expr(span);
                }
                hir::Expr {
                    kind: hir::ExprKind::Contains {
                        haystack: Box::new(haystack),
                        needle: Box::new(needle),
                        negated,
                    },
                    ty: TypeId::BOOL,
                    span,
                }
            }
            crate::types::Type::Optional(_) => {
                self.check_expr(left);
                self.require_narrowed(haystack.span, haystack.ty);
                self.error_expr(span)
            }
            _ => {
                self.check_expr(left);
                let found = self.types.name(haystack.ty);
                self.error(
                    Diagnostic::error(format!("`in` is not defined for `{found}`"))
                        .with_label(op_span, format!("cannot search {}", a_type(&found)))
                        .with_help(
                            "`in` works on a `list<T>`, a `str`, a `dict<K, V>` and a `set<T>`",
                        ),
                );
                self.error_expr(span)
            }
        }
    }
}
