//! Constant-expression evaluation.
//!
//! Top-level constants (DESIGN §3.3) and default parameter values
//! (DESIGN §3.2) must be compile-time constants. They are folded here and
//! substituted at every use site, so the generated IR sees literals.
//!
//! The supported forms are literals, references to constants declared earlier
//! in the file, the unary operators, the arithmetic, bitwise and comparison
//! operators, and `and` / `or` / `not`. Anything else — in particular any
//! function call — is rejected.

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use crate::check::Checker;
use crate::hir;
use crate::types::TypeId;

/// Special-case lowering for `x ** y` on `float`s when `y` is a float literal
/// or named constant (DESIGN §4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FloatPowSpecial {
    Sqrt,
    Square,
}

/// Shared predicate used by both compile-time constant folding and runtime HIR
/// lowering: returns the special-case form when the exponent is a float literal
/// or named constant whose value is `0.5` or `2.0`.
pub(crate) fn special_float_pow_exp(value: f64) -> Option<FloatPowSpecial> {
    if value == 0.5 {
        Some(FloatPowSpecial::Sqrt)
    } else if value == 2.0 {
        Some(FloatPowSpecial::Square)
    } else {
        None
    }
}

/// Whether `expr` lowers directly to a `hir::ExprKind::Float` at runtime: a
/// float literal, a named constant, or unary `+`/`-` around one.
fn is_literal_or_const_name(expr: &ast::Expr) -> bool {
    match &expr.kind {
        ast::ExprKind::Float(_) | ast::ExprKind::Name(_) => true,
        ast::ExprKind::Unary {
            op: ast::UnaryOp::Pos | ast::UnaryOp::Neg,
            expr: inner,
            ..
        } => is_literal_or_const_name(inner),
        _ => false,
    }
}

/// A compile-time constant value: what a top-level constant or a default
/// parameter evaluates to (DESIGN §3.2, §3.3).
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ConstValue {
    Int(i64),
    Float(f64),
    Bool(bool),
    Str(String),
    /// The literal `None`. Only useful as the default of a `C | None` field or
    /// parameter, where [`Checker::coerce`] turns it into a null reference.
    Unit,
}

impl ConstValue {
    pub(crate) fn ty(&self) -> TypeId {
        match self {
            ConstValue::Int(_) => TypeId::INT,
            ConstValue::Float(_) => TypeId::FLOAT,
            ConstValue::Bool(_) => TypeId::BOOL,
            ConstValue::Str(_) => TypeId::STR,
            ConstValue::Unit => TypeId::UNIT,
        }
    }

    /// The literal HIR expression this constant is folded into at every use.
    pub(crate) fn to_expr(&self, span: Span) -> hir::Expr {
        let kind = match self {
            ConstValue::Int(v) => hir::ExprKind::Int(*v),
            ConstValue::Float(v) => hir::ExprKind::Float(*v),
            ConstValue::Bool(v) => hir::ExprKind::Bool(*v),
            ConstValue::Str(v) => hir::ExprKind::Str(v.clone()),
            ConstValue::Unit => hir::ExprKind::Unit,
        };
        hir::Expr {
            kind,
            ty: self.ty(),
            span,
        }
    }
}

/// The default of a struct field (DESIGN §3.8).
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum FieldDefault {
    /// The declaration has none.
    Absent,
    /// The one written has no value. That was reported, unless the instance it
    /// belongs to is rolled back.
    Invalid,
    Value(ConstValue),
}

impl FieldDefault {
    /// What a declaration says that has a default if `written`, which was found
    /// to be `value`.
    pub(crate) fn new(written: bool, value: Option<ConstValue>) -> Self {
        match value {
            Some(value) => Self::Value(value),
            None if written => Self::Invalid,
            None => Self::Absent,
        }
    }

    pub(crate) fn value(&self) -> Option<&ConstValue> {
        match self {
            Self::Value(value) => Some(value),
            Self::Absent | Self::Invalid => None,
        }
    }
}

