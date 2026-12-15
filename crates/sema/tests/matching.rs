//! `match` (RFC-0008 §4.4, §4.8 #2): the types of pattern bindings, how `|`
//! alternatives are judged, how a mistake in a pattern keeps to one
//! diagnostic, and the shape of the lowered statement: a decision tree, or
//! arm by arm past `MAX_DECISION_NODES`.

use typhoon_diag::{Diagnostics, SourceMap, render_all};
use typhoon_sema::check_module;
use typhoon_sema::dump_program;
use typhoon_sema::hir::Program;

/// Type-checks `src`, returning the program or the rendered diagnostics.
fn check(src: &str) -> Result<Program, String> {
    let mut sources = SourceMap::new();
    let file = sources.add("main.ty", src);
    let mut diags = Diagnostics::new();
    let module = typhoon_parser::parse_module(file, src, &mut diags);
    assert!(
        !diags.has_errors(),
        "the test program must parse:\n{}",
        render_all(&diags, &sources, false)
    );
    check_module(&module, file, &mut diags).ok_or_else(|| render_all(&diags, &sources, false))
}

#[track_caller]
fn ok(src: &str) -> Program {
    check(src).unwrap_or_else(|err| panic!("expected the program to check:\n{err}"))
}

/// Asserts that `src` is rejected with exactly `count` errors, mentioning
/// every `wanted` substring.
#[track_caller]
fn rejects(src: &str, count: usize, wanted: &[&str]) {
    let rendered = match check(src) {
        Ok(_) => panic!("expected the program to be rejected"),
        Err(rendered) => rendered,
    };
    let errors = rendered.matches("error:").count();
    assert_eq!(errors, count, "expected {count} error(s):\n{rendered}");
    for want in wanted {
        assert!(rendered.contains(want), "expected {want:?} in:\n{rendered}");
    }
}

/// The type of the local `local` of the function `func`, as written.
#[track_caller]
fn local_type(program: &Program, func: &str, local: &str) -> String {
    let function = program
        .functions
        .iter()
        .find(|f| f.name == func)
        .unwrap_or_else(|| panic!("no function `{func}`"));
    let found = function
        .locals
        .iter()
        .find(|l| l.name == local)
        .unwrap_or_else(|| panic!("no local `{local}` in `{func}`"));
    program.types.name(found.ty)
}

#[test]
fn a_binding_is_narrowed_where_none_cannot_reach_it() {
    let program = ok(concat!(
        "fn top(s: str | None) {\n    match s {\n        None => {}\n        t => { print(t) }\n    }\n}\n\n",
        "fn alone(s: int | None) {\n    match s {\n        v => { print(v) }\n    }\n}\n\n",
        "fn reachable(p: tuple<int | None, int>) {\n    match p {\n        (None, 0) => {}\n",
        "        (x, y) => { print(x, y) }\n    }\n}\n\n",
        "fn covered(p: tuple<int | None, int>) {\n    match p {\n        (None, _) => {}\n",
        "        (x, y) => { print(x, y) }\n    }\n}\n\n",
        "fn nested(r: Result<str | None, str>) {\n    match r {\n        Ok(None) => {}\n",
        "        Ok(v) => { print(v) }\n        Err(e) => { print(e) }\n    }\n}\n\n",
        "fn main() {}\n",
    ));
    assert_eq!(local_type(&program, "top", "t"), "str");
    assert_eq!(local_type(&program, "alone", "v"), "int | None");
    assert_eq!(local_type(&program, "reachable", "x"), "int | None");
    assert_eq!(local_type(&program, "covered", "x"), "int");
    assert_eq!(local_type(&program, "nested", "v"), "str");
}

#[test]
fn alternatives_are_judged_left_to_right() {
    // `Ok(_)` comes after `Ok(1 | 2)`, so neither `1` nor `2` is covered.
    ok(concat!(
        "fn f(r: Result<int, str>) {\n    match r {\n        Ok(1 | 2) | Ok(_) => {}\n",
        "        Err(_) => {}\n    }\n}\n\nfn main() {}\n",
    ));
    // The whole `Ok(1 | 2)` is covered, and is reported once.
    rejects(
        concat!(
            "fn f(r: Result<int, str>) {\n    match r {\n        Ok(_) | Ok(1 | 2) => {}\n",
            "        Err(_) => {}\n    }\n}\n\nfn main() {}\n",
        ),
        1,
        &["unreachable pattern in `|`"],
    );
}

