//! How much one check for an editor makes at most, whatever the program asks for. The
//! programs are in `lsp_room.ty`, which tells what each of them has taken; what may be
//! made is counted there as well, so that a limit is not about bytes alone.
//!
//! There are 64 MiB to spend, and what is counted instead of being measured has a
//! weight of 64 bytes each. That is right as long as the weight is not far below what
//! really stays in memory, which is what the limits of `live` are about.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Duration;

use crate::compiler::Compiler;
use crate::heap::{Program, printed_by};
use crate::run::{Test, tests};

pub(super) fn tests() -> Vec<Test> {
    tests![a_check_makes_no_more_than_it_may]
}

const MIB: i64 = 1 << 20;

/// So many things of 64 bytes there is room for.
const MOST: i64 = 1 << 20;

/// What may stay in memory after a check that has spent everything. The most that was
/// seen is 135 MiB.
const LIVE: i64 = 192 * MIB;

/// The slowest of the programs takes two seconds where nothing else runs.
const LIMIT: Duration = Duration::from_secs(60);

/// How many of the programs run at the same time.
const WORKERS: usize = 4;

struct Room(Program);

/// What a program tells, by name.
struct Told {
    args: String,
    numbers: BTreeMap<String, i64>,
}

impl Told {
    #[track_caller]
    fn get(&self, name: &str) -> i64 {
        let found = self.numbers.get(name);
        *found.unwrap_or_else(|| panic!("`{}` tells no {name}", self.args))
    }

    #[track_caller]
    fn is(&self, name: &str, value: i64) {
        assert_eq!(self.get(name), value, "{name} of `{}`", self.args);
    }

    #[track_caller]
    fn at_most(&self, name: &str, most: i64) {
        let value = self.get(name);
        assert!(value <= most, "{name} of `{}`: {value} > {most}", self.args);
    }

    #[track_caller]
    fn at_least(&self, name: &str, least: i64) {
        let value = self.get(name);
        assert!(
            value >= least,
            "{name} of `{}`: {value} < {least}",
            self.args
        );
    }

    /// How many arguments were filled in. Each call that has any was written with one
    /// more.
    fn filled(&self) -> i64 {
        let args = self.get("filled");
        args - args / 501
    }
}

/// How much more `one` tells than `other`.
#[track_caller]
fn more(one: &Told, other: &Told, name: &str) -> i64 {
    one.get(name) - other.get(name)
}

impl Room {
    fn run(&self, args: &str) -> Told {
        self.run_with(args, false)
    }

    /// With `keeps_all` nothing is ever collected, so that `used` has all that was
    /// there at any time.
    fn run_with(&self, args: &str, keeps_all: bool) -> Told {
        let mut cmd = self.0.command();
        cmd.args(args.split(' '));
        // Without a limit there are texts that the collector would warn about.
        cmd.env("GC_LARGE_ALLOC_WARN_INTERVAL", "1000000");
        if keeps_all {
            cmd.env("NO_GC", "1");
        }
        let mut numbers = BTreeMap::new();
        for line in printed_by(cmd, LIMIT).lines() {
            let (name, value) = line.rsplit_once(' ').expect("a name and a number");
            numbers.insert(name.to_owned(), value.parse().expect("a number"));
        }
        let args = args.to_owned();
        Told { args, numbers }
    }
}

fn a_check_makes_no_more_than_it_may(compiler: &Compiler) {
    let room = Room(Program::build_with_all(
        compiler,
        include_str!("lsp_room.ty"),
    ));
    let cases: Mutex<Vec<fn(&Room)>> = Mutex::new(vec![
        slots_of_instances,
        methods_that_a_trait_adds,
        methods_that_a_trait_may_not_add,
        owners_of_methods,
        generic_types_that_nobody_uses,
        arguments_for_one_instance,
        arguments_for_many_instances,
        parameters_that_nobody_uses,
        placeholders_of_a_definition,
        values_that_are_the_same,
        one_long_diagnostic,
        many_diagnostics,
        traits_that_are_derived,
        calls_in_calls,
    ]);
    std::thread::scope(|scope| {
        for _ in 0..WORKERS {
            scope.spawn(|| {
                loop {
                    let next = cases.lock().expect("the cases").pop();
                    let Some(case) = next else { break };
                    case(&room);
                }
            });
        }
    });
}

