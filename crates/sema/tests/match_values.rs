//! `match` expressions (RFC-0015 §4.7, §4.11): what they lower to, compared
//! with the statements a programmer would write by hand, the decision trees
//! they keep, and the diagnostics whose absence `tests/fail` cannot check.

#[path = "common/check.rs"]
mod common;

use common::check;
use typhoon_sema::dump_program;
use typhoon_sema::hir::Program;

/// Type-checks `src`, which must succeed.
#[track_caller]
fn program(src: &str) -> Program {
    match check(src) {
        Ok(program) => program,
        Err(err) => panic!("expected the program to check:\n{err}"),
    }
}

/// Type-checks `src`, which must succeed, and dumps its HIR.
#[track_caller]
fn ok(src: &str) -> String {
    dump_program(&program(src))
}

/// Type-checks `src`, which must fail with exactly `count` errors, and
/// returns the rendered diagnostics.
#[track_caller]
fn rejects(src: &str, count: usize) -> String {
    let rendered = match check(src) {
        Ok(_) => panic!("expected the program to be rejected:\n{src}"),
        Err(rendered) => rendered,
    };
    let errors = rendered.matches("error:").count();
    assert_eq!(errors, count, "expected {count} error(s):\n{rendered}");
    rendered
}

/// Asserts that `new` and `by_hand`, two programs whose only function is
/// `f`, lower to the same HIR.
#[track_caller]
fn same_hir(new: &str, by_hand: &str) {
    let main = "\nfn main() {}\n";
    assert_eq!(ok(&format!("{new}{main}")), ok(&format!("{by_hand}{main}")));
}

#[test]
fn a_final_match_and_a_return_match_lower_to_one_return_per_arm() {
    let by_hand = "fn f(n: int) -> int {\n    match n {\n        0 => {\n            return 1;\n        }\n        _ => {\n            return 2;\n        }\n    }\n}\n";
    for new in [
        "fn f(n: int) -> int {\n    match n {\n        0 => { 1 }\n        _ => { 2 }\n    }\n}\n",
        "fn f(n: int) -> int {\n    (match n {\n        0 => { 1 }\n        _ => { 2 }\n    })\n}\n",
        "fn f(n: int) -> int {\n    return match n {\n        0 => { 1 }\n        _ => { 2 }\n    };\n}\n",
    ] {
        same_hir(new, by_hand);
    }
}

#[test]
fn a_match_value_lowers_to_a_store_in_each_arm() {
    same_hir(
        "fn f(n: int) -> int {\n    let x = match n {\n        0 => { 1 }\n        _ => { 2 }\n    };\n    return x;\n}\n",
        "fn f(n: int) -> int {\n    let x: int;\n    match n {\n        0 => {\n            x = 1;\n        }\n        _ => {\n            x = 2;\n        }\n    }\n    return x;\n}\n",
    );
    same_hir(
        "fn f(n: int) -> int | None {\n    let mut x: int | None = None;\n    x = match n {\n        0 => { 1 }\n        1 => { None }\n        v => { v }\n    };\n    return x;\n}\n",
        "fn f(n: int) -> int | None {\n    let mut x: int | None = None;\n    match n {\n        0 => {\n            x = 1;\n        }\n        1 => {\n            x = None;\n        }\n        v => {\n            x = v;\n        }\n    }\n    return x;\n}\n",
    );
}

#[test]
fn a_return_match_in_a_function_returning_none_returns_after_the_arms() {
    same_hir(
        "fn f(n: int) {\n    return match n {\n        0 => { print(1) }\n        _ => { print(2); }\n    };\n}\n",
        "fn f(n: int) {\n    match n {\n        0 => {\n            print(1);\n        }\n        _ => {\n            print(2);\n        }\n    }\n    return;\n}\n",
    );
}

