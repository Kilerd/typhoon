//! The decision trees of `match` (RFC-0008 §4.8 #2): the shape of the
//! lowered statement, and the bounds past which a `match` is lowered arm by
//! arm instead. A tree reads the fields it tests into `match.field` locals,
//! and the arm-by-arm lowering into `match.part` locals.

#[path = "common/check.rs"]
mod common;

use common::check;
use typhoon_sema::dump_program;
use typhoon_sema::hir::Program;

#[track_caller]
fn ok(src: &str) -> Program {
    check(src).unwrap_or_else(|err| panic!("expected the program to check:\n{err}"))
}

/// The number of lines of `dump` that start with `prefix` after their
/// indentation.
fn lines_starting(dump: &str, prefix: &str) -> usize {
    dump.lines()
        .filter(|line| line.trim_start().starts_with(prefix))
        .count()
}

/// `n` items made by `item`, separated by `sep`.
fn join(n: usize, sep: &str, item: impl Fn(usize) -> String) -> String {
    (0..n).map(item).collect::<Vec<_>>().join(sep)
}

#[test]
fn an_enum_is_dispatched_by_one_switch_on_its_tag() {
    let program = ok(concat!(
        "enum Dir {\n    North\n    East\n    South\n    West\n}\n\n",
        "fn f(d: Dir) {\n    match d {\n        Dir.North => { print(\"n\") }\n",
        "        Dir.East => { print(\"e\") }\n        Dir.South => { print(\"s\") }\n",
        "        Dir.West => { print(\"w\") }\n    }\n}\n\nfn main() {}\n",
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
        "enum Color {\n    Red\n    Green\n    Blue\n}\n\n",
        "fn keep(a: Color, b: Color) {}\n\n",
        "fn f(a: Color, b: Color) {\n    match (a, b) {\n",
        "        (Color.Red, _) => { print(\"red\") }\n",
        "        (Color.Green, Color.Red) => { print(\"green-red\") }\n",
        "        (_, Color.Green) => { print(\"any-green\") }\n",
        "        (x, y) => {\n            print(\"rest\")\n            keep(x, y)\n        }\n",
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
        format!("        \"s{i}\" => {{ print(\"{i}\") }}")
    });
    let src = format!(
        "fn f(s: str) {{\n    match s {{\n{arms}\n        _ => {{ print(\"other\") }}\n    }}\n}}\n\nfn main() {{}}\n"
    );
    let dump = dump_program(&ok(&src));
    // One `if` per literal, none inside another, then the switch on the
    // index of the literal found.
    assert_eq!(lines_starting(&dump, "if "), 40, "{dump}");
    assert_eq!(lines_starting(&dump, "else"), 0, "{dump}");
    assert_eq!(dump.matches("switch ").count(), 1, "{dump}");
}

#[test]
fn a_tree_over_the_node_budget_falls_back_to_arm_by_arm() {
    // `n` pairs of `bool` columns, one arm per pair: every pair the first
    // arms leave untested is tested again on both paths, so the tree has
    // `2^(n + 2) - 2` tests and leaves, and reads `2 n` members: 2,064
    // nodes for nine pairs and 4,114 for ten.
    let tree = dump_program(&ok(&pairs_match(9)));
    assert!(lines_starting(&tree, "if ") > 500, "{tree}");
    assert!(tree.contains("match.field"), "{tree}");
    // Arm by arm: one test per arm but the last, and no flag, as every arm
    // returns.
    let linear = dump_program(&ok(&pairs_match(10)));
    assert_eq!(lines_starting(&linear, "if "), 10, "{linear}");
    assert!(!linear.contains("match.field"), "{linear}");
    assert!(!linear.contains("match.done"), "{linear}");
}

/// A `match` on a tuple of `n` pairs of `bool`s, one arm per pair that is
/// `(True, True)`, then `_`.
fn pairs_match(n: usize) -> String {
    let arms = join(n, "\n", |pair| {
        let columns = join(2 * n, ", ", |c| {
            if c / 2 == pair { "True" } else { "_" }.to_string()
        });
        format!("        ({columns}) => {{ return {pair} }}")
    });
    let types = vec!["bool"; 2 * n].join(", ");
    format!(
        "fn f(t: tuple<{types}>) -> int {{\n    match t {{\n{arms}\n        _ => {{ return -1 }}\n    }}\n}}\n\nfn main() {{}}\n"
    )
}

#[test]
fn more_arms_than_the_node_budget_are_tested_one_by_one() {
    // Each arm takes a leaf, so 4,096 arms cannot fit a tree of 4,096
    // nodes; 4,000 fit one `switch`.
    let int_arms = |n: usize| {
        let arms = join(n, "\n", |i| format!("        {i} => {{ return {i} }}"));
        format!(
            "fn f(k: int) -> int {{\n    match k {{\n{arms}\n        _ => {{ return -1 }}\n    }}\n}}\n\nfn main() {{}}\n"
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
    let last_variant = |n: usize| {
        let variants = join(n, "\n", |i| format!("    V{i}"));
        format!(
            "enum E {{\n{variants}\n}}\n\nfn f(e: E) -> int {{\n    match e {{\n        E.V{} => {{ return 1 }}\n        _ => {{ return 0 }}\n    }}\n}}\n\nfn main() {{}}\n",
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
            "fn f(r: {ty}) -> int {{\n    match r {{\n        {pattern} => {{ return 1 }}\n        _ => {{ return 0 }}\n    }}\n}}\n\nfn main() {{}}\n"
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
    // its own row ends it at once: 4,003 nodes, but 1,000 cases of 3,000
    // rows each, past the work a tree may take to build.
    let src = |firsts: usize| {
        let arms = format!(
            "{}\n{}",
            join(firsts, "\n", |i| format!(
                "        ({i}, _) => {{ return {i} }}"
            )),
            join(3_000, "\n", |j| format!(
                "        (_, {j}) => {{ return {j} }}"
            ))
        );
        format!(
            "fn f(p: tuple<int, int>) -> int {{\n    match p {{\n{arms}\n        _ => {{ return -1 }}\n    }}\n}}\n\nfn main() {{}}\n"
        )
    };
    let linear = dump_program(&ok(&src(1_000)));
    assert!(!linear.contains("match.field"), "{linear}");
    // With 10 such cases, the copies fit.
    let tree = dump_program(&ok(&src(10)));
    assert!(tree.contains("match.field"), "{tree}");
}

#[test]
fn arm_by_arm_a_flag_skips_only_what_follows_an_arm_that_falls_through() {
    // 4,096 arms: no tree. The first arm returns, the second falls through,
    // so only the arms after the second test the flag.
    let arms = join(4_094, "\n", |i| {
        format!("        {} => {{ return {i} }}", i + 2)
    });
    let src = format!(
        "fn f(k: int) -> int {{\n    match k {{\n        0 => {{ return 0 }}\n        1 => {{ print(\"one\") }}\n{arms}\n        _ => {{ return -1 }}\n    }}\n    return 1\n}}\n\nfn main() {{}}\n"
    );
    let dump = dump_program(&ok(&src));
    assert!(!dump.contains("switch "), "a tree for 4,096 arms");
    // Tested by each arm after the one that falls through, and by no other.
    let guarded = dump
        .lines()
        .filter(|line| line.trim_start().starts_with("if ") && line.contains("match.done"))
        .count();
    assert_eq!(guarded, 4_095);
    assert_eq!(lines_starting(&dump, "if "), 4_097);
}
