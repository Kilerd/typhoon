//! Bytes literal scanning (`b"..."` and `b'...'`, RFC-0009 §4.2).

use typhoon_diag::Diagnostic;

use super::Scanner;
use crate::token::TokenKind;

impl Scanner<'_> {
    /// Scans a `b"..."` or `b'...'` bytes literal.
    pub(super) fn scan_bytes(&mut self) {
        let start = self.pos;
        self.bump(); // `b`
        let open = self.pos;
        let Some(quote) = self.bump() else {
            return;
        };
        let mut value = Vec::new();
        loop {
            if self.at_eof() || self.at_line_break() {
                self.unterminated(open, quote, "bytes literal");
                break;
            }
            match self.peek() {
                Some(c) if c == quote => {
                    self.bump();
                    break;
                }
                Some('\\') => {
                    if !self.scan_bytes_escape(&mut value, quote) {
                        self.unterminated(open, quote, "bytes literal");
                        break;
                    }
                }
                Some(c) if c.is_ascii() => {
                    self.bump();
                    value.push(c as u8);
                }
                Some(_) => {
                    let at = self.pos;
                    self.bump();
                    let span = self.span(at, self.pos);
                    self.error(
                        Diagnostic::error("non-ASCII character in a bytes literal")
                            .with_label(span, "not ASCII")
                            .with_help(
                                "write its UTF-8 bytes as `\\xNN` escapes, or use `\"...\".encode()`",
                            ),
                    );
                }
                None => unreachable!("checked by at_eof"),
            }
        }
        self.emit(TokenKind::Bytes(value), start, self.pos);
    }

    /// Decodes one `\...` escape inside a bytes literal into `out`.
    fn scan_bytes_escape(&mut self, out: &mut Vec<u8>, quote: char) -> bool {
        let start = self.pos;
        self.bump(); // the backslash
        if self.at_eof() || self.at_line_break() {
            return false;
        }
        let Some(c) = self.bump() else { return false };
        match c {
            'n' => out.push(b'\n'),
            't' => out.push(b'\t'),
            'r' => out.push(b'\r'),
            '0' => out.push(0),
            '\\' => out.push(b'\\'),
            '"' => out.push(b'"'),
            '\'' => out.push(b'\''),
            'x' => self.scan_bytes_hex_escape(start, out),
            'u' => self.reject_bytes_unicode_escape(start, quote),
            other => {
                let span = self.span(start, self.pos);
                self.error(
                    Diagnostic::error(format!(
                        "unknown character escape `\\{}`",
                        other.escape_debug()
                    ))
                    .with_label(span, "unknown escape sequence")
                    .with_help("write `\\\\` for a literal backslash"),
                );
                if other.is_ascii() {
                    out.push(other as u8);
                }
            }
        }
        true
    }

    /// Decodes `\xNN` into a single raw byte; the cursor is just after the `x`.
    fn scan_bytes_hex_escape(&mut self, start: usize, out: &mut Vec<u8>) {
        let mut value = 0u32;
        let mut digits = 0;
        while digits < 2 {
            let Some(c) = self.peek() else { break };
            let Some(d) = c.to_digit(16) else { break };
            self.bump();
            value = value * 16 + d;
            digits += 1;
        }
        if digits == 2 {
            out.push(value as u8);
            return;
        }
        let span = self.span(start, self.pos);
        self.error(
            Diagnostic::error("invalid `\\x` escape")
                .with_label(span, "expected two hexadecimal digits after `\\x`")
                .with_help("write `\\x41` for `A`"),
        );
        if digits == 1 {
            out.push(value as u8);
        }
    }

    /// Rejects `\u{...}` inside a bytes literal (RFC-0009 §4.2 #3), consuming
    /// the braced body when present so recovery does not cascade.
    fn reject_bytes_unicode_escape(&mut self, start: usize, quote: char) {
        if self.eat('{') {
            while let Some(c) = self.peek() {
                if self.at_line_break() || c == quote {
                    break;
                }
                self.bump();
                if c == '}' {
                    break;
                }
            }
        }
        let span = self.span(start, self.pos);
        self.error(
            Diagnostic::error("`\\u{...}` escapes are not allowed in a bytes literal")
                .with_label(span, "unicode escape in a bytes literal")
                .with_help(
                    "write the character's UTF-8 bytes with `\\xNN`, or use `\"\\u{e9}\".encode()`",
                ),
        );
    }
}