#[test]
fn arms_that_all_exit_keep_their_statements() {
    let dump = ok(
        "fn f(n: int) -> int {\n    match n {\n        0 => { return 1; }\n        _ => { panic(\"x\") }\n    }\n}\n\nfn main() {}\n",
    );
    assert!(dump.contains("return 1:int"), "{dump}");
    assert!(dump.contains("panic"), "{dump}");
    let dump = ok(
        "fn f(n: int) -> int {\n    let x = match n {\n        0 => { 1 }\n        1 => { return 2; }\n        _ => { return 3; }\n    };\n    x\n}\n\nfn main() {}\n",
    );
    assert!(dump.contains("return 2:int"), "{dump}");
    assert!(dump.contains("return 3:int"), "{dump}");
}

#[test]
fn a_tuple_let_whose_arms_all_exit_unpacks_nothing() {
    let dump = ok(
        "fn f(n: int) -> int {\n    let (a, b): tuple<int, int> = match n {\n        0 => { return 1; }\n        _ => { return 2; }\n    };\n    a + b\n}\n\nfn main() {}\n",
    );
    assert!(dump.contains("local a: int"), "{dump}");
    assert!(dump.contains("local b: int"), "{dump}");
    assert!(!dump.contains("unpack"), "{dump}");
    assert!(!dump.contains("a = "), "{dump}");
}

#[test]
fn a_deferred_local_is_judged_by_what_the_arms_assign() {
    ok(
        "fn f(n: int) -> int {\n    let x: int;\n    x = match n {\n        0 => { return 1; }\n        _ => { return 2; }\n    };\n    x\n}\n\nfn main() {}\n",
    );
    let rendered = rejects(
        "fn f(n: int) -> int {\n    let x: int;\n    x = match n {\n        0 => {\n            x = 1;\n            2\n        }\n        _ => { 3 }\n    };\n    x\n}\n\nfn main() {}\n",
        1,
    );
    assert!(
        rendered.contains("cannot assign twice to immutable variable `x`"),
        "{rendered}"
    );
}

#[test]
fn an_arm_shared_through_alternatives_stores_its_value_once() {
    let src = "union C {\n    R\n    G\n    B\n}\n\nfn f(c: C) -> str {\n    let s = match c {\n        C.R | C.G => { \"warm\" }\n        C.B => { \"cool\" }\n    };\n    s\n}\n\nfn main() {}\n";
    let dump = ok(src);
    assert!(dump.contains("match.arm"), "{dump}");
    assert_eq!(dump.matches("\"warm\"").count(), 1, "{dump}");
    if let Err(err) = typhoon_codegen_wasm::tree_locals(&program(src)) {
        panic!("{err}");
    }
}

#[test]
fn match_values_keep_the_bounds_of_their_trees() {
    // Every position a `match` stores its value in, a `match` nested in an
    // arm's tail and one in an arm's statement: the trees take no more wasm
    // locals than were counted, and none counts as costing more arm by arm
    // than that lowering emits.
    let src = "fn f(t: tuple<int, int>, c: bool) -> int {\n    let a = match t {\n        (0, _) | (_, 0) => { 0 }\n        (x, y) => {\n            match c {\n                True => { x }\n                False => { y }\n            }\n        }\n    };\n    let mut b = 0;\n    b = match t {\n        (1, _) => {\n            let d = match c {\n                True => { 1 }\n                False => { 2 }\n            };\n            d\n        }\n        _ => { a }\n    };\n    return match (a, b) {\n        (0, 0) => { 0 }\n        _ => { a + b }\n    };\n}\n\nfn main() {}\n";
    if let Err(err) = typhoon_codegen_wasm::tree_locals(&program(src)) {
        panic!("{err}");
    }
    match typhoon_sema::arm_by_arm(|| check(src)) {
        (Err(err), _) => panic!("checked arm by arm, the program did not check:\n{err}"),
        (Ok(_), Err(over)) => panic!("counted as costing more arm by arm than it emits: {over:?}"),
        (Ok(_), Ok(lowered)) => assert_eq!(lowered.len(), 5, "{lowered:?}"),
    }
}

