//! The bracket structure of a Rust source's tokens, and what each bracket
//! opens.

use std::collections::HashMap;

use crate::rust_lits::{Lexed, Tok};
use crate::sinks::{Callee, Import, Names};

use super::{INSPECTING, KEYWORDS, Role, TRANSPARENT, Uses, is_name};

/// What a bracket opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Group {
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
pub(super) enum Postfix {
    /// Nothing, or only calls that hand the value on.
    Plain,
    /// The value is only looked up.
    Inspected,
    /// The value is transformed.
    Opaque,
}

pub(super) struct Tree<'a> {
    pub(super) path: &'a str,
    pub(super) lexed: &'a Lexed,
    /// For each token, the innermost open bracket around it.
    pub(super) parent: Vec<Option<usize>>,
    /// For an open bracket, its close (the token count when unclosed); for
    /// a close, its open; for any other token, itself.
    pub(super) close: Vec<usize>,
    /// Whether each format or `concat!` call holds a program, by its open
    /// bracket.
    pub(super) holds: HashMap<usize, bool>,
    /// What the file defines and imports.
    pub(super) names: Names,
    /// The role of each variable's uses the walk has read.
    pub(super) uses: HashMap<Uses, Role>,
}

impl<'a> Tree<'a> {
    pub(super) fn new(path: &'a str, lexed: &'a Lexed) -> Tree<'a> {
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
        let mut tree = Tree {
            path,
            lexed,
            parent,
            close,
            holds: HashMap::new(),
            names: Names::default(),
            uses: HashMap::new(),
        };
        tree.names = tree.file_names();
        tree
    }

    /// The functions and macros the file defines, and the names its `use`
    /// items import with the first segment of their paths.
    fn file_names(&self) -> Names {
        let mut names = Names::default();
        for at in 0..self.lexed.tokens.len() {
            match self.ident(at) {
                Some("fn") => names.defined.extend(self.ident(at + 1).map(str::to_string)),
                Some("macro_rules") if self.is_punct(at + 1, b'!') => {
                    names.defined.extend(self.ident(at + 2).map(str::to_string));
                }
                Some("use") => names.imported.extend(self.imports(at)),
                _ => {}
            }
        }
        names
    }

    /// The names the `use` item at `at` imports one by one, each with the
    /// first segment of the item's path; a glob imports none.
    fn imports(&self, at: usize) -> Vec<Import> {
        let mut first = at + 1;
        while self.is_punct(first, b':') {
            first += 1;
        }
        let Some(root) = self.ident(first) else {
            return Vec::new();
        };
        let mut out: Vec<Import> = Vec::new();
        let mut i = first + 1;
        while i < self.lexed.tokens.len() && !self.is_punct(i, b';') {
            let segment = self.is_punct(i + 1, b':') && self.is_punct(i + 2, b':');
            let renamed = i >= 1 && self.ident(i - 1) == Some("as");
            match self.ident(i) {
                Some(name) if renamed => {
                    if let Some(last) = out.last_mut() {
                        last.name = name.to_string();
                    }
                }
                Some(name) if !segment && name != "as" => out.push(Import {
                    name: name.to_string(),
                    original: name.to_string(),
                    root: root.to_string(),
                }),
                _ => {}
            }
            i += 1;
        }
        out
    }

    /// How the call whose name is at `name` names its function or macro.
    pub(super) fn callee(&self, name: usize) -> Callee<'a> {
        let Some(before) = name.checked_sub(1) else {
            return Callee::Bare;
        };
        if self.is_punct(before, b'.') {
            return Callee::Method;
        }
        let qualified =
            before >= 2 && self.is_punct(before, b':') && self.is_punct(before - 1, b':');
        match qualified.then(|| self.ident(before - 2)).flatten() {
            Some(segment) if self.path_start(name) == before - 2 => Callee::Path(segment),
            Some(segment) => Callee::Nested(segment),
            None => Callee::Bare,
        }
    }

    pub(super) fn tok(&self, at: usize) -> Option<&'a Tok> {
        self.lexed.tokens.get(at).map(|t| &t.tok)
    }

    pub(super) fn ident(&self, at: usize) -> Option<&'a str> {
        match self.tok(at) {
            Some(Tok::Ident(name)) => Some(name.as_str()),
            _ => None,
        }
    }

    pub(super) fn is_punct(&self, at: usize, c: u8) -> bool {
        self.tok(at) == Some(&Tok::Punct(c))
    }

    /// The token after the group or token at `at`.
    pub(super) fn next(&self, at: usize) -> usize {
        match self.tok(at) {
            Some(Tok::Open(_)) => self.close[at].saturating_add(1),
            _ => at + 1,
        }
    }

    /// The string value of the literal token at `at`.
    pub(super) fn str_value(&self, at: usize) -> Option<&'a str> {
        match self.tok(at) {
            Some(Tok::Str(i)) => self.lexed.strs.get(*i).map(|s| s.value.as_str()),
            _ => None,
        }
    }

    /// The macro whose name is at `at`: its name and open bracket.
    pub(super) fn macro_at(&self, at: usize) -> Option<(&'a str, usize)> {
        let name = self.ident(at)?;
        let open = at + 2;
        (self.is_punct(at + 1, b'!') && matches!(self.tok(open), Some(Tok::Open(_))))
            .then_some((name, open))
    }

    /// Extends the occurrence ending at `b` over the method calls, fields,
    /// indexes, and `?` that follow it; with how many indexes it takes.
    pub(super) fn postfix(&self, b: usize) -> (usize, Postfix, usize) {
        let mut end = b;
        let mut kind = Postfix::Plain;
        let mut indexes = 0;
        loop {
            let dot = end + 1;
            if self.is_punct(dot, b'?') {
                end = dot;
                kind = Postfix::Opaque;
            } else if matches!(self.tok(dot), Some(Tok::Open(b'['))) {
                end = self.close[dot];
                indexes += 1;
            } else if self.is_punct(dot, b'.') && !self.is_punct(dot + 1, b'.') {
                let Some(method) = self.ident(dot + 1) else {
                    return (end, kind, indexes);
                };
                if !matches!(self.tok(dot + 2), Some(Tok::Open(b'('))) {
                    end = dot + 1;
                    kind = Postfix::Opaque;
                    continue;
                }
                end = self.close[dot + 2];
                if INSPECTING.contains(&method) && kind == Postfix::Plain {
                    return (end, Postfix::Inspected, indexes);
                }
                if !TRANSPARENT.contains(&method) {
                    kind = Postfix::Opaque;
                }
            } else {
                return (end, kind, indexes);
            }
        }
    }

    /// What the bracket at `open` opens.
    pub(super) fn group(&self, open: usize) -> Group {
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
    pub(super) fn struct_name(&self, at: usize) -> Option<&'a str> {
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
    pub(super) fn path_start(&self, at: usize) -> usize {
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
    pub(super) fn segments(&self, open: usize) -> Vec<(usize, usize)> {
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
    pub(super) fn segment(&self, open: usize, a: usize) -> Option<(usize, usize, usize)> {
        self.segments(open)
            .into_iter()
            .enumerate()
            .find(|(_, (first, last))| (*first..=*last).contains(&a))
            .map(|(k, (first, last))| (k, first, last))
    }

    /// Whether `a..=b` is all of `first..=last` but for leading `&`, `mut`.
    pub(super) fn direct(&self, first: usize, last: usize, a: usize, b: usize) -> bool {
        b == last && (first..a).all(|at| self.is_punct(at, b'&') || self.ident(at) == Some("mut"))
    }

    /// Whether the `k`th segment of `open` holds a string that names a
    /// `.ty` file.
    pub(super) fn names_ty(&self, open: usize, k: usize) -> bool {
        self.segments(open).get(k).is_some_and(|&(first, last)| {
            (first..=last).any(|at| self.str_value(at).is_some_and(|v| v.ends_with(".ty")))
        })
    }
}
