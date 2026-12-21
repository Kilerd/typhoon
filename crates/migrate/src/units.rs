//! The Typhoon sources inside one file (RFC-0015 §4.13 #1): a whole `.ty`
//! file, the `typhoon` code blocks of a Markdown file, and the string
//! literals of a Rust file, in its code and in the code blocks of its doc
//! comments. Each source keeps a map from its bytes back to the file, so
//! that an edit to the source becomes an edit to the file.
//!
//! A Rust string is a source only where `crate::rust_roles` finds it
//! written as an argument of a call that surely names a sink; other strings
//! that may hold a program, the format and `concat!` calls that hold one,
//! and the `typhoon` blocks of doc comments are reported instead.

use crate::locked::Kind;
use crate::probe;
use crate::rust_lits::{self, Lexed, RustStr};
use crate::rust_roles::{self, Role};
use crate::sinks::{Shape, Wrapper};

/// The kinds of file that hold Typhoon sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum FileKind {
    /// A `.ty` file.
    Typhoon,
    /// `README.md` or `docs/DESIGN.md`.
    Markdown,
    /// A `.rs` file.
    Rust,
}

/// How a source is treated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Origin {
    /// A `.ty` file, a `typhoon` code block of a Markdown file, or a Rust
    /// string written as an argument of a call that surely names a sink:
    /// rewritten, and it must parse.
    Source,
    /// A Rust string built into a program at run time: reported when it
    /// may be part of a program, never rewritten.
    Piece,
    /// A Rust string that may reach a sink another way, or a `typhoon`
    /// block of a doc comment: always reported, never rewritten. It is in
    /// the shape of its one known use as source when `shaped`.
    Indirect { shaped: bool },
    /// A Rust string used in a way the tool does not know: reported when it
    /// may hold a program.
    Unknown,
}

/// One Typhoon source inside a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Unit {
    /// The module to parse: the source, or a fragment in its wrapper.
    pub(crate) text: String,
    /// Where the source starts in `text`.
    pub(crate) offset: usize,
    /// For each byte of the source, the file offset just past the text that
    /// produced it.
    pub(crate) ends: Vec<usize>,
    /// The 1-based line of the file on which the source starts.
    pub(crate) line: usize,
    pub(crate) origin: Origin,
}

impl Unit {
    /// The file offset at which text inserted at `at` in [`Unit::text`]
    /// goes: just past the source byte before `at`. `None` outside the
    /// source, in a fragment's wrapper.
    pub(crate) fn file_offset(&self, at: usize) -> Option<usize> {
        let index = at.checked_sub(self.offset + 1)?;
        self.ends.get(index).copied()
    }

    /// The source without its wrapper.
    pub(crate) fn own(&self) -> &str {
        let end = self.offset + self.ends.len();
        self.text.get(self.offset..end).unwrap_or_default()
    }
}

/// A place reported as it is, without parsing it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Note {
    pub(crate) line: usize,
    pub(crate) kind: Kind,
    pub(crate) what: &'static str,
    /// The text the place is identified by.
    pub(crate) text: String,
}

/// The sources of a file and the places reported without parsing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Sources {
    pub(crate) units: Vec<Unit>,
    pub(crate) notes: Vec<Note>,
}

/// Every Typhoon source of the file `path` (relative to the repository
/// root), of kind `kind`, whose text is `src`.
pub(crate) fn sources(kind: FileKind, path: &str, src: &str) -> Sources {
    match kind {
        FileKind::Typhoon => Sources {
            units: vec![Unit {
                text: src.to_string(),
                offset: 0,
                ends: (1..=src.len()).collect(),
                line: 1,
                origin: Origin::Source,
            }],
            notes: Vec::new(),
        },
        FileKind::Markdown => Sources {
            units: fences(src)
                .into_iter()
                .filter(|fence| fence.info == "typhoon")
                .map(|fence| block_unit(src, &fence, &(1..=src.len()).collect::<Vec<_>>()))
                .collect(),
            notes: Vec::new(),
        },
        FileKind::Rust => rust_sources(path, src),
    }
}

/// The sources of a Rust file: its string literals, those of the Rust code
/// blocks of its doc comments, and its doc comments' `typhoon` blocks.
fn rust_sources(path: &str, src: &str) -> Sources {
    let mut out = Sources::default();
    let identity: Vec<usize> = (1..=src.len()).collect();
    code_sources(path, src, src, &identity, &mut out);
    for doc in rust_lits::doc_comments(src) {
        for fence in fences(&doc.text) {
            if fence.info == "typhoon" {
                let mut unit = block_unit(src, &fence, &doc.ends);
                unit.origin = Origin::Indirect { shaped: true };
                out.units.push(unit);
            } else if is_rust_fence(&fence.info) {
                let code = doc.text.get(fence.start..fence.end).unwrap_or_default();
                let ends = doc.ends.get(fence.start..fence.end).unwrap_or_default();
                code_sources(path, src, code, ends, &mut out);
            }
        }
    }
    out.units
        .sort_by_key(|unit| (unit.line, unit.ends.first().copied()));
    out.notes.sort_by_key(|note| note.line);
    out
}

/// The sources of the Rust code `code`, whose bytes map to the file `src`
/// through `ends`.
fn code_sources(path: &str, src: &str, code: &str, ends: &[usize], out: &mut Sources) {
    let lexed = rust_lits::lex(code);
    let roles = rust_roles::roles(path, &lexed);
    let line = |at: usize| line_of(src, file_start(ends, at));
    for (lit, role) in lexed.strs.iter().zip(&roles.strs) {
        if let Some(unit) = literal_unit(lit, *role, ends, line(lit.start)) {
            out.units.push(unit);
        }
    }
    for call in roles
        .calls
        .iter()
        .filter(|call| call.holds || probe::template_like(&call.text, &call.bare))
    {
        let (kind, what) = if call.concat {
            (Kind::Concatenated, "a `concat!` call holds a program")
        } else {
            (Kind::FormatTemplate, "a format template holds a program")
        };
        out.notes.push(Note {
            line: line(call.start),
            kind,
            what,
            text: code
                .get(call.start..call.end)
                .unwrap_or_default()
                .to_string(),
        });
    }
    out.notes.extend(bad_strings(code, &lexed, line));
}

