//! The tokens of a Rust source file, with its string literals decoded and
//! every decoded byte mapped back to the source (RFC-0015 §4.13 #1).
//!
//! The lexer knows just enough of Rust's lexical grammar to find the string
//! literals and the brackets around them: line and nested block comments,
//! char and byte literals, lifetimes, raw identifiers, and cooked and raw
//! string literals. Byte and C strings are kept as opaque literals, since
//! they never hold Typhoon source. A string literal with an invalid escape
//! is kept apart, never decoded.

/// A string literal in Rust source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RustStr {
    /// The decoded value.
    pub(crate) value: String,
    /// For each byte of `value`, the source offset just past the text that
    /// produced it (past the whole escape sequence for an escaped byte).
    pub(crate) ends: Vec<usize>,
    /// The source offset of the literal's first byte (its prefix or quote).
    pub(crate) start: usize,
}

/// What a token is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Tok {
    /// An identifier or keyword (a raw identifier without its `r#`).
    Ident(String),
    /// A punctuation byte; `::` is two `:` tokens.
    Punct(u8),
    /// `(`, `[`, or `{`.
    Open(u8),
    /// `)`, `]`, or `}`.
    Close(u8),
    /// A string literal: its index in [`Lexed::strs`].
    Str(usize),
    /// A string literal with an invalid escape: its index in [`Lexed::bad`].
    BadStr(usize),
    /// Any other literal (a number, a char, a byte or C string) or a
    /// lifetime.
    Other,
}

/// One token and the source range it covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Token {
    pub(crate) tok: Tok,
    pub(crate) start: usize,
    pub(crate) end: usize,
}

/// A string literal that holds an invalid escape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BadStr {
    /// The source range of the literal.
    pub(crate) start: usize,
    pub(crate) end: usize,
    /// The source offset of the invalid escape's `\`.
    pub(crate) escape: usize,
}

/// A lexed Rust source.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Lexed {
    pub(crate) tokens: Vec<Token>,
    pub(crate) strs: Vec<RustStr>,
    pub(crate) bad: Vec<BadStr>,
    /// The source offset of each `///` or `//!` doc comment.
    pub(crate) docs: Vec<usize>,
}

/// Lexes `src`.
pub(crate) fn lex(src: &str) -> Lexed {
    let mut lexer = Lexer {
        src,
        out: Lexed::default(),
    };
    lexer.run();
    lexer.out
}

struct Lexer<'a> {
    src: &'a str,
    out: Lexed,
}

