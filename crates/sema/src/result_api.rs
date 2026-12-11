//! The minimal standard API of RFC-0004 §4.6: the built-in methods of
//! `Result<T, E>`, `int.parse` / `float.parse`, and the statement-level
//! builtin `panic(msg)`.

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use crate::check::{Checker, Flow};
use crate::hir;
use crate::traits::Builtin;
use crate::types::{Type, TypeId};

impl Checker<'_> {
    /// `r.is_ok()`, `r.is_err()`, `r.unwrap()`, `r.expect(msg)`,
    /// `r.unwrap_or(default)` and `r.unwrap_err()` on a `Result`.
    pub(crate) fn check_result_method(
        &mut self,
        recv: hir::Expr,
        name: &ast::Ident,
        args: &[ast::Arg],
        span: Span,
    ) -> hir::Expr {
        let recv_name = self.types.name(recv.ty);
        let method = name.as_str();
        let wanted = match method {
            "is_ok" | "is_err" | "unwrap" | "unwrap_err" => Vec::new(),
            "expect" => vec![TypeId::STR],
            "unwrap_or" => vec![self.payload_ty(recv.ty, ast::Variant::Ok)],
            _ => {
                for arg in args {
                    self.check_expr(&arg.value);
                }
                self.error(
                    Diagnostic::error(format!("`{recv_name}` has no method `{method}`"))
                        .with_label(name.span, "unknown method")
                        .with_help(
                            "a `Result` has `is_ok`, `is_err`, `unwrap`, `expect`, \
                             `unwrap_or` and `unwrap_err`",
                        ),
                );
                return self.error_expr(span);
            }
        };
        let Some(mut checked) = self.builtin_args(&recv_name, method, args, &wanted, span) else {
            return self.error_expr(span);
        };
        let (kind, ty) = match method {
            "is_ok" | "is_err" => {
                let variant = if method == "is_ok" {
                    ast::Variant::Ok
                } else {
                    ast::Variant::Err
                };
                let kind = hir::ExprKind::IsVariant {
                    value: Box::new(recv),
                    variant,
                    negated: false,
                };
                (kind, TypeId::BOOL)
            }
            "unwrap_or" => {
                let ty = self.payload_ty(recv.ty, ast::Variant::Ok);
                let Some(default) = checked.pop() else {
                    return self.error_expr(span);
                };
                let kind = hir::ExprKind::ResultUnwrapOr {
                    value: Box::new(recv),
                    default: Box::new(default),
                };
                (kind, ty)
            }
            _ => {
                let expected = if method == "unwrap_err" {
                    ast::Variant::Err
                } else {
                    ast::Variant::Ok
                };
                if !self.unwrap_renders_other(method, recv.ty, expected, name.span) {
                    return self.error_expr(span);
                }
                let ty = self.payload_ty(recv.ty, expected);
                let kind = hir::ExprKind::ResultUnwrap {
                    value: Box::new(recv),
                    expected,
                    message: checked.pop().map(Box::new),
                };
                (kind, ty)
            }
        };
        hir::Expr { kind, ty, span }
    }

    /// Whether the panic message of `unwrap`, `expect` or `unwrap_err` can
    /// render the payload of the variant other than `expected`, which needs
    /// `Repr` (a unit payload renders as `None`).
    fn unwrap_renders_other(
        &mut self,
        method: &str,
        result: TypeId,
        expected: ast::Variant,
        at: Span,
    ) -> bool {
        let other = match expected {
            ast::Variant::Ok => ast::Variant::Err,
            ast::Variant::Err => ast::Variant::Ok,
        };
        let payload = self.payload_ty(result, other);
        if payload == TypeId::UNIT || payload == TypeId::ERROR || self.ensure_repr(payload, at) {
            return true;
        }
        if self.derive_failed_in(payload, &[Builtin::Repr]) {
            return false;
        }
        let name = self.types.name(payload);
        let fix = match self.types.get(payload) {
            Type::Struct(class) if self.is_opaque(class) => format!("add the bound `{name}: Repr`"),
            _ => "add `@derive(Repr)`".to_string(),
        };
        self.error(
            Diagnostic::error(format!("`{method}` needs `{name}` to implement `Repr`"))
                .with_label(at, format!("the panic message shows the `{other}` payload"))
                .with_help(format!("{fix}, or test the variant with `is {other}`")),
        );
        false
    }

    // -- `int.parse` / `float.parse` ---------------------------------------------

    /// The number type `base.attr` parses when it is `int.parse` or
    /// `float.parse` and no local named `int` / `float` is in scope.
    pub(crate) fn parse_target(
        &self,
        base: &ast::Expr,
        attr: &ast::Ident,
    ) -> Option<hir::NumberKind> {
        let ast::ExprKind::Name(name) = &base.kind else {
            return None;
        };
        if attr.as_str() != "parse" || self.fn_state.scope.get(name.as_str()).is_some() {
            return None;
        }
        match name.as_str() {
            "int" => Some(hir::NumberKind::Int),
            "float" => Some(hir::NumberKind::Float),
            _ => None,
        }
    }

    /// `int.parse(s)` / `float.parse(s)` (RFC-0004 §4.6 #3).
    pub(crate) fn check_parse(
        &mut self,
        kind: hir::NumberKind,
        args: &[ast::Arg],
        span: Span,
    ) -> hir::Expr {
        let (receiver, number) = match kind {
            hir::NumberKind::Int => ("int", TypeId::INT),
            hir::NumberKind::Float => ("float", TypeId::FLOAT),
        };
        let Some(mut checked) = self.builtin_args(receiver, "parse", args, &[TypeId::STR], span)
        else {
            return self.error_expr(span);
        };
        let Some(text) = checked.pop() else {
            return self.error_expr(span);
        };
        let ty = self.types.result_of(number, TypeId::STR);
        hir::Expr {
            kind: hir::ExprKind::ParseNumber {
                kind,
                text: Box::new(text),
            },
            ty,
            span,
        }
    }

    // -- `panic` ----------------------------------------------------------------

    /// The arguments of `expr` when it is a call of the builtin `panic`: no
    /// local, struct or function of that name shadows it.
    pub(crate) fn builtin_panic_args<'e>(&self, expr: &'e ast::Expr) -> Option<&'e [ast::Arg]> {
        let ast::ExprKind::Call {
            callee,
            type_args: None,
            args,
        } = &expr.kind
        else {
            return None;
        };
        let ast::ExprKind::Name(name) = &callee.kind else {
            return None;
        };
        let key = self.key_of(name);
        let shadowed = self.fn_state.scope.get("panic").is_some()
            || self.classes.contains_key(&key)
            || self.fn_index.contains_key(&key)
            || self.generics.has_fn(&key);
        (name.as_str() == "panic" && !shadowed).then_some(args.as_slice())
    }

    /// `panic(msg)` as a statement (RFC-0004 §4.6 #2): it diverges, so no
    /// `return` is needed after it.
    pub(crate) fn check_panic(
        &mut self,
        args: &[ast::Arg],
        span: Span,
    ) -> (Option<hir::Stmt>, Flow) {
        let message = match args {
            [arg] if arg.name.is_none() => Some(self.check_expr(&arg.value)),
            _ => {
                for arg in args {
                    self.check_expr(&arg.value);
                }
                self.error(
                    Diagnostic::error("`panic` takes exactly one argument, the message")
                        .with_label(span, "expected `panic(\"message\")`"),
                );
                None
            }
        };
        match message {
            Some(message) if message.ty == TypeId::STR => {
                (Some(hir::Stmt::Panic(message)), Flow::Diverges)
            }
            Some(message) => {
                self.mismatch(message.span, TypeId::STR, message.ty);
                (None, Flow::Diverges)
            }
            None => (None, Flow::Diverges),
        }
    }

    /// Reports `panic(...)` used as a value.
    pub(crate) fn panic_as_value(&mut self, args: &[ast::Arg], span: Span) -> hir::Expr {
        for arg in args {
            self.check_expr(&arg.value);
        }
        self.error(
            Diagnostic::error("`panic(...)` can only be used as a statement")
                .with_label(span, "`panic` produces no value")
                .with_help("put it on a line of its own, e.g. `if bad { panic(\"...\") }`"),
        );
        self.error_expr(span)
    }
}
