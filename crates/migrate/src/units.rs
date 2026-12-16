//! The Typhoon sources inside one file (RFC-0015 §4.13 #1): a whole `.ty`
//! file, the `typhoon` code blocks of a Markdown file, and the string
//! literals of a Rust file, in its code and in the code blocks of its doc
//! comments. Each source keeps a map from its bytes back to the file, so
//! that an edit to the source becomes an edit to the file.

use crate::rust_lits::{self, Context, RustStr};

/// What a statement fragment is wrapped in to parse it as a module.
const FRAGMENT_PREFIX: &str = "fn main() {\n";
const FRAGMENT_SUFFIX: &str = "\n}\n";

/// The test helpers that wrap their first argument, a string of statements,
/// in `fn main() { ... }` (`crates/parser/tests`, `crates/sema/tests`).
const FRAGMENT_HELPERS: &[&str] = &[
    "in_main",
    "match_arms",
    "ok_main",
    "only",
    "rejects_main",
    "stmts",
    "stmts_dump",
    "with_max",
    "with_stack",
    "wrap_in_main",
];

/// The argument of a formatting macro that is its template, never source as
/// is: `format!("...")`, `writeln!(out, "...")`, `assert_eq!(a, b, "...")`.
fn template_arg(name: &str) -> Option<usize> {
    match name {
        "eprint" | "eprintln" | "format" | "format_args" | "panic" | "print" | "println"
        | "todo" | "unreachable" => Some(0),
        "assert" | "debug_assert" | "write" | "writeln" => Some(1),
        "assert_eq" | "assert_ne" | "debug_assert_eq" | "debug_assert_ne" => Some(2),
        _ => None,
    }
}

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

/// How a source is treated when it does not parse, or needs edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Origin {
    /// A `.ty` file or a `typhoon` code block: it must parse.
    Source,
    /// A Rust string passed to a fragment helper: it must parse.
    Fragment,
    /// Any other Rust string: rewritten when it parses as a module, and
    /// reported when it does not but looks like a Typhoon program.
    RustString,
    /// A Rust format template that looks like a Typhoon program: never
    /// rewritten, always reported.
    FormatTemplate,
    /// A piece of `concat!(...)` that looks like a Typhoon program: never
    /// rewritten, always reported.
    Concatenated,
}

/// One Typhoon source inside a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Unit {
    /// The module to parse: the source, or a fragment wrapped in `fn main`.
    pub(crate) text: String,
    /// Where the source starts in `text`.
    pub(crate) offset: usize,
    /// For each byte of the source, the file offset just past the text that
    /// produced it.
    pub(crate) ends: Vec<usize>,
    /// The 1-based line of the file on which the source starts.
    pub(crate) line: usize,
    /// How the source is treated.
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
}

/// Every Typhoon source of a file of kind `kind` whose text is `src`.
pub(crate) fn units(kind: FileKind, src: &str) -> Vec<Unit> {
    match kind {
        FileKind::Typhoon => vec![Unit {
            text: src.to_string(),
            offset: 0,
            ends: (1..=src.len()).collect(),
            line: 1,
            origin: Origin::Source,
        }],
        FileKind::Markdown => fences(src)
            .into_iter()
            .filter(|fence| fence.info == "typhoon")
            .map(|fence| block_unit(src, &fence, &identity(src.len())))
            .collect(),
        FileKind::Rust => rust_units(src),
    }
}

fn identity(len: usize) -> Vec<usize> {
    (1..=len).collect()
}

/// The sources of a Rust file: its string literals, and those of the Rust
/// code blocks of its doc comments, and its doc comments' `typhoon` blocks.
fn rust_units(src: &str) -> Vec<Unit> {
    let mut out: Vec<Unit> = rust_lits::string_literals(src)
        .into_iter()
        .filter_map(|lit| {
            let ends = lit.ends.clone();
            literal_unit(src, &lit, ends)
        })
        .collect();
    for doc in rust_lits::doc_comments(src) {
        for fence in fences(&doc.text) {
            if fence.info == "typhoon" {
                out.push(block_unit(src, &fence, &doc.ends));
            } else if is_rust_fence(&fence.info) {
                let code = doc.text.get(fence.start..fence.end).unwrap_or_default();
                for lit in rust_lits::string_literals(code) {
                    let ends = compose(&doc.ends, fence.start, &lit.ends);
                    out.extend(literal_unit(src, &lit, ends));
                }
            }
        }
    }
    out.sort_by_key(|unit| (unit.line, unit.ends.first().copied()));
    out
}

/// Maps the end offsets `inner`, relative to `outer_text[base..]`, through
/// `outer`, the end offsets of `outer_text` in the file.
fn compose(outer: &[usize], base: usize, inner: &[usize]) -> Vec<usize> {
    inner
        .iter()
        .map(|&end| {
            let at = (base + end).checked_sub(1);
            at.and_then(|at| outer.get(at)).copied().unwrap_or(0)
        })
        .collect()
}

/// The source a Rust string literal holds, or `None` when it is not one.
/// `ends` maps the literal's bytes to the file.
fn literal_unit(src: &str, lit: &RustStr, ends: Vec<usize>) -> Option<Unit> {
    let origin = match &lit.context {
        Context::Call { name, arg: 0 } if FRAGMENT_HELPERS.contains(&name.as_str()) => {
            Origin::Fragment
        }
        Context::Macro { name, .. } if name == "concat" => Origin::Concatenated,
        Context::Macro { name, arg } if template_arg(name) == Some(*arg) => Origin::FormatTemplate,
        _ => Origin::RustString,
    };
    if matches!(origin, Origin::FormatTemplate | Origin::Concatenated)
        && !looks_like_typhoon(&lit.value)
    {
        return None;
    }
    let first = ends.first().map_or(lit.start, |end| end.saturating_sub(1));
    let line = line_of(src, first);
    let (text, offset) = if origin == Origin::Fragment {
        let text = format!("{FRAGMENT_PREFIX}{}{FRAGMENT_SUFFIX}", lit.value);
        (text, FRAGMENT_PREFIX.len())
    } else {
        (lit.value.clone(), 0)
    };
    Some(Unit {
        text,
        offset,
        ends,
        line,
        origin,
    })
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

fn line_of(src: &str, offset: usize) -> usize {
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
