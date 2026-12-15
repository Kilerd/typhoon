//! `match` (RFC-0008 §4.4): the types of pattern bindings, how `|`
//! alternatives are judged, how a mistake in a pattern keeps to one
//! diagnostic, and the shape of the lowered statement.

#[path = "common/check.rs"]
mod common;

use common::check;
use typhoon_sema::dump_program;
use typhoon_sema::hir::Program;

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
fn an_unreachable_arm_does_not_hide_a_missing_one() {
    rejects(
        "fn f(b: bool) {\n    match b {\n        True | True => {}\n    }\n}\n\nfn main() {}\n",
        2,
        &["unreachable pattern in `|`", "missing pattern: `False`"],
    );
    rejects(
        concat!(
            "fn f(b: bool) {\n    match b {\n        True => {}\n        True => {}\n    }\n}\n\n",
            "fn main() {}\n",
        ),
        2,
        &["unreachable match arm", "missing pattern: `False`"],
    );
}

#[test]
fn a_match_whose_arms_all_diverge_leaves_nothing_assigned() {
    // As after an `if` whose branches all diverge, whatever follows is
    // unreachable and assigns `x` for the first time.
    ok(concat!(
        "fn f(n: int) -> int {\n    let x: int\n    match n {\n",
        "        _ => {\n            x = 1\n            return x\n        }\n    }\n",
        "    x = 2\n    return x\n}\n\nfn main() {}\n",
    ));
}