#[test]
fn a_mistake_in_a_pattern_stays_one_diagnostic() {
    // No exhaustiveness error on top of the pattern's own, and the arm body
    // reads the binding of the failed pattern silently.
    rejects(
        concat!(
            "enum Color {\n    Red\n    Green\n}\n\n",
            "fn f(c: Color) {\n    match c {\n        Color.Red(x) => { print(x + 1) }\n    }\n}\n\n",
            "fn main() {}\n",
        ),
        1,
        &["unit variant `Color.Red` has no payload"],
    );
    // An unknown subject reports itself only.
    rejects(
        concat!(
            "enum Color {\n    Red\n    Green\n}\n\n",
            "fn f() {\n    match nothing {\n        Color.Red => {}\n        n => { print(n) }\n    }\n}\n\n",
            "fn main() {}\n",
        ),
        1,
        &["nothing"],
    );
}

#[test]
fn a_match_in_a_generic_function_is_checked_per_instance() {
    ok(concat!(
        "fn pick<T>(x: T, y: T, n: int) -> T {\n    match n {\n        0 => { return x }\n",
        "        _ => { return y }\n    }\n}\n\n",
        "fn wrap<T>(x: T) -> T {\n    match x {\n        v => { return v }\n    }\n}\n\n",
        "fn main() {\n    print(pick(1, 2, 0), pick(\"a\", \"b\", 1), wrap(3))\n}\n",
    ));
}

#[test]
fn every_arm_body_is_lowered_once() {
    let program = ok(concat!(
        "enum Tok {\n    Plus\n    Minus\n    Star\n    Num(int)\n}\n\n",
        "fn f(t: Tok) {\n    match t {\n        Tok.Plus | Tok.Minus | Tok.Num(0 | 1) => { print(\"small\") }\n",
        "        _ => { print(\"other\") }\n    }\n}\n\nfn main() {}\n",
    ));
    let dump = dump_program(&program);
    assert_eq!(dump.matches("\"small\"").count(), 1, "{dump}");
    assert_eq!(dump.matches("\"other\"").count(), 1, "{dump}");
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
fn a_tree_over_the_node_budget_falls_back_to_arm_by_arm() {
    // `n` pairs of `bool` columns, one arm per pair: every pair the first
    // arms leave untested is tested again on both paths, so the tree has
    // `2^(n + 2) - 2` nodes, 4094 for ten pairs and 8190 for eleven.
    let tree = dump_program(&ok(&pairs_match(10)));
    assert!(lines_starting(&tree, "if ") > 1000, "{tree}");
    // Arm by arm: one test per arm but the last.
    let linear = dump_program(&ok(&pairs_match(11)));
    assert_eq!(lines_starting(&linear, "if "), 11, "{linear}");
}

/// A `match` on a tuple of `n` pairs of `bool`s, one arm per pair that is
/// `(True, True)`, then `_`.
fn pairs_match(n: usize) -> String {
    let mut arms = String::new();
    for pair in 0..n {
        let columns: Vec<&str> = (0..2 * n)
            .map(|c| if c / 2 == pair { "True" } else { "_" })
            .collect();
        arms.push_str(&format!(
            "        ({}) => {{ return {pair} }}\n",
            columns.join(", ")
        ));
    }
    let types = vec!["bool"; 2 * n].join(", ");
    format!(
        "fn f(t: tuple<{types}>) -> int {{\n    match t {{\n{arms}        _ => {{ return -1 }}\n    }}\n}}\n\nfn main() {{}}\n"
    )
}

/// The number of lines of `dump` that start with `prefix` after their
/// indentation.
fn lines_starting(dump: &str, prefix: &str) -> usize {
    dump.lines()
        .filter(|line| line.trim_start().starts_with(prefix))
        .count()
}
