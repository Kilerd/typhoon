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

mod bindings;
mod flow;
mod templates;
mod tree;

use crate::rust_lits::{Lexed, Tok};
use crate::sinks::Shape;

use tree::Tree;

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

#[cfg(test)]
#[path = "rust_roles_tests.rs"]
mod tests;
