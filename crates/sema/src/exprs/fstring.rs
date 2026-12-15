//! f-strings and their format specs.

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use super::is_scalar;
use crate::check::{Checker, a_type};
use crate::hir;
use crate::traits::Builtin;
use crate::types::TypeId;

impl Checker<'_> {
    // -- f-strings --------------------------------------------------------

    pub(super) fn check_fstring(&mut self, parts: &[ast::FStringPart], span: Span) -> hir::Expr {
        let mut out = Vec::with_capacity(parts.len());
        for part in parts {
            match part {
                ast::FStringPart::Literal { value, .. } => {
                    if !value.is_empty() {
                        out.push(hir::FStringPart::Literal(value.clone()));
                    }
                }
                ast::FStringPart::Expr {
                    expr, spec, span, ..
                } => {
                    let value = self.check_expr(expr);
                    if value.ty == TypeId::ERROR {
                        continue;
                    }
                    if value.ty == TypeId::UNIT {
                        self.error(
                            Diagnostic::error("cannot interpolate a value of type `None`")
                                .with_label(value.span, "this expression produces no value"),
                        );
                        continue;
                    }
                    // A `T | None` renders as its value or `None`, like Python;
                    // a class instance through its `__repr__` (DESIGN §3.11).
                    let scalar = is_scalar(value.ty)
                        || self.types.as_optional(value.ty).is_some_and(is_scalar)
                        || (self.types.class_of(value.ty).is_some()
                            && self.ensure_repr(value.ty, value.span));
                    // A container (or a `T | None` of one) renders exactly as
                    // `print` writes it, through `repr` (DESIGN §3.11, §4.6).
                    let container = !scalar && self.ensure_repr(value.ty, value.span);
                    if !scalar && !container && self.derive_failed_in(value.ty, &[Builtin::Repr]) {
                        continue;
                    }
                    if !scalar && !container {
                        let found = self.types.name(value.ty);
                        self.error(
                            Diagnostic::error(format!("cannot interpolate {}", a_type(&found)))
                                .with_label(value.span, format!("this is {}", a_type(&found)))
                                .with_help(
                                    "an f-string hole takes any value `print` can render; \
                                     a struct needs `__repr__` (derive or implement `Repr`), \
                                     also inside a container",
                                )
                                .with_note("see DESIGN.md sections 3.7 and 3.11"),
                        );
                        continue;
                    }
                    let Some(spec) = self.check_format_spec(spec.as_deref(), *span, value.ty)
                    else {
                        continue;
                    };
                    let value = if container {
                        let at = value.span;
                        self.repr_value(value, at)
                    } else {
                        value
                    };
                    out.push(hir::FStringPart::Value { expr: value, spec });
                }
            }
        }
        hir::Expr {
            kind: hir::ExprKind::FString(out),
            ty: TypeId::STR,
            span,
        }
    }

    /// Validates a format spec against the type of the interpolated value.
    fn check_format_spec(
        &mut self,
        spec: Option<&str>,
        span: Span,
        ty: TypeId,
    ) -> Option<hir::FormatSpec> {
        let Some(spec) = spec else {
            return Some(hir::FormatSpec::Display);
        };
        let type_error = |checker: &mut Self, wanted: &str| {
            let found = checker.types.name(ty);
            let article = if wanted == "int" { "an" } else { "a" };
            let mut diag = Diagnostic::error(format!(
                "the format spec `{spec}` requires {article} `{wanted}`, found `{found}`"
            ))
            .with_label(span, format!("this is {}", a_type(&found)));
            if wanted == "float" && ty == TypeId::INT {
                diag = diag.with_help("use `float(x)` to convert an `int` to a `float`");
            }
            checker.error(diag);
        };
        match spec {
            "d" => {
                if ty != TypeId::INT {
                    type_error(self, "int");
                    return None;
                }
                Some(hir::FormatSpec::Display)
            }
            "s" => {
                if ty != TypeId::STR {
                    type_error(self, "str");
                    return None;
                }
                Some(hir::FormatSpec::Display)
            }
            fixed if fixed.starts_with('.') && fixed.ends_with('f') => {
                let digits = &fixed[1..fixed.len() - 1];
                match digits.parse::<u32>() {
                    Ok(precision) if precision <= 32 => {
                        if ty != TypeId::FLOAT {
                            type_error(self, "float");
                            return None;
                        }
                        Some(hir::FormatSpec::Fixed(precision))
                    }
                    _ => {
                        self.error(
                            Diagnostic::error(format!("invalid format spec `{spec}`"))
                                .with_label(span, "expected `.Nf` with N between 0 and 32"),
                        );
                        None
                    }
                }
            }
            other => {
                self.error(
                    Diagnostic::error(format!("unsupported format spec `{other}`"))
                        .with_label(span, "not a supported format spec")
                        .with_note(
                            "M1 supports `{x}`, `{x:d}`, `{x:s}` and `{x:.Nf}`, \
                             see DESIGN.md section 3.7",
                        ),
                );
                None
            }
        }
    }
}
