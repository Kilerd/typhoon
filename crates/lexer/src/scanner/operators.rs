//! Operator and punctuation scanning, maximal munch first.

use typhoon_diag::Diagnostic;

use super::{Scanner, quoted};
use crate::token::TokenKind;

/// The token of a punctuation character that never combines with the one
/// after it, or `None` for any other character.
fn single_char_token(c: char) -> Option<TokenKind> {
    let kind = match c {
        ':' => TokenKind::Colon,
        ',' => TokenKind::Comma,
        ';' => TokenKind::Semi,
        '@' => TokenKind::At,
        '?' => TokenKind::Question,
        '~' => TokenKind::Tilde,
        '(' => TokenKind::LParen,
        '[' => TokenKind::LBracket,
        '{' => TokenKind::LBrace,
        ')' => TokenKind::RParen,
        ']' => TokenKind::RBracket,
        '}' => TokenKind::RBrace,
        _ => return None,
    };
    Some(kind)
}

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

    /// After `c`: for `*`, `/`, `<` and `>`, consumes a second `c`, then `=`,
    /// each if present, and returns the operator they spell (`c`, `c=`, `cc`
    /// or `cc=`). For any other `c`, returns `None` and consumes nothing.
    fn pick_repeat_eq(&mut self, c: char) -> Option<TokenKind> {
        let (doubled, single) = match c {
            '*' => (
                (TokenKind::StarStarEq, TokenKind::StarStar),
                (TokenKind::StarEq, TokenKind::Star),
            ),
            '/' => (
                (TokenKind::SlashSlashEq, TokenKind::SlashSlash),
                (TokenKind::SlashEq, TokenKind::Slash),
            ),
            '<' => (
                (TokenKind::LtLtEq, TokenKind::LtLt),
                (TokenKind::LtEq, TokenKind::Lt),
            ),
            '>' => (
                (TokenKind::GtGtEq, TokenKind::GtGt),
                (TokenKind::GtEq, TokenKind::Gt),
            ),
            _ => return None,
        };
        let (with_eq, plain) = if self.eat(c) { doubled } else { single };
        Some(self.pick_eq(with_eq, plain))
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
            // A `.` before a digit was already scanned as a float.
            '.' => self.pick('.', TokenKind::DotDot, TokenKind::Dot),
            '|' => self.pick_eq(TokenKind::PipeEq, TokenKind::Pipe),
            '&' => self.pick_eq(TokenKind::AmpEq, TokenKind::Amp),
            '^' => self.pick_eq(TokenKind::CaretEq, TokenKind::Caret),
            // `*`, `/`, `<` and `>`, then the lone punctuation.
            _ => match self.pick_repeat_eq(c).or_else(|| single_char_token(c)) {
                Some(kind) => kind,
                None => {
                    self.error(
                        Diagnostic::error(format!("unknown character {}", quoted(c)))
                            .with_label(self.span(start, self.pos), "not valid in typhoon source"),
                    );
                    return;
                }
            },
        };
        self.emit(kind, start, self.pos);
    }
}

#[cfg(test)]
#[path = "operators_tests.rs"]
mod tests;
