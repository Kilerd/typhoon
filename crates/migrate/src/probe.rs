//! Whether a text that the rewriter does not rewrite may hold a program,
//! and so must be reported (RFC-0015 §4.13 #1): it parses, as a module or
//! in a helper's wrapper, and then needs a `;` or holds a hand item, or it
//! looks like a program although it does not parse.

use typhoon_diag::{Diagnostics, FileId};

use crate::edits;
use crate::sinks::Wrapper;
use crate::units;

/// The module `text` parses as, if it parses without an error.
pub(crate) fn parses(text: &str) -> Option<typhoon_ast::Module> {
    let mut diags = Diagnostics::new();
    let module = typhoon_parser::parse_module(FileId(0), text, &mut diags);
    (!diags.has_errors()).then_some(module)
}

/// Whether `text` parses as a module and then needs a `;` or holds a hand
/// item.
pub(crate) fn needs_edit(text: &str) -> bool {
    parses(text).is_some_and(|module| {
        let scan = edits::scan(&module, text);
        !scan.inserts.is_empty() || !scan.hand.is_empty()
    })
}

/// `text` in `wrapper`, the way a helper wraps it before parsing it.
pub(crate) fn wrap(text: &str, wrapper: Wrapper) -> String {
    let (prefix, suffix) = wrapper.parts();
    format!("{prefix}{text}{suffix}")
}

/// Whether `text` is one word or path, such as `int`, `geo/shapes.ty`, or
/// a scratch directory's `memory-check`: a statement only by accident.
pub(crate) fn is_word(text: &str) -> bool {
    text.trim()
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | '-' | '/'))
}

/// Whether `text`, read as statements or as `match` arms unless it is one
/// word, or as a module, needs an edit.
fn needs_edit_somewhere(text: &str) -> bool {
    needs_edit(text)
        || (!is_word(text)
            && (needs_edit(&wrap(text, Wrapper::Main)) || needs_edit(&wrap(text, Wrapper::Arms))))
}

/// Whether a string built into a program may hold part of one, or a string
/// whose use the tool does not know may be one: it looks like a program,
/// or it needs an edit as a module, as statements, or as `match` arms.
pub(crate) fn may_hold_program(text: &str) -> bool {
    units::looks_like_typhoon(text) || needs_edit_somewhere(text)
}

/// Keywords that begin or end a statement or a block.
const STATEMENT_WORDS: &[&str] = &[
    "break", "continue", "else", "for", "if", "import", "let", "match", "print", "return", "while",
];

/// Whether `text` holds a mark of statements: a `=>`, or a keyword that
/// begins or ends a statement.
fn marks_statements(text: &str) -> bool {
    text.contains("=>")
        || text
            .split(|c: char| !(c.is_alphanumeric() || c == '_'))
            .any(|word| STATEMENT_WORDS.contains(&word))
}

/// Whether the text of a format template or `concat!` call whose result
/// goes where the walk cannot follow reads as code: it looks like a
/// program, or it holds a mark of statements and parses as a module, as
/// statements, as `match` arms, or as a pattern.
pub(crate) fn code_like(text: &str) -> bool {
    if units::looks_like_typhoon(text) {
        return true;
    }
    if is_word(text) || !marks_statements(text) {
        return false;
    }
    let pattern = format!("{text} => {{}}");
    [
        text.to_string(),
        wrap(text, Wrapper::Main),
        wrap(text, Wrapper::Arms),
        wrap(&pattern, Wrapper::Arms),
    ]
    .iter()
    .any(|candidate| parses(candidate).is_some())
}

/// Whether the text of a format template or `concat!` call whose result
/// goes where the walk cannot follow reads as code, with each placeholder
/// an identifier (`text`) or left out (`bare`), or has a line that begins a
/// function or a `return`, whether or not it parses.
pub(crate) fn template_like(text: &str, bare: &str) -> bool {
    code_like(text) || code_like(bare) || declares_code(bare)
}

/// Whether a line of `text` begins a function or a `return`.
fn declares_code(text: &str) -> bool {
    text.lines().map(str::trim_start).any(|line| {
        let line = line.strip_prefix("pub ").unwrap_or(line);
        line.starts_with("fn ") || line == "return" || line.starts_with("return ")
    })
}

/// Whether `text` is a statement of one word, such as `return`.
pub(crate) fn is_word_statement(text: &str) -> bool {
    ["break", "continue", "return"].contains(&text.trim())
}

#[cfg(test)]
#[path = "probe_tests.rs"]
mod tests;
