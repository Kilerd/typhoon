//! The statements a value is part of: `let`, `const`, and `static`
//! bindings and the tables of `for` loops, and the uses of a binding.

use crate::rust_lits::Tok;

use super::templates::placeholders;
use super::tree::{Group, Tree};
use super::{Role, Step, Walk, combine, finish};

impl<'a> Tree<'a> {
    /// The role of a value in a statement of the block at `block`, or of
    /// the file.
    pub(super) fn statement(&mut self, block: Option<usize>, a: usize, b: usize, w: Walk) -> Role {
        let (start, end) = self.statement_range(block, a, b);
        let mut s = start;
        // Attributes and visibility.
        while self.is_punct(s, b'#') && matches!(self.tok(s + 1), Some(Tok::Open(b'['))) {
            s = self.next(s + 1);
        }
        if self.ident(s) == Some("pub") {
            s += 1;
            if matches!(self.tok(s), Some(Tok::Open(b'('))) {
                s = self.next(s);
            }
        }
        let scope_end = block.map_or(self.lexed.tokens.len(), |open| self.close[open]);
        let outer = w.clone();
        let role = match self.ident(s) {
            Some("let") => self.binding_statement((s, end), (a, b), (end + 1, scope_end), w),
            Some("const" | "static") => {
                let scope_start = block.map_or(0, |open| open + 1);
                self.binding_statement((s, end), (a, b), (scope_start, scope_end), w)
            }
            Some("for") => self.for_table(s, a, b, w),
            _ => Role::Unknown,
        };
        finish(&outer, role)
    }

    /// The statement around `a..=b`: from after the `;` or block before it
    /// to before the `;` after it.
    pub(super) fn statement_range(
        &self,
        block: Option<usize>,
        a: usize,
        b: usize,
    ) -> (usize, usize) {
        let floor = block.map_or(0, |open| open + 1);
        let mut start = a;
        while start > floor {
            let before = start - 1;
            match self.tok(before) {
                Some(Tok::Punct(b';')) => break,
                Some(Tok::Close(b'}')) => {
                    let open = self.close[before];
                    if !matches!(self.group(open), Group::Struct(_)) {
                        break;
                    }
                    start = open;
                }
                Some(Tok::Close(_)) => start = self.close[before],
                _ => start = before,
            }
        }
        let ceiling = block.map_or(self.lexed.tokens.len(), |open| self.close[open]);
        let mut end = b;
        let mut at = b + 1;
        while at < ceiling && !self.is_punct(at, b';') {
            end = match self.tok(at) {
                Some(Tok::Open(_)) => self.close[at].min(ceiling.saturating_sub(1)),
                _ => at,
            };
            at = end + 1;
        }
        (start, end)
    }

    /// `let NAME [: T] = VALUE`, `const NAME: T = VALUE`, or `static`.
    pub(super) fn binding_statement(
        &mut self,
        (s, end): (usize, usize),
        (a, b): (usize, usize),
        scope: (usize, usize),
        mut w: Walk,
    ) -> Role {
        let mut at = s + 1;
        if self.ident(at) == Some("mut") {
            at += 1;
        }
        let Some(name) = self.ident(at) else {
            return Role::Unknown;
        };
        let Some(eq) = (at + 1..=end).find(|&i| self.is_assign(i)) else {
            return Role::Unknown;
        };
        if a <= eq {
            return Role::Unknown;
        }
        w.embedded |= !self.direct(eq + 1, end, a, b);
        self.binding(name, scope, w)
    }

    /// Whether the token at `at` is a lone `=`, not part of `==`, `=>`,
    /// `<=`, `>=`, `!=`, or a compound assignment.
    pub(super) fn is_assign(&self, at: usize) -> bool {
        let Some(token) = self.lexed.tokens.get(at) else {
            return false;
        };
        let glued = |other: Option<&crate::rust_lits::Token>, before: bool| {
            other.is_some_and(|o| {
                let touches = (before && o.end == token.start) || (!before && o.start == token.end);
                touches && matches!(o.tok, Tok::Punct(_))
            })
        };
        token.tok == Tok::Punct(b'=')
            && !glued(
                at.checked_sub(1).and_then(|i| self.lexed.tokens.get(i)),
                true,
            )
            && !glued(self.lexed.tokens.get(at + 1), false)
    }

