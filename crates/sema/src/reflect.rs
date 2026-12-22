//! Compile-time reflection (RFC-0016), which parses but is not checked yet.
//!
//! [`Qualify`](crate::modules::Qualify) reports every reflection construct
//! of every function body once, generic or not, so that a template nobody
//! instantiates is rejected too. The checker then treats one as code that
//! was rejected without being checked, like a `match` too complex to check
//! (RFC-0008 §4.4 #3): a statement does not fall through, an expression has
//! the error type, and a local that one of its bodies might assign counts
//! as assigned, so that nothing it might have done is reported again.

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use crate::check::{Checker, Flow};
use crate::hir;

/// The message of the diagnostic every reflection construct gets for now.
const REFLECTION_UNSUPPORTED: &str = "compile-time reflection is not supported yet";

impl Checker<'_> {
    /// Reports the reflection statement `stmt`.
    pub(crate) fn reject_reflection_stmt(&mut self, stmt: &ast::ReflectStmt) {
        let (what, span) = match stmt {
            ast::ReflectStmt::ConstMatch(dispatch) => ("`const match`", dispatch.keyword),
            ast::ReflectStmt::ConstIf(chain) => ("`const if`", chain.keyword),
            ast::ReflectStmt::ConstFor(unrolled) => ("`const for`", unrolled.keyword),
        };
        self.reject_reflection(what, span);
    }

    /// Reports the reflection expression `expr`, which spans `span`.
    pub(crate) fn reject_reflection_expr(&mut self, expr: &ast::ReflectExpr, span: Span) {
        let (what, span) = match expr {
            ast::ReflectExpr::ConstMatch(dispatch) => ("`const match`", dispatch.keyword),
            ast::ReflectExpr::ConstIf(chain) => ("`const if`", chain.keyword),
            ast::ReflectExpr::ConstBuild(build) => ("`const build`", build.keyword),
            ast::ReflectExpr::Meta(meta) => (meta_name(meta), span),
        };
        self.reject_reflection(what, span);
    }

    /// `` compile-time reflection is not supported yet `` for `what`, at
    /// `span`.
    fn reject_reflection(&mut self, what: &str, span: Span) {
        self.error(
            Diagnostic::error(REFLECTION_UNSUPPORTED)
                .with_label(span, format!("{what} is compile-time reflection"))
                .with_note(
                    "compile-time reflection (RFC-0016) is parsed, but not checked or compiled \
                     yet",
                ),
        );
    }

    /// A reflection statement, reported already: it does not fall through.
    pub(crate) fn check_reflect_stmt(
        &mut self,
        stmt: &ast::ReflectStmt,
    ) -> (Option<hir::Stmt>, Flow) {
        self.assume_reflection_stmt_ran(stmt);
        (None, Flow::Diverges)
    }

    /// A reflection expression spanning `span`, reported already: it has
    /// the error type.
    pub(crate) fn check_reflect_expr(&mut self, expr: &ast::ReflectExpr, span: Span) -> hir::Expr {
        self.assume_reflection_expr_ran(expr);
        self.error_expr(span)
    }
}

/// The name of a meta-primitive, as written.
fn meta_name(meta: &ast::MetaExpr) -> &'static str {
    match meta {
        ast::MetaExpr::Field { .. } => "`@field`",
        ast::MetaExpr::TypeName(_) => "`@type_name`",
        ast::MetaExpr::EnumTag(_) => "`@enum_tag`",
        ast::MetaExpr::CompileError(_) => "`@compile_error`",
    }
}
