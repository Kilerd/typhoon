//! Format templates and `concat!` calls: what they capture, and whether
//! they hold a program.

use crate::sinks;
use crate::units::looks_like_typhoon;

use super::Walk;
use super::tree::{Group, Tree};

impl<'a> Tree<'a> {
    /// The open bracket of the formatting macro whose template is the
    /// literal at `at`.
    pub(super) fn template_open(&self, at: usize) -> Option<usize> {
        let open = self.parent[at]?;
        let Group::Macro(name) = self.group(open) else {
            return None;
        };
        let (k, first, last) = self.segment(open, at)?;
        (sinks::template_arg(&name) == Some(k) && first == at && last == at).then_some(open)
    }

    /// The template literal of the formatting macro at `open`.
    pub(super) fn template(&self, open: usize) -> Option<usize> {
        let Group::Macro(name) = self.group(open) else {
            return None;
        };
        let (first, last) = *self.segments(open).get(sinks::template_arg(&name)?)?;
        (first == last && self.str_value(first).is_some()).then_some(first)
    }

    /// The strings that are whole arguments of the group at `open`.
    pub(super) fn string_args(&self, open: usize) -> Vec<&'a str> {
        let segments = self.segments(open);
        let single = segments.iter().filter(|(first, last)| first == last);
        single.filter_map(|&(at, _)| self.str_value(at)).collect()
    }

    /// The text of the format or `concat!` call at `open`, as two readings:
    /// its template with each placeholder an identifier, and with each
    /// placeholder left out; or twice the strings it joins.
    pub(super) fn call_text(&self, open: usize, concat: bool) -> Option<(String, String)> {
        if concat {
            let text = self.string_args(open).concat();
            return Some((text.clone(), text));
        }
        let template = self.str_value(self.template(open)?).unwrap_or_default();
        Some((template_code(template, "x"), template_code(template, "")))
    }

    /// Whether the format or `concat!` call at `open` holds a program: its
    /// result reaches a program, or its text looks like one.
    pub(super) fn holds_program(&mut self, open: usize) -> bool {
        if let Some(&known) = self.holds.get(&open) {
            return known;
        }
        // A call that reaches itself holds nothing more.
        self.holds.insert(open, false);
        let (start, end) = (open.saturating_sub(2), self.close[open]);
        let reaches = self.walk(start, end, Walk::default()).in_program();
        let strings = self.string_args(open);
        let text = match self.template(open) {
            Some(at) => template_text(self.str_value(at).unwrap_or_default()),
            None => strings.concat(),
        };
        let pieces = strings.iter().any(|s| looks_like_typhoon(s));
        let holds = reaches || looks_like_typhoon(&text) || pieces;
        self.holds.insert(open, holds);
        holds
    }
}

/// The names a format template captures, as in `{name}` or `{name:?}`.
pub(crate) fn placeholders(template: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = template;
    while let Some(at) = rest.find('{') {
        let after = &rest[at + 1..];
        if let Some(stripped) = after.strip_prefix('{') {
            rest = stripped;
            continue;
        }
        let Some(close) = after.find('}') else {
            break;
        };
        let inner = &after[..close];
        let name = inner.split(':').next().unwrap_or_default().trim();
        if name.starts_with(|c: char| c.is_alphabetic() || c == '_') {
            out.push(name);
        }
        rest = &after[close + 1..];
    }
    out
}

/// A format template's text with each placeholder on a line of its own
/// and its braces unescaped, to judge whether it holds a program.
pub(crate) fn template_text(template: &str) -> String {
    let mut out = String::new();
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                out.push('{');
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
                out.push('}');
            }
            '{' => {
                for skipped in chars.by_ref() {
                    if skipped == '}' {
                        break;
                    }
                }
                out.push('\n');
            }
            other => out.push(other),
        }
    }
    out
}

/// A format template as code: each placeholder `with`, its braces
/// unescaped.
pub(crate) fn template_code(template: &str, with: &str) -> String {
    let mut out = String::new();
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                out.push('{');
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
                out.push('}');
            }
            '{' => {
                for skipped in chars.by_ref() {
                    if skipped == '}' {
                        break;
                    }
                }
                out.push_str(with);
            }
            other => out.push(other),
        }
    }
    out
}