impl Checker<'_> {
    /// Evaluates `expr` as a constant, reporting why it is not one. An error
    /// node is no constant without a diagnostic of its own.
    pub(crate) fn eval_const(&mut self, expr: &ast::Expr) -> Option<ConstValue> {
        if let Some(value) = self.try_eval_reflect_const(expr) {
            return value;
        }
        match &expr.kind {
            ast::ExprKind::Error => None,
            // `None` is only a usable constant as the default of a `C | None`
            // field or parameter; every other use is rejected by the type check
            // that follows.
            ast::ExprKind::None => Some(ConstValue::Unit),
            ast::ExprKind::Int(v) => Some(ConstValue::Int(*v)),
            ast::ExprKind::Float(v) => Some(ConstValue::Float(*v)),
            ast::ExprKind::Bool(v) => Some(ConstValue::Bool(*v)),
            ast::ExprKind::Str(v) => Some(ConstValue::Str(v.clone())),
            ast::ExprKind::Name(name) => match self.consts.get(&self.key_of(name)) {
                Some(entry) => Some(entry.value.clone()),
                None => {
                    self.not_constant(expr.span, "only constants declared earlier may be used");
                    None
                }
            },
            ast::ExprKind::Unary {
                op, expr: inner, ..
            } => self.eval_const_unary(*op, inner, expr.span),
            ast::ExprKind::Binary { op, lhs, rhs, .. } => {
                let a = self.eval_const(lhs)?;
                let b = self.eval_const(rhs)?;
                self.const_binary(*op, &a, &b, is_literal_or_const_name(rhs), expr.span)
            }
            ast::ExprKind::BoolOp { op, lhs, rhs, .. } => {
                self.eval_const_bool_op(*op, lhs, rhs, expr.span)
            }
            ast::ExprKind::Compare { left, tail } => self.eval_const_compare(left, tail, expr.span),
            _ if self.is_extern_call_expr(expr) => {
                self.error(
                    Diagnostic::error("a C function cannot be called in a constant initializer")
                        .with_label(expr.span, "C calls cannot run at compile time"),
                );
                None
            }
            _ => {
                self.not_constant(expr.span, "this is not a constant expression");
                None
            }
        }
    }

    fn eval_const_unary(
        &mut self,
        op: ast::UnaryOp,
        inner: &ast::Expr,
        span: Span,
    ) -> Option<ConstValue> {
        let value = self.eval_const(inner)?;
        match (op, &value) {
            (ast::UnaryOp::Neg, ConstValue::Int(v)) => Some(ConstValue::Int(v.wrapping_neg())),
            (ast::UnaryOp::Neg, ConstValue::Float(v)) => Some(ConstValue::Float(-v)),
            (ast::UnaryOp::Pos, ConstValue::Int(_) | ConstValue::Float(_)) => Some(value),
            (ast::UnaryOp::BitNot, ConstValue::Int(v)) => Some(ConstValue::Int(!v)),
            (ast::UnaryOp::Not, ConstValue::Bool(v)) => Some(ConstValue::Bool(!v)),
            _ => {
                self.const_type_error(span, op.as_str(), &value, &value);
                None
            }
        }
    }

    fn eval_const_bool_op(
        &mut self,
        op: ast::BoolOp,
        lhs: &ast::Expr,
        rhs: &ast::Expr,
        span: Span,
    ) -> Option<ConstValue> {
        let a = self.eval_const(lhs)?;
        // `False and x` / `True or x` never evaluate `x`, as at run time.
        let decided = matches!(
            (op, &a),
            (ast::BoolOp::And, ConstValue::Bool(false)) | (ast::BoolOp::Or, ConstValue::Bool(true))
        );
        let b = self.eval_const_reached(rhs, !decided)?;
        match (&a, &b) {
            (ConstValue::Bool(x), ConstValue::Bool(y)) => Some(ConstValue::Bool(match op {
                ast::BoolOp::And => *x && *y,
                ast::BoolOp::Or => *x || *y,
            })),
            _ => {
                self.const_type_error(span, op.as_str(), &a, &b);
                None
            }
        }
    }

    fn eval_const_compare(
        &mut self,
        left: &ast::Expr,
        tail: &[ast::CompareTail],
        span: Span,
    ) -> Option<ConstValue> {
        if let Some(value) = self.try_eval_type_compare(left, tail, span) {
            return value;
        }
        // A chain holds when every link does, and stops at the first link that
        // does not (DESIGN §3.6): the operands after it are checked but never
        // evaluated, as at run time.
        let mut lhs = self.eval_const(left)?;
        let mut holds = true;
        for link in tail {
            let rhs = self.eval_const_reached(&link.rhs, holds)?;
            match self.const_compare(link.op, &lhs, &rhs, span)? {
                ConstValue::Bool(value) => holds = holds && value,
                other => return Some(other),
            }
            lhs = rhs;
        }
        Some(ConstValue::Bool(holds))
    }

    /// Evaluates `expr`, or — when a short-circuit means it is never reached
    /// — only checks it: an error in its value (a division by zero, say) is
    /// then not an error, while one in its types still is.
    fn eval_const_reached(&mut self, expr: &ast::Expr, reached: bool) -> Option<ConstValue> {
        if reached {
            return self.eval_const(expr);
        }
        self.const_unreached += 1;
        let value = self.eval_const(expr);
        self.const_unreached -= 1;
        value
    }

    /// Reports an error in the value of a constant expression, or, in an
    /// operand that is never evaluated, stands in a value of the right type
    /// so that the rest of the expression is still checked.
    fn const_fault(&mut self, diag: Diagnostic, stand_in: ConstValue) -> Option<ConstValue> {
        if self.const_unreached > 0 {
            return Some(stand_in);
        }
        self.error(diag);
        None
    }

    fn not_constant(&mut self, span: Span, label: &str) {
        self.error(
            Diagnostic::error("expected a constant expression")
                .with_label(span, label)
                .with_note(
                    "constants and default arguments are evaluated at compile time, \
                     see DESIGN.md section 3.3",
                ),
        );
    }

    fn const_type_error(&mut self, span: Span, op: &str, a: &ConstValue, b: &ConstValue) {
        let (x, y) = (const_type_name(a), const_type_name(b));
        self.error(
            Diagnostic::error(format!("`{op}` cannot be applied to `{x}` and `{y}`"))
                .with_label(span, "invalid constant expression"),
        );
    }

    fn const_binary(
        &mut self,
        op: ast::BinOp,
        a: &ConstValue,
        b: &ConstValue,
        rhs_is_literal_or_name: bool,
        span: Span,
    ) -> Option<ConstValue> {
        match (a, b) {
            (ConstValue::Int(x), ConstValue::Int(y)) => {
                let (x, y) = (*x, *y);
                let value = match op {
                    ast::BinOp::Add => x.wrapping_add(y),
                    ast::BinOp::Sub => x.wrapping_sub(y),
                    ast::BinOp::Mul => x.wrapping_mul(y),
                    ast::BinOp::Div => {
                        if y == 0 {
                            return self.const_fault(div_by_zero(span), ConstValue::Float(0.0));
                        }
                        return Some(ConstValue::Float(x as f64 / y as f64));
                    }
                    ast::BinOp::FloorDiv => {
                        if y == 0 {
                            return self.const_fault(div_by_zero(span), ConstValue::Int(0));
                        }
                        floor_div(x, y)
                    }
                    ast::BinOp::Mod => {
                        if y == 0 {
                            return self.const_fault(div_by_zero(span), ConstValue::Int(0));
                        }
                        floor_mod(x, y)
                    }
                    ast::BinOp::Pow => {
                        if y < 0 {
                            let diag = Diagnostic::error("negative exponent in an integer power")
                                .with_label(span, "`int ** int` needs a non-negative exponent")
                                .with_help("use `float(x) ** float(y)` for a negative exponent");
                            return self.const_fault(diag, ConstValue::Int(0));
                        }
                        int_pow(x, y)
                    }
                    ast::BinOp::BitAnd => x & y,
                    ast::BinOp::BitOr => x | y,
                    ast::BinOp::BitXor => x ^ y,
                    ast::BinOp::Shl | ast::BinOp::Shr => {
                        if y < 0 {
                            let diag = Diagnostic::error("negative shift amount")
                                .with_label(span, "a shift amount must not be negative");
                            return self.const_fault(diag, ConstValue::Int(0));
                        }
                        let amount = y.min(63) as u32;
                        if op == ast::BinOp::Shl {
                            if y > 63 { 0 } else { x.wrapping_shl(amount) }
                        } else {
                            x >> amount
                        }
                    }
                };
                Some(ConstValue::Int(value))
            }
            (ConstValue::Float(x), ConstValue::Float(y)) => {
                let (x, y) = (*x, *y);
                let value = match op {
                    ast::BinOp::Add => x + y,
                    ast::BinOp::Sub => x - y,
                    ast::BinOp::Mul => x * y,
                    ast::BinOp::Div => x / y,
                    ast::BinOp::FloorDiv => (x / y).floor(),
                    ast::BinOp::Mod => x - y * (x / y).floor(),
                    ast::BinOp::Pow => match rhs_is_literal_or_name
                        .then(|| special_float_pow_exp(y))
                        .flatten()
                    {
                        Some(FloatPowSpecial::Sqrt) => x.sqrt(),
                        Some(FloatPowSpecial::Square) => x * x,
                        None => libm::pow(x, y),
                    },
                    _ => {
                        self.const_type_error(span, op.as_str(), a, b);
                        return None;
                    }
                };
                Some(ConstValue::Float(value))
            }
            (ConstValue::Str(x), ConstValue::Str(y)) if op == ast::BinOp::Add => {
                Some(ConstValue::Str(format!("{x}{y}")))
            }
            _ => {
                self.const_type_error(span, op.as_str(), a, b);
                None
            }
        }
    }

    fn const_compare(
        &mut self,
        op: ast::CmpOp,
        a: &ConstValue,
        b: &ConstValue,
        span: Span,
    ) -> Option<ConstValue> {
        let ordering = match (a, b) {
            (ConstValue::Int(x), ConstValue::Int(y)) => x.partial_cmp(y),
            (ConstValue::Float(x), ConstValue::Float(y)) => x.partial_cmp(y),
            (ConstValue::Str(x), ConstValue::Str(y)) => x.partial_cmp(y),
            (ConstValue::Bool(x), ConstValue::Bool(y)) => x.partial_cmp(y),
            _ => {
                self.const_type_error(span, op.as_str(), a, b);
                return None;
            }
        };
        use std::cmp::Ordering;
        let value = match (op, ordering) {
            (ast::CmpOp::Eq, o) => o == Some(Ordering::Equal),
            (ast::CmpOp::Ne, o) => o != Some(Ordering::Equal),
            (ast::CmpOp::Lt, Some(o)) => o == Ordering::Less,
            (ast::CmpOp::Le, Some(o)) => o != Ordering::Greater,
            (ast::CmpOp::Gt, Some(o)) => o == Ordering::Greater,
            (ast::CmpOp::Ge, Some(o)) => o != Ordering::Less,
            (_, None) => false,
            _ => {
                self.unsupported(span, "the `is` operator", "M3");
                return None;
            }
        };
        Some(ConstValue::Bool(value))
    }
}

