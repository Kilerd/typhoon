//! Operator and punctuation scanning, maximal munch first.

use typhoon_diag::Diagnostic;

use super::{Scanner, quoted};
use crate::token::TokenKind;

impl Scanner<'_> {
    /// Consumes `=` if present, returning `with_eq` when matched and `plain` otherwise.
    fn pick_eq(&mut self, with_eq: TokenKind, plain: TokenKind) -> TokenKind {
        self.pick('=', with_eq, plain)
    }

    /// Consumes `next` if present, returning `matched` when it was and `plain`
    /// otherwise.
    fn pick(&mut self, next: char, matched: TokenKind, plain: TokenKind) -> TokenKind {
        if self.eat(next) { matched } else { plain }
    }

    /// `!=` after its `!` (at `start`); a lone `!` is reported and yields
    /// `None`.
    fn scan_bang(&mut self, start: usize) -> Option<TokenKind> {
        if self.eat('=') {
            return Some(TokenKind::BangEq);
        }
        self.error(
            Diagnostic::error("unknown character `!`")
                .with_label(self.span(start, self.pos), "not a typhoon operator")
                .with_help("use `not` for logical negation, `!=` for inequality"),
        );
        None
    }

    /// Scans an operator or a punctuation token, maximal munch first.
    pub(super) fn scan_operator(&mut self) {
        let start = self.pos;
        let Some(c) = self.bump() else { return };
        let kind = match c {
            '+' => self.pick_eq(TokenKind::PlusEq, TokenKind::Plus),
            '-' => {
                if self.eat('=') {
                    TokenKind::MinusEq
                } else {
                    self.pick('>', TokenKind::Arrow, TokenKind::Minus)
                }
            }
            '*' => {
                if self.eat('*') {
                    self.pick_eq(TokenKind::StarStarEq, TokenKind::StarStar)
                } else {
                    self.pick_eq(TokenKind::StarEq, TokenKind::Star)
                }
            }
            '/' => {
                if self.eat('/') {
                    self.pick_eq(TokenKind::SlashSlashEq, TokenKind::SlashSlash)
                } else {
                    self.pick_eq(TokenKind::SlashEq, TokenKind::Slash)
                }
            }
            '%' => self.pick_eq(TokenKind::PercentEq, TokenKind::Percent),
            '=' => {
                if self.eat('=') {
                    TokenKind::EqEq
                } else {
                    self.pick('>', TokenKind::FatArrow, TokenKind::Eq)
                }
            }
            '!' => {
                let Some(kind) = self.scan_bang(start) else {
                    return;
                };
                kind
            }
            '<' => {
                if self.eat('=') {
                    TokenKind::LtEq
                } else if self.eat('<') {
                    self.pick_eq(TokenKind::LtLtEq, TokenKind::LtLt)
                } else {
                    TokenKind::Lt
                }
            }
            '>' => {
                if self.eat('=') {
                    TokenKind::GtEq
                } else if self.eat('>') {
                    self.pick_eq(TokenKind::GtGtEq, TokenKind::GtGt)
                } else {
                    TokenKind::Gt
                }
            }
            ':' => TokenKind::Colon,
            ',' => TokenKind::Comma,
            // A `.` before a digit was already scanned as a float.
            '.' => self.pick('.', TokenKind::DotDot, TokenKind::Dot),
            ';' => TokenKind::Semi,
            '@' => TokenKind::At,
            '?' => TokenKind::Question,
            '|' => self.pick_eq(TokenKind::PipeEq, TokenKind::Pipe),
            '&' => self.pick_eq(TokenKind::AmpEq, TokenKind::Amp),
            '^' => self.pick_eq(TokenKind::CaretEq, TokenKind::Caret),
            '~' => TokenKind::Tilde,
            '(' => TokenKind::LParen,
            '[' => TokenKind::LBracket,
            '{' => TokenKind::LBrace,
            ')' => TokenKind::RParen,
            ']' => TokenKind::RBracket,
            '}' => TokenKind::RBrace,
            other => {
                self.error(
                    Diagnostic::error(format!("unknown character {}", quoted(other)))
                        .with_label(self.span(start, self.pos), "not valid in typhoon source"),
                );
                return;
            }
        };
        self.emit(kind, start, self.pos);
    }
}
