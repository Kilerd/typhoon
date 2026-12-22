//! `@` inside a function body (RFC-0016 §4.2 #2, RFC-0018 §4.7): the
//! compile-time meta-primitives `@field`, `@type_name`, `@union_tag` and
//! `@compile_error`, and the iterables of `const for`. A nested `@derive`
//! or `@link` attribute is reported as before; at the top level, `@` only
//! ever starts an attribute.

use typhoon_ast::{ConstIter, Expr, ExprKind, MetaExpr, ReflectExpr, Stmt};
use typhoon_diag::{Diagnostic, Span};
use typhoon_lexer::TokenKind;

use crate::parser::Parser;

/// The meta-primitives that are expressions.
const META_PRIMITIVES: [&str; 4] = ["field", "type_name", "union_tag", "compile_error"];

/// The meta-primitives that are only the iterable of a `const for`.
const ITERABLES: [&str; 5] = [
    "fields",
    "tuple_fields",
    "variants",
    "variant_fields",
    "members",
];

impl Parser<'_> {
    /// A statement at `@`: an expression statement or a block's tail for a
    /// meta-primitive, a reported nested attribute otherwise.
    pub(crate) fn parse_at_stmt(&mut self, start: Span) -> Option<Stmt> {
        let name = self.kind_at(1).ident_name().map(str::to_string);
        match name.as_deref() {
            Some("derive" | "link") | None => self.reject_nested_attribute(),
            Some(name) if META_PRIMITIVES.contains(&name) || ITERABLES.contains(&name) => {
                let expr = self.parse_expr_or_bare_tuple();
                self.parse_stmt_after_expr(start, expr)
            }
            Some(_) => {
                self.reject_unknown_primitive_stmt();
                None
            }
        }
    }

    /// A meta-primitive in expression position, at `@`. An iterable or an
    /// unknown primitive is reported and becomes an error node.
    pub(crate) fn parse_meta_expr(&mut self) -> Expr {
        let start = self.span();
        let Some(name) = self.kind_at(1).ident_name().map(str::to_string) else {
            self.expected("an expression");
            return Expr::new(ExprKind::Error, start);
        };
        let meta = match name.as_str() {
            "field" => self.parse_field_meta(),
            "type_name" => self.parse_meta_args(|p| Some(MetaExpr::TypeName(p.parse_type()))),
            "union_tag" => self.parse_meta_args(|p| Some(MetaExpr::UnionTag(p.parse_expr()))),
            "compile_error" => {
                self.parse_meta_args(|p| Some(MetaExpr::CompileError(p.parse_expr())))
            }
            _ if ITERABLES.contains(&name.as_str()) => {
                if let Some((_, span)) = self.parse_const_iter() {
                    self.report_iterable_outside_const_for(&name, span);
                }
                None
            }
            _ => {
                let span = self.skip_unknown_primitive();
                self.report(unknown_primitive(&name, span));
                None
            }
        };
        let kind = match meta {
            Some(meta) => ExprKind::Reflect(Box::new(ReflectExpr::Meta(meta))),
            None => ExprKind::Error,
        };
        Expr::new(kind, self.span_from(start))
    }

    /// `@field(target, f)`, at `@`.
    fn parse_field_meta(&mut self) -> Option<MetaExpr> {
        self.parse_meta_args(|p| {
            let target = p.parse_expr();
            if !p.expect(&TokenKind::Comma, "`,` after the `@field` target") {
                return None;
            }
            let desc = p.expect_ident("a field descriptor name")?;
            Some(MetaExpr::Field { target, desc })
        })
    }

    /// `@name(...)`, at `@`, with `args` parsing what is between the
    /// parentheses; `None` after reporting a broken one, whose `)` is
    /// skipped to.
    fn parse_meta_args(
        &mut self,
        args: impl FnOnce(&mut Self) -> Option<MetaExpr>,
    ) -> Option<MetaExpr> {
        let name = self.kind_at(1).ident_name().unwrap_or_default().to_string();
        self.bump(); // `@`
        self.bump(); // the name
        if !self.at(&TokenKind::LParen) {
            self.expected(&format!("`(` after `@{name}`"));
            return None;
        }
        self.bump(); // `(`
        let meta = self.in_brackets(args);
        if meta.is_some() && self.eat(&TokenKind::RParen) {
            return meta;
        }
        if meta.is_some() {
            self.expected("`)`");
        }
        self.skip_to_close_paren();
        None
    }

    /// `@fields(T)`, `@tuple_fields(T)`, `@variants(T)` or
    /// `@variant_fields(v)` (RFC-0016 §4.6 #1), at `@`, with its span;
    /// `None` after reporting a broken one, or anything else.
    pub(crate) fn parse_const_iter(&mut self) -> Option<(ConstIter, Span)> {
        let start = self.span();
        let name = (self.at(&TokenKind::At))
            .then_some(self.kind_at(1))
            .and_then(TokenKind::ident_name)
            .filter(|name| ITERABLES.contains(name))
            .map(str::to_string);
        let Some(name) = name else {
            self.expected_with_help(
                "a compile-time iterable",
                "`const for` iterates over `@fields(T)`, `@tuple_fields(T)`, `@variants(T)`, \
                 `@variant_fields(v)`, or `@members(T)`",
            );
            return None;
        };
        self.bump(); // `@`
        self.bump(); // the name
        if !self.expect(&TokenKind::LParen, &format!("`(` after `@{name}`")) {
            return None;
        }
        let iter = self.in_brackets(|p| match name.as_str() {
            "variant_fields" => p
                .expect_ident("a variant descriptor name")
                .map(ConstIter::VariantFields),
            "fields" => Some(ConstIter::Fields(p.parse_type())),
            "tuple_fields" => Some(ConstIter::TupleFields(p.parse_type())),
            "members" => Some(ConstIter::Members(p.parse_type())),
            _ => Some(ConstIter::Variants(p.parse_type())),
        });
        let closed = iter.is_some() && self.expect(&TokenKind::RParen, "`)`");
        if !closed {
            self.skip_to_close_paren();
            return None;
        }
        Some((iter?, self.span_from(start)))
    }

    /// `` `@fields(...)` can only be used as the iterable of `const for` ``
    /// (RFC-0016 §4.14 #3), at the iterable `span`.
    fn report_iterable_outside_const_for(&mut self, name: &str, span: Span) {
        self.report(
            Diagnostic::error(format!(
                "`@{name}(...)` can only be used as the iterable of `const for`"
            ))
            .with_label(span, "a compile-time iterable used as a value")
            .with_help(format!(
                "iterate over it: `const for f in @{name}(...) {{ ... }}`"
            )),
        );
    }

    /// Reports `@name` at the start of a statement where `name` is neither
    /// a meta-primitive nor `derive` or `link`, and skips its line, plus a
    /// block that follows it. Above a `struct`, an `enum` or an `extern`
    /// block, `pub` or not, it says where attributes go.
    fn reject_unknown_primitive_stmt(&mut self) {
        let name = self.kind_at(1).ident_name().unwrap_or_default().to_string();
        let span = self.skip_unknown_primitive();
        self.recover_from_broken_header();
        let mut diag = unknown_primitive(&name, span);
        let decl = usize::from(self.at(&TokenKind::Pub));
        if matches!(
            self.kind_at(decl),
            TokenKind::Struct | TokenKind::Union | TokenKind::Enum | TokenKind::Extern
        ) {
            diag = diag.with_help(
                "attributes are only allowed at the top level, on the line above a `struct`, \
                 a `union`, an `enum` or an `extern` block",
            );
        }
        self.report(diag);
    }

    /// Skips `@name` and its parenthesized arguments, if any, at `@`;
    /// returns the span of `@name`.
    fn skip_unknown_primitive(&mut self) -> Span {
        let start = self.span();
        self.bump(); // `@`
        self.bump(); // the name
        let span = self.span_from(start);
        if self.at(&TokenKind::LParen) && !self.line_start() {
            self.bump();
            self.skip_to_close_paren();
        }
        span
    }

    /// Skips to just past the `)` that closes the parenthesis the parser is
    /// in. Stops early, at nesting depth 0, at a `{`, a `}`, a `;`, or the
    /// end of the file, so an unclosed `(` loses nothing after it.
    fn skip_to_close_paren(&mut self) {
        let mut depth = 0usize;
        loop {
            match self.kind() {
                TokenKind::LBrace | TokenKind::RBrace | TokenKind::Semi | TokenKind::Eof
                    if depth == 0 =>
                {
                    return;
                }
                TokenKind::Eof => return,
                TokenKind::RParen if depth == 0 => {
                    self.bump();
                    return;
                }
                TokenKind::LParen => depth += 1,
                TokenKind::RParen => depth -= 1,
                _ => {}
            }
            self.bump();
        }
    }
}

/// Whether `expr` is `@field(...)`, which may be the whole target of an
/// assignment (RFC-0016 §4.6 #3).
pub(crate) fn is_field_meta(expr: &Expr) -> bool {
    matches!(&expr.kind, ExprKind::Reflect(reflect)
        if matches!(**reflect, ReflectExpr::Meta(MetaExpr::Field { .. })))
}

/// `` unknown compile-time primitive `@name` ``, at `span`.
fn unknown_primitive(name: &str, span: Span) -> Diagnostic {
    Diagnostic::error(format!("unknown compile-time primitive `@{name}`"))
        .with_label(span, "not a compile-time primitive")
        .with_help(
            "the compile-time primitives are `@field`, `@type_name`, `@union_tag`, \
             `@compile_error`, and, as the iterable of `const for`, `@fields`, \
             `@tuple_fields`, `@variants`, `@variant_fields` and `@members`",
        )
}
