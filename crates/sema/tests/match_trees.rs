//! The decision trees of `match` (RFC-0008 §4.8 #2): the shape of the
//! lowered statement, and the bounds past which a `match` is lowered arm by
//! arm instead. A tree holds its subject in `match.tree` and reads the
//! fields it tests into `match.field` locals; the arm-by-arm lowering holds
//! the subject in `match` and reads into `match.part` locals. Each program
//! is also compiled to wasm, twice, to check that its trees take no more
//! wasm locals than were counted for them, and checked again with every
//! `match` lowered arm by arm, to check that none was counted as costing
//! more that way than that lowering emits.

#[path = "common/check.rs"]
mod common;
#[path = "common/program.rs"]
mod program;
#[path = "common/source.rs"]
mod source;

use std::collections::BTreeSet;

use source::join;
use typhoon_sema::dump_program;
use typhoon_sema::hir::{Function, Program};

/// The program of `src`, whose trees each function took no more wasm locals
/// for than were counted, and none of whose `match`es was counted as
/// costing more arm by arm than lowering it so emits.
#[track_caller]
fn ok(src: &str) -> Program {
    let program = program::ok(src);
    if let Err(err) = typhoon_codegen_wasm::tree_locals(&program) {
        panic!("{err}");
    }
    match typhoon_sema::arm_by_arm(|| common::check(src)) {
        (Err(err), _) => panic!("checked arm by arm, the program did not check:\n{err}"),
        (Ok(_), Err(over)) => panic!("counted as costing more arm by arm than it emits: {over:?}"),
        (Ok(_), Ok(_)) => {}
    }
    program
}

/// The number of lines of `dump` that start with `prefix` after their
/// indentation.
fn lines_starting(dump: &str, prefix: &str) -> usize {
    dump.lines()
        .filter(|line| line.trim_start().starts_with(prefix))
        .count()
}

/// The indentations of the lines of `dump` that start with `prefix`.
fn indents(dump: &str, prefix: &str) -> BTreeSet<usize> {
    dump.lines()
        .filter(|line| line.trim_start().starts_with(prefix))
        .map(|line| line.len() - line.trim_start().len())
        .collect()
}

/// The hidden locals of `dump` named `<prefix>.<n>`.
fn hidden_locals(dump: &str, prefix: &str) -> BTreeSet<String> {
    dump.split(|c: char| !(c.is_alphanumeric() || c == '.' || c == '_'))
        .filter(|word| {
            word.strip_prefix(prefix)
                .and_then(|rest| rest.strip_prefix('.'))
                .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
        })
        .map(str::to_string)
        .collect()
}

/// A program whose function `f` takes `param` and matches it against
/// `arms`, then returns `-1`.
fn matching(param: &str, arms: &str) -> String {
    format!(
        "fn f(p: {param}) -> int {{\n    match p {{\n{arms}\n    }}\n    return -1;\n}}\n\nfn main() {{}}\n"
    )
}

#[test]
fn an_enum_is_dispatched_by_one_switch_on_its_tag() {
    let program = ok(concat!(
        "union Dir {\n    North\n    East\n    South\n    West\n}\n\n",
        "fn f(d: Dir) {\n    match d {\n        Dir.North => { print(\"n\"); }\n",
        "        Dir.East => { print(\"e\"); }\n        Dir.South => { print(\"s\"); }\n",
        "        Dir.West => { print(\"w\"); }\n    }\n}\n\nfn main() {}\n",
    ));
    let dump = dump_program(&program);
    // The last variant is the default.
    assert_eq!(dump.matches("switch ").count(), 1, "{dump}");
    assert_eq!(dump.matches("case ").count(), 3, "{dump}");
    assert_eq!(lines_starting(&dump, "if "), 0, "{dump}");
}

#[test]
fn an_arm_several_paths_reach_runs_once_after_the_tree() {
    // `(_, Color.Green)` and `(x, y)` are each reached from `Color.Green`
    // and from `Color.Blue` in the first column.
    let program = ok(concat!(
        "union Color {\n    Red\n    Green\n    Blue\n}\n\n",
        "fn keep(a: Color, b: Color) {}\n\n",
        "fn f(a: Color, b: Color) {\n    match (a, b) {\n",
        "        (Color.Red, _) => { print(\"red\"); }\n",
        "        (Color.Green, Color.Red) => { print(\"green-red\"); }\n",
        "        (_, Color.Green) => { print(\"any-green\"); }\n",
        "        (x, y) => {\n            print(\"rest\");\n            keep(x, y);\n        }\n",
        "    }\n}\n\nfn main() {}\n",
    ));
    let dump = dump_program(&program);
    for body in ["\"red\"", "\"green-red\"", "\"any-green\"", "\"rest\""] {
        assert_eq!(dump.matches(body).count(), 1, "{body} in:\n{dump}");
    }
    // One switch per column test, and one on the arm the tree chose.
    assert_eq!(dump.matches("switch ").count(), 4, "{dump}");
}

