//! Unary, binary, and boolean operators.

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use crate::check::{Checker, a_type};
use crate::hir;
use crate::types::{Type, TypeId};

impl Checker<'_> {
    // -- operators --------------------------------------------------------

    pub(super) fn check_unary(
        &mut self,
        op: ast::UnaryOp,
        op_span: Span,
        operand: &ast::Expr,
        span: Span,
    ) -> hir::Expr {
        let value = self.check_expr(operand);
        self.unary_value(op, op_span, value, span)
    }

    /// A prefix operator applied to an already-checked operand.
    pub(crate) fn unary_value(
        &mut self,
        op: ast::UnaryOp,
        op_span: Span,
        value: hir::Expr,
        span: Span,
    ) -> hir::Expr {
        if value.ty == TypeId::ERROR {
            return self.error_expr(span);
        }
        // DESIGN §3.11: `-x` on a class instance calls `x.__neg__()`.
        if matches!(self.types.get(value.ty), Type::Struct(_)) {
            return self.class_unary(op, op_span, value, span);
        }
        // `-1` is a negated literal, not a negative literal (Python has no
        // negative literals); folding it here keeps `range(10, 0, -2)` and
        // `x // -1` on the constant paths of codegen.
        match (op, &value.kind) {
            (ast::UnaryOp::Neg, hir::ExprKind::Int(v)) => {
                return hir::Expr {
                    kind: hir::ExprKind::Int(v.wrapping_neg()),
                    ty: TypeId::INT,
                    span,
                };
            }
            (ast::UnaryOp::Neg, hir::ExprKind::Float(v)) => {
                return hir::Expr {
                    kind: hir::ExprKind::Float(-v),
                    ty: TypeId::FLOAT,
                    span,
                };
            }
            _ => {}
        }
        let (kind, ty) = match (op, value.ty) {
            (ast::UnaryOp::Neg, TypeId::INT) => {
                (hir::ExprKind::IntNeg(Box::new(value)), TypeId::INT)
            }
            (ast::UnaryOp::Neg, TypeId::FLOAT) => {
                (hir::ExprKind::FloatNeg(Box::new(value)), TypeId::FLOAT)
            }
            (ast::UnaryOp::Pos, TypeId::INT) | (ast::UnaryOp::Pos, TypeId::FLOAT) => {
                let ty = value.ty;
                (value.kind, ty)
            }
            (ast::UnaryOp::BitNot, TypeId::INT) => {
                (hir::ExprKind::IntNot(Box::new(value)), TypeId::INT)
            }
            (ast::UnaryOp::Not, TypeId::BOOL) => {
                (hir::ExprKind::Not(Box::new(value)), TypeId::BOOL)
            }
            _ if self.types.as_optional(value.ty).is_some() => {
                self.require_narrowed(value.span, value.ty);
                return self.error_expr(span);
            }
            _ => {
                let found = self.types.name(value.ty);
                let mut diag = Diagnostic::error(format!(
                    "`{}` cannot be applied to a value of type `{found}`",
                    op.as_str()
                ))
                .with_label(
                    op_span,
                    format!("no `{}` operator for `{found}`", op.as_str()),
                )
                .with_secondary(value.span, format!("this is {}", a_type(&found)));
                if op == ast::UnaryOp::Not {
                    diag = diag
                        .with_help("compare explicitly, e.g. `x != 0`")
                        .with_note("typhoon has no truthiness, see DESIGN.md section 3.6");
                }
                if op == ast::UnaryOp::BitNot {
                    diag = diag.with_help("bitwise operators only apply to `int`");
                }
                self.error(diag);
                return self.error_expr(span);
            }
        };
        hir::Expr { kind, ty, span }
    }

    pub(super) fn check_binary(
        &mut self,
        op: ast::BinOp,
        op_span: Span,
        lhs: &ast::Expr,
        rhs: &ast::Expr,
        span: Span,
    ) -> hir::Expr {
        let lhs = self.check_expr(lhs);
        // DESIGN §3.11: on a class instance the operator is its dunder, whose
        // parameter types the right operand is checked against.
        if matches!(self.types.get(lhs.ty), Type::Struct(_)) {
            return self.class_binary(op, op_span, lhs, rhs, span);
        }
        let rhs = self.check_expr_hint(rhs, Some(lhs.ty));
        self.binary_values(op, op_span, lhs, rhs, span)
    }

    /// An arithmetic or bitwise operator on two already-checked operands.
    pub(crate) fn binary_values(
        &mut self,
        op: ast::BinOp,
        op_span: Span,
        lhs: hir::Expr,
        rhs: hir::Expr,
        span: Span,
    ) -> hir::Expr {
        if lhs.ty == TypeId::ERROR || rhs.ty == TypeId::ERROR {
            return self.error_expr(span);
        }
        if self.reject_optional_operand(&lhs) || self.reject_optional_operand(&rhs) {
            return self.error_expr(span);
        }
        if lhs.ty != rhs.ty {
            return self.report_operand_mismatch(&lhs, &rhs, true, span);
        }

        let ty = lhs.ty;
        let int_op = |op: ast::BinOp| -> Option<hir::IntOp> {
            Some(match op {
                ast::BinOp::Add => hir::IntOp::Add,
                ast::BinOp::Sub => hir::IntOp::Sub,
                ast::BinOp::Mul => hir::IntOp::Mul,
                ast::BinOp::FloorDiv => hir::IntOp::FloorDiv,
                ast::BinOp::Mod => hir::IntOp::Mod,
                ast::BinOp::Pow => hir::IntOp::Pow,
                ast::BinOp::BitAnd => hir::IntOp::BitAnd,
                ast::BinOp::BitOr => hir::IntOp::BitOr,
                ast::BinOp::BitXor => hir::IntOp::BitXor,
                ast::BinOp::Shl => hir::IntOp::Shl,
                ast::BinOp::Shr => hir::IntOp::Shr,
                ast::BinOp::Div => return None,
            })
        };

        match ty {
            TypeId::INT => {
                if op == ast::BinOp::Div {
                    return hir::Expr {
                        kind: hir::ExprKind::IntDiv {
                            lhs: Box::new(lhs),
                            rhs: Box::new(rhs),
                        },
                        ty: TypeId::FLOAT,
                        span,
                    };
                }
                // `x ** 2` is a multiplication, not a runtime call.
                if op == ast::BinOp::Pow && matches!(rhs.kind, hir::ExprKind::Int(2)) {
                    return hir::Expr {
                        kind: hir::ExprKind::IntSquare(Box::new(lhs)),
                        ty: TypeId::INT,
                        span,
                    };
                }
                let op = int_op(op).expect("Div handled above");
                hir::Expr {
                    kind: hir::ExprKind::IntBin {
                        op,
                        lhs: Box::new(lhs),
                        rhs: Box::new(rhs),
                    },
                    ty: TypeId::INT,
                    span,
                }
            }
            TypeId::FLOAT => {
                let float_op = match op {
                    ast::BinOp::Add => hir::FloatOp::Add,
                    ast::BinOp::Sub => hir::FloatOp::Sub,
                    ast::BinOp::Mul => hir::FloatOp::Mul,
                    ast::BinOp::Div => hir::FloatOp::Div,
                    ast::BinOp::FloorDiv => hir::FloatOp::FloorDiv,
                    ast::BinOp::Mod => hir::FloatOp::Mod,
                    ast::BinOp::Pow => {
                        // DESIGN §4.3: `x ** 0.5` is a square root and
                        // `x ** 2.0` a multiplication when the exponent is a
                        // literal or named constant (`hir::ExprKind::Float`).
                        if let hir::ExprKind::Float(v) = rhs.kind
                            && let Some(special) = crate::consts::special_float_pow_exp(v)
                        {
                            let kind = match special {
                                crate::consts::FloatPowSpecial::Sqrt => {
                                    hir::ExprKind::FloatSqrt(Box::new(lhs))
                                }
                                crate::consts::FloatPowSpecial::Square => {
                                    hir::ExprKind::FloatSquare(Box::new(lhs))
                                }
                            };
                            return hir::Expr {
                                kind,
                                ty: TypeId::FLOAT,
                                span,
                            };
                        }
                        hir::FloatOp::Pow
                    }
                    ast::BinOp::BitAnd
                    | ast::BinOp::BitOr
                    | ast::BinOp::BitXor
                    | ast::BinOp::Shl
                    | ast::BinOp::Shr => {
                        self.bitwise_on_non_int(op, op_span, ty);
                        return self.error_expr(span);
                    }
                };
                hir::Expr {
                    kind: hir::ExprKind::FloatBin {
                        op: float_op,
                        lhs: Box::new(lhs),
                        rhs: Box::new(rhs),
                    },
                    ty: TypeId::FLOAT,
                    span,
                }
            }
            TypeId::STR if op == ast::BinOp::Add => hir::Expr {
                kind: hir::ExprKind::StrConcat {
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                ty: TypeId::STR,
                span,
            },
            TypeId::BYTES if op == ast::BinOp::Add => self.bytes_concat_expr(lhs, rhs, span),
            _ if op == ast::BinOp::Add && self.types.as_list(ty).is_some() => hir::Expr {
                kind: hir::ExprKind::ListConcat {
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                ty,
                span,
            },
            _ => {
                let name = self.types.name(ty);
                if matches!(
                    op,
                    ast::BinOp::BitAnd
                        | ast::BinOp::BitOr
                        | ast::BinOp::BitXor
                        | ast::BinOp::Shl
                        | ast::BinOp::Shr
                ) {
                    self.bitwise_on_non_int(op, op_span, ty);
                } else {
                    self.error(
                        Diagnostic::error(format!(
                            "`{}` cannot be applied to `{name}` and `{name}`",
                            op.as_str()
                        ))
                        .with_label(
                            op_span,
                            format!("no `{}` operator for `{name}`", op.as_str()),
                        ),
                    );
                }
                self.error_expr(span)
            }
        }
    }

    fn bitwise_on_non_int(&mut self, op: ast::BinOp, op_span: Span, ty: TypeId) {
        let name = self.types.name(ty);
        self.error(
            Diagnostic::error(format!(
                "`{}` cannot be applied to `{name}` and `{name}`",
                op.as_str()
            ))
            .with_label(op_span, "bitwise operators require `int` operands")
            .with_note("see DESIGN.md section 3.6"),
        );
    }

    pub(super) fn check_bool_op(
        &mut self,
        op: ast::BoolOp,
        lhs: &ast::Expr,
        rhs: &ast::Expr,
        span: Span,
    ) -> hir::Expr {
        let lhs = self.check_bool_operand(lhs, op);
        let rhs = self.check_bool_operand(rhs, op);
        if lhs.ty == TypeId::ERROR || rhs.ty == TypeId::ERROR {
            return self.error_expr(span);
        }
        let kind = match op {
            ast::BoolOp::And => hir::ExprKind::And {
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            },
            ast::BoolOp::Or => hir::ExprKind::Or {
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            },
        };
        hir::Expr {
            kind,
            ty: TypeId::BOOL,
            span,
        }
    }

    fn check_bool_operand(&mut self, expr: &ast::Expr, op: ast::BoolOp) -> hir::Expr {
        let value = self.check_expr(expr);
        if value.ty == TypeId::BOOL || value.ty == TypeId::ERROR {
            return value;
        }
        let found = self.types.name(value.ty);
        self.error(
            Diagnostic::error(format!(
                "mismatched types: expected `bool`, found `{found}`"
            ))
            .with_label(
                value.span,
                format!("the operands of `{}` must be `bool`", op.as_str()),
            )
            .with_help("compare explicitly, e.g. `x != 0`")
            .with_note("typhoon has no truthiness, see DESIGN.md section 3.6"),
        );
        self.error_expr(value.span)
    }
}
