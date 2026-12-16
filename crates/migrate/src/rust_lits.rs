//! The string literals of a Rust source file, decoded, with every decoded
//! byte mapped back to the source (RFC-0015 §4.13 #1).
//!
//! The scanner knows just enough of Rust's lexical grammar to find them:
//! line and nested block comments, char and byte literals, lifetimes, raw
//! identifiers, and cooked and raw string literals. Byte and C strings are
//! skipped, since they never hold Typhoon source.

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
    /// The call or macro whose arguments the literal is among.
    pub(crate) context: Context,
}

/// The call or macro whose argument list holds a literal, as in
/// `ok_main("...")`, `format!("...")`, or `writeln!(out, "...")`, with the
/// literal's argument index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Context {
    /// `name(...)`, including a method call `.name(...)`.
    Call { name: String, arg: usize },
    /// `name!(...)`.
    Macro { name: String, arg: usize },
    /// Anything else.
    Other,
}

/// Every string literal of `src`, in source order.
pub(crate) fn string_literals(src: &str) -> Vec<RustStr> {
    let mut scanner = Scanner {
        src,
        out: Vec::new(),
        frames: Vec::new(),
    };
    scanner.run();
    scanner.out
}

/// An open bracket: for a `(`, the call or macro it opens (its name and
/// whether it is a macro), and the commas seen at its level so far.
struct Frame {
    callee: Option<(String, bool)>,
    commas: usize,
}

struct Scanner<'a> {
    src: &'a str,
    out: Vec<RustStr>,
    frames: Vec<Frame>,
}

impl Scanner<'_> {
    fn run(&mut self) {
        let bytes = self.src.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            i = match bytes[i] {
                b'/' if bytes.get(i + 1) == Some(&b'/') => line_end(bytes, i),
                b'/' if bytes.get(i + 1) == Some(&b'*') => block_comment_end(bytes, i),
                b'\'' => char_or_lifetime_end(bytes, i),
                b'"' => {
                    let (value, ends, next) = cooked(self.src, i + 1);
                    self.push(i, value, ends);
                    next
                }
                b'(' | b'[' | b'{' => {
                    let callee = (bytes[i] == b'(').then(|| callee_before(self.src, i));
                    self.frames.push(Frame {
                        callee: callee.flatten(),
                        commas: 0,
                    });
                    i + 1
                }
                b')' | b']' | b'}' => {
                    self.frames.pop();
                    i + 1
                }
                b',' => {
                    if let Some(frame) = self.frames.last_mut() {
                        frame.commas += 1;
                    }
                    i + 1
                }
                b if b.is_ascii_alphanumeric() || b == b'_' => {
                    let end = ident_end(bytes, i);
                    self.prefixed(i, end)
                }
                _ => i + 1,
            };
        }
    }

    /// Handles the identifier or number `src[start..end]`, which may be the
    /// prefix of a literal (`r"..."`, `b"..."`, `br#"..."#`, `b'x'`) or of a
    /// raw identifier (`r#type`). Returns where scanning continues.
    fn prefixed(&mut self, start: usize, end: usize) -> usize {
        let bytes = self.src.as_bytes();
        match (&self.src[start..end], bytes.get(end)) {
            ("r", Some(b'"' | b'#')) => match raw(self.src, end) {
                Some((value, ends, next)) => {
                    self.push(start, value, ends);
                    next
                }
                // A raw identifier such as `r#type`.
                None => end + 1,
            },
            ("br" | "cr", Some(b'"' | b'#')) => {
                raw(self.src, end).map_or(end + 1, |(_, _, next)| next)
            }
            ("b" | "c", Some(b'"')) => cooked(self.src, end + 1).2,
            ("b", Some(b'\'')) => char_or_lifetime_end(bytes, end),
            _ => end,
        }
    }

    fn push(&mut self, start: usize, value: String, ends: Vec<usize>) {
        let context = match self.frames.last() {
            Some(Frame {
                callee: Some((name, is_macro)),
                commas,
            }) => {
                let (name, arg) = (name.clone(), *commas);
                if *is_macro {
                    Context::Macro { name, arg }
                } else {
                    Context::Call { name, arg }
                }
            }
            _ => Context::Other,
        };
        self.out.push(RustStr {
            value,
            ends,
            start,
            context,
        });
    }
}

/// The name of the call or macro that the `(` at `open` starts, and
/// whether it is a macro: `f(`, `x.f(`, `f!(`.
fn callee_before(src: &str, open: usize) -> Option<(String, bool)> {
    let before = src[..open].trim_end();
    let (before, is_macro) = match before.strip_suffix('!') {
        Some(rest) => (rest, true),
        None => (before, false),
    };
    let name_start = before
        .char_indices()
        .rev()
        .find(|&(_, c)| !(c.is_ascii_alphanumeric() || c == '_'))
        .map_or(0, |(i, c)| i + c.len_utf8());
    let name = &before[name_start..];
    let is_name = name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_');
    is_name.then(|| (name.to_string(), is_macro))
}

fn line_end(bytes: &[u8], from: usize) -> usize {
    bytes[from..]
        .iter()
        .position(|&b| b == b'\n')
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
                depth -= 1;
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
        let close = bytes[from..].iter().position(|&b| b == b'\'');
        return close.map_or(bytes.len(), |n| from + n + 1);
    }
    // One character, possibly several UTF-8 bytes, then the closing `'`.
    let mut j = i + 1;
    while j < bytes.len() && (bytes[j] & 0xC0) == 0x80 {
        j += 1;
    }
    if bytes.get(j) == Some(&b'\'') {
        j + 1
    } else {
        i
    }
}