#[test]
fn a_str_is_tested_by_a_flat_run_of_ifs_and_one_switch() {
    let arms = join(40, "\n", |i| {
        format!("        \"s{i}\" => {{ print(\"{i}\"); }}")
    });
    let src = format!(
        "fn f(s: str) {{\n    match s {{\n{arms}\n        _ => {{ print(\"other\"); }}\n    }}\n}}\n\nfn main() {{}}\n"
    );
    let dump = dump_program(&ok(&src));
    // One `if` per literal, each a statement of the same block as the
    // switch on the index of the literal found, which follows them.
    assert_eq!(lines_starting(&dump, "if "), 40, "{dump}");
    assert_eq!(lines_starting(&dump, "else"), 0, "{dump}");
    assert_eq!(dump.matches("switch ").count(), 1, "{dump}");
    let level = indents(&dump, "switch ");
    assert_eq!(indents(&dump, "if "), level, "{dump}");
}

/// A `match` on a tuple of a `bool` and `n` pairs of `bool`s: one arm per
/// pair, for the first `bool` `True` and that pair `(True, True)`, then
/// `_`.
fn pairs_match(n: usize) -> String {
    let arms = join(n, "\n", |pair| {
        let columns = join(2 * n, ", ", |c| {
            if c / 2 == pair { "True" } else { "_" }.to_string()
        });
        format!("        (True, {columns}) => {{ return {pair}; }}")
    });
    let types = vec!["bool"; 2 * n + 1].join(", ");
    format!(
        "fn f(t: tuple<{types}>) -> int {{\n    match t {{\n{arms}\n        _ => {{ return -1; }}\n    }}\n}}\n\nfn main() {{}}\n"
    )
}

#[test]
fn a_tree_that_costs_eight_times_its_arms_falls_back_to_arm_by_arm() {
    // `n` pairs: every pair the first arms leave untested is tested again
    // on both paths, so the tree has `2^(n + 2) + 2 n + 1` nodes, while
    // the arms cost `4 n` one by one (an `if`, and a test per `True`; the
    // last arm is entered untested). Five pairs take 139 nodes, past 128
    // but within eight times 20; six take 269, past eight times 24.
    let tree = dump_program(&ok(&pairs_match(5)));
    assert!(lines_starting(&tree, "if ") > 30, "{tree}");
    assert!(tree.contains("match.field"), "{tree}");
    // Arm by arm: one test per arm but the last, and no flag, as every arm
    // returns.
    let linear = dump_program(&ok(&pairs_match(6)));
    assert_eq!(lines_starting(&linear, "if "), 6, "{linear}");
    assert!(!linear.contains("match.field"), "{linear}");
    assert!(!linear.contains("match.done"), "{linear}");
}

#[test]
fn alternatives_the_arms_are_not_tested_for_one_by_one_buy_no_tree() {
    // The last arm is entered untested arm by arm, and so is a `|` with a
    // `_` among its alternatives: after `(100, 100)`, the 1,024 `(i, j)`
    // alternatives cost nothing, so the arms cost an `if` and two tests,
    // and their tree, of more than a thousand nodes, is not built.
    let pairs = join(1_024, " | ", |k| format!("({}, {})", k / 32, k % 32));
    let two = format!(
        "fn f(t: tuple<int, int>) -> int {{\n    match t {{\n        (100, 100) => {{ return 1; }}\n        {pairs} | _ => {{ return 2; }}\n    }}\n}}\n\nfn main() {{}}\n"
    );
    let dump = dump_program(&ok(&two));
    assert!(!dump.contains("match.tree"), "{dump}");
    assert_eq!(lines_starting(&dump, "if "), 1, "{dump}");
    // A `match` of one arm tests nothing arm by arm, so the 16 alternatives
    // that cover a `tuple<bool, E>` get no tree.
    let alternatives = join(16, " | ", |k| {
        let first = if k < 8 { "True" } else { "False" };
        format!("({first}, E.V{})", k % 8)
    });
    let union = format!(
        "union E {{ V0, V1, V2, V3, V4, V5, V6, V7 }}\n\nfn f(t: tuple<bool, E>) -> int {{\n    match t {{\n        {alternatives} => {{ return 2; }}\n    }}\n}}\n\nfn main() {{}}\n"
    );
    let dump = dump_program(&ok(&union));
    assert!(!dump.contains("match.tree"), "{dump}");
    assert_eq!(lines_starting(&dump, "if "), 0, "{dump}");
}