/// The slots of a type are paid for before the types inside it are made, so of the types
/// that are open at the same time there are no more than can be paid.
fn slots_of_instances(room: &Room) {
    let turning = room.run("slots turning 0");
    turning.is("spent", 1);
    turning.is("instances", 17);
    let mut all = vec![turning];
    for kind in ["struct", "union"] {
        let some = room.run(&format!("slots {kind} 4000"));
        let twice = room.run(&format!("slots {kind} 8000"));
        // Not one more, except that each of the others costs its name.
        assert!(more(&twice, &some, "slots") <= 0, "{kind}");
        all.extend([some, twice]);
    }
    // One of a type that is short to write, but not to keep.
    all.push(room.run("slots wide 0"));
    for told in all {
        told.is("spent", 1);
        told.at_most("slots", MOST);
        told.at_most("live", LIVE);
    }
}

fn methods_that_a_trait_adds(room: &Room) {
    for place in ["same", "other"] {
        let sizes = ["1000 5000", "2000 5000", "1000 10000"];
        let told = sizes.map(|size| room.run(&format!("adopted {place} {size}")));
        for one in &told {
            one.is("spent", 1);
            for name in ["members", "bodies"] {
                one.at_most(name, MOST);
                one.at_least(name, MOST - 2000);
            }
            one.at_most("live", LIVE);
            // It does not grow with the product of the two.
            assert!(more(one, &told[0], "total") < 8 * MIB, "{place} {sizes:?}");
        }
    }
}

/// An `impl` that is not allowed costs nothing but its diagnostic.
fn methods_that_a_trait_may_not_add(room: &Room) {
    let some = room.run("adopted refused 1000 5000");
    let twice = room.run("adopted refused 2000 5000");
    for told in [&some, &twice] {
        told.is("spent", 0);
        told.is("diags", 5000);
        told.is("members", 0);
    }
    assert!(more(&twice, &some, "total") < MIB);
}

/// Every method knows its type by one name, however long that is.
fn owners_of_methods(room: &Room) {
    let (long, short) = (room.run("owners 12288"), room.run("owners 1"));
    long.is("owned", 8192);
    short.is("owned", 8192);
    assert!(more(&long, &short, "live") < MIB);
}

/// Three passes look at their methods, and one or two of them pay, once each.
fn generic_types_that_nobody_uses(room: &Room) {
    const EACH: i64 = 800 * 500 * 64;
    for kind in ["struct", "struct-bounded", "union", "union-bounded"] {
        let run = |types: i64, params: i64, how: &str| {
            let told = room.run(&format!("unused {kind} {types} {params} {how}"));
            told.is("spent before", 0);
            told
        };
        let (with, without) = (run(800, 500, "once"), run(800, 0, "once"));
        for told in [&with, &without] {
            told.is("spent", 0);
        }
        assert_eq!(more(&with, &without, "items"), EACH, "{kind}");
        // What the trait itself pays for its own `Self`, and with a bound the instances for
        // the placeholders.
        let own = 500 * 64;
        let bounded = if kind.ends_with("bounded") { EACH } else { 0 };
        assert_eq!(
            more(&with, &without, "definitions"),
            own + bounded,
            "{kind}"
        );
        assert_eq!(more(&with, &without, "must use"), 0, "{kind}");

        let more_than_alone = |types: i64| {
            let told = run(types, 500, "twice");
            told.is("spent", 1);
            assert!(told.get("looked at") * 501 <= MOST, "{kind}");
            told.at_least("looked at", 2000);
            told.is("more", 0);
            more(&told, &run(types, 0, "once"), "total")
        };
        let (some, twice) = (more_than_alone(4000), more_than_alone(8000));
        assert!((twice - some).abs() * 10 <= some, "{kind}: {some}, {twice}");
    }
}

fn arguments_for_one_instance(room: &Room) {
    for kind in ["same", "function", "method", "struct", "generic"] {
        let told = room.run(&format!("calls {kind} 4000 limited"));
        told.is("spent", 1);
        assert!(told.filled() <= MOST, "{kind}: {}", told.filled());
        assert!(told.filled() >= MOST - 2000, "{kind}: {}", told.filled());
        told.at_most("live", LIVE);
    }
    // There would be more.
    let free = room.run("calls same 4000 free");
    assert_eq!(free.filled(), 2_000_000);
}

