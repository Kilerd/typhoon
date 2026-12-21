//! The RFC-0004 error-handling syntax: `Ok(value)` / `Err(value)`, the
//! postfix `?` and the `is Ok` / `is Err` variant tests.

use typhoon_ast::{Expr, ExprKind, Variant};
use typhoon_diag::{Diagnostic, Span};
use typhoon_lexer::TokenKind;

use crate::parser::Parser;

impl<'a> Parser<'a> {
    /// The variant of a variant test right after `is` or `is not`: an `Ok` or
    /// `Err` keyword not followed by `(`, so `r is Ok(1)` stays an ordinary
    /// `is` comparison (RFC-0004 §4.1 #4).
    pub(crate) fn variant_test_keyword(&self) -> Option<Variant> {
        let variant = match self.kind() {
            TokenKind::Ok => Variant::Ok,
            TokenKind::Err => Variant::Err,
            _ => return None,
        };
        (!matches!(self.kind_at(1), TokenKind::LParen)).then_some(variant)
    }

    /// `Ok(value)` / `Err(value)`, with the current token on `Ok` or `Err`.
    /// A bare keyword or any argument list other than one positional
    /// argument is reported; a lone keyword argument is still kept as the
    /// payload so that later phases check it.
    pub(crate) fn parse_result_ctor(&mut self, variant: Variant) -> Expr {
        let start = self.span();
        self.bump();
        if !self.at(&TokenKind::LParen) {
            self.report(
                Diagnostic::error(format!("expected `(` after `{variant}`"))
                    .with_label(
                        start,
                        format!("`{variant}` builds a `Result` from one value"),
                    )
                    .with_help("to test a result, write `r is Ok`"),
            );
            return Expr::new(ExprKind::Error, start);
        }
        let open = self.span();
        let mut args = self.parse_call_args();
        let span = self.span_from(start);
        let well_formed = args.len() == 1 && args[0].name.is_none();
        if !well_formed {
            let label = match args.as_slice() {
                [] => "no value given".to_string(),
                [arg] if arg.name.is_some() => "the value cannot be a keyword argument".to_string(),
                _ => format!("{} values given", args.len()),
            };
            self.report(
                Diagnostic::error(format!(
                    "`{variant}(...)` takes exactly one positional argument"
                ))
                .with_label(open.merge(span), label)
                .with_help("use `Ok(None)` for `Result<None, E>`"),
            );
        }
        if args.len() != 1 {
            return Expr::new(ExprKind::Error, span);
        }
        let value = args.swap_remove(0).value;
        Expr::new(
            ExprKind::ResultCtor {
                variant,
                value: Box::new(value),
            },
            span,
        )
    }

    /// `operand?`, with the current token on the `?`. A `?` that starts a
    /// line is reported (RFC-0004 §4.1 #4, RFC-0015 §4.4 #5); the node is
    /// still built.
    pub(crate) fn parse_propagate(&mut self, operand: Expr) -> Expr {
        let on_new_line = self.line_start();
        let span = self.span();
        self.bump();
        if on_new_line {
            self.report_question_on_new_line(span);
        }
        let whole = operand.span.merge(span);
        Expr::new(ExprKind::Propagate(Box::new(operand)), whole)
    }

    /// A `?` that starts a line, where an expression should start. It is
    /// reported, and the rest of the line is parsed as the expression.
    pub(crate) fn parse_stray_question(&mut self) -> Expr {
        let span = self.span();
        self.bump();
        self.report_question_on_new_line(span);
        if self.line_start()
            || matches!(
                self.kind(),
                TokenKind::Semi
                    | TokenKind::Eof
                    | TokenKind::RBrace
                    | TokenKind::RParen
                    | TokenKind::RBracket
                    | TokenKind::Comma
            )
        {
            return Expr::new(ExprKind::Error, span);
        }
        self.parse_primary()
    }

    fn report_question_on_new_line(&mut self, span: Span) {
        self.report(
            Diagnostic::error("a `?` must be on the same line as the expression it applies to")
                .with_label(span, "this `?` starts a new line")
                .with_help("move the `?` to the end of the previous line"),
        );
    }

    /// Finishes a comparison whose tail held an `is Ok` / `is Err` test at
    /// `test`. A variant test must be the comparison's only tail, so
    /// anything else reports one diagnostic and yields an error node.
    pub(crate) fn finish_variant_test(
        &mut self,
        left: Expr,
        test: VariantTest,
        chained: bool,
        end: Span,
    ) -> Expr {
        let span = left.span.merge(end);
        if chained {
            self.report(
                Diagnostic::error("a variant test cannot be chained")
                    .with_label(test.span, "this variant test is part of a comparison chain")
                    .with_help(
                        "test the variant on its own, e.g. `(r is Ok) == flag` \
                         or `x < y and r is Ok`",
                    ),
            );
            return Expr::new(ExprKind::Error, span);
        }
        Expr::new(
            ExprKind::IsVariant {
                value: Box::new(left),
                variant: test.variant,
                negated: test.negated,
            },
            span,
        )
    }
}

/// An `is [not] Ok` / `is [not] Err` tail seen while parsing a comparison.
#[derive(Clone, Copy)]
pub(crate) struct VariantTest {
    /// The tested variant.
    pub(crate) variant: Variant,
    /// `true` for `is not`.
    pub(crate) negated: bool,
    /// From `is` to the variant keyword.
    pub(crate) span: Span,
}