/// The error for a division by zero in a constant expression.
fn div_by_zero(span: Span) -> Diagnostic {
    Diagnostic::error("division by zero in a constant expression")
        .with_label(span, "this divides by zero")
}

/// The name of a constant's type, for diagnostics.
fn const_type_name(value: &ConstValue) -> &'static str {
    match value {
        ConstValue::Int(_) => "int",
        ConstValue::Float(_) => "float",
        ConstValue::Bool(_) => "bool",
        ConstValue::Str(_) => "str",
        ConstValue::Unit => "None",
    }
}

/// Flooring integer division, matching the runtime lowering (DESIGN §4.3).
pub(crate) fn floor_div(a: i64, b: i64) -> i64 {
    let q = a.wrapping_div(b);
    let r = a.wrapping_rem(b);
    if r != 0 && ((r < 0) != (b < 0)) {
        q.wrapping_sub(1)
    } else {
        q
    }
}

/// Flooring integer remainder, matching the runtime lowering (DESIGN §4.3).
pub(crate) fn floor_mod(a: i64, b: i64) -> i64 {
    let r = a.wrapping_rem(b);
    if r != 0 && ((r < 0) != (b < 0)) {
        r.wrapping_add(b)
    } else {
        r
    }
}

/// Wrapping exponentiation by squaring, matching `ty_int_pow`.
pub(crate) fn int_pow(mut base: i64, mut exp: i64) -> i64 {
    let mut acc: i64 = 1;
    while exp > 0 {
        if exp & 1 == 1 {
            acc = acc.wrapping_mul(base);
        }
        exp >>= 1;
        if exp > 0 {
            base = base.wrapping_mul(base);
        }
    }
    acc
}

#[cfg(test)]
#[path = "consts_tests.rs"]
mod tests;