fn ident_end(bytes: &[u8], from: usize) -> usize {
    bytes[from..]
        .iter()
        .position(|&b| !(b.is_ascii_alphanumeric() || b == b'_'))
        .map_or(bytes.len(), |n| from + n)
}

/// Decodes a cooked string whose content starts at `from`, returning the
/// value, the end offsets of its bytes, and the offset past the closing `"`.
fn cooked(src: &str, from: usize) -> (String, Vec<usize>, usize) {
    let bytes = src.as_bytes();
    let mut value = String::new();
    let mut ends = Vec::new();
    let mut i = from;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => return (value, ends, i + 1),
            b'\\' => {
                let (decoded, next) = escape(src, i);
                if let Some(c) = decoded {
                    push(&mut value, &mut ends, c, next);
                }
                i = next;
            }
            _ => {
                let Some(c) = src[i..].chars().next() else {
                    break;
                };
                let next = i + c.len_utf8();
                push(&mut value, &mut ends, c, next);
                i = next;
            }
        }
    }
    (value, ends, bytes.len())
}

fn push(value: &mut String, ends: &mut Vec<usize>, c: char, end: usize) {
    value.push(c);
    ends.resize(value.len(), end);
}

/// Decodes the escape sequence at `at` (a `\`): the character it stands for
/// (`None` for a line continuation) and the offset past it.
fn escape(src: &str, at: usize) -> (Option<char>, usize) {
    let bytes = src.as_bytes();
    let Some(&kind) = bytes.get(at + 1) else {
        return (None, bytes.len());
    };
    let simple = |c: char| (Some(c), at + 2);
    match kind {
        b'n' => simple('\n'),
        b't' => simple('\t'),
        b'r' => simple('\r'),
        b'0' => simple('\0'),
        b'\\' => simple('\\'),
        b'"' => simple('"'),
        b'\'' => simple('\''),
        b'x' => {
            let end = (at + 4).min(bytes.len());
            let digits = src.get(at + 2..end).unwrap_or("");
            let c = u8::from_str_radix(digits, 16).map_or('\u{FFFD}', char::from);
            (Some(c), end)
        }
        b'u' => {
            let close = src[at..].find('}').map_or(bytes.len(), |n| at + n);
            let digits = src.get(at + 3..close).unwrap_or("");
            let c = u32::from_str_radix(digits, 16)
                .ok()
                .and_then(char::from_u32)
                .unwrap_or('\u{FFFD}');
            (Some(c), (close + 1).min(bytes.len()))
        }
        b'\n' | b'\r' => {
            // A line continuation skips the line break and the whitespace
            // that starts the next line.
            let rest = &bytes[at + 1..];
            let skip = rest
                .iter()
                .position(|b| !b.is_ascii_whitespace())
                .unwrap_or(rest.len());
            (None, at + 1 + skip)
        }
        _ => {
            let c = src[at + 1..].chars().next().unwrap_or('\\');
            (Some(c), at + 1 + c.len_utf8())
        }
    }
}

/// Reads a raw string whose `#`s or `"` start at `from`. Returns `None` when
/// no `"` follows the `#`s, as for the raw identifier `r#type`.
fn raw(src: &str, from: usize) -> Option<(String, Vec<usize>, usize)> {
    let bytes = src.as_bytes();
    let hashes = bytes[from..].iter().take_while(|&&b| b == b'#').count();
    let quote = from + hashes;
    if bytes.get(quote) != Some(&b'"') {
        return None;
    }
    let content = quote + 1;
    let closing = format!("\"{}", "#".repeat(hashes));
    let len = src[content..].find(&closing).unwrap_or(src.len() - content);
    let value = src[content..content + len].to_string();
    let ends = (1..=len).map(|n| content + n).collect();
    Some((value, ends, content + len + closing.len()))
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

/// Every run of consecutive doc comment lines in `src`.
pub(crate) fn doc_comments(src: &str) -> Vec<DocText> {
    let mut out = Vec::new();
    let mut current: Option<DocText> = None;
    let mut offset = 0;
    for line in src.split_inclusive('\n') {
        let indent = line.len() - line.trim_start().len();
        let rest = &line[indent..];
        let marker = ["///", "//!"]
            .into_iter()
            .find(|m| rest.starts_with(m) && !rest.starts_with("////"));
        match marker {
            Some(marker) => {
                let mut body = offset + indent + marker.len();
                if src.as_bytes().get(body) == Some(&b' ') {
                    body += 1;
                }
                let doc = current.get_or_insert_with(|| DocText {
                    text: String::new(),
                    ends: Vec::new(),
                });
                let line_end = offset + line.len();
                doc.text.push_str(&src[body..line_end]);
                doc.ends.extend((body..line_end).map(|n| n + 1));
                if !line.ends_with('\n') {
                    doc.text.push('\n');
                    doc.ends.push(line_end);
                }
            }
            None => out.extend(current.take()),
        }
        offset += line.len();
    }
    out.extend(current);
    out
}

#[cfg(test)]
#[path = "rust_lits_tests.rs"]
mod tests;