impl Lexer<'_> {
    fn run(&mut self) {
        let bytes = self.src.as_bytes();
        let mut i = 0;
        while let Some(&b) = bytes.get(i) {
            i = match b {
                b'/' if bytes.get(i + 1) == Some(&b'/') => self.line_comment(i),
                b'/' if bytes.get(i + 1) == Some(&b'*') => block_comment_end(bytes, i),
                b'\'' => self.token(i, char_or_lifetime_end(bytes, i), Tok::Other),
                b'"' => self.cooked(i, i + 1),
                b'(' | b'[' | b'{' => self.token(i, i + 1, Tok::Open(b)),
                b')' | b']' | b'}' => self.token(i, i + 1, Tok::Close(b)),
                b if b.is_ascii_alphanumeric() || b == b'_' => self.word(i, ident_end(bytes, i)),
                b if b.is_ascii_whitespace() => i + 1,
                b if b.is_ascii() => self.token(i, i + 1, Tok::Punct(b)),
                // A non-ASCII character outside a literal or comment.
                _ => {
                    i + self
                        .src
                        .get(i..)
                        .and_then(|s| s.chars().next())
                        .map_or(1, char::len_utf8)
                }
            };
        }
    }

    /// A line comment at `start`, which may be a doc comment.
    fn line_comment(&mut self, start: usize) -> usize {
        let text = self.src.get(start..).unwrap_or_default();
        if (text.starts_with("///") && !text.starts_with("////")) || text.starts_with("//!") {
            self.out.docs.push(start);
        }
        line_end(self.src.as_bytes(), start)
    }

    fn token(&mut self, start: usize, end: usize, tok: Tok) -> usize {
        self.out.tokens.push(Token { tok, start, end });
        end
    }

    /// Handles the identifier or number `src[start..end]`, which may be the
    /// prefix of a literal (`r"..."`, `b"..."`, `br#"..."#`, `b'x'`) or of a
    /// raw identifier (`r#type`). Returns where lexing continues.
    fn word(&mut self, start: usize, end: usize) -> usize {
        let bytes = self.src.as_bytes();
        let word = self.src.get(start..end).unwrap_or_default();
        match (word, bytes.get(end)) {
            ("r", Some(b'"' | b'#')) => match raw(self.src, end) {
                Some((value, ends, next)) => {
                    self.string(start, next, value, ends);
                    next
                }
                None => self.raw_ident(start, end),
            },
            ("br" | "cr", Some(b'"' | b'#')) => match raw(self.src, end) {
                Some((_, _, next)) => self.token(start, next, Tok::Other),
                None => self.token(start, end, Tok::Ident(word.to_string())),
            },
            ("b" | "c", Some(b'"')) => {
                let next = cooked(self.src, end + 1).map_or_else(|bad| bad.end, |(_, _, n)| n);
                self.token(start, next, Tok::Other)
            }
            ("b", Some(b'\'')) => self.token(start, char_or_lifetime_end(bytes, end), Tok::Other),
            _ => self.token(start, end, Tok::Ident(word.to_string())),
        }
    }

    /// A raw identifier such as `r#type`, whose `r` ends at `r_end`.
    fn raw_ident(&mut self, start: usize, r_end: usize) -> usize {
        let bytes = self.src.as_bytes();
        let name_end = ident_end(bytes, r_end + 1);
        let name = self.src.get(r_end + 1..name_end).unwrap_or_default();
        if name.is_empty() {
            return self.token(start, r_end, Tok::Ident("r".to_string()));
        }
        self.token(start, name_end, Tok::Ident(name.to_string()))
    }

    /// A cooked string whose `"` is at `start` and content at `from`.
    fn cooked(&mut self, start: usize, from: usize) -> usize {
        match cooked(self.src, from) {
            Ok((value, ends, next)) => {
                self.string(start, next, value, ends);
                next
            }
            Err(bad) => {
                let index = self.out.bad.len();
                self.out.bad.push(BadStr {
                    start,
                    end: bad.end,
                    escape: bad.escape,
                });
                self.token(start, bad.end, Tok::BadStr(index))
            }
        }
    }

    fn string(&mut self, start: usize, end: usize, value: String, ends: Vec<usize>) {
        let index = self.out.strs.len();
        self.out.strs.push(RustStr { value, ends, start });
        self.token(start, end, Tok::Str(index));
    }
}

fn line_end(bytes: &[u8], from: usize) -> usize {
    bytes
        .get(from..)
        .and_then(|rest| rest.iter().position(|&b| b == b'\n'))
        .map_or(bytes.len(), |n| from + n + 1)
}

fn block_comment_end(bytes: &[u8], from: usize) -> usize {
    let mut depth = 0usize;
    let mut i = from;
    while i + 1 < bytes.len() {
        match (bytes[i], bytes[i + 1]) {
            (b'/', b'*') => {
                depth += 1;
                i += 2;
            }
            (b'*', b'/') => {
                depth = depth.saturating_sub(1);
                i += 2;
                if depth == 0 {
                    return i;
                }
            }
            _ => i += 1,
        }
    }
    bytes.len()
}

/// Skips a char literal (`'x'`, `'\n'`, `'\u{1F600}'`, `'é'`) or the quote
/// of a lifetime (`'a`), starting at the `'`.
fn char_or_lifetime_end(bytes: &[u8], quote: usize) -> usize {
    let i = quote + 1;
    if bytes.get(i) == Some(&b'\\') {
        // The escaped character itself may be a `'`, as in `'\''`.
        let from = (i + 2).min(bytes.len());
        let close = bytes
            .get(from..)
            .and_then(|r| r.iter().position(|&b| b == b'\''));
        return close.map_or(bytes.len(), |n| from + n + 1);
    }
    // One character, possibly several UTF-8 bytes, then the closing `'`.
    let mut j = i + 1;
    while bytes.get(j).is_some_and(|&b| (b & 0xC0) == 0x80) {
        j += 1;
    }
    if bytes.get(j) == Some(&b'\'') {
        j + 1
    } else {
        i
    }
}