#[test]
fn a_match_value_past_the_cost_ratio_is_stored_arm_by_arm() {
    // Six pairs of `True` columns cost the tree more than eight times the
    // arms (`tests/match_trees.rs`); every arm stores the value and falls
    // through, so the arms after the first that matches are skipped by the
    // `match.done` flag.
    let arms: Vec<String> = (0..6)
        .map(|pair| {
            let columns: Vec<&str> = (0..12)
                .map(|c| if c / 2 == pair { "True" } else { "_" })
                .collect();
            format!("        (True, {}) => {{ {pair} }}", columns.join(", "))
        })
        .collect();
    let types = vec!["bool"; 13].join(", ");
    let src = format!(
        "fn f(t: tuple<{types}>) -> int {{\n    let v = match t {{\n{}\n        _ => {{ -1 }}\n    }};\n    v\n}}\n\nfn main() {{}}\n",
        arms.join("\n")
    );
    let dump = ok(&src);
    assert!(!dump.contains("match.tree"), "{dump}");
    assert!(dump.contains("match.done"), "{dump}");
}

#[test]
fn a_loop_forgets_the_narrowing_of_a_local_a_match_expression_assigns() {
    let stores = [
        "let y = match 1 {\n    _ => { x = None; 1 }\n};",
        "let mut y = 0;\ny = match 1 {\n    _ => { x = None; 1 }\n};",
        "if False {\n    return match 1 {\n        _ => { x = None; 1 }\n    };\n}",
        "let y = match 1 {\n    _ => {\n        match 2 {\n            _ => { x = None; 1 }\n        }\n    }\n};",
    ];
    for store in stores {
        let body: String = store
            .lines()
            .map(|line| format!("            {line}\n"))
            .collect();
        let src = format!(
            "fn f() -> int {{\n    let mut x: int | None = 1;\n    if x is not None {{\n        while True {{\n            print(x + 1);\n{body}        }}\n    }}\n    0\n}}\n\nfn main() {{}}\n"
        );
        let rendered = rejects(&src, 1);
        assert!(
            rendered.contains("`int | None` may be `None` here"),
            "{store}:\n{rendered}"
        );
    }
}

#[test]
fn an_arm_that_shadows_the_local_keeps_the_narrowing() {
    for arm in ["_ => { let mut x = 0; x = 1; x }", "mut x => { x = 1; x }"] {
        ok(&format!(
            "fn main() {{\n    let x: int | None = 1;\n    if x is not None {{\n        while True {{\n            print(x + 1);\n            let y = match 2 {{\n                {arm}\n            }};\n        }}\n    }}\n}}\n"
        ));
    }
}

#[test]
fn a_dropped_arm_value_is_reported_once_across_instances_and_copies() {
    let drop_last =
        "fn drop_last<T>(xs: list<T>) {\n    match 1 {\n        _ => { xs.pop() }\n    }\n}\n";
    for calls in [
        "drop_last([1]);\ndrop_last([\"a\"]);",
        "drop_last([1]);\nlet rs: list<Result<int, str>> = [Ok(1)];\ndrop_last(rs);",
    ] {
        let body: String = calls.lines().map(|line| format!("    {line}\n")).collect();
        let rendered = rejects(&format!("{drop_last}\nfn main() {{\n{body}}}\n"), 1);
        assert!(
            rendered.contains("the value of this match arm is not used"),
            "{rendered}"
        );
        assert!(
            !rendered.contains("cannot produce a value yet"),
            "{rendered}"
        );
    }
    rejects(
        "trait T {\n    fn f(self) {\n        match 1 {\n            _ => { 1 }\n        }\n    }\n}\n\nstruct A {}\n\nstruct B {}\n\nimpl T for A {}\n\nimpl T for B {}\n\nfn main() {\n    A().f();\n    B().f();\n}\n",
        1,
    );
}

#[test]
fn a_non_exhaustive_match_value_reports_only_what_is_missing() {
    let rendered = rejects(
        "union C {\n    R\n    G\n}\n\nfn f(c: C) -> int {\n    let n = match c {\n        C.R => { 1 }\n    };\n    n + 1\n}\n\nfn main() {}\n",
        1,
    );
    assert!(rendered.contains("non-exhaustive"), "{rendered}");
}