fn arguments_for_many_instances(room: &Room) {
    let told = room.run("calls each 4000 limited");
    told.is("spent", 1);
    let made = told.get("params") + told.filled();
    assert!((MOST - 20_000..=MOST).contains(&made), "{made}");
    told.at_most("live", LIVE);
    for (kind, least) in [("same", 7), ("each", 7)] {
        let some = room.run(&format!("calls {kind} 300 free"));
        let twice = room.run(&format!("calls {kind} 600 free"));
        let ratio = twice.get("live") * 4 / some.get("live");
        assert!(ratio >= least, "{kind}: what stays has to grow: {ratio}/4");
    }
    let free = room.run("calls each 4000 free");
    assert!(free.get("params") + free.filled() > 4_000_000 - 5000);
}

fn parameters_that_nobody_uses(room: &Room) {
    let told = room.run("params 4000");
    told.is("spent", 1);
    told.at_most("params", MOST);
    told.at_least("params", MOST - 20_000);
    told.at_most("live", LIVE);
}

fn placeholders_of_a_definition(room: &Room) {
    let some = room.run("placeholders 5000");
    let twice = room.run("placeholders 10000");
    for told in [&some, &twice] {
        told.is("spent", 1);
        told.at_most("live", LIVE);
    }
    assert!(more(&twice, &some, "total") < 32 * MIB);
}

/// A text that cannot be shown is not put together, and not copied for each time that it
/// is there.
fn values_that_are_the_same(room: &Room) {
    for (level, most) in [(24, 48 * MIB), (22, 24 * MIB)] {
        let one = room.run(&format!("values {level} 1 limited"));
        let many = room.run(&format!("values {level} 2000 limited"));
        for told in [&one, &many] {
            told.is("spent", 1);
            told.is("diags", 0);
            // What was put together to get there is paid for, twice as much each time.
            told.at_most("left", 64 * MIB - (2 << level) + 2);
        }
        one.at_most("total", most);
        assert!(more(&many, &one, "total") < 4 * MIB, "{level}");
        let free = room.run(&format!("values {level} 1 free"));
        free.is("diags", 1);
        free.at_least("total", 160 * MIB);
    }
}

fn one_long_diagnostic(room: &Room) {
    for kind in ["union", "trait", "missing", "open"] {
        let long = room.run(&format!("report {kind} 12000 limited"));
        long.is("spent", 1);
        long.is("diags", 0);
        let short = room.run(&format!("report {kind} 1 limited"));
        short.is("spent", 0);
        short.is("diags", 1);
        // To infer thousands of type arguments takes something as well.
        assert!(more(&long, &short, "total") < 32 * MIB, "{kind}");
        let free = room.run(&format!("report {kind} 12000 free"));
        free.is("diags", 1);
        free.at_least("total", 160 * MIB);
    }
}

/// Of many diagnostics that are not long the first ones are kept, and the others are put
/// together and dropped, one at a time.
fn many_diagnostics(room: &Room) {
    let (some, twice) = (room.run("mistakes 3000"), room.run("mistakes 6000"));
    for told in [&some, &twice] {
        told.is("spent", 1);
        told.at_most("live", LIVE);
    }
    for name in ["diags", "bytes", "hash"] {
        assert_eq!(some.get(name), twice.get(name), "{name}");
    }
    assert!((2600..2800).contains(&some.get("diags")));
    assert!(more(&twice, &some, "live") < 4 * MIB);
    let length = some.get("bytes") / some.get("diags");
    let each = more(&twice, &some, "total") / 3000;
    assert!(each < 4 * length, "{each} for {length} bytes");
}

/// Which field cannot be compared is only written down if there is one.
fn traits_that_are_derived(room: &Room) {
    for kind in ["right", "wrong", "generic"] {
        for form in ["plain", "named"] {
            for keeps_all in [false, true] {
                let run = |length: i64| {
                    let told = room.run_with(&format!("derived {kind} {length} {form}"), keeps_all);
                    told.is("spent", 0);
                    told.is("diags", i64::from(kind == "wrong"));
                    told
                };
                let name = if keeps_all { "used" } else { "total" };
                let grown = more(&run(12_288), &run(1), name);
                assert!(grown.abs() < MIB, "{kind} {form}: {grown} more {name}");
            }
        }
    }
}

/// What a call needs while it is checked is not paid for: it is gone with the call, and
/// there are only so many of them inside each other. This just shows that both forms are
/// the same otherwise.
fn calls_in_calls(room: &Room) {
    for kind in ["call", "box"] {
        let nested = room.run(&format!("nested {kind} nested"));
        let flat = room.run(&format!("nested {kind} flat"));
        nested.is("spent", 0);
        nested.is("diags", 0);
        assert_eq!(nested.get("left"), flat.get("left"), "{kind}");
        assert_eq!(flat.get("diags"), 0, "{kind}");
    }
}
