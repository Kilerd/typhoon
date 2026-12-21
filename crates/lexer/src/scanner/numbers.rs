//! Number literal scanning: decimal ints and floats, and `0x` / `0b` / `0o`
//! ints.

use typhoon_diag::{Diagnostic, Span};

use super::{Scanner, ends_an_operand, is_ident_continue, is_ident_start, quoted};
use crate::token::{Token, TokenKind};

impl Scanner<'_> {
    // ---------------------------------------------------------------- numbers

    /// Scans a number literal: `Int` or `Float`.
    pub(super) fn scan_number(&mut self) {
        let start = self.pos;
        if self.peek() == Some('0') {
            let radix = match self.peek_nth(1) {
                Some('x' | 'X') => Some(16),
                Some('b' | 'B') => Some(2),
                Some('o' | 'O') => Some(8),
                _ => None,
            };
            if let Some(radix) = radix {
                self.pos += 2;
                self.scan_radix_int(start, radix);
                return;
            }
        }
        self.scan_decimal(start);
    }

    /// Scans the digits of a `0x` / `0b` / `0o` literal; the cursor is just
    /// after the prefix, which starts at `start`.
    fn scan_radix_int(&mut self, start: usize, radix: u32) {
        let mut digits = String::new();
        let mut bad: Option<(usize, char)> = None;
        while let Some(c) = self.peek() {
            if c == '_' {
                self.bump();
                continue;
            }
            if !is_ident_continue(c) {
                break;
            }
            let at = self.pos;
            self.bump();
            if c.is_digit(radix) {
                digits.push(c);
            } else if bad.is_none() {
                bad = Some((at, c));
            }
        }
        let end = self.pos;
        let prefix = self.src[start..start + 2].to_string();
        let mut value = 0i64;
        if let Some((at, c)) = bad {
            let span = self.span(at, at + c.len_utf8());
            self.error(
                Diagnostic::error(format!("invalid digit for a base {radix} literal"))
                    .with_label(span, format!("{} is not a base {radix} digit", quoted(c))),
            );
        } else if digits.is_empty() {
            let span = self.span(start, end);
            self.error(
                Diagnostic::error(format!("missing digits after the `{prefix}` base prefix"))
                    .with_label(span, "expected at least one digit here")
                    .with_help(format!("write `{prefix}0` for zero")),
            );
        } else if let Ok(v) = i64::from_str_radix(&digits, radix) {
            value = v;
        } else if self.fold_int_min(&digits, radix, start, end) {
            return;
        } else {
            let span = self.span(start, end);
            self.error(int_too_large(span));
        }
        self.emit(TokenKind::Int(value), start, end);
    }

    /// Folds a leading unary minus into the literal `9223372036854775808`.
    ///
    /// `i64::MIN` has no positive counterpart, so `-9223372036854775808` can
    /// only be written by treating the sign as part of the literal — Python
    /// has no negative literals and the magnitude alone does not fit. The fold
    /// happens here, and only for this one magnitude, so that no other literal
    /// changes shape: in particular `-2 ** 2` keeps parsing as `-(2 ** 2)`
    /// because `2` is not `i64::MIN`'s magnitude.
    ///
    /// Returns whether the literal, which ends at `end`, was emitted: as an
    /// [`TokenKind::Int`] holding [`i64::MIN`] that replaces the previous `-`
    /// and takes its line-start mark, or, when a `}` comes before that `-`,
    /// as a [`TokenKind::IntMinMagnitude`] after it that the parser folds
    /// (RFC-0015 §4.2 #5): after a block statement the `-` starts a new
    /// statement, after a `dict` or `set` literal it is binary, and only the
    /// parser knows which. The `-` must be in prefix position:
    /// `a - 9223372036854775808` is still out of range.
    fn fold_int_min(&mut self, digits: &str, radix: u32, start: usize, end: usize) -> bool {
        if u128::from_str_radix(digits, radix) != Ok(1u128 << 63) {
            return false;
        }
        let end_at = self.abs(end);
        let Some((last, before)) = self.tokens.split_last_mut() else {
            return false;
        };
        if last.kind != TokenKind::Minus {
            return false;
        }
        let before = before.last().map(|t| &t.kind);
        if before == Some(&TokenKind::RBrace) {
            self.emit(TokenKind::IntMinMagnitude, start, end);
            return true;
        }
        if before.is_some_and(ends_an_operand) {
            return false;
        }
        let span = Span::new(last.span.file, last.span.start, end_at);
        *last = Token::new(TokenKind::Int(i64::MIN), span).with_line_start(last.line_start);
        // The literal took the place of a token, so a line break between the
        // sign and the digits marks nothing after them (RFC-0015 §4.2 #2).
        self.at_line_start = false;
        true
    }

    /// Consumes decimal digits and `_` separators, pushing the digits into
    /// `out`. Returns how many digits were pushed.
    pub(super) fn take_digits(&mut self, out: &mut String) -> usize {
        let mut count = 0;
        while let Some(c) = self.peek() {
            if c == '_' {
                self.bump();
            } else if c.is_ascii_digit() {
                self.bump();
                out.push(c);
                count += 1;
            } else {
                break;
            }
        }
        count
    }

    /// Scans a decimal int or float starting at `start` (the cursor is on the
    /// first digit, or on a `.` directly followed by a digit).
    fn scan_decimal(&mut self, start: usize) {
        // `norm` collects the literal without `_` separators, in a shape that
        // `str::parse` accepts even after error recovery.
        let mut norm = String::new();
        let mut is_float = false;
        let mut had_error = false;

        if self.peek() == Some('.') {
            is_float = true;
            had_error = true;
            self.bump();
            norm.push('0');
            norm.push('.');
            self.take_digits(&mut norm);
            let span = self.span(start, self.pos);
            let text = &self.src[start..self.pos];
            let help = format!("write `0{text}`");
            self.error(
                Diagnostic::error("floats must have a digit before the decimal point")
                    .with_label(span, "missing a digit before `.`")
                    .with_help(help),
            );
        } else {
            self.take_digits(&mut norm);
            // `1..2` is `1`, `..`, `2` (RFC-0008 §4.1 #1), not `1.` and `.2`.
            let dot_is_decimal_point = self.peek() == Some('.')
                && !matches!(self.peek_nth(1), Some(c) if c == '.' || is_ident_start(c));
            if dot_is_decimal_point {
                is_float = true;
                self.bump();
                norm.push('.');
                if self.take_digits(&mut norm) == 0 {
                    norm.push('0');
                    had_error = true;
                    let span = self.span(start, self.pos);
                    let text = &self.src[start..self.pos];
                    let help = format!("write `{text}0`");
                    self.error(
                        Diagnostic::error("floats must have a digit after the decimal point")
                            .with_label(span, "missing a digit after `.`")
                            .with_help(help),
                    );
                }
            }
        }

        if matches!(self.peek(), Some('e' | 'E')) {
            self.scan_exponent(&mut norm, &mut is_float, &mut had_error);
        }

        // A literal may not be glued to an identifier: `123abc`.
        if matches!(self.peek(), Some(c) if is_ident_continue(c)) {
            self.reject_suffix(had_error);
        }

        let end = self.pos;
        let kind = if is_float {
            TokenKind::Float(norm.parse::<f64>().unwrap_or(0.0))
        } else {
            match norm.parse::<i64>() {
                Ok(value) => TokenKind::Int(value),
                Err(_) if self.fold_int_min(&norm, 10, start, end) => return,
                Err(_) => {
                    let span = self.span(start, end);
                    self.error(int_too_large(span));
                    TokenKind::Int(0)
                }
            }
        };
        self.emit(kind, start, end);
    }

    /// Scans the exponent of a decimal literal into `norm`; the cursor is on
    /// the `e` or `E`. Marks the literal as a float, and as having an error
    /// when the exponent has no digits.
    fn scan_exponent(&mut self, norm: &mut String, is_float: &mut bool, had_error: &mut bool) {
        let exp_start = self.pos;
        let mut look = self.pos + 1;
        let sign = match self.byte_at(look) {
            Some(b'+') => {
                look += 1;
                Some('+')
            }
            Some(b'-') => {
                look += 1;
                Some('-')
            }
            _ => None,
        };
        let has_digits = matches!(self.byte_at(look), Some(b) if b.is_ascii_digit());
        self.pos = look;
        *is_float = true;
        if has_digits {
            norm.push('e');
            if let Some(sign) = sign {
                norm.push(sign);
            }
            self.take_digits(norm);
        } else {
            *had_error = true;
            let span = self.span(exp_start, self.pos);
            self.error(
                Diagnostic::error("expected at least one digit in the exponent")
                    .with_label(span, "this exponent has no digits")
                    .with_help("write `1e10` or `1e-3`"),
            );
        }
    }

    /// Consumes the identifier characters glued to a numeric literal (the
    /// cursor is on the first one) and reports them, unless the literal
    /// already has an error.
    fn reject_suffix(&mut self, had_error: bool) {
        let suffix_start = self.pos;
        while matches!(self.peek(), Some(c) if is_ident_continue(c)) {
            self.bump();
        }
        if !had_error {
            let span = self.span(suffix_start, self.pos);
            let suffix = &self.src[suffix_start..self.pos];
            let message = format!("invalid suffix `{suffix}` on a numeric literal");
            self.error(
                Diagnostic::error(message)
                    .with_label(span, "invalid suffix")
                    .with_help("typhoon has no literal suffixes; separate them with a space"),
            );
        }
    }
}

/// The diagnostic for an integer literal that does not fit in an `int`.
///
/// The lexer reports it for every such literal but one: the parser reports it
/// for a [`TokenKind::IntMinMagnitude`] after a binary `-` (RFC-0015 §4.2 #5).
pub fn int_too_large(span: Span) -> Diagnostic {
    Diagnostic::error("integer literal is too large for `int`")
        .with_label(span, "does not fit in a 64-bit signed integer")
        .with_note("`int` is a 64-bit signed integer, see DESIGN 1.4")
}