fn ident_end(bytes: &[u8], from: usize) -> usize {
    bytes
        .get(from..)
        .and_then(|rest| {
            rest.iter()
                .position(|&b| !(b.is_ascii_alphanumeric() || b == b'_'))
        })
        .map_or(bytes.len(), |n| from + n)
}

/// Where a string literal with an invalid escape is.
struct Invalid {
    /// The offset of the escape's `\`.
    escape: usize,
    /// The offset past the literal's closing `"`.
    end: usize,
}

type Decoded = (String, Vec<usize>, usize);

/// Decodes a cooked string whose content starts at `from`, returning the
/// value, the end offsets of its bytes, and the offset past the closing `"`.
fn cooked(src: &str, from: usize) -> Result<Decoded, Invalid> {
    let bytes = src.as_bytes();
    let mut value = String::new();
    let mut ends = Vec::new();
    let mut invalid = None;
    let mut i = from;
    while let Some(&b) = bytes.get(i) {
        match b {
            b'"' => {
                return match invalid {
                    Some(escape) => Err(Invalid { escape, end: i + 1 }),
                    None => Ok((value, ends, i + 1)),
                };
            }
            b'\\' => match escape(src, i) {
                Ok((decoded, next)) => {
                    if let Some(c) = decoded {
                        push(&mut value, &mut ends, c, next);
                    }
                    i = next;
                }
                Err(next) => {
                    invalid = invalid.or(Some(i));
                    i = next;
                }
            },
            _ => {
                let c = src
                    .get(i..)
                    .and_then(|s| s.chars().next())
                    .unwrap_or('\u{FFFD}');
                let next = i + c.len_utf8();
                push(&mut value, &mut ends, c, next);
                i = next;
            }
        }
    }
    // An unterminated literal runs to the end of the file.
    Err(Invalid {
        escape: invalid.unwrap_or(from.saturating_sub(1)),
        end: bytes.len(),
    })
}

fn push(value: &mut String, ends: &mut Vec<usize>, c: char, end: usize) {
    value.push(c);
    ends.resize(value.len(), end);
}

/// Decodes the escape sequence at `at` (a `\`): the character it stands for
/// (`None` for a line continuation) and the offset past it, or, for an
/// invalid escape, the offset at which decoding resumes (a character
/// boundary).
fn escape(src: &str, at: usize) -> Result<(Option<char>, usize), usize> {
    let bytes = src.as_bytes();
    let Some(&kind) = bytes.get(at + 1) else {
        return Err(bytes.len());
    };
    let simple = |c: char| Ok((Some(c), at + 2));
    match kind {
        b'n' => simple('\n'),
        b't' => simple('\t'),
        b'r' => simple('\r'),
        b'0' => simple('\0'),
        b'\\' => simple('\\'),
        b'"' => simple('"'),
        b'\'' => simple('\''),
        b'x' => {
            let digits = bytes
                .get(at + 2..at + 4)
                .filter(|d| d.iter().all(u8::is_ascii_hexdigit));
            let value = digits
                .and_then(|d| std::str::from_utf8(d).ok())
                .and_then(|d| u8::from_str_radix(d, 16).ok())
                .filter(u8::is_ascii);
            value.map(|v| (Some(char::from(v)), at + 4)).ok_or(at + 2)
        }
        b'u' => unicode_escape(src, at).ok_or(at + 2),
        b'\n' => Ok((None, continuation_end(bytes, at + 1))),
        b'\r' if bytes.get(at + 2) == Some(&b'\n') => Ok((None, continuation_end(bytes, at + 1))),
        // Not an escape: resume at the character after the `\`.
        _ => Err(at + 1),
    }
}

