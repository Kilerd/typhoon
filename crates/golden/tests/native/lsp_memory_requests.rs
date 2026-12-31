//! What a request keeps from one step to the next, and that nothing of it is left when it
//! is answered, whoever still knows the request. What can be written somewhere is found out
//! in one step, so for that it is what there is after each part of the step. The programs are
//! in `lsp_memory_requests.ty`.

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

/// The parts of a step that finds out about a member, and all of it for other names.
const PARTS: &[&str] = &["loaded", "checked", "chosen"];
const WHOLE: &[&str] = &["listed"];

/// What is asked two hundred times, in a file with two thousand functions or the like.
const WRITTEN: [&str; 5] = [
    "written scope 2000 200",
    "written members 2000 200",
    "written file 2000 200",
    "written broken 2000 200",
    "written import 200 200",
];

/// The same, but the program keeps what the last answer was made of. That has to be seen.
const KEPT: &str = "kept file 2000 200";

/// What is twice as large, and how many names there are in both: one that is known, those that
/// are shown in the end, or all that were found.
const STAGES: [(&[&str], [&str; 2], [i64; 2]); 6] = [
    (
        WHOLE,
        ["stages scope 10000", "stages scope 20000"],
        [10_000, 20_000],
    ),
    (
        PARTS,
        ["stages members 10000", "stages members 20000"],
        [200, 200],
    ),
    (PARTS, ["stages file 5000", "stages file 10000"], [1, 1]),
    (PARTS, ["stages broken 3000", "stages broken 6000"], [1, 1]),
    // The type of such a tuple is not known, so nothing is chosen.
    (
        &["loaded", "checked"],
        ["stages tuple 100", "stages tuple 200"],
        [0, 0],
    ),
    (
        WHOLE,
        ["stages import 2000", "stages import 4000"],
        [2000, 4000],
    ),
];

/// What is twice as large when nothing but how much is made for one answer counts.
const MADE: [[&str; 2]; 2] = [
    ["made brackets 20000", "made brackets 40000"],
    ["made prefix 5000", "made prefix 10000"],
];

/// How many programs measure what there is after a part of a step, of which the least counts. In
/// about one of thirty the collector takes something for the address of what the part has thrown
/// away, and does so until the program ends. To do the part again in there is no help.
const PROGRAMS: usize = 4;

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
        Box::new(|| where_declarations_begin(&run("parsed 20000"))),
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
        Box::new(|| {
            for args in WRITTEN {
                answers_that_are_over(&run(args));
            }
            let told = run(KEPT);
            let least = SLACK.max(told.get("text"));
            assert!(told.get("left") > least, "{}", told.text);
        }),
        Box::new(|| {
            for (stages, both, names) in STAGES {
                let some = |args| std::array::from_fn(|_| run(args));
                parts_of_a_step(stages, &both.map(some), names);
            }
            for both in MADE {
                what_is_made(&both.map(run));
            }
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

fn answers_that_are_over(told: &Told) {
    // There was something in each of the two hundred answers.
    assert!(told.get("size") > 200 * 100, "{}", told.text);
    assert_eq!(told.get("tasks"), 0, "requests that wait");
    let left = told.get("left");
    assert!(left.abs() < SLACK, "{left} bytes after `{}`", told.args);
}

fn parts_of_a_step(stages: &[&str], both: &[[Told; PROGRAMS]; 2], names: [i64; 2]) {
    for (told, names) in both.iter().zip(names) {
        for one in told {
            // Some names come with the language.
            let more = one.get("names") - names;
            assert!((0..100).contains(&more), "{more} more: `{}`", one.args);
        }
    }
    for stage in stages {
        let [small, large] = both.each_ref().map(|told| {
            let there = told.iter().map(|one| one.get(stage)).min().unwrap_or(0);
            // Whoever has the result of a part has its trees, or at least the names.
            let least = told[0].get("text").max(told[0].get("names") * 32);
            let args = told[0].args;
            assert!(there > least, "{stage} of `{args}`: {there}, {least}");
            there
        });
        let args = both[1][0].args;
        assert!(
            large * 2 >= small * 3 && large * 2 <= small * 5,
            "{stage} of `{args}`: {small}, {large}"
        );
        // The most that was seen is 24 MiB.
        assert!(large < 40 * MIB, "{stage} of `{args}`: {large}");
    }
}

/// Whoever does not ask where the declarations of a file begin does not pay for it. A number has
/// eight bytes, and the list grows a few times.
fn where_declarations_begin(told: &Told) {
    let begins = told.get("begins");
    assert_eq!(begins, 20_000);
    let more = told.get("noted") - told.get("plain");
    assert!(
        (8 * begins..64 * begins).contains(&more),
        "{more} bytes more to note {begins} numbers"
    );
}

/// Twice as many brackets, or both twice as many names and a word that is twice as long.
fn what_is_made(both: &[Told; 2]) {
    let [some, twice] = both;
    let (small, large) = (some.get("made"), twice.get("made"));
    assert!(small > some.get("text"), "{}", some.text);
    assert!(large * 2 <= small * 5, "`{}`: {small}, {large}", twice.args);
}
