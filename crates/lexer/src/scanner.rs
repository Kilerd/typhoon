//! The hand-written scanner.
//!
//! The scanner walks the source text once, from left to right, keeping two
//! pieces of state: the byte cursor [`Scanner::pos`] and whether the physical
//! line being scanned has produced a token yet ([`Scanner::line_has_tokens`]).
//! Everything else is local to one method.
//!
//! See the crate documentation for the token stream shape that comes out.

use typhoon_diag::{Diagnostic, Diagnostics, FileId, Span};

use crate::token::{Token, TokenKind};

/// Returns `true` if `c` can start an identifier.
fn is_ident_start(c: char) -> bool {
    c == '_' || c.is_ascii_alphabetic()
}

/// Returns `true` if `c` can continue an identifier.
fn is_ident_continue(c: char) -> bool {
    c == '_' || c.is_ascii_alphanumeric()
}

/// Renders a character for a diagnostic message, escaping control characters.
/// Whether a token can end an operand, i.e. whether a `-` after it is the
/// binary subtraction operator rather than a prefix sign.
fn ends_an_operand(kind: &TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::Ident(_)
            | TokenKind::Int(_)
            | TokenKind::Float(_)
            | TokenKind::Str(_)
            | TokenKind::Bytes(_)
            | TokenKind::FString(_)
            | TokenKind::True
            | TokenKind::False
            | TokenKind::None
            | TokenKind::RParen
            | TokenKind::RBracket
            | TokenKind::RBrace
    )
}

fn quoted(c: char) -> String {
    format!("`{}`", c.escape_debug())
}

/// The lexer state machine. Created and driven by [`crate::tokenize_fragment`].
pub(crate) struct Scanner<'a> {
    /// The text being scanned. Offsets in the produced spans are relative to
    /// this text plus [`Scanner::base`].
    src: &'a str,
    /// The file every produced span points into.
    file: FileId,
    /// Added to every offset, so that fragments (f-string holes) produce spans
    /// pointing at the enclosing file.
    base: u32,
    /// Byte offset of the cursor inside `src`; always on a `char` boundary.
    pos: usize,
    /// The tokens produced so far.
    tokens: Vec<Token>,
    /// Whether the current physical line has produced at least one token, i.e.
    /// whether it still needs a terminating [`TokenKind::Newline`].
    line_has_tokens: bool,
    /// Where diagnostics go.
    diags: &'a mut Diagnostics,
}

