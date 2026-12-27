//! The words and punctuation of a source file, without its comments and without
//! what its literals hold.

/// The reserved words, none of which is an identifier.
#[rustfmt::skip]
pub(super) const KEYWORDS: [&str; 39] = [
    "fn", "struct", "union", "enum", "impl", "trait", "let", "mut", "const", "pub", "extern",
    "if", "elif", "else", "while", "for", "in", "not", "and", "or", "return", "break", "continue",
    "pass", "True", "False", "None", "Ok", "Err", "is", "import", "from", "try", "except",
    "finally", "raise", "match", "case", "as",
];

/// Whether the text of a token is an identifier.
pub(super) fn is_name(text: &str) -> bool {
    text.starts_with(|c: char| c == '_' || c.is_ascii_alphabetic()) && !KEYWORDS.contains(&text)
}

/// A token, as far as they have to be told apart here: a word (a name, a keyword
/// or a number), a character of punctuation, or a literal, of which `text` is
/// only the opening quote.
#[derive(Debug, Clone, Copy)]
pub(super) struct Token<'a> {
    pub(super) text: &'a str,
    pub(super) first_on_line: bool,
}

/// The characters outside of literals and words that belong to a token.
pub(super) const PUNCTUATION: &str = "+-*/%=<>|&^~.:,;@?()[]{}";

/// A position among the tokens of a file.
pub(super) struct Cursor<'a> {
    pub(super) tokens: Vec<Token<'a>>,
    pub(super) at: usize,
}

impl<'a> Cursor<'a> {
    /// The start of `source`.
    pub(super) fn new(source: &'a str) -> Self {
        let tokens = tokens(source);
        Self { tokens, at: 0 }
    }

    /// The text of the next token.
    pub(super) fn peek(&self) -> Option<&'a str> {
        self.peek_nth(0)
    }

    /// The text of the token that comes `ahead` tokens after the next one.
    pub(super) fn peek_nth(&self, ahead: usize) -> Option<&'a str> {
        let token = self.tokens.get(self.at + ahead);
        token.map(|token| token.text)
    }

    /// Whether the next token is the first of its line.
    pub(super) fn at_line_start(&self) -> bool {
        let next = self.tokens.get(self.at);
        next.is_some_and(|token| token.first_on_line)
    }

    /// Whether the next token is one of `texts`, or there is none.
    pub(super) fn at_any(&self, texts: &[&str]) -> bool {
        self.peek().is_none_or(|text| texts.contains(&text))
    }

    /// Moves to the next token that is one of `texts`, or to the end.
    pub(super) fn skip_to(&mut self, texts: &[&str]) {
        while !self.at_any(texts) {
            self.at += 1;
        }
    }

    /// Moves past the next token if it is `text`.
    pub(super) fn eat(&mut self, text: &str) -> bool {
        let found = self.peek() == Some(text);
        self.at += usize::from(found);
        found
    }

    /// Moves past the next token if it is an identifier.
    pub(super) fn eat_name(&mut self) -> bool {
        let found = self.peek().is_some_and(is_name);
        self.at += usize::from(found);
        found
    }
}

/// Splits `source` into tokens, leaving out blanks and comments.
fn tokens(source: &str) -> Vec<Token<'_>> {
    let mut scanner = Scanner { source, pos: 0 };
    let mut tokens = Vec::new();
    let mut first_on_line = true;
    while let Some(c) = scanner.peek() {
        let mut start = scanner.pos;
        scanner.pos += c.len_utf8();
        let end = match c {
            '\n' => {
                first_on_line = true;
                continue;
            }
            ' ' | '\t' | '\r' => continue,
            '#' => {
                while scanner.bump().is_some() {}
                continue;
            }
            '"' | '\'' => {
                scanner.skip_string(c);
                start + 1
            }
            'f' | 'b' if matches!(scanner.peek(), Some('"' | '\'')) => {
                let quote = scanner.bump().unwrap_or_default();
                if c == 'f' {
                    scanner.skip_format_string(quote);
                } else {
                    scanner.skip_string(quote);
                }
                // With its letter it would look like a name.
                start += 1;
                start + 1
            }
            c if is_word(c) => {
                while scanner.peek().is_some_and(is_word) {
                    scanner.pos += 1;
                }
                scanner.pos
            }
            // `..` and `.5` have no `.` of a path.
            '.' if matches!(scanner.peek(), Some('.' | '0'..='9')) => {
                scanner.pos += 1;
                scanner.pos
            }
            c if PUNCTUATION.contains(c) => scanner.pos,
            // The compiler reports any other character and goes on without it,
            // but for the `!` of `!=`, whose `=` does as well here.
            _ => continue,
        };
        tokens.push(Token {
            text: &source[start..end],
            first_on_line: std::mem::take(&mut first_on_line),
        });
    }
    tokens
}

fn is_word(c: char) -> bool {
    c == '_' || c.is_ascii_alphanumeric()
}

/// A position in a source text.
struct Scanner<'a> {
    source: &'a str,
    pos: usize,
}

impl Scanner<'_> {
    fn peek(&self) -> Option<char> {
        self.source[self.pos..].chars().next()
    }

    /// Moves past the next character of this line and returns it; `None` at the
    /// end of the line, which also ends every comment and literal.
    fn bump(&mut self) -> Option<char> {
        let c = self.peek().filter(|&c| c != '\n')?;
        self.pos += c.len_utf8();
        Some(c)
    }

    /// Moves past the rest of a string after its opening `quote`.
    fn skip_string(&mut self, quote: char) {
        while let Some(c) = self.bump() {
            if c == quote {
                return;
            }
            if c == '\\' {
                self.bump();
            }
        }
    }

    /// Moves past the rest of an f-string after its opening `quote`.
    fn skip_format_string(&mut self, quote: char) {
        while let Some(c) = self.bump() {
            if c == quote {
                return;
            }
            match c {
                '\\' => {
                    self.bump();
                }
                '{' if self.peek() == Some('{') => self.pos += 1,
                '{' if !self.skip_hole(quote) => return,
                _ => {}
            }
        }
    }

    /// Moves past the rest of an f-string hole after its `{`. A string of the
    /// other kind of quote may stand in it, and hold `quote` or a bracket.
    /// Returns `false` when the hole is not closed: at the end of the line, or
    /// at a `quote`, which ends the f-string as well.
    fn skip_hole(&mut self, quote: char) -> bool {
        let mut depth = 0usize;
        while let Some(c) = self.bump() {
            match c {
                _ if c == quote => return false,
                '"' | '\'' => self.skip_string(c),
                '(' | '[' | '{' => depth += 1,
                '}' if depth == 0 => return true,
                ')' | ']' | '}' => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
        false
    }
}