/// `\u{...}`: one to six hex digits, with `_` allowed after the first, that
/// name a Unicode scalar value.
fn unicode_escape(src: &str, at: usize) -> Option<(Option<char>, usize)> {
    let bytes = src.as_bytes();
    if bytes.get(at + 2) != Some(&b'{') {
        return None;
    }
    let body = at + 3;
    let len = bytes
        .get(body..)?
        .iter()
        .position(|&b| !(b.is_ascii_hexdigit() || b == b'_'))?;
    if bytes.get(body + len) != Some(&b'}') || bytes.get(body) == Some(&b'_') {
        return None;
    }
    let digits: String = src
        .get(body..body + len)?
        .chars()
        .filter(|&c| c != '_')
        .collect();
    if digits.is_empty() || digits.len() > 6 {
        return None;
    }
    let c = u32::from_str_radix(&digits, 16)
        .ok()
        .and_then(char::from_u32)?;
    Some((Some(c), body + len + 1))
}

/// The end of a line continuation whose line break starts at `from`: past
/// the whitespace that starts the next line.
fn continuation_end(bytes: &[u8], from: usize) -> usize {
    let rest = bytes.get(from..).unwrap_or_default();
    let skip = rest
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(rest.len());
    from + skip
}

/// Reads a raw string whose `#`s or `"` start at `from`. Returns `None` when
/// no `"` follows the `#`s, as for the raw identifier `r#type`.
fn raw(src: &str, from: usize) -> Option<Decoded> {
    let bytes = src.as_bytes();
    let hashes = bytes
        .get(from..)?
        .iter()
        .take_while(|&&b| b == b'#')
        .count();
    let quote = from + hashes;
    if bytes.get(quote) != Some(&b'"') {
        return None;
    }
    let content = quote + 1;
    let closing = format!("\"{}", "#".repeat(hashes));
    let rest = src.get(content..)?;
    let len = rest.find(&closing).unwrap_or(rest.len());
    let value = rest.get(..len)?.to_string();
    let ends = (1..=len).map(|n| content + n).collect();
    Some((value, ends, (content + len + closing.len()).min(src.len())))
}

/// A run of `///` or `//!` doc comment lines with the comment markers
/// removed, mapped back to the source like a decoded literal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DocText {
    /// The text of the lines, each ending with `\n`.
    pub(crate) text: String,
    /// For each byte of `text`, the source offset just past it.
    pub(crate) ends: Vec<usize>,
}

/// Every run of consecutive doc comment lines in `src`: the line doc
/// comments the lexer finds, each alone on its line, and never text inside
/// a string or a block comment.
pub(crate) fn doc_comments(src: &str) -> Vec<DocText> {
    let mut out = Vec::new();
    let mut current: Option<DocText> = None;
    let mut last_end = 0;
    for start in lex(src).docs {
        let line_start = src
            .get(..start)
            .and_then(|t| t.rfind('\n'))
            .map_or(0, |n| n + 1);
        let blank = |from: usize| {
            src.get(from..start)
                .is_some_and(|t| t.bytes().all(|b| b == b' ' || b == b'\t'))
        };
        if !blank(last_end) {
            out.extend(current.take());
        }
        let end = line_end(src.as_bytes(), start);
        last_end = end;
        if !blank(line_start) {
            continue;
        }
        let mut body = start + 3;
        if src.as_bytes().get(body) == Some(&b' ') {
            body += 1;
        }
        let doc = current.get_or_insert_with(|| DocText {
            text: String::new(),
            ends: Vec::new(),
        });
        doc.text.push_str(src.get(body..end).unwrap_or_default());
        doc.ends.extend((body..end).map(|n| n + 1));
        if !src.get(..end).is_some_and(|t| t.ends_with('\n')) {
            doc.text.push('\n');
            doc.ends.push(end);
        }
    }
    out.extend(current);
    out
}

#[cfg(test)]
#[path = "rust_lits_tests.rs"]
mod tests;