#[test]
fn more_nodes_than_the_budget_are_tested_arm_by_arm() {
    // A switch on `n` literals takes `n + 2` nodes (the test, a leaf for
    // each arm and one for the default): 4,000 arms fit the budget of
    // 4,096, and 4,095 do not, though both cost far less than eight times
    // what they cost arm by arm.
    let int_arms = |n: usize| {
        let arms = join(n, "\n", |i| format!("        {i} => {{ return {i}; }}"));
        format!(
            "fn f(k: int) -> int {{\n    match k {{\n{arms}\n        _ => {{ return -1; }}\n    }}\n}}\n\nfn main() {{}}\n"
        )
    };
    let tree = dump_program(&ok(&int_arms(4_000)));
    assert_eq!(tree.matches("switch ").count(), 1);
    assert_eq!(lines_starting(&tree, "if "), 0);
    let linear = dump_program(&ok(&int_arms(4_095)));
    assert_eq!(linear.matches("switch ").count(), 0);
    assert_eq!(lines_starting(&linear, "if "), 4_095);
}

#[test]
fn a_jump_table_the_default_mostly_takes_counts_toward_the_node_budget() {
    // One arm on the last of `n` variants: the table of the tag test has an
    // entry for each of the `n - 1` other tags, which the default takes.
    // They count toward the 4,096 nodes, not toward the cost of the tree
    // against its arms.
    let last_variant = |n: usize| {
        let variants = join(n, "\n", |i| format!("    V{i}"));
        format!(
            "union E {{\n{variants}\n}}\n\nfn f(e: E) -> int {{\n    match e {{\n        E.V{} => {{ return 1; }}\n        _ => {{ return 0; }}\n    }}\n}}\n\nfn main() {{}}\n",
            n - 1
        )
    };
    let tree = dump_program(&ok(&last_variant(4_000)));
    assert_eq!(tree.matches("switch ").count(), 1, "{tree}");
    let linear = dump_program(&ok(&last_variant(4_200)));
    assert_eq!(linear.matches("switch ").count(), 0, "{linear}");
    assert_eq!(lines_starting(&linear, "if "), 1, "{linear}");
}

#[test]
fn a_pattern_nested_past_the_depth_of_a_tree_is_tested_arm_by_arm() {
    // Each `Ok` is one more test on the path to the `int`.
    let nested = |depth: usize| {
        let ty = (0..depth).fold("int".to_string(), |ty, _| format!("Result<{ty}, str>"));
        let pattern = (0..depth).fold("1".to_string(), |p, _| format!("Ok({p})"));
        format!(
            "fn f(r: {ty}) -> int {{\n    match r {{\n        {pattern} => {{ return 1; }}\n        _ => {{ return 0; }}\n    }}\n}}\n\nfn main() {{}}\n"
        )
    };
    let tree = dump_program(&ok(&nested(30)));
    assert!(tree.contains("match.field"), "{tree}");
    let linear = dump_program(&ok(&nested(40)));
    assert!(!linear.contains("match.field"), "{linear}");
}

#[test]
fn rows_every_case_would_copy_past_the_work_limit_are_tested_arm_by_arm() {
    // Every `(i, _)` case copies the 3,000 `(_, j)` rows below it, though
    // its own row ends it at once: 4,006 nodes (with the root and its two
    // reads), but 1,000 cases of 3,000 rows each, past the work a tree may
    // take to build.
    let src = |firsts: usize| {
        let arms = format!(
            "{}\n{}\n        _ => {{ return -1; }}",
            join(firsts, "\n", |i| format!(
                "        ({i}, _) => {{ return {i}; }}"
            )),
            join(3_000, "\n", |j| format!(
                "        (_, {j}) => {{ return {j}; }}"
            ))
        );
        matching("tuple<int, int>", &arms)
    };
    let linear = dump_program(&ok(&src(1_000)));
    assert!(!linear.contains("match.field"), "{linear}");
    // With 10 such cases, the copies fit.
    let tree = dump_program(&ok(&src(10)));
    assert!(tree.contains("match.field"), "{tree}");
}

