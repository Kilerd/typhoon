//! Shared argument-checking helpers for built-in methods and standard library
//! calls (arity, keyword rejection, fixed types, and `bytes | str` leading
//! parameters).

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use crate::check::Checker;
use crate::hir;
use crate::types::TypeId;

impl Checker<'_> {
    /// Validates that a single-argument builtin call received exactly 1
    /// argument, returning its AST expression before checking it so callers
    /// such as `ord("a")` can inspect literals first.
    pub(crate) fn one_arg_ast<'a>(
        &mut self,
        builtin: &str,
        args: &'a [ast::Arg],
        span: Span,
    ) -> Option<&'a ast::Expr> {
        if args.len() != 1 {
            for arg in args {
                self.check_expr(&arg.value);
            }
            self.error(
                Diagnostic::error(format!(
                    "`{builtin}` takes 1 argument but {} were supplied",
                    args.len()
                ))
                .with_label(span, "wrong number of arguments"),
            );
            return None;
        }
        Some(&args[0].value)
    }

    /// Validates that `args` has no keyword arguments and exactly `expected_len`
    /// positional arguments, checking every argument expression on error so
    /// secondary diagnostics still surface.
    fn check_positional_arity(
        &mut self,
        receiver: &str,
        method: &str,
        args: &[ast::Arg],
        expected_len: usize,
        span: Span,
    ) -> bool {
        if let Some(kw) = args.iter().find(|a| a.name.is_some()) {
            for arg in args {
                self.check_expr(&arg.value);
            }
            self.error(
                Diagnostic::error(format!(
                    "`{receiver}.{method}` does not take keyword arguments"
                ))
                .with_label(kw.span, "unexpected keyword argument"),
            );
            return false;
        }
        if args.len() != expected_len {
            for arg in args {
                self.check_expr(&arg.value);
            }
            self.error(
                Diagnostic::error(format!(
                    "`{receiver}.{method}` takes {expected_len} argument{} but {} {} supplied",
                    if expected_len == 1 { "" } else { "s" },
                    args.len(),
                    if args.len() == 1 { "was" } else { "were" }
                ))
                .with_label(span, "wrong number of arguments"),
            );
            return false;
        }
        true
    }

    /// Checks a slice of positional arguments against `wanted`, appending each
    /// coerced expression into `into` and returning whether all matched.
    fn check_typed_args(
        &mut self,
        args: &[ast::Arg],
        wanted: &[TypeId],
        into: &mut Vec<hir::Expr>,
    ) -> bool {
        let mut ok = true;
        for (arg, want) in args.iter().zip(wanted) {
            let value = self.check_expr_hint(&arg.value, Some(*want));
            if !self.assignable(*want, value.ty) {
                self.mismatch(value.span, *want, value.ty);
                ok = false;
                continue;
            }
            into.push(self.coerce(value, *want));
        }
        ok
    }

    /// Checks the fixed argument list of a builtin method, returning the
    /// checked arguments when the arity and types match.
    pub(crate) fn builtin_args(
        &mut self,
        receiver: &str,
        method: &str,
        args: &[ast::Arg],
        wanted: &[TypeId],
        span: Span,
    ) -> Option<Vec<hir::Expr>> {
        if !self.check_positional_arity(receiver, method, args, wanted.len(), span) {
            return None;
        }
        let mut checked = Vec::with_capacity(args.len());
        self.check_typed_args(args, wanted, &mut checked)
            .then_some(checked)
    }

    /// Checks a single `bytes | str` positional parameter (RFC-0009 §4.4 #1,
    /// RFC-0010 §4.1 #2).
    pub(crate) fn check_bytes_or_str_arg(
        &mut self,
        receiver: &str,
        method: &str,
        args: &[ast::Arg],
        span: Span,
    ) -> Option<hir::Expr> {
        self.check_bytes_or_str_plus_args(receiver, method, args, &[], span)?
            .into_iter()
            .next()
    }

    /// Checks a `bytes | str` leading positional argument followed by fixed
    /// typed positional arguments (RFC-0009 §4.4 #1, RFC-0013 §4.4 #3).
    pub(crate) fn check_bytes_or_str_plus_args(
        &mut self,
        receiver: &str,
        method: &str,
        args: &[ast::Arg],
        tail_wanted: &[TypeId],
        span: Span,
    ) -> Option<Vec<hir::Expr>> {
        let expected_len = 1 + tail_wanted.len();
        if !self.check_positional_arity(receiver, method, args, expected_len, span) {
            return None;
        }
        let mut checked = Vec::with_capacity(expected_len);
        let mut ok = true;
        let first = self.check_expr(&args[0].value);
        if first.ty == TypeId::ERROR || first.ty == TypeId::BYTES || first.ty == TypeId::STR {
            checked.push(first);
        } else {
            let found = self.types.name(first.ty);
            self.error(
                Diagnostic::error(format!("expected `bytes` or `str`, found `{found}`"))
                    .with_label(
                        first.span,
                        format!("expected `bytes` or `str`, found `{found}`"),
                    ),
            );
            ok = false;
        }
        let tail_ok = self.check_typed_args(&args[1..], tail_wanted, &mut checked);
        (ok && tail_ok).then_some(checked)
    }
}
