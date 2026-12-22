//! Parsing of type expressions (DESIGN 3.9, 3.10, 4.1).
//!
//! In type context a `<` *always* opens a type-argument list, so no
//! speculation is needed here; the ambiguity only exists in expressions.

use typhoon_ast::{Ident, Path, TypeExpr, TypeExprKind};
use typhoon_diag::Span;
use typhoon_lexer::TokenKind;

use crate::parser::Parser;

impl Parser<'_> {
    /// Parses a type, reporting `expected a type` and returning an
    /// [`TypeExprKind::Error`] node when the tokens are not a type.
    pub(crate) fn parse_type(&mut self) -> TypeExpr {
        let cp = self.checkpoint();
        match self.try_parse_type() {
            Some(ty) => ty,
            None => {
                self.rewind(cp);
                let span = self.span();
                self.expected("a type");
                TypeExpr::new(TypeExprKind::Error, span)
            }
        }
    }

    /// Parses a type, returning `None` (with tokens possibly consumed, so the
    /// caller must rewind) when the tokens do not form a type.
    pub(crate) fn try_parse_type(&mut self) -> Option<TypeExpr> {
        let first = self.try_parse_type_atom()?;
        if !self.at(&TokenKind::Pipe) {
            return Some(first);
        }
        let mut members = vec![first];
        while self.eat(&TokenKind::Pipe) {
            members.push(self.try_parse_type_atom()?);
        }
        let span = members[0].span.merge(members[members.len() - 1].span);
        Some(TypeExpr::new(TypeExprKind::Union(members), span))
    }

    /// Parses a type without `|`, like [`Parser::try_parse_type`].
    pub(crate) fn try_parse_type_atom(&mut self) -> Option<TypeExpr> {
        let start = self.span();
        match self.kind().clone() {
            TokenKind::None => {
                self.bump();
                Some(TypeExpr::new(TypeExprKind::None, start))
            }
            TokenKind::Ident(name) => {
                self.bump();
                // RFC-0005: a qualified type, `geo.Point`.
                let mut segments = vec![Ident::new(name, start)];
                while self.at(&TokenKind::Dot) {
                    let TokenKind::Ident(next) = self.kind_at(1).clone() else {
                        break;
                    };
                    self.bump(); // `.`
                    segments.push(Ident::new(next, self.span()));
                    self.bump();
                }
                let name = Path::new(segments);
                let mut args = Vec::new();
                if self.eat(&TokenKind::Lt) {
                    loop {
                        args.push(self.try_parse_type()?);
                        if self.eat(&TokenKind::Comma) {
                            // Speculation in a bare tuple stops at a `,`
                            // that ends a line (RFC-0015 §4.4 #7).
                            if self.comma_ended_line() {
                                return Option::None;
                            }
                            // A trailing comma is allowed: `list<int,>`.
                            if self.eat_type_args_close() {
                                break;
                            }
                            continue;
                        }
                        if self.eat_type_args_close() {
                            break;
                        }
                        return Option::None;
                    }
                    if args.is_empty() {
                        return Option::None;
                    }
                }
                Some(TypeExpr::new(
                    TypeExprKind::Named { name, args },
                    self.span_from(start),
                ))
            }
            _ => Option::None,
        }
    }

    /// Consumes the `>` that closes a type-argument list.
    ///
    /// The lexer produces `>>`, `>=` and `>>=` as single tokens, so closing a
    /// nested list such as `dict<str, list<int>>` or `list<list<int>>=[]`
    /// requires splitting them (DESIGN 3.9 point 4; RFC-0011 §4.1 #2). The
    /// replacement is undone by [`Parser::rewind`] if the surrounding
    /// speculative parse fails.
    pub(crate) fn eat_type_args_close(&mut self) -> bool {
        match self.kind() {
            TokenKind::Gt => {
                self.bump();
                true
            }
            TokenKind::GtGt => {
                let span = self.span();
                let rest = Span::new(self.file, span.start + 1, span.end);
                self.patch(TokenKind::Gt, rest);
                true
            }
            TokenKind::GtEq => {
                let span = self.span();
                let rest = Span::new(self.file, span.start + 1, span.end);
                self.patch(TokenKind::Eq, rest);
                true
            }
            TokenKind::GtGtEq => {
                let span = self.span();
                let rest = Span::new(self.file, span.start + 1, span.end);
                self.patch(TokenKind::GtEq, rest);
                true
            }
            _ => false,
        }
    }

    /// Parses `<T, U>` after a `fn` or `class` name.
    pub(crate) fn parse_generic_params(&mut self) -> Vec<typhoon_ast::GenericParam> {
        let mut generics = Vec::new();
        if !self.eat(&TokenKind::Lt) {
            return generics;
        }
        loop {
            if self.eat_type_args_close() {
                break;
            }
            if matches!(
                self.kind(),
                TokenKind::Eof | TokenKind::LBrace | TokenKind::RBrace | TokenKind::LParen
            ) {
                self.expected("`>`");
                break;
            }
            let before = self.pos();
            match self.expect_ident("a generic parameter name") {
                Some(name) => {
                    // `T: A + B` (DESIGN 3.11), `T: geo.Shape` (RFC-0005).
                    let mut bounds = Vec::new();
                    if self.eat(&TokenKind::Colon) {
                        while let Some(bound) = self.parse_path("a trait name") {
                            bounds.push(bound);
                            if !self.eat(&TokenKind::Plus) {
                                break;
                            }
                        }
                    }
                    let span = match bounds.last() {
                        Some(last) => name.span.merge(last.span()),
                        None => name.span,
                    };
                    generics.push(typhoon_ast::GenericParam { name, bounds, span });
                }
                None => {
                    if self.pos() == before {
                        self.bump();
                    }
                    continue;
                }
            }
            if self.eat(&TokenKind::Comma) {
                continue;
            }
            if self.eat_type_args_close() {
                break;
            }
            self.expected("`,` or `>`");
            break;
        }
        generics
    }
}
