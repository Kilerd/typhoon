//! What each string literal of a Rust source is to the rewriter (RFC-0015
//! §4.13 #1), found from where its value goes.
//!
//! A literal is source only when it reaches a known sink (`crate::sinks`)
//! as is: as the argument itself, through a `let`, `const`, or `static`
//! binding, through a table that a `for` loop destructures, or beside a
//! `.ty` file name, as in `("main.ty", "...")`. A literal that is formatted,
//! concatenated, or otherwise built into a program is a piece of it, and a
//! format template or `concat!` call that holds a program is reported as a
//! whole; neither is ever rewritten. Assertion operands, lexer inputs, and
//! looked-up strings are data. Anything else is unknown, and the caller
//! reports it when it looks like a program.

use std::collections::HashMap;

use crate::rust_lits::{Lexed, Tok};
use crate::sinks::{self, Shape};
use crate::units::looks_like_typhoon;

/// What a string literal is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    /// Source passed to a known sink: rewritten, and it must parse.
    Source(Shape),
    /// A string beside a `.ty` file name: rewritten when it parses as a
    /// module, reported when it does not but looks like a program.
    Named,
    /// A piece of a program built at run time: never rewritten, reported
    /// when it looks like part of a program.
    Piece,
    /// The template or an argument of a format or `concat!` call that holds
    /// a program: never rewritten; the call is reported.
    InCall,
    /// Source in one place and a piece, or source of another shape, in
    /// another: reported.
    Conflict,
    /// Never source: an assertion's operand, a lexer's input, a string that
    /// is only looked up.
    Data,
    /// Used in a way the tool does not know: reported when it looks like a
    /// program.
    Unknown,
}

impl Role {
    /// Whether a value with this role ends up in a program.
    fn in_program(self) -> bool {
        matches!(
            self,
            Role::Source(_) | Role::Named | Role::Piece | Role::InCall | Role::Conflict
        )
    }
}

/// A format template or `concat!` call that holds a program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProgramCall {
    /// The source range of the call, from the macro's name to its closing
    /// bracket.
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) concat: bool,
}

/// The roles of a Rust source's literals.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Roles {
    /// The role of each literal of [`Lexed::strs`].
    pub(crate) strs: Vec<Role>,
    /// The calls that hold a program, in source order.
    pub(crate) calls: Vec<ProgramCall>,
}

/// The roles of the literals of `lexed`, the tokens of a source of the file
/// `path` (relative to the repository root).
pub(crate) fn roles(path: &str, lexed: &Lexed) -> Roles {
    let mut tree = Tree::new(path, lexed);
    let mut out = Roles::default();
    let mut index = vec![0; lexed.strs.len()];
    for (at, token) in lexed.tokens.iter().enumerate() {
        if let Tok::Str(i) = token.tok {
            index[i] = at;
        }
    }
    out.strs = index
        .iter()
        .map(|&at| tree.walk(at, at, Walk::default()))
        .collect();
    for at in 0..lexed.tokens.len() {
        let Some((name, open)) = tree.macro_at(at) else {
            continue;
        };
        let concat = name == "concat";
        if (concat || tree.template(open).is_some()) && tree.holds_program(open) {
            out.calls.push(ProgramCall {
                start: lexed.tokens[at].start,
                end: lexed
                    .tokens
                    .get(tree.close[open])
                    .or(lexed.tokens.last())
                    .map_or(0, |t| t.end),
                concat,
            });
        }
    }
    out
}

/// How deep the walk follows bindings and calls.
const MAX_DEPTH: usize = 12;

/// Methods after which a string is only looked up.
const INSPECTING: &[&str] = &[
    "bytes",
    "char_indices",
    "chars",
    "contains",
    "ends_with",
    "eq",
    "find",
    "is_empty",
    "len",
    "match_indices",
    "matches",
    "ne",
    "parse",
    "rfind",
    "rsplit_once",
    "split_once",
    "starts_with",
    "strip_prefix",
    "strip_suffix",
];

/// Methods and calls that hand their receiver or argument on unchanged.
const TRANSPARENT: &[&str] = &[
    "Ok",
    "Some",
    "as_ref",
    "as_slice",
    "as_str",
    "borrow",
    "clone",
    "cloned",
    "copied",
    "from",
    "into",
    "into_iter",
    "iter",
    "to_owned",
    "to_string",
    "to_vec",
];

const KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "fn",
    "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref",
    "return", "self", "Self", "static", "struct", "super", "trait", "type", "unsafe", "use",
    "where", "while",
];

/// The way from an occurrence of a value out to where it is used.
#[derive(Debug, Clone, Default)]
struct Walk {
    /// The steps from the literal into the value, innermost first.
    path: Vec<Step>,
    /// Whether the literal is only part of the value.
    embedded: bool,
    /// Whether a sibling names a `.ty` file.
    named: bool,
    depth: usize,
}

impl Walk {
    fn deeper(&self) -> Walk {
        Walk {
            path: self.path.clone(),
            embedded: false,
            named: false,
            depth: self.depth + 1,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// An element of an array or `vec!`.
    Elem,
    /// An element of a tuple.
    Tuple(usize),
    /// A field of a struct literal.
    Field,
}

/// What a bracket opens.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Group {
    Block,
    Struct(String),
    Call(String),
    Macro(String),
    Index,
    Tuple,
    Paren,
    Array,
}

/// What follows an occurrence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Postfix {
    /// Nothing, or only calls that hand the value on.
    Plain,
    /// The value is only looked up.
    Inspected,
    /// The value is transformed.
    Opaque,
}

struct Tree<'a> {
    path: &'a str,
    lexed: &'a Lexed,
    /// For each token, the innermost open bracket around it.
    parent: Vec<Option<usize>>,
    /// For an open bracket, its close (the token count when unclosed); for
    /// a close, its open; for any other token, itself.
    close: Vec<usize>,
    /// Whether each format or `concat!` call holds a program, by its open
    /// bracket.
    holds: HashMap<usize, bool>,
}