/// The string literals of `lexed` whose escapes are invalid.
fn bad_strings(code: &str, lexed: &Lexed, line: impl Fn(usize) -> usize) -> Vec<Note> {
    lexed
        .bad
        .iter()
        .map(|bad| Note {
            line: line(bad.escape),
            kind: Kind::SyntaxError,
            what: "a string literal has an invalid escape",
            text: code.get(bad.start..bad.end).unwrap_or_default().to_string(),
        })
        .collect()
}

/// The file offset of the byte at `at` in a text that maps to the file
/// through `ends`.
fn file_start(ends: &[usize], at: usize) -> usize {
    ends.get(at).map_or(0, |end| end.saturating_sub(1))
}

/// The source a Rust string literal with `role` holds, or `None` when the
/// rewriter has nothing to do with it. `ends` maps the code to the file.
fn literal_unit(lit: &RustStr, role: Role, ends: &[usize], line: usize) -> Option<Unit> {
    let (origin, wrapper) = match role {
        Role::Source(Shape::Module) => (Origin::Source, None),
        Role::Source(Shape::Wrapped(wrapper)) => (Origin::Source, Some(wrapper)),
        Role::Piece => (Origin::Piece, None),
        Role::Indirect(Some(Shape::Module)) => (Origin::Indirect { shaped: true }, None),
        Role::Indirect(Some(Shape::Wrapped(wrapper))) => {
            (Origin::Indirect { shaped: true }, Some(wrapper))
        }
        Role::Indirect(None) => (Origin::Indirect { shaped: false }, None),
        Role::Unknown => (Origin::Unknown, None),
        Role::InCall | Role::Data => return None,
    };
    let lit_ends = compose(ends, &lit.ends);
    let (prefix, suffix) = wrapper.map_or(("", ""), Wrapper::parts);
    Some(Unit {
        text: format!("{prefix}{}{suffix}", lit.value),
        offset: prefix.len(),
        ends: lit_ends,
        line,
        origin,
    })
}

/// Maps the end offsets `inner`, relative to a text whose bytes map to the
/// file through `outer`, to file offsets.
fn compose(outer: &[usize], inner: &[usize]) -> Vec<usize> {
    inner
        .iter()
        .map(|&end| {
            let at = end.checked_sub(1);
            at.and_then(|at| outer.get(at)).copied().unwrap_or(0)
        })
        .collect()
}

/// Whether `text`, which does not parse, is still meant as a Typhoon
/// program: a line declares a function or opens a declaration body.
pub(crate) fn looks_like_typhoon(text: &str) -> bool {
    text.lines().any(|line| {
        let line = line.trim_start();
        let line = line.strip_prefix("pub ").unwrap_or(line);
        let declares = |keyword: &str, mark: char| line.starts_with(keyword) && line.contains(mark);
        declares("fn ", '(')
            || ["struct ", "enum ", "trait ", "impl ", "extern "]
                .iter()
                .any(|keyword| declares(keyword, '{'))
    })
}

pub(crate) fn line_of(src: &str, offset: usize) -> usize {
    let end = offset.min(src.len());
    src.as_bytes()[..end]
        .iter()
        .filter(|&&b| b == b'\n')
        .count()
        + 1
}

/// A fenced code block: its info string and the byte range of its content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Fence {
    pub(crate) info: String,
    pub(crate) start: usize,
    pub(crate) end: usize,
}

/// The fenced code blocks of Markdown `text`. An unclosed block runs to the
/// end of the text.
pub(crate) fn fences(text: &str) -> Vec<Fence> {
    let mut out = Vec::new();
    let mut open: Option<(String, usize)> = None;
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim();
        if let Some(info) = trimmed.strip_prefix("```") {
            match open.take() {
                Some((info, start)) => out.push(Fence {
                    info,
                    start,
                    end: offset,
                }),
                None => open = Some((info.trim().to_string(), offset + line.len())),
            }
        }
        offset += line.len();
    }
    if let Some((info, start)) = open {
        out.push(Fence {
            info,
            start,
            end: text.len(),
        });
    }
    out
}

/// Whether rustdoc compiles a block with this info string as Rust.
fn is_rust_fence(info: &str) -> bool {
    info.split(',').map(str::trim).all(|attr| {
        attr.is_empty()
            || attr.starts_with("edition")
            || ["rust", "no_run", "ignore", "should_panic", "compile_fail"].contains(&attr)
    })
}

/// The source of the code block `fence` in a text whose bytes map to the
/// file through `ends`.
fn block_unit(src: &str, fence: &Fence, ends: &[usize]) -> Unit {
    let block_ends = ends
        .get(fence.start..fence.end)
        .unwrap_or_default()
        .to_vec();
    // The content, read back from the file byte by byte.
    let bytes: Vec<u8> = block_ends
        .iter()
        .filter_map(|&end| src.as_bytes().get(end.checked_sub(1)?).copied())
        .collect();
    let first = block_ends.first().map_or(0, |end| end.saturating_sub(1));
    Unit {
        text: String::from_utf8_lossy(&bytes).into_owned(),
        offset: 0,
        ends: block_ends,
        line: line_of(src, first),
        origin: Origin::Source,
    }
}

#[cfg(test)]
#[path = "units_tests.rs"]
mod tests;
