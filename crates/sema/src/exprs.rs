//! Expression checking: synthesis of a type for every AST expression and the
//! lowering into the typed [`hir`](crate::hir).
//!
//! There are no implicit conversions (DESIGN §4.3), so every rule is
//! "synthesize both operands, then demand that they agree"; the checking
//! direction is only used to phrase the diagnostic.

mod calls;
mod compare;
mod containers;
mod fstring;
mod ops;

pub(crate) use containers::describe_fields;

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use crate::check::Checker;
use crate::hir;
use crate::types::{Type, TypeId};

impl Checker<'_> {
    /// Type-checks one expression and lowers it.
    pub(crate) fn check_expr(&mut self, expr: &ast::Expr) -> hir::Expr {
        self.check_expr_hint(expr, None)
    }

    /// Type-checks one expression against an optional expected type.
    ///
    /// Typhoon's inference is bidirectional but strictly local (DESIGN §4.4):
    /// the hint only reaches the three literals that cannot synthesize a type
    /// on their own — an empty `list` literal, a tuple whose members need
    /// widening, and `None` as a `C | None`. Everything else synthesizes and is
    /// then checked by the caller.
    pub(crate) fn check_expr_hint(
        &mut self,
        expr: &ast::Expr,
        expected: Option<TypeId>,
    ) -> hir::Expr {
        let value = self.check_expr_whole(expr, expected);
        self.complete_type(value.ty);
        value
    }

    /// [`Checker::check_expr_hint`], but for what the must-use pass still has
    /// to make of the type.
    fn check_expr_whole(&mut self, expr: &ast::Expr, expected: Option<TypeId>) -> hir::Expr {
        if !self.chain_operands.is_empty()
            && let Some(lowered) = self.chain_operand(expr, expected)
        {
            return lowered;
        }
        if let Some(call) = self.check_struct_call(expr, expected) {
            return call;
        }
        if let Some(checked) = self.check_against_hint(expr, expected) {
            return checked;
        }
        self.synthesize_expr(expr)
    }

    /// Checks the expressions that take the expected type: container
    /// literals and comprehensions, generic calls, `Result` constructors, `?`,
    /// empty constructors and `None` as a `C | None`. `None` when `expr`
    /// synthesizes its type instead.
    fn check_against_hint(
        &mut self,
        expr: &ast::Expr,
        expected: Option<TypeId>,
    ) -> Option<hir::Expr> {
        let span = expr.span;
        // A container literal checked against `T | None` is checked against `T`
        // and widened by the caller.
        let literal_hint = expected.map(|ty| self.types.as_optional(ty).unwrap_or(ty));
        let checked = match &expr.kind {
            ast::ExprKind::List(items) => self.check_list_literal(items, literal_hint, span),
            ast::ExprKind::Tuple(items) => self.check_tuple_literal(items, literal_hint, span),
            ast::ExprKind::ListComp { elem, clauses } => {
                self.check_list_comp(elem, clauses, literal_hint, span)
            }
            ast::ExprKind::SetComp { elem, clauses } => {
                self.check_set_comp(elem, clauses, literal_hint, span)
            }
            ast::ExprKind::DictComp {
                key,
                value,
                clauses,
            } => self.check_dict_comp(key, value, clauses, literal_hint, span),
            // DESIGN §3.9, §4.4: a generic call infers from the expected type too.
            ast::ExprKind::Call {
                callee,
                type_args,
                args,
            } if self.is_generic_call(callee, type_args.is_some()) => {
                self.check_generic_call(callee, type_args.as_deref(), args, expected, span)
            }
            ast::ExprKind::Dict(entries) => self.check_dict_literal(entries, literal_hint, span),
            ast::ExprKind::Set(items) => self.check_set_literal(items, literal_hint, span),
            // RFC-0004: a constructor is checked against the expected
            // `Result`, and `?` passes the expected payload type on.
            ast::ExprKind::ResultCtor { variant, value } => {
                self.check_result_ctor(*variant, value, expected, span)
            }
            ast::ExprKind::Propagate(operand) => self.check_propagate(operand, expected, span),
            ast::ExprKind::Call { args, .. } if self.empty_ctor_name(expr).is_some() => {
                let name = self.empty_ctor_name(expr).unwrap_or("set").to_string();
                self.check_empty_ctor(&name, args, literal_hint, span)
            }
            ast::ExprKind::None => return self.none_optional(expected, span),
            _ => return None,
        };
        Some(checked)
    }

    /// Synthesizes the type of an expression that does not take the expected
    /// type.
    fn synthesize_expr(&mut self, expr: &ast::Expr) -> hir::Expr {
        let span = expr.span;
        match &expr.kind {
            // The parser already reported whatever produced this node.
            ast::ExprKind::Error => self.error_expr(span),
            // Only an error leads here: the positions where an `if` or a
            // `match` is a value check it themselves (RFC-0015 §4.6 #1).
            ast::ExprKind::If { .. } | ast::ExprKind::Match { .. } => {
                self.check_misplaced_branching(expr)
            }
            ast::ExprKind::Reflect(reflect) => self.check_reflect_expr(expr, reflect),
            ast::ExprKind::Int(v) => self.lit(hir::ExprKind::Int(*v), TypeId::INT, span),
            ast::ExprKind::Float(v) => self.lit(hir::ExprKind::Float(*v), TypeId::FLOAT, span),
            ast::ExprKind::Bool(v) => self.lit(hir::ExprKind::Bool(*v), TypeId::BOOL, span),
            ast::ExprKind::Str(v) => self.lit(hir::ExprKind::Str(v.clone()), TypeId::STR, span),
            ast::ExprKind::Bytes(v) => self.bytes_lit(v, span),
            ast::ExprKind::None => self.lit(hir::ExprKind::Unit, TypeId::UNIT, span),
            ast::ExprKind::Name(name) => self.check_name(name),
            ast::ExprKind::FString(parts) => self.check_fstring(parts, span),
            ast::ExprKind::Unary { op, op_span, expr } => {
                self.check_unary(*op, *op_span, expr, span)
            }
            ast::ExprKind::Binary {
                op,
                op_span,
                lhs,
                rhs,
            } => self.check_binary(*op, *op_span, lhs, rhs, span),
            ast::ExprKind::BoolOp { op, lhs, rhs, .. } => self.check_bool_op(*op, lhs, rhs, span),
            ast::ExprKind::Compare { left, tail } => self.check_compare(left, tail, span),
            ast::ExprKind::IsVariant {
                value,
                variant,
                negated,
            } => self.check_is_variant(value, *variant, *negated, span),
            ast::ExprKind::Call {
                callee,
                type_args,
                args,
            } => {
                debug_assert!(type_args.is_none(), "handled by `check_generic_call`");
                self.check_call(callee, args, span)
            }
            ast::ExprKind::Attribute { base, attr } => self.check_attribute(base, attr, span),
            ast::ExprKind::Index { base, index } => self.check_index(base, index, span),
            ast::ExprKind::Slice { base, start, stop } => {
                self.check_slice(base, start.as_deref(), stop.as_deref(), span)
            }
            // Handled by `check_expr_hint`, with the expected type.
            ast::ExprKind::AssocCall(_)
            | ast::ExprKind::AssocValue(_)
            | ast::ExprKind::List(_)
            | ast::ExprKind::Tuple(_)
            | ast::ExprKind::ListComp { .. }
            | ast::ExprKind::SetComp { .. }
            | ast::ExprKind::DictComp { .. }
            | ast::ExprKind::Dict(_)
            | ast::ExprKind::Set(_)
            | ast::ExprKind::ResultCtor { .. }
            | ast::ExprKind::Propagate(_) => self.error_expr(span),
        }
    }

    fn lit(&self, kind: hir::ExprKind, ty: TypeId, span: Span) -> hir::Expr {
        hir::Expr { kind, ty, span }
    }

    fn none_optional(&self, expected: Option<TypeId>, span: Span) -> Option<hir::Expr> {
        let ty = expected?;
        matches!(self.types.get(ty), Type::Optional(_)).then_some(hir::Expr {
            kind: hir::ExprKind::NoneRef,
            ty,
            span,
        })
    }

    // -- names ------------------------------------------------------------

    pub(crate) fn check_name(&mut self, name: &ast::Ident) -> hir::Expr {
        let span = name.span;
        if let Some(err) = self.check_descriptor_name(name) {
            return err;
        }
        if let Some(id) = self.fn_state.scope.get(name.as_str()) {
            return self.check_local_read(id, name);
        }
        if let Some(entry) = self.consts.get(&self.key_of(name)) {
            return entry.value.to_expr(span);
        }
        if self.poisoned.contains(&self.key_of(name)) {
            return self.error_expr(span);
        }
        if self.names_fn(name) {
            self.error(
                Diagnostic::error(format!("`{}` is a function, not a value", name.as_str()))
                    .with_label(span, "functions cannot be used as values")
                    .with_help(format!("call it: `{}(...)`", name.as_str())),
            );
            return self.error_expr(span);
        }
        if is_builtin(name.as_str()) {
            self.error(
                Diagnostic::error(format!(
                    "the builtin `{}` can only be called",
                    name.as_str()
                ))
                .with_label(span, "expected a value"),
            );
            return self.error_expr(span);
        }
        if let Some(error) = self.extern_block_as_value(name) {
            return error;
        }
        if let Some(error) = self.type_as_value(name) {
            return error;
        }
        if name.as_str() == "Result" {
            return self.result_as_value(span);
        }
        self.error(
            Diagnostic::error(format!(
                "cannot find value `{}` in this scope",
                name.as_str()
            ))
            .with_label(span, "not found in this scope"),
        );
        self.error_expr(span)
    }

    fn check_local_read(&mut self, id: hir::LocalId, name: &ast::Ident) -> hir::Expr {
        let span = name.span;
        let ty = self.fn_state.locals[id.index()].ty;
        if ty == TypeId::ERROR {
            return self.error_expr(span);
        }
        if !self.fn_state.assigned.is_definite(id)
            && !(self.generics.validating && self.fn_state.reflect.saw_deferred_const)
        {
            let decl = self.fn_state.locals[id.index()].span;
            self.error(
                Diagnostic::error(format!(
                    "use of possibly-uninitialized variable `{}`",
                    name.as_str()
                ))
                .with_label(
                    span,
                    format!("`{}` may be uninitialized here", name.as_str()),
                )
                .with_secondary(decl, "it is only assigned on some paths")
                .with_note(
                    "every path reaching a read must assign the variable, \
                     see DESIGN.md section 3.4",
                ),
            );
            return self.error_expr(span);
        }
        let read = hir::Expr {
            kind: hir::ExprKind::Local(id),
            ty,
            span,
        };
        // A narrowed local reads as its payload (DESIGN §3.8, RFC-0004 §4.3 #5).
        self.narrowed_read(id, read)
    }
}