    /// `for PATTERN in TABLE { BODY }`, where the value is `TABLE`.
    pub(super) fn for_table(&mut self, s: usize, a: usize, b: usize, mut w: Walk) -> Role {
        let mut at = s + 1;
        while at < a && self.ident(at) != Some("in") {
            at = self.next(at);
        }
        let pattern = (s + 1, at);
        let mut body = at + 1;
        while body < self.lexed.tokens.len() && !matches!(self.tok(body), Some(Tok::Open(b'{'))) {
            body = self.next(body);
        }
        let Some(&end) = self.close.get(body) else {
            return Role::Unknown;
        };
        if a <= at || b >= body || w.embedded || !self.direct(at + 1, body - 1, a, b) {
            return Role::Unknown;
        }
        if w.path.pop() != Some(Step::Elem) {
            return Role::Data;
        }
        let Some(var) = self.pattern_var(pattern, &mut w.path) else {
            return Role::Unknown;
        };
        if var == "_" {
            return Role::Data;
        }
        self.binding(var, (body + 1, end), w)
    }

    /// The variable of `pattern` (tokens `from..to`) that binds the value
    /// at the end of `path`, which loses that step.
    pub(super) fn pattern_var(
        &self,
        (from, to): (usize, usize),
        path: &mut Vec<Step>,
    ) -> Option<&'a str> {
        let mut at = from;
        while self.is_punct(at, b'&') {
            at += 1;
        }
        if self.ident(at) == Some("mut") {
            at += 1;
        }
        if at + 1 == to {
            return self.ident(at);
        }
        if !matches!(self.tok(at), Some(Tok::Open(b'('))) || self.next(at) != to {
            return None;
        }
        let Some(Step::Tuple(k)) = path.pop() else {
            return None;
        };
        let (first, last) = *self.segments(at).get(k)?;
        let first = if self.ident(first) == Some("mut") {
            first + 1
        } else {
            first
        };
        if first == last {
            self.ident(first)
        } else {
            None
        }
    }

    /// The role of the binding `name`, used in the tokens `scope`.
    pub(super) fn binding(&mut self, name: &str, (from, to): (usize, usize), w: Walk) -> Role {
        let mut uses = Vec::new();
        for at in from..to.min(self.lexed.tokens.len()) {
            if self.ident(at) == Some(name) && self.is_use(at) {
                uses.push(self.walk(at, at, w.deeper()));
                continue;
            }
            let captures = self
                .str_value(at)
                .is_some_and(|v| v.contains('{') && placeholders(v).contains(&name));
            if let Some(open) = self.template_open(at).filter(|_| captures) {
                uses.push(if self.holds_program(open) {
                    Role::InCall
                } else {
                    Role::Data
                });
            }
        }
        let used = combine(&uses);
        if w.embedded {
            return if used.in_program() {
                Role::Piece
            } else if used == Role::Data {
                Role::Data
            } else {
                Role::Unknown
            };
        }
        finish(&w, used)
    }

    /// Whether the identifier at `at` reads a variable.
    pub(super) fn is_use(&self, at: usize) -> bool {
        let before = at.checked_sub(1);
        let after_path = before.is_some_and(|i| self.is_punct(i, b'.') || self.is_punct(i, b':'));
        let declares = before
            .and_then(|i| self.ident(i))
            .is_some_and(|w| matches!(w, "const" | "let" | "mut" | "static"));
        let called = matches!(self.tok(at + 1), Some(Tok::Open(b'(')))
            || self.is_punct(at + 1, b'!')
            || self.is_punct(at + 1, b':');
        !(after_path || declares || called)
    }
}
