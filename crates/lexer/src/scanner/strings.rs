//! String and f-string literal scanning, escapes included.

use typhoon_diag::Diagnostic;

use super::Scanner;
use crate::token::{RawFStringPart, TokenKind};

/// Where the parts of a closed f-string hole, `{expr}` or `{expr:spec}`, sit
/// in the source.
struct FStringHole {
    /// The opening `{`.
    open: usize,
    /// The start of the expression, just after the `{`.
    expr_start: usize,
    /// The end of the expression, at the `:` of the spec; `None` when there
    /// is no spec, in which case it ends at `close`.
    expr_end: Option<usize>,
    /// The start of the spec, just after its `:`.
    spec_start: Option<usize>,
    /// The closing `}`.
    close: usize,
}

impl Scanner<'_> {
    // ---------------------------------------------------------------- strings

    /// Scans a `"..."` or `'...'` string literal.
    pub(super) fn scan_string(&mut self) {
        let start = self.pos;
        let quote = self.bump().expect("caller checked the quote");
        let mut value = String::new();
        loop {
            if self.at_eof() || self.at_line_break() {
                self.unterminated(start, quote, "string literal");
                break;
            }
            match self.peek() {
                Some(c) if c == quote => {
                    self.bump();
                    break;
                }
                Some('\\') => {
                    if !self.scan_escape(&mut value) {
                        self.unterminated(start, quote, "string literal");
                        break;
                    }
                }
                Some(c) => {
                    self.bump();
                    value.push(c);
                }
                None => unreachable!("checked by at_eof"),
            }
        }
        self.emit(TokenKind::Str(value), start, self.pos);
    }

    /// Reports an unterminated string or f-string; `open` is the offset of the
    /// opening quote (of the `f` prefix's quote, not of the `f`).
    pub(super) fn unterminated(&mut self, open: usize, quote: char, what: &str) {
        let span = self.span(open, open + quote.len_utf8());
        self.error(
            Diagnostic::error(format!("unterminated {what}"))
                .with_label(span, "this string is never closed")
                .with_help(format!("add a closing `{quote}`"))
                .with_note("typhoon string literals may not span multiple lines"),
        );
    }

    /// Decodes one `\...` escape into `out`. Returns `false` if the escape is
    /// cut short by the end of the line or of the input, in which case the
    /// caller reports the string as unterminated.
    fn scan_escape(&mut self, out: &mut String) -> bool {
        let start = self.pos;
        self.bump(); // the backslash
        if self.at_eof() || self.at_line_break() {
            return false;
        }
        let Some(c) = self.bump() else { return false };
        match c {
            'n' => out.push('\n'),
            't' => out.push('\t'),
            'r' => out.push('\r'),
            '0' => out.push('\0'),
            '\\' => out.push('\\'),
            '"' => out.push('"'),
            '\'' => out.push('\''),
            'x' => self.scan_hex_escape(start, out),
            'u' => self.scan_unicode_escape(start, out),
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
                out.push(other);
            }
        }
        true
    }

    /// Decodes `\xNN`; the cursor is just after the `x`.
    fn scan_hex_escape(&mut self, start: usize, out: &mut String) {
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
            out.push(char::from_u32(value).expect("0x00..=0xff is always a scalar value"));
            return;
        }
        let span = self.span(start, self.pos);
        self.error(
            Diagnostic::error("invalid `\\x` escape")
                .with_label(span, "expected two hexadecimal digits after `\\x`")
                .with_help("write `\\x41` for `A`"),
        );
        if digits == 1 {
            out.push(char::from_u32(value).expect("0x0..=0xf is always a scalar value"));
        }
    }

    /// Decodes `\u{XXXX}`; the cursor is just after the `u`.
    fn scan_unicode_escape(&mut self, start: usize, out: &mut String) {
        if !self.eat('{') {
            let span = self.span(start, self.pos);
            self.error(
                Diagnostic::error("invalid `\\u` escape")
                    .with_label(span, "expected `{` after `\\u`")
                    .with_help("write `\\u{1f600}`"),
            );
            return;
        }
        let mut value: u32 = 0;
        let mut digits = 0;
        let mut too_long = false;
        while let Some(c) = self.peek() {
            let Some(d) = c.to_digit(16) else { break };
            self.bump();
            digits += 1;
            if digits <= 6 {
                value = value * 16 + d;
            } else {
                too_long = true;
            }
        }
        if !self.eat('}') {
            let span = self.span(start, self.pos);
            self.error(
                Diagnostic::error("unterminated `\\u` escape")
                    .with_label(span, "expected `}` to close this escape")
                    .with_help("write `\\u{1f600}`"),
            );
            return;
        }
        let span = self.span(start, self.pos);
        if digits == 0 {
            self.error(
                Diagnostic::error("empty `\\u` escape")
                    .with_label(span, "expected between one and six hexadecimal digits")
                    .with_help("write `\\u{41}` for `A`"),
            );
            return;
        }
        if too_long || digits > 6 {
            self.error(
                Diagnostic::error("overlong `\\u` escape")
                    .with_label(span, "expected at most six hexadecimal digits")
                    .with_note("the largest scalar value is `\\u{10ffff}`"),
            );
            return;
        }
        match char::from_u32(value) {
            Some(c) => out.push(c),
            None => self.error(
                Diagnostic::error("invalid unicode scalar value in `\\u` escape")
                    .with_label(span, "not a valid unicode scalar value")
                    .with_note("values `d800..=dfff` and above `10ffff` are not scalar values"),
            ),
        }
    }

    // -------------------------------------------------------------- f-strings

    /// Scans an `f"..."` / `f'...'` literal into [`RawFStringPart`]s.
    pub(super) fn scan_fstring(&mut self) {
        let start = self.pos;
        self.bump(); // `f`
        let open = self.pos;
        let quote = self.bump().expect("caller checked the quote");
        let mut parts = Vec::new();
        let mut literal = String::new();
        let mut literal_start = self.pos;
        // Where the trailing literal run ends: the closing quote, the line
        // break, or wherever recovery stopped.
        let content_end;
        loop {
            if self.at_eof() || self.at_line_break() {
                content_end = self.pos;
                self.unterminated(open, quote, "f-string literal");
                break;
            }
            match self.peek() {
                Some(c) if c == quote => {
                    content_end = self.pos;
                    self.bump();
                    break;
                }
                Some('{') if self.peek_nth(1) == Some('{') => {
                    self.pos += 2;
                    literal.push('{');
                }
                Some('}') if self.peek_nth(1) == Some('}') => {
                    self.pos += 2;
                    literal.push('}');
                }
                Some('}') => {
                    let at = self.pos;
                    self.bump();
                    let span = self.span(at, self.pos);
                    self.error(
                        Diagnostic::error("single `}` is not allowed in an f-string")
                            .with_label(span, "unmatched `}`")
                            .with_help("write `}}` for a literal brace"),
                    );
                    literal.push('}');
                }
                Some('{') => {
                    self.push_literal(&mut parts, &mut literal, literal_start, self.pos);
                    let keep_going = self.scan_fstring_hole(&mut parts, quote);
                    literal_start = self.pos;
                    if !keep_going {
                        content_end = self.pos;
                        break;
                    }
                }
                Some('\\') => {
                    if !self.scan_escape(&mut literal) {
                        content_end = self.pos;
                        self.unterminated(open, quote, "f-string literal");
                        break;
                    }
                }
                Some(c) => {
                    self.bump();
                    literal.push(c);
                }
                None => unreachable!("checked by at_eof"),
            }
        }
        self.push_literal(&mut parts, &mut literal, literal_start, content_end);
        self.emit(TokenKind::FString(parts), start, self.pos);
    }

    /// Flushes the accumulated literal text of an f-string, if any. The run
    /// covers `start..end` in the source.
    fn push_literal(
        &self,
        parts: &mut Vec<RawFStringPart>,
        value: &mut String,
        start: usize,
        end: usize,
    ) {
        if value.is_empty() {
            return;
        }
        parts.push(RawFStringPart::Literal {
            value: std::mem::take(value),
            span: self.span(start, end),
        });
    }

    /// Scans one `{expr}` / `{expr:spec}` hole. The cursor is on the `{`.
    /// Returns `false` if the enclosing f-string must be abandoned.
    fn scan_fstring_hole(&mut self, parts: &mut Vec<RawFStringPart>, quote: char) -> bool {
        let open = self.pos;
        self.bump(); // `{`
        let expr_start = self.pos;
        let mut expr_end = None;
        let mut spec_start = None;
        let mut depth = 0u32;
        let close;
        loop {
            if self.at_eof() || self.at_line_break() {
                let span = self.span(open, open + 1);
                self.error(
                    Diagnostic::error("unterminated f-string hole")
                        .with_label(span, "this `{` is never closed")
                        .with_help("add a closing `}`"),
                );
                return false;
            }
            let Some(c) = self.peek() else { return false };
            if c == quote {
                let span = self.span(self.pos, self.pos + c.len_utf8());
                let hole = self.span(open, open + 1);
                self.bump();
                self.error(
                    Diagnostic::error(
                        "nested quotes of the same kind are not supported in f-strings",
                    )
                    .with_label(span, "this quote ends the f-string")
                    .with_secondary(hole, "inside this hole")
                    .with_help("use a different quote style inside the braces"),
                );
                return false;
            }
            match c {
                '"' | '\'' => {
                    if !self.skip_nested_string(c) {
                        continue;
                    }
                }
                '(' | '[' | '{' => {
                    depth += 1;
                    self.bump();
                }
                ')' | ']' => {
                    depth = depth.saturating_sub(1);
                    self.bump();
                }
                '}' => {
                    if depth == 0 {
                        close = self.pos;
                        self.bump();
                        break;
                    }
                    depth -= 1;
                    self.bump();
                }
                ':' if depth == 0 && spec_start.is_none() => {
                    expr_end = Some(self.pos);
                    self.bump();
                    spec_start = Some(self.pos);
                }
                _ => {
                    self.bump();
                }
            }
        }

        let hole = FStringHole {
            open,
            expr_start,
            expr_end,
            spec_start,
            close,
        };
        self.finish_fstring_hole(parts, hole);
        true
    }

    /// Pushes the [`RawFStringPart::Expr`] of `hole`, which ends at
    /// `self.pos` (its closing `}` has just been consumed), or reports its
    /// expression as empty. The enclosing f-string goes on either way.
    fn finish_fstring_hole(&mut self, parts: &mut Vec<RawFStringPart>, hole: FStringHole) {
        let raw_end = hole.expr_end.unwrap_or(hole.close);
        let raw = &self.src[hole.expr_start..raw_end];
        if raw.trim().is_empty() {
            let span = self.span(hole.open, self.pos);
            self.error(
                Diagnostic::error("empty expression in f-string")
                    .with_label(span, "this hole has no expression")
                    .with_help("write an expression between `{` and `}`, or `{{` for a brace"),
            );
            return;
        }
        // Surrounding whitespace is trimmed off `text` and its span together,
        // so that re-lexing the text does not start with an `Indent`.
        let text = raw.trim();
        let text_start = hole.expr_start + (raw.len() - raw.trim_start().len());
        let text_end = text_start + text.len();
        let (spec, spec_span) = match hole.spec_start {
            Some(at) => (
                Some(self.src[at..hole.close].to_string()),
                Some(self.span(at, hole.close)),
            ),
            None => (None, None),
        };
        parts.push(RawFStringPart::Expr {
            text: text.to_string(),
            span: self.span(text_start, text_end),
            spec,
            spec_span,
            full_span: self.span(hole.open, self.pos),
        });
    }

    /// Skips over a string literal of the *other* quote kind inside an
    /// f-string hole. Returns `false` if it ran into the end of the line, in
    /// which case the caller's loop reports the unterminated hole.
    pub(super) fn skip_nested_string(&mut self, quote: char) -> bool {
        self.bump(); // opening quote
        loop {
            if self.at_eof() || self.at_line_break() {
                return false;
            }
            match self.peek() {
                Some(c) if c == quote => {
                    self.bump();
                    return true;
                }
                Some('\\') => {
                    self.bump();
                    if self.at_eof() || self.at_line_break() {
                        return false;
                    }
                    self.bump();
                }
                _ => {
                    self.bump();
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "strings_tests.rs"]
mod tests;