#[test]
fn every_row_a_case_rebuilds_counts_toward_the_work_limit() {
    // `n` arms test an `int` seven pairs deep in the first of 101 members,
    // and a last arm binds the other 100, so every row carries them. Each
    // pair is a case that reads one field and rebuilds each row with it
    // and the 100 members: with 900 arms that is past the work of a tree,
    // with 400 within it.
    let src = |n: usize| {
        let (ty, pattern) = (0..7).fold(("int".to_string(), "{i}".to_string()), |(t, p), _| {
            (format!("tuple<{t}, int>"), format!("({p}, _)"))
        });
        let wild = ["_"; 100].join(", ");
        let rows = join(n, "\n", |i| {
            let first = pattern.replace("{i}", &i.to_string());
            format!("        ({first}, {wild}) => {{ return {i}; }}")
        });
        let binds = join(100, ", ", |c| format!("b{c}"));
        let ints = ["int"; 100].join(", ");
        let arms = format!("{rows}\n        (_, {binds}) => {{ return b0; }}");
        matching(&format!("tuple<{ty}, {ints}>"), &arms)
    };
    let linear = dump_program(&ok(&src(900)));
    assert!(!linear.contains("match.field"), "{linear}");
    let tree = dump_program(&ok(&src(400)));
    assert!(tree.contains("match.field"), "{tree}");
    // Three columns crossed: each of the `(_, j, _)` rows is copied into
    // every `(i, _, _)` case, two members each: 927,883 units of work with
    // 550 of each, within the limit of 1,048,576, and past it with 600.
    let crossed = |n: usize| {
        let arms = format!(
            "{}\n{}\n        (_, _, 0) => {{ return 0; }}\n        _ => {{ return -1; }}",
            join(n, "\n", |i| format!(
                "        ({i}, _, _) => {{ return {i}; }}"
            )),
            join(n, "\n", |j| format!(
                "        (_, {j}, _) => {{ return {j}; }}"
            ))
        );
        matching("tuple<int, int, int>", &arms)
    };
    assert!(dump_program(&ok(&crossed(550))).contains("match.field"));
    assert!(!dump_program(&ok(&crossed(600))).contains("match.field"));
}

#[test]
fn the_text_of_a_str_literal_counts_toward_the_work_limit() {
    // Numbering a literal pays two units a word, and copying it into its
    // case and its test two more: with the 5 the rows take, 524,293 units
    // for a mebibyte, within the limit of 1,048,576, and 1,048,581 for two,
    // past it.
    let src = |mebibytes: usize| {
        let text = "x".repeat(mebibytes << 20);
        format!(
            "fn f(s: str) -> int {{\n    match s {{\n        \"{text}\" => {{ return 1; }}\n        _ => {{ return 0; }}\n    }}\n}}\n\nfn main() {{}}\n"
        )
    };
    let tree = dump_program(&ok(&src(1)));
    assert!(tree.contains("match.case"));
    let linear = dump_program(&ok(&src(2)));
    assert!(!linear.contains("match.case"));
}

#[test]
fn a_field_several_paths_read_is_held_by_one_local() {
    // Each `(k, Ok(0))` reads the payload of the `Ok` under its own case of
    // the `int`, into the same local: with the two members of the tuple,
    // three `match.field` locals however many arms there are.
    let arms = join(10, "\n", |k| {
        format!("        ({k}, Ok(0)) => {{ return {k}; }}")
    });
    let dump = dump_program(&ok(&matching(
        "tuple<int, Result<int, str>>",
        &format!("{arms}\n        _ => {{}}"),
    )));
    assert_eq!(lines_starting(&dump, "if "), 10, "{dump}");
    assert_eq!(hidden_locals(&dump, "match.field").len(), 3, "{dump}");
}

/// A function that matches a tuple of an `int` and a tuple of 128 `int`s
/// or `None` `matches` times, each with `n` arms `(k, None)`.
fn wide_optionals(n: usize, matches: usize) -> String {
    let optional = format!("tuple<{}> | None", ["int"; 128].join(", "));
    let arms = join(n, "\n", |k| {
        format!("        ({k}, None) => {{ return {k}; }}")
    });
    let one = format!("    match p {{\n{arms}\n        _ => {{}}\n    }}");
    format!(
        "fn f(p: tuple<int, {optional}>) -> int {{\n{}\n    return -1;\n}}\n\nfn main() {{}}\n",
        join(matches, "\n", |_| one.clone())
    )
}

