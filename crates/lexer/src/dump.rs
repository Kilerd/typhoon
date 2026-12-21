//! Deterministic textual rendering of a token stream, for snapshot tests.

use std::fmt::Write as _;

use typhoon_diag::Span;

use crate::token::{RawFStringPart, Token, TokenKind};

/// The variant name of a token kind, e.g. `Ident`, `Int`, `Eof`.
fn variant_name(kind: &TokenKind) -> String {
    let debug = format!("{kind:?}");
    match debug.split('(').next() {
        Some(name) => name.to_string(),
        None => debug,
    }
}

/// The `<Kind> <detail?>` part of a dump line.
fn head(kind: &TokenKind) -> String {
    let name = variant_name(kind);
    match kind {
        TokenKind::Ident(name_text) => format!("{name} `{name_text}`"),
        TokenKind::Int(value) => format!("{name} {value}"),
        TokenKind::Float(value) => format!("{name} {value:?}"),
        TokenKind::Str(value) => format!("{name} {value:?}"),
        TokenKind::Bytes(value) => format!("{name} {value:?}"),
        _ => name,
    }
}

/// Renders a span as `@start..end`.
fn at(span: Span) -> String {
    format!("@{}..{}", span.start, span.end)
}

/// Renders a token stream as one token per line, for `insta` snapshots and for
/// debugging.
///
/// The format is `<Kind> <detail?> @<start>..<end>`, followed by
/// ` line_start` for a token that starts a line ([`Token::line_start`]); the
/// parts of an f-string follow on indented continuation lines. String and
/// float payloads are printed with `{:?}` so that they round-trip. There is no
/// trailing newline.
///
/// ```
/// use typhoon_diag::{Diagnostics, FileId};
/// use typhoon_lexer::{dump_tokens, tokenize};
///
/// let mut diags = Diagnostics::new();
/// let tokens = tokenize(FileId(0), "x = 42;\ny", &mut diags);
/// assert_eq!(
///     dump_tokens(&tokens),
///     "Ident `x` @0..1 line_start\nEq @2..3\nInt 42 @4..6\nSemi @6..7\n\
///      Ident `y` @8..9 line_start\nEof @9..9"
/// );
/// ```
pub fn dump_tokens(tokens: &[Token]) -> String {
    let mut out = String::new();
    for (index, token) in tokens.iter().enumerate() {
        if index > 0 {
            out.push('\n');
        }
        let _ = write!(out, "{} {}", head(&token.kind), at(token.span));
        if token.line_start {
            out.push_str(" line_start");
        }
        if let TokenKind::FString(parts) = &token.kind {
            for part in parts {
                out.push('\n');
                match part {
                    RawFStringPart::Literal { value, span } => {
                        let _ = write!(out, "    Literal {value:?} {}", at(*span));
                    }
                    RawFStringPart::Expr {
                        text,
                        span,
                        spec,
                        spec_span,
                        full_span,
                    } => {
                        let _ = write!(out, "    Expr {text:?} {}", at(*span));
                        if let Some(spec) = spec {
                            let _ = write!(out, " spec {spec:?}");
                            if let Some(spec_span) = spec_span {
                                let _ = write!(out, " {}", at(*spec_span));
                            }
                        }
                        let _ = write!(out, " full {}", at(*full_span));
                    }
                }
            }
        }
    }
    out
}

#[cfg(test)]
#[path = "dump_tests.rs"]
mod tests;
