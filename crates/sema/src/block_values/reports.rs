//! The diagnostics of block values that do not belong to `if` expressions:
//! a value that a discard context drops (RFC-0015 §4.10 #4), a `None`-typed
//! tail where a `T | None` is expected (#17), and a function body without a
//! value (`missing return`, #3), together with the rule that a "remove this
//! `;`" fix replaces the statement's own diagnostic (§4.9 #4).

use typhoon_ast as ast;
use typhoon_diag::Diagnostic;

use super::{Checked, Context, Discarded, NoValue, Outcome, SemiStmt, Sink};
use crate::check::Checker;
use crate::hir;
use crate::must_use::{UNUSED_RESULT, contains, discardable};
use crate::types::TypeId;

impl Checker<'_> {
    /// The context of a function body: its value is the result, or is
    /// dropped when the function returns `None` (RFC-0015 §4.5 #3).
    pub(crate) fn body_context(&self) -> Context {
        match self.fn_state.ret_ty {
            TypeId::UNIT => Context::Discard(Discarded::Return),
            ty => Context::Target { ty, returns: true },
        }
    }

    /// The checked body of the function being checked, with its value
    /// returned; a body that can reach its end without a value reports
    /// `missing return` (RFC-0015 §4.5 #6).
    pub(crate) fn finish_body(&mut self, name: &ast::Ident, mut checked: Checked) -> hir::Block {
        let ret = self.fn_state.ret_ty;
        if let Outcome::NoValue(missing) = &mut checked.outcome {
            let missing = std::mem::replace(missing, NoValue::Plain);
            let deferred = self.generics.validating && self.fn_state.reflect.saw_deferred_const;
            match missing {
                NoValue::Semi(semi) if ret == TypeId::ERROR || deferred => {
                    self.report_unused(*semi)
                }
                // A body that returns `None` is in discard context.
                _ if ret == TypeId::ERROR || ret == TypeId::UNIT || deferred => {}
                NoValue::Semi(semi) => self.report_missing_return(name, Some(*semi)),
                NoValue::Plain => self.report_missing_return(name, None),
            }
        }
        let sink = match ret {
            TypeId::UNIT => Sink::Discard,
            _ => Sink::Return,
        };
        self.store(checked, sink)
    }

    /// `` missing return in function `f` returning `T` ``; when the body
    /// ends in `e;` and `e` could be its value, the label on the `;` names
    /// the fix (RFC-0015 §4.10 #3).
    fn report_missing_return(&mut self, name: &ast::Ident, semi: Option<SemiStmt>) {
        let ret = self.fn_state.ret_ty;
        let ret_name = self.types.name(ret);
        let fn_name = self.fn_state.fn_name.clone();
        let diag = Diagnostic::error(format!(
            "missing return in function `{fn_name}` returning `{ret_name}`"
        ))
        .with_label(
            name.span,
            "this function can reach its end without returning a value",
        );
        let help = format!("add a `return <{ret_name}>` on every path");
        match semi {
            Some(semi) if self.could_be(&semi, ret) => {
                let diag = diag
                    .with_secondary(semi.semi, "help: remove this `;` to return the value")
                    .with_help(help);
                self.report_replacing(diag, &semi);
            }
            semi => {
                if let Some(semi) = semi {
                    self.report_unused(semi);
                }
                self.error(diag.with_help(help));
            }
        }
    }

    /// Reports the diagnostic that the statement of a block without a value
    /// got, now that no fix replaces it.
    pub(crate) fn report_unused(&mut self, semi: SemiStmt) {
        if let Some(diag) = semi.unused {
            self.error(diag);
        }
    }

    /// Reports `diag`, which names the "remove this `;`" fix of `semi` and
    /// so replaces the statement's own diagnostic (RFC-0015 §4.9 #4). In a
    /// template's definition-time pass, the replacement is made only for
    /// `` unused `Result` value ``, which the pass keeps; its instances then
    /// leave the statement to the definition.
    pub(crate) fn report_replacing(&mut self, diag: Diagnostic, semi: &SemiStmt) {
        let replaces_must_use = semi
            .unused
            .as_ref()
            .is_some_and(|unused| unused.message == UNUSED_RESULT);
        let must_use = &mut self.generics.must_use;
        if must_use.in_pass {
            // The pass keeps nothing else: every instance reports it.
            if !replaces_must_use {
                return;
            }
            must_use.replaced.insert(semi.stmt);
            must_use.kept.insert((diag.message.clone(), diag.span()));
        } else if must_use.replaced.contains(&semi.stmt) {
            return;
        }
        self.error(diag);
    }

    /// Reports the tail `expr` of a block in discard context when its value,
    /// `value`, is not `None` (RFC-0015 §4.5 #3, §4.10 #4). Each tail is
    /// reported once across a template's definition and its instances, and
    /// across the types a `trait` default is copied into (§4.9 #3); the
    /// definition-time pass reports only an unused `Result`.
    pub(crate) fn check_discarded_tail(
        &mut self,
        expr: &ast::Expr,
        value: &hir::Expr,
        by: Discarded,
    ) {
        let ty = value.ty;
        if ty == TypeId::UNIT || ty == TypeId::ERROR {
            return;
        }
        let result = self.types.as_result(ty).is_some();
        let must_use = &mut self.generics.must_use;
        if (must_use.in_pass && !result) || !must_use.reported.insert(value.span) {
            return;
        }
        if result {
            let diag = self.unused_result_diag(value);
            self.error(diag);
            return;
        }
        let ty_name = self.types.name(ty);
        let call = discardable(expr);
        let diag = match by {
            Discarded::Return => {
                let fn_name = self.fn_state.fn_name.clone();
                Diagnostic::error(format!(
                    "cannot return a value from function `{fn_name}`, which returns no value"
                ))
                .with_label(value.span, format!("this is a `{ty_name}` value"))
                .with_help(if call {
                    "add `;` to discard the result".to_string()
                } else {
                    format!("add `-> {ty_name}` to the signature of `{fn_name}`")
                })
            }
            _ => {
                let help = match by {
                    _ if call => "add `;` to discard the result",
                    Discarded::If => "use the `if` as a value, or remove this expression",
                    _ => "remove this expression",
                };
                Diagnostic::error(format!(
                    "the value of this {} is not used",
                    discarded_name(by)
                ))
                .with_label(value.span, format!("this `{ty_name}` value ends the block"))
                .with_help(help)
            }
        };
        self.error(diag);
    }

    /// `` `log(...)` returns no value, so it cannot be the value of this
    /// block `` (RFC-0015 §4.10 #17): the tail `expr` has type `None` where
    /// a `target` that is `T | None` is expected. The help is a fix that
    /// compiles.
    pub(crate) fn report_none_tail(&mut self, expr: &ast::Expr, target: TypeId) {
        let message = match call_text(expr) {
            Some(call) => {
                format!("`{call}` returns no value, so it cannot be the value of this block")
            }
            None => "this expression has type `None`, so it cannot be the value of this block"
                .to_string(),
        };
        let effects = contains(expr, &|e| {
            matches!(
                e.kind,
                ast::ExprKind::Call { .. }
                    | ast::ExprKind::AssocCall(_)
                    | ast::ExprKind::Propagate(_)
            )
        });
        let help = if discardable(expr) {
            "add `;` and end the block with `None`"
        } else if !effects {
            "replace it with `None`"
        } else {
            "check it explicitly, e.g. `if r is Err { ... }`, and end the block with `None`"
        };
        let target = self.types.name(target);
        self.error(
            Diagnostic::error(message)
                .with_label(
                    expr.span,
                    format!("a value of type `{target}` is expected here"),
                )
                .with_help(help),
        );
    }
}

