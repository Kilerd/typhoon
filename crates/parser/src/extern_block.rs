//! `extern` blocks and `@link(...)` attributes (RFC-0007 §4.1).

use typhoon_ast::{ExternDecl, ExternFn, Ident, LinkAttr, TypeExpr};
use typhoon_diag::{Diagnostic, Span};
use typhoon_lexer::TokenKind;

use crate::parser::Parser;

impl Parser<'_> {
    /// Parses `@link("...")` through the end of its line, after `@` and `link`
    /// have been confirmed. `at` is the span of `@`.
    pub(crate) fn parse_link_attr(&mut self, at: Span) -> Option<LinkAttr> {
        self.bump(); // `link`
        if !self.at(&TokenKind::LParen) {
            self.expected("`(` after `@link`");
            self.sync_to_newline();
            return None;
        }
        self.bump(); // `(`
        let value = self.parse_link_attr_arg();
        let attr_span = at.merge(self.prev_span());
        match self.kind() {
            TokenKind::Newline | TokenKind::Eof => {}
            TokenKind::Extern | TokenKind::Pub => {
                let span = self.span();
                self.report(
                    Diagnostic::error("`@link(...)` must be on a line of its own")
                        .with_label(span, "start a new line before `extern`"),
                );
            }
            _ => {
                self.expected("end of line after `@link(...)`");
                self.sync_to_newline();
            }
        }
        value.map(|value| LinkAttr {
            value,
            span: attr_span,
        })
    }

    /// Parses the parenthesized string literal argument of `@link("...")`,
    /// after `(` has been consumed, through the closing `)`.
    fn parse_link_attr_arg(&mut self) -> Option<String> {
        let mut p = self.enter_expr_delim();
        let value = match p.kind().clone() {
            TokenKind::Str(text) => {
                p.bump();
                Some(text)
            }
            TokenKind::FString(_) => {
                let span = p.span();
                p.report(
                    Diagnostic::error("`@link(...)` requires a plain string literal")
                        .with_label(span, "f-strings cannot be used in `@link`")
                        .with_help("write a plain string literal, e.g. `@link(\"helper.c\")`"),
                );
                p.bump();
                None
            }
            TokenKind::RParen => {
                let span = p.error_span();
                p.report(
                    Diagnostic::error("`@link(...)` requires one string argument")
                        .with_label(span, "expected a string literal")
                        .with_help(concat!(
                            "name a C file, archive, object or system library, ",
                            "e.g. `@link(\"helper.c\")`",
                        )),
                );
                None
            }
            _ => {
                p.expected("a string literal");
                p.bump();
                None
            }
        };
        if p.eat(&TokenKind::Comma) && !p.at(&TokenKind::RParen) {
            let extra = p.span();
            p.report(
                Diagnostic::error("`@link(...)` takes exactly one string literal")
                    .with_label(extra, "unexpected second argument")
                    .with_help("put each input on its own `@link(\"...\")` line"),
            );
            while !matches!(
                p.kind(),
                TokenKind::RParen | TokenKind::LBrace | TokenKind::RBrace | TokenKind::Eof
            ) {
                p.bump();
            }
        }
        if !p.expect(&TokenKind::RParen, "`)`") {
            while !matches!(
                p.kind(),
                TokenKind::LBrace | TokenKind::RBrace | TokenKind::Eof
            ) {
                p.bump();
            }
        }
        value
    }

    /// Parses `extern Name { fn ... }` (RFC-0007 §4.1), with any `@link(...)`
    /// attributes above it starting at `attr_start`.
    pub(crate) fn parse_extern_decl(
        &mut self,
        links: Vec<LinkAttr>,
        attr_start: Option<Span>,
    ) -> Option<ExternDecl> {
        let keyword_span = self.span();
        let start = attr_start.unwrap_or(keyword_span);
        self.bump(); // `extern`
        if matches!(self.kind(), TokenKind::Str(_)) {
            let span = self.span();
            self.report(
                Diagnostic::error("an `extern` block needs a name, as in `extern libc { ... }`")
                    .with_label(span, "unexpected ABI string")
                    .with_note("the C ABI is the only one, so no ABI string is written"),
            );
            self.bump();
            if self.at(&TokenKind::LBrace) {
                self.skip_block();
            } else {
                self.sync_to_item();
            }
            return None;
        }
        let Some(name) = self.expect_ident("an extern block name") else {
            self.sync_to_item();
            return None;
        };
        if !self.expect_lbrace("the extern block header", true) {
            return Some(ExternDecl {
                is_pub: false,
                keyword_span,
                name,
                links,
                fns: Vec::new(),
                span: start.merge(self.prev_span()),
            });
        }
        let mut fns = Vec::new();
        let end = self.parse_extern_body(&mut fns);
        self.expect_stmt_end("the extern block");
        Some(ExternDecl {
            is_pub: false,
            keyword_span,
            name,
            links,
            fns,
            span: start.merge(end),
        })
    }

    /// Parses the `{ ... }` body of an `extern` block, after its `{`.
    fn parse_extern_body(&mut self, fns: &mut Vec<ExternFn>) -> Span {
        let mut p = self.enter_block_delim();
        loop {
            p.skip_newlines();
            if matches!(p.kind(), TokenKind::RBrace | TokenKind::Eof) {
                break;
            }
            let before = p.pos();
            match p.kind() {
                TokenKind::Pub if matches!(p.kind_at(1), TokenKind::Fn) => {
                    let span = p.span();
                    p.report(
                        Diagnostic::error(
                            "functions in an `extern` block take the visibility of their block",
                        )
                        .with_label(span, "remove this `pub`")
                        .with_help("write `pub extern ...` to expose the whole block"),
                    );
                    p.bump(); // `pub`
                    if let Some(func) = p.parse_extern_fn() {
                        fns.push(func);
                    }
                }
                TokenKind::Fn => {
                    if let Some(func) = p.parse_extern_fn() {
                        fns.push(func);
                    }
                }
                _ => {
                    let span = p.span();
                    p.report(
                        Diagnostic::error("an `extern` block contains only `fn` signatures")
                            .with_label(span, "expected a `fn` signature"),
                    );
                    p.recover_from_stray_header();
                }
            }
            if p.pos() == before {
                p.bump();
            }
        }
        p.expect(&TokenKind::RBrace, "`}` to close the extern block");
        p.prev_span()
    }

    /// Parses one `fn name(x: T, ...) [-> R]` signature inside an `extern` block.
    fn parse_extern_fn(&mut self) -> Option<ExternFn> {
        let start = self.span();
        self.bump(); // `fn`
        let Some(name) = self.expect_ident("a C function name") else {
            self.recover_from_stray_header();
            return None;
        };
        if self.at(&TokenKind::Lt) {
            let span = self.span();
            self.report(
                Diagnostic::error("C functions cannot be generic")
                    .with_label(span, "generic parameters are not allowed on a C function"),
            );
            self.parse_generic_params();
        }
        let params = self.parse_extern_params();
        let ret = if self.eat(&TokenKind::Arrow) {
            self.skip_newlines();
            Some(self.parse_type())
        } else {
            None
        };
        let has_body = self.at(&TokenKind::LBrace)
            || self.at(&TokenKind::Colon)
            || (self.at(&TokenKind::Newline) && matches!(self.kind_at(1), TokenKind::LBrace));
        if has_body {
            let body_span = if self.at(&TokenKind::Newline) {
                self.bump();
                self.span()
            } else {
                self.span()
            };
            self.report(
                Diagnostic::error("a function in an `extern` block has no body")
                    .with_label(body_span, "unexpected function body")
                    .with_help("write it in C and link the file with `@link(\"file.c\")`"),
            );
            if self.at(&TokenKind::LBrace) {
                self.skip_block();
            } else {
                self.sync_to_newline();
            }
            self.expect_terminator("an extern function signature");
            return Some(ExternFn {
                name,
                params,
                ret,
                span: self.span_from(start),
            });
        }
        let span = self.span_from(start);
        self.expect_terminator("an extern function signature");
        Some(ExternFn {
            name,
            params,
            ret,
            span,
        })
    }

    /// Parses `(x: T, y: U)` for an extern function signature.
    fn parse_extern_params(&mut self) -> Vec<(Ident, TypeExpr)> {
        let mut params = Vec::new();
        if !self.expect(&TokenKind::LParen, "`(` after the function name") {
            return params;
        }
        let mut p = self.enter_expr_delim();
        loop {
            if matches!(
                p.kind(),
                TokenKind::RParen
                    | TokenKind::LBrace
                    | TokenKind::RBrace
                    | TokenKind::Arrow
                    | TokenKind::Eof
            ) {
                break;
            }
            let before = p.pos();
            if let Some(param) = p.parse_extern_param() {
                params.push(param);
            }
            if p.pos() == before {
                p.bump();
            }
            if !p.eat(&TokenKind::Comma) {
                break;
            }
        }
        p.expect(&TokenKind::RParen, "`)`");
        params
    }

    /// Parses one `name: T` parameter of an extern function.
    fn parse_extern_param(&mut self) -> Option<(Ident, TypeExpr)> {
        let mut_span = self.span();
        let mutable = self.eat(&TokenKind::Mut);
        let name = self.expect_ident("a parameter name")?;
        if name.as_str() == "self" {
            self.report(
                Diagnostic::error("a C function has no `self`")
                    .with_label(name.span, "unexpected `self` parameter"),
            );
            if self.eat(&TokenKind::Colon) {
                self.parse_type();
            }
            return None;
        }
        if mutable {
            self.report(
                Diagnostic::error(format!(
                    "the parameter `{}` of an `extern` function cannot be `mut`",
                    name.as_str()
                ))
                .with_label(mut_span, "remove this `mut`"),
            );
        }
        let ty = if self.expect(&TokenKind::Colon, "`:` after the parameter name") {
            self.parse_type()
        } else {
            return None;
        };
        if self.at(&TokenKind::Eq) {
            let eq_span = self.span();
            self.bump(); // `=`
            let default = self.parse_expr();
            self.report(
                Diagnostic::error("C function parameters cannot have default values")
                    .with_label(eq_span.merge(default.span), "unexpected default value"),
            );
        }
        Some((name, ty))
    }
}
