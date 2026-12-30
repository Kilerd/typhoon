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

/// So much may be there that belongs to nobody. The collector may take a number, or a place on
/// the stack that is not used any more, for the address of a table, and one with a thousand
/// programs has a hundred thousand bytes. What matters is counted, not weighed.
const SLACK: i64 = MIB / 4;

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
        let value = |line: &str| line.strip_prefix(name)?.trim_start().parse().ok();
        let value = self.text.lines().find_map(value);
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
        Box::new(|| a_request_that_waits(&run("waiting 1000"))),
        Box::new(|| documents_that_are_closed(&run("closed 200"))),
        Box::new(|| {
            for args in ["half 200 50", "half 100 100", "half 200 100"] {
                what_is_kept_between_two_steps(&run(args));
            }
        }),
        Box::new(|| {
            a_name_with_many_meanings(&run("meanings 1000"));
            outlines(&run("outline tree 5000"), &run("outline tree 10000"));
            outlines(&run("outline flat 5000"), &run("outline flat 10000"));
        }),
    ];
    at_once(tasks);
}

fn requests_that_are_over(told: &Told) {
    for kind in ["found", "renamed", "refused", "cancelled", "changed"] {
        assert_eq!(told.get(&format!("{kind} names")), 0, "new names, {kind}");
        let left = told.get(&format!("{kind} bytes"));
        assert!(left < SLACK, "{left} bytes of a hundred that were {kind}");
    }
}

/// Between two steps there is nothing that grows with how many files each program has: what
/// was found has been paid for, at 200 bytes each, and the texts by their length.
#[track_caller]
fn has_paid(told: &Told, stage: &str) {
    let get = |name: &str| told.get(format!("{stage} {name}").trim_start());
    let (live, paid) = (get("live"), get("entries") * 200 + get("bytes"));
    assert!(
        live < paid + SLACK,
        "{stage} of `{}`: {live}, {paid} are paid for",
        told.args
    );
}

fn what_is_kept_between_two_steps(told: &Told) {
    for stage in ["Plan", "Recheck", "Answer"] {
        has_paid(told, stage);
    }
}

fn a_request_that_waits(told: &Told) {
    // A thousand programs. Then the module and the first of them, a use in each, and two
    // places that are to change.
    assert_eq!(told.get("entries"), 1000 + 2 + 2 + 2);
    has_paid(told, "");
    // It has the new name for as long as it waits, and then nobody has.
    assert_eq!((told.get("names then"), told.get("names")), (1, 0));
    let after = told.get("after");
    assert!(after < SLACK, "{after} bytes when nobody waits any more");
}

fn documents_that_are_closed(told: &Told) {
    // Each text begins with its own number, and there is one of each.
    assert_eq!((told.get("open texts"), told.get("texts")), (200, 0));
    let (open, closed) = (told.get("open"), told.get("closed"));
    assert!(open > 190 * MIB, "only {open} bytes with all documents");
    // The tables that had them stay as large as they were. That is less than one document.
    assert!(closed < MIB / 2, "{closed} bytes without them");
}

fn a_name_with_many_meanings(told: &Told) {
    let text = told.get("text");
    assert!(text > 1_000_000, "{text}");
    assert_eq!((told.get("found"), told.get("refused")), (1001, 1));
    for request in ["uses", "rename"] {
        let made = told.get(request);
        assert!(
            made < 100 * text,
            "{request}: {made} bytes for a text of {text}"
        );
    }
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
