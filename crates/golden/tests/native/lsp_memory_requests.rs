//! What a request keeps from one step to the next, and that nothing of it is left when it
//! is answered, whoever still knows the request. The programs are in
//! `lsp_memory_requests.ty`.

use std::time::Duration;

use crate::compiler::Compiler;
use crate::heap::{Program, Task, at_once, printed_by};
use crate::run::{Test, tests};

pub(super) fn tests() -> Vec<Test> {
    tests![requests_keep_what_they_have_paid_for]
}

const MIB: i64 = 1 << 20;

/// The slowest of the programs takes three seconds where nothing else runs, but there may be
/// one processor for all of them and for the tests beside this one.
const LIMIT: Duration = Duration::from_secs(180);

struct Told {
    args: &'static str,
    text: String,
}

impl Told {
    #[track_caller]
    fn get(&self, name: &str) -> i64 {
        let line = self.text.lines().find_map(|line| line.strip_prefix(name));
        let value = line.and_then(|line| line.trim_start().parse().ok());
        value.unwrap_or_else(|| panic!("`{}` tells no {name}: {}", self.args, self.text))
    }
}

/// One program for all of this, since to build it takes longer than to run it.
fn requests_keep_what_they_have_paid_for(compiler: &Compiler) {
    let source = include_str!("lsp_memory_requests.ty");
    let program = Program::build_with_all(compiler, source);
    let run = |args: &'static str| {
        let mut cmd = program.command();
        cmd.args(args.split(' '));
        let text = printed_by(cmd, LIMIT);
        Told { args, text }
    };
    let tasks: Vec<Task> = vec![
        Box::new(|| requests_that_are_over(&run("done 100"))),
        Box::new(|| requests_that_wait(&run("waiting 500"))),
        Box::new(|| documents_that_are_closed(&run("closed 200"))),
        Box::new(|| {
            for args in ["half 200 50", "half 100 100", "half 200 100"] {
                what_is_kept_between_two_steps(&run(args));
            }
        }),
        Box::new(|| {
            outlines(&run("outline tree 5000"), &run("outline tree 10000"));
            outlines(&run("outline flat 5000"), &run("outline flat 10000"));
        }),
    ];
    at_once(tasks);
}

fn requests_that_are_over(told: &Told) {
    for kind in ["found", "renamed", "refused", "cancelled", "changed"] {
        let left = told.get(kind);
        assert!(left < MIB / 4, "{left} bytes of a hundred that were {kind}");
    }
}

/// Between two steps there is nothing that grows with how many files each program has: what
/// was found has been paid for, at 200 bytes each, and the texts by their length.
fn what_is_kept_between_two_steps(told: &Told) {
    for stage in ["Plan", "Recheck", "Answer"] {
        let get = |name: &str| told.get(&format!("{stage} {name}"));
        let (live, entries, bytes) = (get("live"), get("entries"), get("bytes"));
        // The collector rounds the size of a text up, and may take a number for the address
        // of a table or two.
        let most = entries * 200 + bytes * 5 / 4 + MIB / 4;
        assert!(live < most, "{stage} of `{}`: {live} > {most}", told.args);
    }
}

fn requests_that_wait(told: &Told) {
    // Five hundred programs. Then the module and the first of them, a use in each, and two
    // places that are to change.
    assert_eq!(told.get("entries"), 500 + 2 + 2 + 2);
    // The collector may take a number for the address of a table with all programs. The
    // largest has fifty thousand bytes.
    let live = told.get("live");
    assert!(live < 506 * 200 + MIB / 4, "{live} bytes while it waits");
    // Forty more of them were taken back since.
    let after = told.get("after");
    assert!(after < 400_000, "{after} bytes when nobody waits any more");
}

fn documents_that_are_closed(told: &Told) {
    let (open, closed) = (told.get("open"), told.get("closed"));
    assert!(open > 190 * MIB, "only {open} bytes with all documents");
    // The collector may take some number for the address of a document or two.
    assert!(closed < 5 * MIB / 2, "{closed} bytes without them");
}

fn outlines(some: &Told, twice: &Told) {
    for stage in ["parsed", "written"] {
        let (small, large) = (some.get(stage), twice.get(stage));
        assert!(large * 2 <= small * 5, "{stage}: {small}, {large}");
        // The most that was seen is 28 MiB, for a text of 400 KiB.
        assert!(large < 48 * MIB, "{stage} of `{}`: {large}", twice.args);
    }
    assert_eq!(twice.get("left"), 0, "all of it was written");
    assert!(twice.get("size") > some.get("size") * 19 / 10);
}