#[test]
fn the_wasm_locals_the_trees_of_a_function_take_are_bounded() {
    // Each case of the `int` tests the optional, which the wasm backend
    // copies into 129 locals: with the local of each member, the `int` of
    // the switch, and the index of the `_` arm every case reaches and its
    // switch, 32 arms take 4,261 of the 8,192 a function's trees may, and
    // 64 arms 8,389.
    let tree = dump_program(&ok(&wide_optionals(32, 1)));
    assert!(tree.contains("match.field"), "{tree}");
    let linear = dump_program(&ok(&wide_optionals(64, 1)));
    assert!(!linear.contains("match.field"), "{linear}");
    // Two such `match`es with 32 arms: the second does not fit what the
    // first left, so only the first reads its members into fields.
    let twice = dump_program(&ok(&wide_optionals(32, 2)));
    assert_eq!(hidden_locals(&twice, "match.field").len(), 2, "{twice}");
}

#[test]
fn arm_by_arm_a_flag_skips_only_what_follows_an_arm_that_falls_through() {
    // 4,097 arms: no tree. The first arm returns, the second falls through,
    // so only the arms after the second test the flag, and only the second
    // sets it.
    let arms = join(4_094, "\n", |i| {
        format!("        {} => {{ return {i}; }}", i + 2)
    });
    let src = format!(
        "fn f(k: int) -> int {{\n    match k {{\n        0 => {{ return 0; }}\n        1 => {{ print(\"one\"); }}\n{arms}\n        _ => {{ return -1; }}\n    }}\n    return 1;\n}}\n\nfn main() {{}}\n"
    );
    let dump = dump_program(&ok(&src));
    assert!(!dump.contains("switch "), "a tree for 4,097 arms");
    // Tested by each arm after the one that falls through, and by no other.
    let guarded = dump
        .lines()
        .filter(|line| line.trim_start().starts_with("if ") && line.contains("match.done"))
        .count();
    assert_eq!(guarded, 4_095);
    assert_eq!(lines_starting(&dump, "if "), 4_097);
    let lines: Vec<&str> = dump.lines().map(str::trim_start).collect();
    let sets: Vec<usize> = (0..lines.len())
        .filter(|&i| lines[i].starts_with("match.done") && lines[i].contains(" = True"))
        .collect();
    assert_eq!(sets.len(), 1, "{dump}");
    assert!(lines[sets[0] + 1].contains("\"one\""), "{dump}");
}

#[test]
fn each_literal_pays_for_its_text_at_fixed_rates() {
    // A literal of `words` words, then 16 of one word, and `_`. Numbering
    // each literal pays two units a word, and so does copying it into its
    // case and its test: `4 * words + 64` units, and 53 for the rows the
    // split copies. However the hash maps probe, 262,114 words take
    // 1,048,573 units, within the limit of 1,048,576, and one word more
    // takes 1,048,577, past it.
    let src = |words: usize| {
        let long = "x".repeat(8 * words);
        let short = join(16, "\n", |i| {
            format!(
                "        \"{}\" => {{ return {i}; }}",
                char::from(b'a' + i as u8)
            )
        });
        format!(
            "fn f(s: str) -> int {{\n    match s {{\n        \"{long}\" => {{ return -2; }}\n{short}\n        _ => {{ return -1; }}\n    }}\n}}\n\nfn main() {{}}\n"
        )
    };
    assert!(dump_program(&ok(&src(262_114))).contains("match.case"));
    assert!(!dump_program(&ok(&src(262_115))).contains("match.case"));
}

#[test]
fn the_switches_and_indexes_of_a_tree_count_toward_its_wasm_locals() {
    // Each `match` tests four `int`s for `0 | 1`, then a `str`: 15 `int`
    // switches (4 blocks each = 60), 16 `str` tests (4 blocks each = 64), and
    // two shared arms (`arm 0` and `_`, 4 blocks in the trailing switch) =
    // 128 blocks against `linear_blocks = 10` (`block_excess = 118`), and 100
    // nodes against `linear_cost = 10` (`node_excess = 90`), so each charges
    // `max(90, 118) = 118` excess units and takes 54 wasm locals. 34 trees
    // take `4,012` of the `4,096` function budget, and the 35th falls back.
    let one = "    match p {\n        (0 | 1, 0 | 1, 0 | 1, 0 | 1, \"x\") => { n = n + 1; }\n        _ => {}\n    }";
    let src = format!(
        "fn f(p: tuple<int, int, int, int, str>) -> int {{\n    let mut n = 0;\n{}\n    return n;\n}}\n\nfn main() {{}}\n",
        join(35, "\n", |_| one.to_string())
    );
    let program = ok(&src);
    let (f, trees) = trees_in(&program, "f");
    assert_eq!((trees, f.tree_slots), (34, 34 * 54));
}

