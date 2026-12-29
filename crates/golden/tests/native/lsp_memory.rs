//! What the language server has forgotten is not in memory any more either.
//!
//! How many entries a `dict` has does not tell: what was removed may be held by
//! the place where it was. So this asks the collector, with a program that uses
//! the module of the server and a few lines of C.

use std::fs;
use std::os::unix::fs::symlink;
use std::process::Command;

use crate::build::{clang, output};
use crate::compiler::{Compiler, GC_STRESS, repo_root};
use crate::lsp_client::LIMIT;
use crate::proc::run_text;
use crate::run::{Test, tests};
use crate::scratch::Scratch;

pub(super) fn tests() -> Vec<Test> {
    tests![
        answers_that_nobody_has_are_freed,
        names_that_nobody_can_ask_about_are_freed,
    ]
}

/// Declared by hand, as in `alloc_elision.rs`: the header is not always there.
const PROBE_C: &str = r#"
#include <stddef.h>
#include <stdint.h>

extern void GC_gcollect(void);
extern size_t GC_get_heap_size(void);
extern size_t GC_get_free_bytes(void);

int64_t probe_live_bytes(void) {
    GC_gcollect();
    return (int64_t)(GC_get_heap_size() - GC_get_free_bytes());
}
"#;

/// Of a thousand programs some import a module with a thousand others below it,
/// which are called something else each time. The tables have so many entries
/// that they are not built anew meanwhile, nor after everybody has left.
const PROGRAM: &str = r#"
import lsp.answers;
import lsp.answers.AnswerBook;
import lsp.answers.Answers;

@link("probe.o")
extern gc { fn probe_live_bytes() -> int; }

const LARGE: int = 20;

fn tell(book: AnswerBook, i: int, names: list<str>) {
    let told = {f"m{i}": Answers(imports={}, below=answers.text_of(names))};
    let _ = book.record(f"p{i}", "/w", "/w", told);
}

fn tell_all(book: AnswerBook, round: int) {
    let long = "".join(["n" for _ in range(100)]);
    for i in range(LARGE) {
        tell(book, i, [f"{long}{round}_{number}" for number in range(1000)]);
    }
}

fn main() {
    let book = AnswerBook.new();
    for i in range(1000) {
        tell(book, i, []);
    }
    tell_all(book, 0);
    let before = gc.probe_live_bytes();
    for round in range(1, 11) {
        tell_all(book, round);
    }
    let replaced = gc.probe_live_bytes();
    for i in range(1000) {
        book.drop_root(f"p{i}");
    }
    print(replaced - before, before - gc.probe_live_bytes(), len(book.by_root) + len(book.known));
}
"#;

/// Forty documents with a thousand functions each, whose names are all in the
/// index of their root. One of them changes ten times, and then all are closed.
const NAMES: &str = r#"
import lsp.project.Project;
import lsp.positions.Position;
import lsp.session.Session;

@link("probe.o")
extern gc { fn probe_live_bytes() -> int; }

const LARGE: int = 40;

fn text(round: int) -> str {
    return "\n".join([f"fn f{round}_{i}(a: int) -> int {{ let b = a; return b + a; }}" for i in range(1000)]);
}

fn settle(session: Session) {
    while True {
        let root = session.next(1 << 60);
        if root is None { return; }
        let _ = session.check(root, 0);
        session.outbox.clear();
    }
}

fn is_known(session: Session, uri: str) -> bool {
    let found = session.find(session.docs.by_uri[uri], Position(line=999, character=3), 0);
    return found is not None;
}

fn fill(session: Session) {
    for i in range(LARGE) {
        session.open(f"untitled:{i}", 1, text(0), False, 0);
    }
    settle(session);
}

fn main() {
    let session = Session.new([], Project(entries=[]), False, False);
    let empty = gc.probe_live_bytes();
    fill(session);
    let full = gc.probe_live_bytes();
    let mut known = 0;
    for round in range(1, 11) {
        session.change("untitled:0", round + 1, text(round), False, 0);
        if is_known(session, "untitled:0") { known += 1; }
    }
    let changed = gc.probe_live_bytes();
    for i in range(LARGE) {
        session.close(f"untitled:{i}", 0);
    }
    print(full - empty, changed - full, gc.probe_live_bytes() - empty, known);
}
"#;

/// Builds `program`, which can use the modules `parts` of the compiler, runs it,
/// and returns the numbers that it prints.
fn numbers_of(compiler: &Compiler, program: &str, parts: &[&str]) -> Vec<i64> {
    let scratch = Scratch::new("lsp-memory");
    let path = |name: &str| scratch.join(name);
    for part in parts {
        symlink(repo_root().join("compiler").join(part), path(part)).expect("a link");
    }
    fs::write(path("probe.c"), PROBE_C).expect("write the C part");
    fs::write(path("main.ty"), program).expect("write the program");
    let mut compile = clang();
    compile.args(["-O2", "-c"]).arg(path("probe.c"));
    let out = output(compile.arg("-o").arg(path("probe.o")));
    assert!(out.status.success(), "{out:?}");
    compiler
        .build(&path("main.ty"), &path("main"), &[])
        .unwrap_or_else(|err| panic!("the program did not compile:\n{err}"));

    let mut program = Command::new(path("main"));
    let (code, stdout, stderr) = run_text(program.env_remove(GC_STRESS), LIMIT);
    assert_eq!((code, stderr.as_str()), (0, ""));
    stdout
        .split_whitespace()
        .map(|word| word.parse().expect("a number"))
        .collect()
}

fn answers_that_nobody_has_are_freed(compiler: &Compiler) {
    let numbers = numbers_of(compiler, PROGRAM, &["lsp"]);
    let [more, less, entries] = numbers[..] else {
        panic!("not three numbers: {numbers:?}");
    };
    // The names for one program, a thousand of a hundred bytes. The collector may take
    // some number for an address, so a few of them can still be there.
    const LARGE: i64 = 100_000;
    assert!(more < 5 * LARGE, "{more} bytes of what was replaced");
    assert!(less > 15 * LARGE, "only {less} bytes less at the end");
    assert_eq!(entries, 0);
}

fn names_that_nobody_can_ask_about_are_freed(compiler: &Compiler) {
    let parts: Vec<String> = fs::read_dir(repo_root().join("compiler"))
        .expect("the compiler")
        .map(|entry| entry.expect("an entry"))
        .filter(|entry| entry.path().is_dir())
        .map(|entry| entry.file_name().into_string().expect("a name"))
        .collect();
    let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
    let numbers = numbers_of(compiler, NAMES, &parts);
    let [all, more, left, known] = numbers[..] else {
        panic!("not four numbers: {numbers:?}");
    };
    assert_eq!(known, 10, "every text was asked about");
    let one = all / 40;
    assert!(one > 500_000, "only {one} bytes for a document");
    assert!(more < 4 * one, "{more} bytes of texts before the last one");
    // The texts themselves are small, but there are other tables as well.
    assert!(left < all / 4, "{left} bytes of {all} after all are closed");
}