impl<'a> Scanner<'a> {
    /// Creates a scanner over `src`.
    pub(crate) fn new(
        file: FileId,
        src: &'a str,
        base: u32,
        diags: &'a mut Diagnostics,
    ) -> Scanner<'a> {
        Scanner {
            src,
            file,
            base,
            pos: 0,
            tokens: Vec::new(),
            line_has_tokens: false,
            diags,
        }
    }

    // ---------------------------------------------------------------- cursor

    /// The character at the cursor, if any.
    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    /// The `n`-th character after the cursor (`n == 0` is [`Scanner::peek`]).
    fn peek_nth(&self, n: usize) -> Option<char> {
        self.src[self.pos..].chars().nth(n)
    }

    /// The byte at absolute offset `at`, if any.
    fn byte_at(&self, at: usize) -> Option<u8> {
        self.src.as_bytes().get(at).copied()
    }

    /// Consumes and returns the character at the cursor.
    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += c.len_utf8();
        Some(c)
    }

    /// Consumes the character at the cursor if it is `c`.
    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(c) {
            self.pos += c.len_utf8();
            true
        } else {
            false
        }
    }

    /// Whether the whole input has been consumed.
    fn at_eof(&self) -> bool {
        self.pos >= self.src.len()
    }

    /// Whether the cursor sits on a line break (`\n` or `\r\n`). A lone `\r`
    /// is ordinary whitespace, not a line break.
    fn at_line_break(&self) -> bool {
        match self.byte_at(self.pos) {
            Some(b'\n') => true,
            Some(b'\r') => self.byte_at(self.pos + 1) == Some(b'\n'),
            _ => false,
        }
    }

    /// Consumes a `\n` or `\r\n` line break; does nothing otherwise.
    fn skip_line_break(&mut self) {
        if self.byte_at(self.pos) == Some(b'\r') && self.byte_at(self.pos + 1) == Some(b'\n') {
            self.pos += 2;
        } else if self.byte_at(self.pos) == Some(b'\n') {
            self.pos += 1;
        }
    }

    /// Absolute (file relative) offset of the local offset `offset`.
    fn abs(&self, offset: usize) -> u32 {
        let offset = u32::try_from(offset).unwrap_or(u32::MAX);
        self.base.saturating_add(offset)
    }

    /// The span of `start..end`, shifted into file coordinates.
    fn span(&self, start: usize, end: usize) -> Span {
        Span::new(self.file, self.abs(start), self.abs(end))
    }

    // ------------------------------------------------------------ diagnostics

    /// Records a diagnostic.
    fn error(&mut self, diag: Diagnostic) {
        self.diags.push(diag);
    }

    // ----------------------------------------------------------------- output

    /// Pushes a token for the current physical line.
    fn emit(&mut self, kind: TokenKind, start: usize, end: usize) {
        let span = self.span(start, end);
        self.line_has_tokens = true;
        self.tokens.push(Token::new(kind, span));
    }

    // ------------------------------------------------------------------- main

    /// Scans the whole input and returns the token stream.
    pub(crate) fn run(mut self) -> Vec<Token> {
        while self.scan_line() {}
        self.finish()
    }

    /// Scans one physical line. Returns `false` at end of input.
    fn scan_line(&mut self) -> bool {
        loop {
            self.skip_inline_whitespace();
            if self.peek() == Some('#') {
                self.skip_comment();
            }
            if self.at_eof() {
                return false;
            }
            if self.at_line_break() {
                let start = self.pos;
                self.skip_line_break();
                if self.line_has_tokens {
                    self.tokens
                        .push(Token::new(TokenKind::Newline, self.span(start, self.pos)));
                    self.line_has_tokens = false;
                }
                return true;
            }
            self.scan_token();
        }
    }

    /// Skips spaces, tabs and lone `\r` anywhere on a line.
    fn skip_inline_whitespace(&mut self) {
        loop {
            match self.byte_at(self.pos) {
                Some(b' ' | b'\t') => self.pos += 1,
                Some(b'\r') if !self.at_line_break() => self.pos += 1,
                _ => return,
            }
        }
    }

    /// Skips a `#` comment up to (but not including) the line break.
    fn skip_comment(&mut self) {
        while !self.at_eof() && !self.at_line_break() {
            self.bump();
        }
    }

    /// Emits the trailing `Newline` (if needed) and `Eof`.
    fn finish(mut self) -> Vec<Token> {
        let end = self.src.len();
        let at = self.span(end, end);
        if self.line_has_tokens {
            self.tokens.push(Token::new(TokenKind::Newline, at));
            self.line_has_tokens = false;
        }
        self.tokens.push(Token::new(TokenKind::Eof, at));
        self.tokens
    }

    // ----------------------------------------------------------------- tokens

    /// Scans a single token (or reports and skips one invalid character).
    fn scan_token(&mut self) {
        let Some(c) = self.peek() else { return };
        match c {
            'f' if matches!(self.peek_nth(1), Some('"' | '\'')) => self.scan_fstring(),
            'b' if matches!(self.peek_nth(1), Some('"' | '\'')) => self.scan_bytes(),
            c if is_ident_start(c) => self.scan_ident(),
            c if c.is_ascii_digit() => self.scan_number(),
            '"' | '\'' => self.scan_string(),
            '.' if matches!(self.peek_nth(1), Some(d) if d.is_ascii_digit()) => self.scan_number(),
            _ => self.scan_operator(),
        }
    }

    /// Scans an identifier or a keyword.
    fn scan_ident(&mut self) {
        let start = self.pos;
        while matches!(self.peek(), Some(c) if is_ident_continue(c)) {
            self.bump();
        }
        let text = &self.src[start..self.pos];
        let kind = TokenKind::keyword(text).unwrap_or_else(|| TokenKind::Ident(text.to_string()));
        self.emit(kind, start, self.pos);
    }
}

mod bytes;
mod numbers;
mod operators;
mod strings;

#[cfg(test)]
mod tests;
