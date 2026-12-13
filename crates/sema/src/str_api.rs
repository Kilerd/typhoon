//! The built-in methods of `str` (DESIGN §4.6). `str` is immutable, so every
//! method returns a new value.

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use crate::check::Checker;
use crate::hir;
use crate::types::TypeId;

impl Checker<'_> {
    /// `s.upper()`, `s.split(sep)` and the other methods of `str`.
    pub(crate) fn check_str_method(
        &mut self,
        recv: hir::Expr,
        name: &ast::Ident,
        args: &[ast::Arg],
        span: Span,
    ) -> hir::Expr {
        let strs = self.types.list_of(TypeId::STR);
        let (op, wanted, ret): (hir::StrMethod, Vec<TypeId>, TypeId) = match name.as_str() {
            "upper" => (hir::StrMethod::Upper, vec![], TypeId::STR),
            "lower" => (hir::StrMethod::Lower, vec![], TypeId::STR),
            "strip" => (hir::StrMethod::Strip, vec![], TypeId::STR),
            "split" => (hir::StrMethod::Split, vec![TypeId::STR], strs),
            "join" => (hir::StrMethod::Join, vec![strs], TypeId::STR),
            "startswith" => (hir::StrMethod::StartsWith, vec![TypeId::STR], TypeId::BOOL),
            "endswith" => (hir::StrMethod::EndsWith, vec![TypeId::STR], TypeId::BOOL),
            "find" => (hir::StrMethod::Find, vec![TypeId::STR], TypeId::INT),
            "replace" => (
                hir::StrMethod::Replace,
                vec![TypeId::STR, TypeId::STR],
                TypeId::STR,
            ),
            "encode" => (hir::StrMethod::Encode, vec![], TypeId::BYTES),
            "byte_len" => (hir::StrMethod::ByteLen, vec![], TypeId::INT),
            other => {
                for arg in args {
                    self.check_expr(&arg.value);
                }
                self.error(
                    Diagnostic::error(format!("`str` has no method `{other}`"))
                        .with_label(name.span, "unknown method")
                        .with_help(
                            "`str` has `upper`, `lower`, `strip`, `split`, `join`, \
                             `startswith`, `endswith`, `find`, `replace`, `encode` and `byte_len`",
                        )
                        .with_note("see DESIGN.md section 4.6"),
                );
                return self.error_expr(span);
            }
        };
        let Some(checked) = self.builtin_args("str", op.as_str(), args, &wanted, span) else {
            return self.error_expr(span);
        };
        hir::Expr {
            kind: hir::ExprKind::StrMethod {
                op,
                recv: Box::new(recv),
                args: checked,
            },
            ty: ret,
            span,
        }
    }
}