/// How a diagnostic names what drops the value (RFC-0015 §4.10 #4).
fn discarded_name(by: Discarded) -> &'static str {
    match by {
        Discarded::Return => "function body",
        Discarded::If => "`if`",
        Discarded::While => "`while` body",
        Discarded::For => "`for` body",
        Discarded::MatchArm => "match arm",
        Discarded::ConstMatch => "`const match` arm",
        Discarded::ConstIf => "`const if`",
        Discarded::ConstFor => "`const for` body",
    }
}

/// `log(...)`, `r.unwrap(...)`: how a message names the call `expr`, when
/// it is one.
fn call_text(expr: &ast::Expr) -> Option<String> {
    match &expr.kind {
        ast::ExprKind::Call { callee, .. } => Some(format!("{}(...)", callee_text(callee)?)),
        ast::ExprKind::AssocCall(call) => {
            Some(format!("{}.{}(...)", call.target, call.method.name))
        }
        _ => None,
    }
}

/// `a.b.c` for a callee written as a dotted name.
fn callee_text(callee: &ast::Expr) -> Option<String> {
    match &callee.kind {
        ast::ExprKind::Name(name) => Some(name.name.clone()),
        ast::ExprKind::Attribute { base, attr } => {
            Some(format!("{}.{}", callee_text(base)?, attr.name))
        }
        _ => None,
    }
}