/// The function `name` of `program`, and how many trees were built in it:
/// one `match.tree` local each.
fn trees_in<'p>(program: &'p Program, name: &str) -> (&'p Function, usize) {
    let function = program
        .functions
        .iter()
        .find(|f| f.name == name)
        .unwrap_or_else(|| panic!("no `{name}`"));
    let trees = function
        .locals
        .iter()
        .filter(|local| local.name.starts_with("match.tree."))
        .count();
    (function, trees)
}

/// A `match` on `k` whose first arm tests `0` (`linear_cost = 2`,
/// `linear_blocks = 1`) and whose last arm lists `1..=alts | _` (`0`). The
/// tree has `alts + 3` nodes (`node_excess = alts + 1`) and opens `alts + 3`
/// primary switch blocks plus `3` shared-arm switch blocks (`block_excess =
/// alts + 5`), so its dual-metric excess is `alts + 5`.
fn spread_of(alts: usize) -> String {
    let rest = join(alts, " | ", |i| (i + 1).to_string());
    format!("    match k {{\n        0 => {{ return 0; }}\n        {rest} | _ => {{}}\n    }}\n")
}

/// A `match` of `k` on `literals` literals from `0`, whose arms return,
/// then `_`: `literals + 2` tree nodes against `2 * literals` linear cost,
/// and `literals + 2` switch blocks against `literals` linear blocks, so
/// `excess = 2` for `literals >= 2` (or `0` when arms fall through).
fn switch_of(literals: usize) -> String {
    let arms = join(literals, "\n", |i| {
        format!("        {i} => {{ return {i}; }}")
    });
    format!("    match k {{\n{arms}\n        _ => {{}}\n    }}\n")
}

/// A falling-through `match` of `k` on `literals` literals from `0` plus `_`:
/// `literals + 2` tree nodes and `literals + 2` switch blocks against
/// `2 * literals` linear nodes and `2 * literals` linear blocks (`excess = 0`
/// for `literals >= 2`).
fn falling_switch_of(literals: usize) -> String {
    let arms = join(literals, "\n", |i| format!("        {i} => {{}}"));
    format!("    match k {{\n{arms}\n        _ => {{}}\n    }}\n")
}

/// A function `name` of `count` spreads of `excess = 64` (`spread_of(59)`),
/// then `last`.
fn spreads(name: &str, count: usize, last: &str) -> String {
    format!(
        "fn {name}(k: int) -> int {{\n{}{last}    return -1;\n}}\n\n",
        spread_of(59).repeat(count)
    )
}

#[test]
fn the_trees_of_one_function_share_a_node_budget() {
    // 64 spreads of `excess = 64` exhaust the `4,096` function budget, so the
    // 65th spread falls back to arm by arm (`if k == 0`). Zero-excess trees
    // (`T == c, B == linear_blocks` with 2 falling literals + `_`, and
    // `T < c, B < linear_blocks` with 62 falling literals + `_`) appended
    // after budget exhaustion still build trees, while a shared-arm
    // `0 | 1` / `2 | 3` match (`block_excess = 4`) falls back. `g` starts
    // fresh and `h` builds 100 compact switches with zero excess.
    let eq_tree = falling_switch_of(2);
    let shared_arm_match =
        "    match k {\n        0 | 1 => {}\n        2 | 3 => {}\n        _ => {}\n    }\n";
    let tail = format!(
        "{}{eq_tree}{}{shared_arm_match}",
        spread_of(59),
        falling_switch_of(62)
    );
    let h = format!(
        "fn h(k: int) -> int {{\n{}    return -1;\n}}\n\n",
        falling_switch_of(62).repeat(100)
    );
    let src = format!(
        "{}{}{}fn main() {{}}\n",
        spreads("f", 64, &tail),
        spreads("g", 64, ""),
        h
    );
    let program = ok(&src);
    assert_eq!(
        (
            trees_in(&program, "f").1,
            trees_in(&program, "g").1,
            trees_in(&program, "h").1
        ),
        (66, 64, 100)
    );
    // In `f`, the 65th spread (1 `if`) and the trailing shared-arm match
    // (3 `if`s, as its arms fall through) fell back; `eq_tree` and
    // `falling_switch_of(62)` stayed trees.
    let dump = dump_program(&program);
    assert_eq!(lines_starting(&dump, "if "), 4, "{dump}");
}

