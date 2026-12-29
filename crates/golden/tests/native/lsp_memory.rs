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
        names_that_another_program_has_are_freed,
        ids_of_roots_that_are_gone_are_freed,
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
import lsp.hover;
import lsp.project.Project;
import lsp.positions.Position;
import lsp.session.Session;

@link("probe.o")
extern gc { fn probe_live_bytes() -> int; }

const LARGE: int = 40;

# Neither the names nor the types are those of the round before.
fn type_of(round: int) -> str {
    return ["int", "str", "float"][round % 3];
}

fn text(round: int) -> str {
    let ty = type_of(round);
    return "\n".join([f"fn f{round}_{i}(a: {ty}) -> {ty} {{ let b = a; return b + a; }}" for i in range(1000)]);
}

fn settle(session: Session) {
    while True {
        let root = session.next(1 << 60);
        if root is None { return; }
        let _ = session.check(root, 0);
        session.outbox.clear();
    }
}

# What is said about a function and a variable is that of the text of this round.
fn is_known(session: Session, uri: str, round: int) -> bool {
    let ty = type_of(round);
    let head = f"fn f{round}_999(a: {ty}) -> {ty}";
    let made = len(head) + len(" { let ");
    let read = made + len("b = ");
    return shown(session, uri, 3) == head
        and shown(session, uri, made) == f"let b: {ty}"
        and shown(session, uri, read) == f"a: {ty}";
}

fn shown(session: Session, uri: str, character: int) -> str {
    let found = session.find(session.docs.by_uri[uri], Position(line=999, character=character), 0);
    return if found is None { "" } else { hover.text_of(found, False) };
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
        if is_known(session, "untitled:0", round) { known += 1; }
    }
    let changed = gc.probe_live_bytes();
    for i in range(LARGE) {
        session.close(f"untitled:{i}", 0);
    }
    let left = gc.probe_live_bytes() - empty;
    # This needs `session`, so its tables were still there just now.
    print(full - empty, changed - full, left, known, len(session.docs.by_uri));
}
"#;

/// Ten programs, of which one after another imports a large module that is open,
/// always one that is asked about it before those that did so already.
const HANDED: &str = r#"
import lsp.hover;
import lsp.positions.Position;
import lsp.tests_play;
import lsp.tests_play.Play;
import lsp.tests_support;

@link("probe.o")
extern gc { fn probe_live_bytes() -> int; }

const PROGRAMS: int = 10;

# The programs that have the names of the module.
fn holders(play: Play) -> str {
    let out: list<str> = [];
    for root in play.session.jobs.all() {
        let snapshot = root.snapshot;
        if snapshot is not None {
            for file in snapshot.index.uses {
                if len(snapshot.index.uses[file]) > 1000 { out.append(f"{root.logical} {snapshot.paths[file]}"); }
            }
        }
    }
    return ", ".join(out).replace(f"{play.files.root}/", "");
}

# What is said about the variable of the last function in the module.
fn shown(play: Play) -> str {
    let session = play.session;
    let at = Position(line=1999, character=len("pub fn f1999(a: int) -> int { let "));
    let found = session.find(session.docs.by_uri[play.uri("u.ty")], at, 0);
    return if found is None { "" } else { hover.text_of(found, False) };
}

fn main() {
    let files = tests_support.new_files("lsp-memory");
    let names = [f"p{i}.ty" for i in range(PROGRAMS)];
    let large = "\n".join([f"pub fn f{i}(a: int) -> int {{ let b = a; return b + a; }}" for i in range(2000)]);
    for name in names { files.write(name, "fn main() {}\n").expect(name); }
    files.write("u.ty", large).expect("u.ty");
    let play = tests_play.start(files, names);
    play.put("u.ty", 1, large);
    for name in names { play.put(name, 1, "fn main() {}\n"); }
    let _ = play.told();
    let empty = gc.probe_live_bytes();
    let mut first = 0;
    let mut right = 0;
    for i in range(PROGRAMS) {
        let name = names[PROGRAMS - 1 - i];
        play.put(name, 2, "import u;\nfn main() { u.f1(1); }\n");
        let _ = play.told();
        if i == 0 { first = gc.probe_live_bytes() - empty; }
        if holders(play) == f"{name} u.ty" and shown(play) == "let b: int" { right += 1; }
    }
    let all = gc.probe_live_bytes() - empty;
    # This needs `play`, so everything was still there just now.
    if holders(play) != f"{names[0]} u.ty" { right = 0; }
    print(first, all, right);
    tests_support.finish(files, Ok(None), "lsp-memory");
}
"#;

/// Documents without a file, whose URIs are long. The id of a root has that of its
/// document, and says who has the names of what. Each of them has a module of the standard
/// library as well, which no other one has. Then there are files that a program has under
/// many names each, all of which go to another program, while the first one stays.
const LONG_IDS: &str = r#"
import diag.source_map.SourceMap;
import lsp.diagnostics.FileTable;
import lsp.snapshot.Snapshot;
import lsp.work.Root;
import lsp.work.RootKind;
import lsp.work.Work;
import sema.query.QueryIndex;

@link("probe.o")
extern gc { fn probe_live_bytes() -> int; }

const COUNT: int = 100;
const FILES: int = 200;
const NAMES: int = 1000;