impl<'a> Tree<'a> {
    fn new(path: &'a str, lexed: &'a Lexed) -> Tree<'a> {
        let n = lexed.tokens.len();
        let mut parent = vec![None; n];
        let mut close: Vec<usize> = (0..n).collect();
        let mut stack: Vec<usize> = Vec::new();
        for (i, token) in lexed.tokens.iter().enumerate() {
            match token.tok {
                Tok::Open(_) => {
                    parent[i] = stack.last().copied();
                    close[i] = n;
                    stack.push(i);
                }
                Tok::Close(_) => {
                    if let Some(open) = stack.pop() {
                        close[open] = i;
                        close[i] = open;
                    }
                    parent[i] = stack.last().copied();
                }
                _ => parent[i] = stack.last().copied(),
            }
        }
        Tree {
            path,
            lexed,
            parent,
            close,
            holds: HashMap::new(),
        }
    }

    fn tok(&self, at: usize) -> Option<&'a Tok> {
        self.lexed.tokens.get(at).map(|t| &t.tok)
    }

    fn ident(&self, at: usize) -> Option<&'a str> {
        match self.tok(at) {
            Some(Tok::Ident(name)) => Some(name.as_str()),
            _ => None,
        }
    }

    fn is_punct(&self, at: usize, c: u8) -> bool {
        self.tok(at) == Some(&Tok::Punct(c))
    }

    /// The token after the group or token at `at`.
    fn next(&self, at: usize) -> usize {
        match self.tok(at) {
            Some(Tok::Open(_)) => self.close[at].saturating_add(1),
            _ => at + 1,
        }
    }

    /// The string value of the literal token at `at`.
    fn str_value(&self, at: usize) -> Option<&'a str> {
        match self.tok(at) {
            Some(Tok::Str(i)) => self.lexed.strs.get(*i).map(|s| s.value.as_str()),
            _ => None,
        }
    }

    /// The macro whose name is at `at`: its name and open bracket.
    fn macro_at(&self, at: usize) -> Option<(&'a str, usize)> {
        let name = self.ident(at)?;
        let open = at + 2;
        (self.is_punct(at + 1, b'!') && matches!(self.tok(open), Some(Tok::Open(_))))
            .then_some((name, open))
    }

    /// The role of the value at tokens `a..=b`.
    fn walk(&mut self, a: usize, b: usize, mut w: Walk) -> Role {
        if w.depth > MAX_DEPTH {
            return Role::Unknown;
        }
        let (b, postfix) = self.postfix(b);
        match postfix {
            Postfix::Inspected => return Role::Data,
            Postfix::Opaque => w.embedded = true,
            Postfix::Plain => {}
        }
        let Some(open) = self.parent[a] else {
            return self.statement(None, a, b, w);
        };
        match self.group(open) {
            Group::Block => self.statement(Some(open), a, b, w),
            Group::Index => Role::Data,
            Group::Struct(ty) => self.field(open, &ty, a, b, w),
            Group::Call(name) => self.call_arg(open, &name, a, b, w),
            Group::Macro(name) => self.macro_arg(open, &name, a, b, w),
            group @ (Group::Tuple | Group::Paren | Group::Array) => {
                self.element(open, &group, a, b, w)
            }
        }
    }

    /// Extends the occurrence ending at `b` over the method calls, fields,
    /// indexes, and `?` that follow it.
    fn postfix(&self, b: usize) -> (usize, Postfix) {
        let mut end = b;
        let mut kind = Postfix::Plain;
        loop {
            let dot = end + 1;
            if self.is_punct(dot, b'?') {
                end = dot;
                kind = Postfix::Opaque;
            } else if matches!(self.tok(dot), Some(Tok::Open(b'['))) {
                return (self.close[dot], Postfix::Inspected);
            } else if self.is_punct(dot, b'.') && !self.is_punct(dot + 1, b'.') {
                let Some(method) = self.ident(dot + 1) else {
                    return (end, kind);
                };
                if !matches!(self.tok(dot + 2), Some(Tok::Open(b'('))) {
                    end = dot + 1;
                    kind = Postfix::Opaque;
                    continue;
                }
                end = self.close[dot + 2];
                if INSPECTING.contains(&method) && kind == Postfix::Plain {
                    return (end, Postfix::Inspected);
                }
                if !TRANSPARENT.contains(&method) {
                    kind = Postfix::Opaque;
                }
            } else {
                return (end, kind);
            }
        }
    }

    /// What the bracket at `open` opens.
    fn group(&self, open: usize) -> Group {
        let Some(Tok::Open(bracket)) = self.tok(open) else {
            return Group::Paren;
        };
        let before = open.checked_sub(1);
        if let Some(at) = before.filter(|&at| self.is_punct(at, b'!'))
            && let Some(name) = at.checked_sub(1).and_then(|n| self.ident(n))
            && !KEYWORDS.contains(&name)
        {
            return Group::Macro(name.to_string());
        }
        if *bracket == b'{' {
            return match before.and_then(|at| self.struct_name(at)) {
                Some(ty) => Group::Struct(ty.to_string()),
                None => Group::Block,
            };
        }
        let callee = before.and_then(|at| self.ident(at)).filter(|n| is_name(n));
        let after_value = before.is_some_and(|at| {
            matches!(self.tok(at), Some(Tok::Close(b')' | b']'))) || self.is_punct(at, b'?')
        });
        match *bracket {
            b'(' if callee.is_some() => Group::Call(callee.unwrap_or_default().to_string()),
            b'(' if after_value => Group::Call(String::new()),
            b'[' if callee.is_some() || after_value => Group::Index,
            b'(' if self.segments(open).len() > 1 => Group::Tuple,
            b'(' => Group::Paren,
            _ => Group::Array,
        }
    }

    /// The type name of a struct literal whose `{` follows `at`.
    fn struct_name(&self, at: usize) -> Option<&'a str> {
        let name = self.ident(at)?;
        if !name.starts_with(|c: char| c.is_ascii_uppercase()) {
            return None;
        }
        let before = self.path_start(at).checked_sub(1)?;
        let starts_value = match self.tok(before)? {
            Tok::Punct(b'=') => self.is_assign(before),
            Tok::Punct(b',' | b'&') | Tok::Open(_) => true,
            Tok::Ident(word) => word == "return",
            _ => false,
        };
        starts_value.then_some(name)
    }

    /// The first token of the path that ends with the name at `at`, as in
    /// `typhoon_std_sources::StdSourceModule` or `String::from`.
    fn path_start(&self, at: usize) -> usize {
        let mut first = at;
        while first >= 3
            && self.is_punct(first - 1, b':')
            && self.is_punct(first - 2, b':')
            && self.ident(first - 3).is_some()
        {
            first -= 3;
        }
        first
    }

    /// The comma-separated segments of the group at `open`, as inclusive
    /// token ranges.
    fn segments(&self, open: usize) -> Vec<(usize, usize)> {
        let end = self.close[open];
        let mut out = Vec::new();
        let mut first = open + 1;
        let mut at = open + 1;
        while at < end {
            if self.is_punct(at, b',') {
                if at > first {
                    out.push((first, at - 1));
                }
                first = at + 1;
            }
            at = self.next(at);
        }
        if end > first {
            out.push((first, end - 1));
        }
        out
    }

    /// The index and range of the segment of `open` that holds `a`.
    fn segment(&self, open: usize, a: usize) -> Option<(usize, usize, usize)> {
        self.segments(open)
            .into_iter()
            .enumerate()
            .find(|(_, (first, last))| (*first..=*last).contains(&a))
            .map(|(k, (first, last))| (k, first, last))
    }

    /// Whether `a..=b` is all of `first..=last` but for leading `&`, `mut`.
    fn direct(&self, first: usize, last: usize, a: usize, b: usize) -> bool {
        b == last && (first..a).all(|at| self.is_punct(at, b'&') || self.ident(at) == Some("mut"))
    }

    /// Whether a segment of `open` other than the `k`th holds a string that
    /// names a `.ty` file.
    fn names_ty_file(&self, open: usize, k: usize) -> bool {
        self.segments(open)
            .into_iter()
            .enumerate()
            .filter(|&(i, _)| i != k)
            .any(|(_, (first, last))| {
                (first..=last).any(|at| self.str_value(at).is_some_and(|v| v.ends_with(".ty")))
            })
    }

    fn call_arg(&mut self, open: usize, name: &str, a: usize, b: usize, mut w: Walk) -> Role {
        let Some((k, first, last)) = self.segment(open, a) else {
            return Role::Unknown;
        };
        let direct = self.direct(first, last, a, b);
        w.embedded |= !direct;
        if let Some(shape) = sinks::call(self.path, name, k) {
            return if !w.embedded && w.path.is_empty() {
                Role::Source(shape)
            } else {
                finish(&w, Role::Piece)
            };
        }
        if !w.embedded && w.path.is_empty() && sinks::data_call(self.path, name) {
            return Role::Data;
        }
        w.named |= self.names_ty_file(open, k);
        let callee = self.path_start(open.saturating_sub(1));
        let end = self.close[open];
        if TRANSPARENT.contains(&name) && direct {
            return self.walk(callee, end, w);
        }
        // An unknown function: its result may carry the value.
        let mut out = w.deeper();
        out.embedded = true;
        let result = self.walk(callee, end, out);
        finish(&w, carried(result))
    }

    fn macro_arg(&mut self, open: usize, name: &str, a: usize, b: usize, mut w: Walk) -> Role {
        let Some((k, first, last)) = self.segment(open, a) else {
            return Role::Unknown;
        };
        let direct = self.direct(first, last, a, b);
        w.embedded |= !direct;
        if sinks::data_macro(name) {
            return Role::Data;
        }
        let start = open.saturating_sub(2);
        let end = self.close[open];
        if name == "vec" {
            w.path.push(Step::Elem);
            return self.walk(start, end, w);
        }
        if name == "concat" || sinks::template_arg(name).is_some() {
            return if self.holds_program(open) {
                Role::InCall
            } else {
                Role::Data
            };
        }
        if let Some(shape) = sinks::macro_call(self.path, name, k) {
            return if !w.embedded && w.path.is_empty() {
                Role::Source(shape)
            } else {
                finish(&w, Role::Piece)
            };
        }
        let mut out = w.deeper();
        out.embedded = true;
        let result = self.walk(start, end, out);
        finish(&w, carried(result))
    }

    fn element(&mut self, open: usize, group: &Group, a: usize, b: usize, mut w: Walk) -> Role {
        let Some((k, first, last)) = self.segment(open, a) else {
            return Role::Unknown;
        };
        w.embedded |= !self.direct(first, last, a, b);
        match group {
            Group::Tuple => {
                w.path.push(Step::Tuple(k));
                w.named |= self.names_ty_file(open, k);
            }
            Group::Array => w.path.push(Step::Elem),
            _ => {}
        }
        self.walk(open, self.close[open], w)
    }

    fn field(&mut self, open: usize, ty: &str, a: usize, b: usize, mut w: Walk) -> Role {
        let Some((k, first, last)) = self.segment(open, a) else {
            return Role::Unknown;
        };
        let named_field = self.ident(first).filter(|_| self.is_punct(first + 1, b':'));
        let value = first + 2;
        let direct = named_field.is_some() && a >= value && self.direct(value, last, a, b);
        w.embedded |= !direct;
        if !w.embedded && w.path.is_empty() && named_field.is_some_and(|f| sinks::field(ty, f)) {
            return Role::Source(Shape::Module);
        }
        w.named |= self.names_ty_file(open, k);
        w.path.push(Step::Field);
        let start = self.path_start(open.saturating_sub(1));
        self.walk(start, self.close[open], w)
    }

    /// The role of a value in a statement of the block at `block`, or of
    /// the file.
    fn statement(&mut self, block: Option<usize>, a: usize, b: usize, w: Walk) -> Role {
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
    fn statement_range(&self, block: Option<usize>, a: usize, b: usize) -> (usize, usize) {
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
    fn binding_statement(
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
    fn is_assign(&self, at: usize) -> bool {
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
    fn for_table(&mut self, s: usize, a: usize, b: usize, mut w: Walk) -> Role {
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
    fn pattern_var(&self, (from, to): (usize, usize), path: &mut Vec<Step>) -> Option<&'a str> {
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
    fn binding(&mut self, name: &str, (from, to): (usize, usize), w: Walk) -> Role {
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
    fn is_use(&self, at: usize) -> bool {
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

    /// The open bracket of the formatting macro whose template is the
    /// literal at `at`.
    fn template_open(&self, at: usize) -> Option<usize> {
        let open = self.parent[at]?;
        let Group::Macro(name) = self.group(open) else {
            return None;
        };
        let (k, first, last) = self.segment(open, at)?;
        (sinks::template_arg(&name) == Some(k) && first == at && last == at).then_some(open)
    }

    /// The template literal of the formatting macro at `open`.
    fn template(&self, open: usize) -> Option<usize> {
        let Group::Macro(name) = self.group(open) else {
            return None;
        };
        let (first, last) = *self.segments(open).get(sinks::template_arg(&name)?)?;
        (first == last && self.str_value(first).is_some()).then_some(first)
    }

    /// The strings that are whole arguments of the group at `open`.
    fn string_args(&self, open: usize) -> Vec<&'a str> {
        let segments = self.segments(open);
        let single = segments.iter().filter(|(first, last)| first == last);
        single.filter_map(|&(at, _)| self.str_value(at)).collect()
    }

    /// Whether the format or `concat!` call at `open` holds a program: its
    /// result reaches a program, or its text looks like one.
    fn holds_program(&mut self, open: usize) -> bool {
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

/// The role of a value passed to an unknown function or macro whose
/// result has the role `result`.
fn carried(result: Role) -> Role {
    if result.in_program() {
        Role::Piece
    } else {
        Role::Unknown
    }
}

/// Whether `word` names a function, not a keyword or a number.
fn is_name(word: &str) -> bool {
    !KEYWORDS.contains(&word) && word.starts_with(|c: char| c.is_alphabetic() || c == '_')
}

/// Settles a role at the end of a walk: an unknown use of a string beside a
/// `.ty` file name is that file's source.
fn finish(w: &Walk, role: Role) -> Role {
    match role {
        Role::Unknown if w.named && !w.embedded => Role::Named,
        Role::Unknown | Role::Piece if w.named && w.embedded => Role::Piece,
        other => other,
    }
}

/// The role of a binding from the roles of its uses.
fn combine(uses: &[Role]) -> Role {
    let mut shapes: Vec<Shape> = uses
        .iter()
        .filter_map(|r| match r {
            Role::Source(shape) => Some(*shape),
            _ => None,
        })
        .collect();
    shapes.dedup();
    let has = |role: Role| uses.contains(&role);
    let piece = has(Role::Piece) || has(Role::InCall);
    let mixed = piece && (!shapes.is_empty() || has(Role::Named));
    if has(Role::Conflict) || shapes.len() > 1 || mixed {
        return Role::Conflict;
    }
    if let Some(&shape) = shapes.first() {
        return Role::Source(shape);
    }
    if has(Role::Named) {
        Role::Named
    } else if piece {
        Role::Piece
    } else if uses.is_empty() || has(Role::Unknown) {
        Role::Unknown
    } else {
        Role::Data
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

#[cfg(test)]
#[path = "rust_roles_tests.rs"]
mod tests;
