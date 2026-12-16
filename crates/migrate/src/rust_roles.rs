//! What each string literal of a Rust source is to the rewriter (RFC-0015
//! §4.13 #1), found from where its value goes.
//!
//! A literal is source only when it surely reaches a known sink
//! (`crate::sinks`) as is: as the argument itself, as the content written
//! to a `.ty` file or paired with a `.ty` name in a file table, or through
//! a `let`, `const`, or `static` binding or a table a `for` loop
//! destructures whose every use is that sink. A binding that is also used
//! another way is a conflict, and one declared again in its scope unknown. A
//! literal that is formatted, concatenated, or otherwise built into a
//! program is a piece of it, and a format template or `concat!` call that
//! holds a program, or whose result goes where the walk cannot follow, is
//! reported as a whole; none of them is ever rewritten. Assertion operands,
//! lexer inputs, and looked-up strings are data. Anything else is unknown,
//! and the caller reports it when it may hold a program.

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
    /// A piece of a program built at run time: never rewritten, reported
    /// when it looks like part of a program.
    Piece,
    /// The template or an argument of a format or `concat!` call that holds
    /// a program: never rewritten; the call is reported.
    InCall,
    /// Source in one place and used another way, or source of another
    /// shape, in another: reported, read in the shape of its one known use
    /// as source, if any.
    Conflict(Option<Shape>),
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
            Role::Source(_) | Role::Piece | Role::InCall | Role::Conflict(_)
        )
    }
}

/// A format template or `concat!` call that holds a program, or may.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProgramCall {
    /// The source range of the call, from the macro's name to its closing
    /// bracket.
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) concat: bool,
    /// Whether the call surely holds a program: its result reaches one, or
    /// its text looks like one. Otherwise its result goes where the walk
    /// cannot follow, and the caller judges its text.
    pub(crate) holds: bool,
    /// The text of the call: the template with each placeholder an
    /// identifier, or the strings `concat!` joins.
    pub(crate) text: String,
}

/// The roles of a Rust source's literals.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Roles {
    /// The role of each literal of [`Lexed::strs`].
    pub(crate) strs: Vec<Role>,
    /// The calls that hold a program or may, in source order.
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
        let Some(text) = tree.call_text(open, concat) else {
            continue;
        };
        let end = tree.close[open];
        let holds = tree.holds_program(open);
        if holds || tree.walk(at, end, Walk::default()) == Role::Unknown {
            out.calls.push(ProgramCall {
                start: lexed.tokens[at].start,
                end: lexed
                    .tokens
                    .get(end)
                    .or(lexed.tokens.last())
                    .map_or(0, |t| t.end),
                concat,
                holds,
                text,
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
    /// Whether the value is what a closure returns, not the value at the
    /// tokens walked.
    returned: bool,
    depth: usize,
}

/// A variable's uses, as the walk reads them: its name, the tokens of its
/// scope, how often it may be declared there, and the walk's state.
type Uses = (String, (usize, usize), usize, bool, bool, Vec<Step>);

impl Walk {
    fn deeper(&self) -> Walk {
        Walk {
            path: self.path.clone(),
            embedded: false,
            returned: false,
            depth: self.depth + 1,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Step {
    /// An element of an array or `vec!`.
    Elem,
    /// An element of a tuple, and whether it is a pair whose first element
    /// names a `.ty` file.
    Tuple(usize, bool),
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

/// The role of a binding from the roles of its uses: source only when
/// every use is source of one shape, and a conflict when any use is source
/// and another is not.
fn combine(uses: &[Role]) -> Role {
    let mut shapes: Vec<Shape> = Vec::new();
    for role in uses {
        if let Role::Source(shape) | Role::Conflict(Some(shape)) = role
            && !shapes.contains(shape)
        {
            shapes.push(*shape);
        }
    }
    let one = shapes.first().copied().filter(|_| shapes.len() == 1);
    let sources = uses.iter().filter(|r| matches!(r, Role::Source(_))).count();
    if sources > 0
        && sources == uses.len()
        && let Some(shape) = one
    {
        return Role::Source(shape);
    }
    if sources > 0 || uses.iter().any(|r| matches!(r, Role::Conflict(_))) {
        return Role::Conflict(one);
    }
    if uses.iter().any(|r| matches!(r, Role::Piece | Role::InCall)) {
        Role::Piece
    } else if uses.is_empty() || uses.contains(&Role::Unknown) {
        Role::Unknown
    } else {
        Role::Data
    }
}

#[cfg(test)]
#[path = "rust_roles_tests.rs"]
mod tests;