fn root_of(number: int) -> Root {
    let uri = f"untitled:{number}" + "".join(["0123456789" for _ in range(2000)]);
    return Root.new(RootKind.Text, uri, "", uri);
}

fn std_of(number: int) -> str {
    return f"<std>/m{number}.ty";
}

fn add(jobs: Work, number: int) {
    let root = root_of(number);
    jobs.add(root);
    let sources = SourceMap.new();
    let _ = sources.add("a.ty", "");
    let _ = sources.add(std_of(number), "");
    let index = QueryIndex.new(sources, {0, 1});
    index.finish();
    jobs.keep(root, Snapshot.new(index, FileTable(sources=sources, ids=[root.own, None], names=["", ""])));
}

# For how many of the roots it is right who has their module, when those before `first`
# are gone.
fn right(jobs: Work, first: int) -> int {
    let mut count = 0;
    for i in range(COUNT) {
        let holder = jobs.root_of_std(std_of(i));
        let is_right = if holder is None { i < first } else { i >= first and holder.id == root_of(i).id };
        if is_right { count += 1; }
    }
    return count;
}

fn remove(jobs: Work, first: int, end: int) {
    for i in range(first, end) { jobs.remove(root_of(i).id); }
}

# How many bytes are free when a snapshot, which stays, has forgotten `FILES` files with
# `NAMES` numbers each.
fn freed_numbers() -> int {
    let sources = SourceMap.new();
    let files: set<int> = set();
    let ids: list<str | None> = [];
    for i in range(FILES * NAMES) {
        files.add(sources.add("a.ty", ""));
        ids.append(f"{i % FILES}");
    }
    let index = QueryIndex.new(sources, files);
    index.finish();
    let snapshot = Snapshot.new(index, FileTable(sources=sources, ids=ids, names=[]));
    let before = gc.probe_live_bytes();
    for i in range(FILES) { snapshot.forget(f"{i}"); }
    let freed = before - gc.probe_live_bytes();
    return if len(snapshot.known.ids) == 0 and len(snapshot.ids) == FILES * NAMES { freed } else { -1 };
}

fn main() {
    let jobs = Work.new();
    let empty = gc.probe_live_bytes();
    for i in range(COUNT) { add(jobs, i); }
    let full = gc.probe_live_bytes() - empty;
    print(len(jobs.ids), len(jobs.std), right(jobs, 0));
    remove(jobs, 0, COUNT // 2);
    print(len(jobs.ids), len(jobs.std), right(jobs, COUNT // 2));
    remove(jobs, COUNT // 2, COUNT);
    let left = gc.probe_live_bytes() - empty;
    # This needs `jobs`, so its tables were still there just now.
    print(len(jobs.ids), len(jobs.std), right(jobs, COUNT));
    print(full, left, freed_numbers());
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

/// The same for a program that can use all of the compiler.
fn numbers_with_all(compiler: &Compiler, program: &str) -> Vec<i64> {
    let parts: Vec<String> = fs::read_dir(repo_root().join("compiler"))
        .expect("the compiler")
        .map(|entry| entry.expect("an entry"))
        .filter(|entry| entry.path().is_dir())
        .map(|entry| entry.file_name().into_string().expect("a name"))
        .collect();
    let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
    numbers_of(compiler, program, &parts)
}

fn names_that_another_program_has_are_freed(compiler: &Compiler) {
    let numbers = numbers_with_all(compiler, HANDED);
    let [first, all, right] = numbers[..] else {
        panic!("not three numbers: {numbers:?}");
    };
    assert_eq!(right, 10, "how often just the last program had the names");
    // The names of the module take more than a megabyte, and were there before the first
    // program had them. What grows with the programs is small.
    assert!(
        first < 2_000_000,
        "{first} bytes more for the first program"
    );
    assert!(all < 4_000_000, "{all} bytes more for all of them");
}

fn ids_of_roots_that_are_gone_are_freed(compiler: &Compiler) {
    let numbers = numbers_with_all(compiler, LONG_IDS);
    // How many documents and how many modules somebody has, and of how many of the hundred
    // roots it is right who has their module: at first, without half of them, and at the end.
    assert_eq!(numbers[..9], [100, 100, 100, 50, 50, 100, 0, 0, 100]);
    let [full, left, freed] = numbers[9..] else {
        panic!("not three numbers: {numbers:?}");
    };
    // Each URI has 20,000 bytes, and is in the id of its root twice.
    assert!(full > 5_000_000, "only {full} bytes for all of them");
    assert!(left < full / 10, "{left} bytes of {full} when all are gone");
    // Two hundred lists of a thousand numbers with eight bytes each. The collector may take
    // some number for the address of one, so a few of them can still be there.
    assert!(freed > 1_000_000, "only {freed} bytes of the numbers");
}

fn names_that_nobody_can_ask_about_are_freed(compiler: &Compiler) {
    let numbers = numbers_with_all(compiler, NAMES);
    let [all, more, left, known, open] = numbers[..] else {
        panic!("not five numbers: {numbers:?}");
    };
    assert_eq!(known, 10, "every text was asked about");
    assert_eq!(open, 0, "documents that are still open");
    let one = all / 40;
    assert!(one > 500_000, "only {one} bytes for a document");
    assert!(more < 4 * one, "{more} bytes of texts before the last one");
    // The texts themselves are small, but there are other tables as well.
    assert!(left < all / 4, "{left} bytes of {all} after all are closed");
}