#[test]
fn the_trees_nested_in_the_arms_of_a_match_count_before_it() {
    // The `match` in the arm of `f`'s last is checked, and its tree built,
    // first: after 63 spreads (`4,032` excess), the inner spread takes the
    // last `64` excess, so the outer `match` (on `100`, `block_excess = 2`)
    // falls back to arm by arm (`if match == 100`). After 62 spreads, both fit.
    let nested = format!(
        "    match k {{\n        100 => {{\n{}            return 100;\n        }}\n        _ => {{}}\n    }}\n",
        spread_of(59)
    );
    let src = format!(
        "{}{}fn main() {{}}\n",
        spreads("f", 63, &nested),
        spreads("g", 62, &nested)
    );
    let program = ok(&src);
    assert_eq!(
        (trees_in(&program, "f").1, trees_in(&program, "g").1),
        (64, 64)
    );
    let dump = dump_program(&program);
    let ifs: Vec<&str> = dump
        .lines()
        .map(str::trim_start)
        .filter(|line| line.starts_with("if "))
        .collect();
    assert_eq!(ifs.len(), 1, "{dump}");
    assert!(
        ifs[0].contains("100"),
        "expected outer match to fall back: {:?}",
        ifs
    );
}

#[test]
fn a_function_is_charged_only_the_nodes_of_the_trees_built() {
    // A test of the last of 4,000 tags has `T = 3, c = 2` (`node_excess = 1`)
    // and `blocks = 3, linear_blocks = 1` (`block_excess = 2`), so `excess = 2`:
    // the 3,999 jump-table holes count toward the tree's own budget only.
    // With 63 spreads (`63 * 64 = 4,032`) after it, `62` excess remain.
    // `spread_of(58)` needs `63` and falls back (charging `0`), so
    // `spread_of(57)` (`excess = 62`) fits right after it.
    let variants = join(4_000, "\n", |i| format!("    V{i}"));
    let src = format!(
        "union E {{\n{variants}\n}}\n\nfn f(e: E, k: int) -> int {{\n    match e {{\n        E.V3999 => {{ return 1; }}\n        _ => {{}}\n    }}\n{}{}{}    return -1;\n}}\n\nfn main() {{}}\n",
        spread_of(59).repeat(63),
        spread_of(58),
        spread_of(57)
    );
    let program = ok(&src);
    assert_eq!(trees_in(&program, "f").1, 65);
    // Only the failed `spread_of(58)` fell back to a single `if`.
    let dump = dump_program(&program);
    assert_eq!(lines_starting(&dump, "if "), 1, "{dump}");
}

#[test]
fn shared_arm_secondary_dispatch_charges_function_excess_budget() {
    // `0 | 1 => {}  2 | 3 => {}  _ => {}` has `T = 6, c = 6` (`node_excess = 0`)
    // and `blocks = 6 + 4 = 10` against `linear_blocks = 6` (`block_excess = 4`).
    // `1,024 * 4 = 4,096` fit in the budget, and the 1,025th falls back.
    let one = "    match k {\n        0 | 1 => {}\n        2 | 3 => {}\n        _ => {}\n    }\n";
    let src = format!(
        "fn f(k: int) {{\n{}}}\n\nfn main() {{}}\n",
        one.repeat(1_025)
    );
    let program = ok(&src);
    assert_eq!(trees_in(&program, "f").1, 1_024);
}

#[test]
fn single_tree_cost_limit_is_unaffected_by_shared_arm_dispatch() {
    // `spread_of(125)` has `c = 2`, cost limit `max(128, 16) = 128`, and
    // `tests = 128` (secondary dispatch only counts toward control-block
    // excess `130 <= 4,096`, not single-tree nodes). `125` builds a tree and
    // `126` (`tests = 129 > 128`) falls back.
    let ok_src = format!(
        "fn f(k: int) -> int {{\n{}    return -1;\n}}\n\nfn main() {{}}\n",
        spread_of(125)
    );
    let fb_src = format!(
        "fn f(k: int) -> int {{\n{}    return -1;\n}}\n\nfn main() {{}}\n",
        spread_of(126)
    );
    assert_eq!(trees_in(&ok(&ok_src), "f").1, 1);
    assert_eq!(trees_in(&ok(&fb_src), "f").1, 0);
}