/// Whether evaluating `expr` can have no effect, so that when it runs
/// relative to its neighbours does not matter.
fn is_effect_free(expr: &hir::Expr) -> bool {
    match &expr.kind {
        hir::ExprKind::OptionalValue(inner) | hir::ExprKind::ResultPayload { value: inner, .. } => {
            matches!(inner.kind, hir::ExprKind::Local(_))
        }
        kind => matches!(
            kind,
            hir::ExprKind::Local(_)
                | hir::ExprKind::Int(_)
                | hir::ExprKind::Float(_)
                | hir::ExprKind::Bool(_)
                | hir::ExprKind::Str(_)
                | hir::ExprKind::Unit
                | hir::ExprKind::NoneRef
        ),
    }
}

/// Whether `ty` is one of the four scalars `print` and f-strings render
/// directly.
fn is_scalar(ty: TypeId) -> bool {
    matches!(ty, TypeId::INT | TypeId::FLOAT | TypeId::BOOL | TypeId::STR)
}

/// Whether `name` is one of the builtin functions of DESIGN §4.6.
pub(crate) fn is_builtin(name: &str) -> bool {
    matches!(
        name,
        "print"
            | "eprint"
            | "len"
            | "range"
            | "float"
            | "int"
            | "bool"
            | "str"
            | "bytes"
            | "ord"
            | "chr"
            | "sorted"
            | "abs"
            | "min"
            | "max"
            | "repr"
            | "hash"
            | "panic"
            | "set"
            | "list"
            | "dict"
            | "tuple"
    )
}
