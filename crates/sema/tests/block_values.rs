//! Block values and `if` expressions (RFC-0015 §4.5, §4.6, §4.11): what
//! they lower to, compared with the statements a programmer would write by
//! hand, and the diagnostics whose absence `tests/fail` cannot check.

#[path = "common/check.rs"]
mod common;

use common::check;
use typhoon_sema::dump_program;

/// Type-checks `src`, which must succeed, and dumps its HIR.
#[track_caller]
fn ok(src: &str) -> String {
    match check(src) {
        Ok(program) => dump_program(&program),
        Err(err) => panic!("expected the program to check:\n{err}"),
    }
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
fn a_tail_lowers_like_return() {
    same_hir(
        "fn f(a: int, b: int) -> int {\n    a + b\n}\n",
        "fn f(a: int, b: int) -> int {\n    return a + b;\n}\n",
    );
    same_hir(
        "fn f(x: int) -> int | None {\n    x\n}\n",
        "fn f(x: int) -> int | None {\n    return x;\n}\n",
    );
}

#[test]
fn a_none_typed_tail_lowers_like_a_statement() {
    same_hir(
        "fn f() {\n    print(1)\n}\n",
        "fn f() {\n    print(1);\n}\n",
    );
    same_hir("fn f() {\n    None\n}\n", "fn f() {}\n");
}

#[test]
fn a_final_if_and_a_parenthesized_if_tail_lower_once_to_one_return_per_branch() {
    let by_hand = "fn f(c: bool) -> int {\n    if c {\n        return 1;\n    } else {\n        return 2;\n    }\n}\n";
    same_hir(
        "fn f(c: bool) -> int {\n    if c { 1 } else { 2 }\n}\n",
        by_hand,
    );
    same_hir(
        "fn f(c: bool) -> int {\n    (if c { 1 } else { 2 })\n}\n",
        by_hand,
    );
    same_hir(
        "fn f(c: bool) -> int {\n    return if c { 1 } else { 2 };\n}\n",
        by_hand,
    );
    let dump = ok(&format!("{by_hand}\nfn main() {{}}\n"));
    assert_eq!(dump.matches("if ").count(), 1, "{dump}");
}

#[test]
fn a_let_if_lowers_to_a_deferred_local_assigned_in_each_branch() {
    same_hir(
        "fn f(c: bool) -> int {\n    let x = if c { 1 } else { 2 };\n    return x;\n}\n",
        "fn f(c: bool) -> int {\n    let x: int;\n    if c {\n        x = 1;\n    } else {\n        x = 2;\n    }\n    return x;\n}\n",
    );
    same_hir(
        "fn f(c: bool) -> int | None {\n    let mut x: int | None = None;\n    x = if c { 1 } else if not c { None } else { 3 };\n    return x;\n}\n",
        "fn f(c: bool) -> int | None {\n    let mut x: int | None = None;\n    if c {\n        x = 1;\n    } else if not c {\n        x = None;\n    } else {\n        x = 3;\n    }\n    return x;\n}\n",
    );
}

#[test]
fn a_return_if_in_a_function_returning_none_returns_after_the_branches() {
    same_hir(
        "fn f(c: bool) {\n    return if c { print(1) } else { print(2); };\n}\n",
        "fn f(c: bool) {\n    if c {\n        print(1);\n    } else {\n        print(2);\n    }\n    return;\n}\n",
    );
}

#[test]
fn branches_that_all_exit_keep_their_statements() {
    let dump = ok(
        "fn f(c: bool) -> int {\n    if c { return 1; } else { panic(\"x\") }\n}\n\nfn main() {}\n",
    );
    assert!(dump.contains("return 1:int"), "{dump}");
    assert!(dump.contains("panic"), "{dump}");
    let dump = ok(
        "fn f(c: bool, d: bool) -> int {\n    let x = if c { 1 } else if d { return 2; } else { return 3; };\n    x\n}\n\nfn main() {}\n",
    );
    assert!(dump.contains("return 2:int"), "{dump}");
    assert!(dump.contains("return 3:int"), "{dump}");
}

#[test]
fn statements_after_a_return_are_checked_but_decide_nothing() {
    ok("fn f(c: bool) -> int {\n    return 1;\n    if c {}\n}\n\nfn main() {}\n");
    let rendered = rejects(
        "fn f() -> int {\n    return 1;\n    let s: str = 2;\n    s\n}\n\nfn main() {}\n",
        2,
    );
    assert!(rendered.contains("mismatched types"), "{rendered}");
}

#[test]
fn the_remove_semicolon_label_is_only_given_for_a_value_that_could_be_returned() {
    let label = "remove this `;` to return the value";
    let rendered = rejects(
        "fn log() {}\n\nfn f() -> int | None {\n    log();\n}\n\nfn main() {}\n",
        1,
    );
    assert!(rendered.contains("missing return"), "{rendered}");
    assert!(!rendered.contains(label), "{rendered}");
    let rendered = rejects("fn f() -> int {\n    \"one\";\n}\n\nfn main() {}\n", 2);
    assert!(!rendered.contains(label), "{rendered}");
    assert!(rendered.contains("value is not used"), "{rendered}");
    let rendered = rejects(
        "fn f(xs: list<int>) -> int | None {\n    xs.pop();\n}\n\nfn main() {}\n",
        1,
    );
    assert!(rendered.contains(label), "{rendered}");
}

#[test]
fn the_remove_semicolon_label_replaces_the_statements_own_diagnostic() {
    let rendered = rejects("fn f() -> int {\n    1;\n}\n\nfn main() {}\n", 1);
    assert!(!rendered.contains("value is not used"), "{rendered}");
    let rendered = rejects(
        "fn f(c: bool) -> Result<int, str> {\n    if c { int.parse(\"1\"); } else { Ok(2) }\n}\n\nfn main() {}\n",
        1,
    );
    assert!(rendered.contains("help: remove this `;`"), "{rendered}");
    assert!(!rendered.contains("unused `Result` value"), "{rendered}");
}

#[test]
fn a_template_reports_a_removed_result_once_at_its_definition() {
    let src = "fn last<T>(xs: list<Result<T, str>>) -> Result<T, str> {\n    xs.pop();\n}\n\nfn main() {\n    let a: list<Result<int, str>> = [Ok(1)];\n    let b: list<Result<str, str>> = [Ok(\"b\")];\n    let _ = last(a);\n    let _ = last(b);\n}\n";
    let rendered = rejects(src, 1);
    assert!(
        rendered.contains("help: remove this `;` to return the value"),
        "{rendered}"
    );
    assert!(!rendered.contains("unused `Result` value"), "{rendered}");
}

#[test]
fn instances_of_a_template_without_a_tail_report_missing_return() {
    let unused = "fn unused<T>(xs: list<T>) -> T {\n    xs.pop();\n}\n";
    ok(&format!("{unused}\nfn main() {{}}\n"));
    let rendered = rejects(
        &format!("{unused}\nfn main() {{\n    let _ = unused([1]);\n}}\n"),
        1,
    );
    assert!(
        rendered.contains("missing return in function `unused<int>`"),
        "{rendered}"
    );
    assert!(
        rendered.contains("remove this `;` to return the value"),
        "{rendered}"
    );
}

#[test]
fn a_loop_forgets_the_narrowing_of_a_local_an_if_expression_assigns() {
    let stores = [
        "let y = if True { x = None; 1 } else { 2 };",
        "let mut y = 0;\ny = if True { x = None; 1 } else { 2 };",
        "if False {\n    return if True { x = None; 1 } else { 2 };\n}",
        "let y = if True { if True { x = None; 1 } else { 2 } } else { 3 };",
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
fn a_shadowing_let_in_a_branch_keeps_the_narrowing() {
    ok(
        "fn main() {\n    let x: int | None = 1;\n    if x is not None {\n        while True {\n            print(x + 1);\n            let y = if True { let mut x = 0; x = 1; x } else { 2 };\n        }\n    }\n}\n",
    );
}

#[test]
fn an_if_whose_branches_all_exit_still_cannot_rebind_an_immutable_local() {
    let exits = "if c { return 1; } else { return 2; }";
    for (src, message) in [
        (
            format!("fn f(c: bool) -> int {{\n    let x = 1;\n    x = {exits};\n    0\n}}\n"),
            "cannot assign twice to immutable variable `x`",
        ),
        (
            format!("fn f(x: int, c: bool) -> int {{\n    x = {exits};\n    0\n}}\n"),
            "cannot assign to immutable parameter `x`",
        ),
        (
            format!("struct P {{\n    x: int\n}}\n\nimpl P {{\n    fn f(self, c: bool) -> int {{\n        self = {exits};\n        0\n    }}\n}}\n"),
            "cannot assign to `self`",
        ),
        (
            "fn f(xs: list<int>, c: bool) {\n    for x in xs {\n        x = if c { break; } else { continue; };\n    }\n}\n".to_string(),
            "cannot assign to immutable loop variable `x`",
        ),
        (
            format!("fn f(v: int, c: bool) -> int {{\n    match v {{\n        n => {{\n            n = {exits};\n        }}\n    }}\n    0\n}}\n"),
            "cannot assign twice to immutable variable `n`",
        ),
    ] {
        let rendered = rejects(&format!("{src}\nfn main() {{}}\n"), 1);
        assert!(rendered.contains(message), "{src}:\n{rendered}");
    }
}

#[test]
fn a_deferred_local_is_judged_by_what_the_branches_assign() {
    ok(
        "fn f(c: bool) -> int {\n    let x: int;\n    x = if c { return 1; } else { return 2; };\n    x\n}\n\nfn main() {}\n",
    );
    let rendered = rejects(
        "fn f(c: bool) -> int {\n    let x: int;\n    x = if c { x = 1; 2 } else { 3 };\n    x\n}\n\nfn main() {}\n",
        1,
    );
    assert!(
        rendered.contains("cannot assign twice to immutable variable `x`"),
        "{rendered}"
    );
}

#[test]
fn a_dropped_tail_is_reported_once_across_instances_and_copies() {
    let drop_last = "fn drop_last<T>(xs: list<T>) {\n    xs.pop()\n}\n";
    for calls in [
        "drop_last([1]);\ndrop_last([\"a\"]);",
        "drop_last([1]);\nlet rs: list<Result<int, str>> = [Ok(1)];\ndrop_last(rs);",
    ] {
        let body: String = calls.lines().map(|line| format!("    {line}\n")).collect();
        rejects(&format!("{drop_last}\nfn main() {{\n{body}}}\n"), 1);
    }
    let rendered = rejects(
        "trait T {\n    fn f(self) {\n        1\n    }\n}\n\nstruct A {}\n\nstruct B {}\n\nimpl T for A {}\n\nimpl T for B {}\n\nfn main() {\n    A().f();\n    B().f();\n}\n",
        1,
    );
    assert!(
        rendered.contains("cannot return a value from function"),
        "{rendered}"
    );
}

#[test]
fn a_tuple_let_whose_branches_all_exit_unpacks_nothing() {
    same_hir(
        "fn f(c: bool) -> int {\n    let (a, b): tuple<int, int> = if c { return 1; } else { return 2; };\n    0\n}\n",
        "fn f(c: bool) -> int {\n    let a: int;\n    let b: int;\n    if c {\n        return 1;\n    } else {\n        return 2;\n    }\n    0\n}\n",
    );
}