#[test]
fn returning_str_and_int_matches_charge_control_block_excess() {
    // Single-column `str` match of 64 returning arms: `tests = 130, c = 128`
    // (`node_excess = 2`), but `blocks = 3 * 64 + 1 = 193` vs
    // `linear_blocks = 64` (`block_excess = 129`). Only `4,096 / 129 = 31`
    // copies build trees out of 32.
    let str_arms = join(64, "\n", |i| {
        format!("        \"s{i}\" => {{ return {i}; }}")
    });
    let one_str = format!("    match s {{\n{str_arms}\n        _ => {{}}\n    }}\n");
    let str_src = format!(
        "fn f(s: str) -> int {{\n{}    return -1;\n}}\n\nfn main() {{}}\n",
        one_str.repeat(32)
    );
    assert_eq!(trees_in(&ok(&str_src), "f").1, 31);

    // Returning `int` match with `|` whose node excess is 0 (`tests = 12 <= c = 17`)
    // still opens `12 + 3 = 15` blocks vs `10` linear blocks (`block_excess = 5`),
    // capping trees at `4,096 / 5 = 819`.
    let one_int = concat!(
        "    match k {\n",
        "        0 | 6 | 2 | 1 => { return 0; }\n",
        "        8 => { return 8; }\n",
        "        9 => { return 9; }\n",
        "        7 => { return 7; }\n",
        "        3 => { return 3; }\n",
        "        4 => { return 4; }\n",
        "        5 => { return 5; }\n",
        "        _ => {}\n",
        "    }\n",
    );
    let int_src = format!(
        "fn f(k: int) -> int {{\n{}    return -1;\n}}\n\nfn main() {{}}\n",
        one_int.repeat(820)
    );
    assert_eq!(trees_in(&ok(&int_src), "f").1, 819);
    // Keep `switch_of` exercised: returning 62-arm int switch has `block_excess = 2`.
    let sw_src = format!(
        "fn f(k: int) -> int {{\n{}    return -1;\n}}\n\nfn main() {{}}\n",
        switch_of(62)
    );
    assert_eq!(trees_in(&ok(&sw_src), "f").1, 1);
}

#[test]
fn arm_by_arm_reuses_match_done_and_match_tag_by_nesting_depth() {
    // Exhaust the excess budget first so every following shared-arm `match`
    // (`excess > 0`) falls back to arm by arm. Sequential matches at depth 0
    // reuse one `match.done` and one `int` `match.tag`, while nested matches
    // inside an arm get distinct depth-1 locals shared across sequential inner
    // matches.
    let enum_def = "union C {\n    R\n    G\n    B\n    Y\n}\n\n";
    let inner = "                match c {\n                    C.R | C.G => { n = n + 1; }\n                    C.B => { n = n + 2; }\n                    C.Y => { n = n + 3; }\n                }\n";
    let nested = format!(
        "    match c {{\n        C.R | C.G => {{\n{inner}{inner}        }}\n        C.B => {{\n{inner}        }}\n        C.Y => {{ n = n + 6; }}\n    }}\n"
    );
    let seq = "    match c {\n        C.R | C.G => { n = n + 10; }\n        C.B => { n = n + 20; }\n        C.Y => { n = n + 30; }\n    }\n";
    let src = format!(
        "{enum_def}fn f(k: int, c: C) -> int {{\n    let mut n = 0;\n{}{}{}    return n;\n}}\n\nfn main() {{}}\n",
        spread_of(59).repeat(64),
        nested,
        seq.repeat(10),
    );
    let program = ok(&src);
    let dump = dump_program(&program);
    // Depth 0 and depth 1 each allocate at most one `match.done` and one
    // `match.tag`, regardless of how many sequential fallbacks follow.
    assert_eq!(hidden_locals(&dump, "match.done").len(), 2, "{dump}");
    assert_eq!(hidden_locals(&dump, "match.tag").len(), 2, "{dump}");
}

#[test]
fn match_scratch_reuse_golden_lowers_every_match_arm_by_arm() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/run/match_scratch_reuse.ty");
    let src = std::fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("cannot read {}: {err}", path.display()));
    let program = ok(&src);
    let total_trees: usize = program
        .functions
        .iter()
        .map(|f| {
            f.locals
                .iter()
                .filter(|l| l.name.starts_with("match.tree."))
                .count()
        })
        .sum();
    assert_eq!(
        total_trees, 0,
        "expected every match in tests/run/match_scratch_reuse.ty to lower arm by arm"
    );
}
