//! Local bindings (RFC-0003): `let` / `let mut`, block scopes and shadowing,
//! which assignments a binding allows, deferred initialization, and how a
//! shadowing local interacts with `T | None` narrowing in loops.

use typhoon_diag::{Diagnostics, SourceMap, render_all};
use typhoon_sema::{check_module, dump_program};

/// Type-checks `src`, returning the dumped IR on success and the rendered
/// diagnostics on failure.
fn check(src: &str) -> Result<String, String> {
    let mut sources = SourceMap::new();
    let file = sources.add("main.ty", src);
    let mut diags = Diagnostics::new();
    let module = typhoon_parser::parse_module(file, src, &mut diags);
    assert!(
        !diags.has_errors(),
        "the test program must parse:\n{}",
        render_all(&diags, &sources, false)
    );
    match check_module(&module, file, &mut diags) {
        Some(program) => Ok(dump_program(&program)),
        None => Err(render_all(&diags, &sources, false)),
    }
}

#[track_caller]
fn ok(src: &str) -> String {
    check(src).unwrap_or_else(|err| panic!("expected the program to check:\n{err}"))
}

/// Asserts that `src` is rejected with exactly `count` errors, mentioning
/// every `wanted` substring.
#[track_caller]
fn rejects(src: &str, count: usize, wanted: &[&str]) -> String {
    let rendered = check(src).expect_err("expected the program to be rejected");
    let errors = rendered.matches("error:").count();
    assert_eq!(errors, count, "expected {count} error(s):\n{rendered}");
    for want in wanted {
        assert!(
            rendered.contains(want),
            "diagnostics do not mention {want:?}:\n{rendered}"
        );
    }
    rendered
}

/// Wraps `body` in a `main` function, indenting it.
fn in_main(body: &str) -> String {
    let mut src = String::from("fn main() {\n");
    for line in body.lines() {
        src.push_str("    ");
        src.push_str(line);
        src.push('\n');
    }
    src.push_str("}\n");
    src
}

#[track_caller]
fn ok_main(body: &str) -> String {
    ok(&in_main(body))
}

#[track_caller]
fn rejects_main(body: &str, count: usize, wanted: &[&str]) -> String {
    rejects(&in_main(body), count, wanted)
}

// ---------------------------------------------------------------------------
// Declarations and scopes
// ---------------------------------------------------------------------------

#[test]
fn a_let_declares_a_typed_local() {
    let dump = ok_main("let a = 1;\nlet b: float = 2.0;\nlet mut c = \"s\";\nc = c + \"t\";");
    assert!(dump.contains("local a: int"), "{dump}");
    assert!(dump.contains("local b: float"), "{dump}");
    assert!(dump.contains("local c: str"), "{dump}");
}

#[test]
fn the_initializer_reads_the_binding_it_shadows() {
    // `let x = x + 1` reads the outer `x`, then binds a fresh local.
    let dump = ok_main("let x = 1;\nlet x = x + 1;\nprint(x);");
    assert!(dump.contains("x-1 = (x:int + 1:int):int"), "{dump}");
    assert!(dump.contains("print(x-1:int)"), "{dump}");
}

#[test]
fn shadowing_may_change_the_type_and_the_mutability() {
    let dump = ok_main(
        "let raw = \"  42  \";\nlet raw = len(raw.strip());\nlet mut raw = raw;\nraw = raw + 1;\nprint(raw);",
    );
    assert!(dump.contains("local raw: str"), "{dump}");
    assert!(dump.contains("local raw-1: int"), "{dump}");
    assert!(dump.contains("local raw-2: int"), "{dump}");
}

#[test]
fn a_let_may_shadow_a_parameter_and_a_constant() {
    ok(
        "const LIMIT: int = 10;\n\nfn f(n: int) -> int {\n    let n = n * 2;\n    let mut LIMIT = n;\n    LIMIT = LIMIT + 1;\n    return LIMIT;\n}\n\nfn main() {\n    print(f(1), LIMIT);\n}\n",
    );
}

#[test]
fn an_inner_block_restores_the_outer_binding() {
    let dump = ok_main(
        "let x = \"outer\";\nif len(x) > 0 {\n    let x = 42;\n    print(x);\n}\nprint(x);",
    );
    assert!(dump.contains("print(x-1:int)"), "{dump}");
    assert!(dump.contains("print(x:str)"), "{dump}");
}

#[test]
fn sibling_blocks_reuse_a_name_with_different_types() {
    ok_main(
        "let c = True;\nif c {\n    let tmp = 1;\n    print(tmp);\n} else {\n    let tmp = \"one\";\n    print(tmp);\n}\nfor tmp in [1.5] {\n    print(tmp);\n}\nwhile c {\n    let tmp = [1];\n    print(tmp);\n    break;\n}",
    );
}

#[test]
fn a_comprehension_variable_is_local_to_the_comprehension() {
    let dump =
        ok_main("let i = 100;\nlet squares = [i * i for i in range(3)];\nprint(i, squares);");
    assert!(dump.contains("print(i:int"), "{dump}");
}

#[test]
fn a_block_local_is_not_visible_after_the_block() {
    rejects_main(
        "let c = True;\nwhile c {\n    let seen = 1;\n    break;\n}\nprint(seen);",
        1,
        &["cannot find value `seen` in this scope"],
    );
    rejects_main(
        "let c = True;\nif c {\n    let a = 1;\n} else {\n    let a = 2;\n}\nprint(a);",
        1,
        &["cannot find value `a` in this scope"],
    );
}

#[test]
fn an_undeclared_assignment_is_one_error() {
    rejects_main(
        "count = 1;\ncount = count + 1;\nprint(count);",
        1,
        &[
            "cannot assign to undeclared variable `count`",
            "declare it with `let count = ...` or `let mut count = ...`",
        ],
    );
    // The same for a target of a tuple assignment.
    rejects_main(
        "let mut a = 1;\na, b = 2, 3;\nprint(a, b);",
        1,
        &["cannot assign to undeclared variable `b`"],
    );
}

#[test]
fn a_constant_is_still_not_assignable() {
    rejects(
        "const LIMIT: int = 1;\n\nfn main() {\n    LIMIT = 2;\n}\n",
        1,
        &["cannot assign to the constant `LIMIT`"],
    );
}

// ---------------------------------------------------------------------------
// Mutability (RFC-0003 §4.3)
// ---------------------------------------------------------------------------

#[test]
fn a_let_binding_is_assigned_once() {
    let rendered = rejects_main(
        "let x = 1;\nx = 2;",
        1,
        &[
            "cannot assign twice to immutable variable `x`",
            "consider making this binding mutable: `let mut x`",
        ],
    );
    assert!(rendered.contains("`x` is declared here"), "{rendered}");
    ok_main("let mut x = 1;\nx = 2;\nx = x + 1;\nprint(x);");
}

#[test]
fn a_parameter_is_immutable_unless_mut() {
    rejects(
        "fn f(n: int) -> int {\n    n = n + 1;\n    return n;\n}\n\nfn main() {\n    print(f(1));\n}\n",
        1,
        &[
            "cannot assign to immutable parameter `n`",
            "consider making this parameter mutable: `mut n: int`",
        ],
    );
    ok(
        "fn f(mut n: int) -> int {\n    n = n + 1;\n    return n;\n}\n\nfn main() {\n    print(f(1));\n}\n",
    );
}

#[test]
fn mut_is_not_part_of_the_signature() {
    // A trait method implemented with a `mut` parameter still conforms.
    ok(
        "trait Grow {\n    fn grow(self, k: int) -> int;\n}\n\nstruct S {\n    n: int\n}\n\nimpl Grow for S {\n    fn grow(self, mut k: int) -> int {\n        k = k + self.n;\n        return k;\n    }\n}\n\nfn main() {\n    print(S(n=1).grow(2));\n}\n",
    );
}

#[test]
fn a_loop_variable_is_immutable_unless_for_mut() {
    rejects_main(
        "for i in range(3) {\n    i = i + 1;\n}",
        1,
        &[
            "cannot assign to immutable loop variable `i`",
            "consider making this binding mutable: `for mut i in ...`",
        ],
    );
    ok_main("for mut i in range(3) {\n    i = i + 1;\n    print(i);\n}");
    ok_main("for mut c in \"ab\" {\n    c = c + c;\n    print(c);\n}");
}

#[test]
fn self_is_never_rebound_but_its_fields_are_assignable() {
    let point = "struct P {\n    x: int\n}\n\n";
    rejects(
        &format!(
            "{point}impl P {{\n    fn reset(self) {{\n        self = P(x=0);\n    }}\n}}\n\nfn main() {{\n    P(x=1).reset();\n}}\n"
        ),
        1,
        &["cannot assign to `self`"],
    );
    ok(&format!(
        "{point}impl P {{\n    fn reset(self) {{\n        self.x = 0;\n    }}\n}}\n\nfn main() {{\n    P(x=1).reset();\n}}\n"
    ));
}

#[test]
fn a_let_heap_reference_may_be_mutated_in_place() {
    // M1 (RFC-0003 §4.3 #1): the binding is frozen, the object is not.
    ok(
        "struct P {\n    x: int\n}\n\nfn main() {\n    let p = P(x=1);\n    p.x = 2;\n    let xs = [1];\n    xs.append(2);\n    xs[0] = 3;\n    let d: dict<str, int> = {};\n    d[\"k\"] = 1;\n    let s: set<int> = set();\n    s.add(1);\n    let pair = (P(x=1), [1]);\n    pair[0].x = 9;\n    pair[1].append(2);\n    print(p.x, xs, d, len(s), pair[0].x, pair[1]);\n}\n",
    );
}

#[test]
fn simultaneous_assignment_needs_mutable_targets() {
    rejects_main(
        "let a = 1;\nlet b = 2;\na, b = b, a;",
        2,
        &[
            "cannot assign twice to immutable variable `a`",
            "cannot assign twice to immutable variable `b`",
        ],
    );
    ok_main("let mut a = 1;\nlet mut b = 2;\na, b = b, a;\nprint(a, b);");
}

#[test]
fn an_assignment_to_a_poisoned_local_is_silent() {
    // `x` failed to check, so its binding is exempt from the mutability rule.
    rejects_main(
        "let x = missing();\nx = 2;\nprint(x);",
        1,
        &["cannot find function `missing`"],
    );
}

// ---------------------------------------------------------------------------
// Deferred initialization (RFC-0003 §4.4)
// ---------------------------------------------------------------------------

#[test]
fn a_deferred_let_is_assigned_once_on_every_path() {
    ok_main("let c = True;\nlet x: int;\nif c {\n    x = 1;\n} else {\n    x = 2;\n}\nprint(x);");
    // `else if` chains and nested `if`s.
    ok_main(
        "let n = 2;\nlet x: str;\nif n == 0 {\n    x = \"zero\";\n} else if n == 1 {\n    x = \"one\";\n} else {\n    if n > 9 {\n        x = \"big\";\n    } else {\n        x = \"small\";\n    }\n}\nprint(x);",
    );
}

#[test]
fn a_deferred_let_is_not_readable_before_its_assignment() {
    rejects_main(
        "let x: int;\nprint(x);",
        1,
        &["use of possibly-uninitialized variable `x`"],
    );
    // The value of an assignment is checked before the local counts as set.
    rejects_main(
        "let mut x: int;\nx = x + 1;",
        1,
        &["use of possibly-uninitialized variable `x`"],
    );
}

#[test]
fn a_second_assignment_after_a_partial_branch_is_rejected() {
    rejects_main(
        "let c = True;\nlet x: int;\nif c {\n    x = 1;\n}\nx = 2;\nprint(x);",
        1,
        &["cannot assign twice to immutable variable `x`"],
    );
    // Without a second write, the read after the partial branch is the error.
    rejects_main(
        "let c = True;\nlet x: int;\nif c {\n    x = 1;\n}\nprint(x);",
        1,
        &["use of possibly-uninitialized variable `x`"],
    );
}

#[test]
fn a_diverging_branch_leaves_a_deferred_let_unassigned() {
    // `return`, `break` and `continue` all end the path that assigned it.
    ok(
        "fn f(c: bool) -> int {\n    let x: int;\n    if c {\n        x = 1;\n        return x;\n    }\n    x = 2;\n    return x;\n}\n\nfn main() {\n    print(f(True));\n}\n",
    );
    ok_main(
        "for i in range(3) {\n    let x: int;\n    if i == 0 {\n        x = 1;\n        continue;\n    }\n    x = 2;\n    print(x);\n}",
    );
    ok_main(
        "for i in range(3) {\n    let x: int;\n    if i == 0 {\n        x = 1;\n        break;\n    }\n    x = 2;\n    print(x);\n}",
    );
}

#[test]
fn branches_that_all_diverge_leave_nothing_assigned() {
    // The code after an `if` whose every branch returns is unreachable; an
    // assignment there is not a second one.
    ok(
        "fn f(c: bool) -> int {\n    let x: int;\n    if c {\n        x = 1;\n        return x;\n    } else {\n        x = 2;\n        return x;\n    }\n    x = 3;\n    return x;\n}\n\nfn main() {\n    print(f(True));\n}\n",
    );
}

#[test]
fn an_outer_immutable_let_is_not_initialized_inside_a_loop() {
    let rendered = rejects_main(
        "let x: int;\nfor i in range(3) {\n    x = i;\n}",
        1,
        &[
            "cannot initialize outer immutable variable `x` inside a loop",
            "declare `let mut x` before the loop or initialize `x` outside the loop",
        ],
    );
    assert!(rendered.contains("declared outside the loop"), "{rendered}");
    rejects_main(
        "let x: int;\nlet c = True;\nwhile c {\n    x = 1;\n    break;\n}",
        1,
        &["cannot initialize outer immutable variable `x` inside a loop"],
    );
    // Declared inside the loop, it is initialized once per iteration.
    ok_main("for i in range(3) {\n    let x: int;\n    x = i;\n    print(x);\n}");
    // A `let mut` may be assigned in the loop, but is not definite after it.
    rejects_main(
        "let mut x: int;\nfor i in range(3) {\n    x = i;\n}\nprint(x);",
        1,
        &["use of possibly-uninitialized variable `x`"],
    );
}

#[test]
fn a_deferred_let_mut_may_be_assigned_again() {
    ok_main("let mut x: int;\nx = 1;\nx = x + 1;\nprint(x);");
}

#[test]
fn a_none_typed_declaration_is_rejected() {
    rejects_main(
        "let x: None = None;",
        1,
        &["cannot declare `x` with type `None`"],
    );
    rejects_main(
        "let x = print(1);",
        1,
        &["cannot declare `x` with type `None`"],
    );
}

// ---------------------------------------------------------------------------
// Tuple patterns
// ---------------------------------------------------------------------------

#[test]
fn a_tuple_pattern_unpacks_once_into_fresh_locals() {
    let dump = ok(
        "fn pair() -> tuple<int, str> {\n    return 1, \"a\";\n}\n\nfn main() {\n    let (n, mut s) = pair();\n    s = s + \"b\";\n    print(n, s);\n}\n",
    );
    assert!(dump.contains("local n: int"), "{dump}");
    assert!(dump.contains("local s: str"), "{dump}");
    assert_eq!(dump.matches("= pair()").count(), 1, "{dump}");
}

#[test]
fn a_tuple_pattern_annotation_types_the_value() {
    let dump = ok_main("let (xs, n): tuple<list<int>, int> = ([], 0);\nxs.append(n);\nprint(xs);");
    assert!(dump.contains("local xs: list<int>"), "{dump}");
}

#[test]
fn a_tuple_pattern_reads_the_names_it_shadows() {
    let dump = ok_main("let a = 1;\nlet b = 2;\nlet (a, b) = (b, a);\nprint(a, b);");
    assert!(dump.contains("local a-3: int"), "{dump}");
}

#[test]
fn a_tuple_pattern_must_match_the_value() {
    rejects_main("let (a, b) = 1;", 1, &["cannot unpack an `int`"]);
    rejects_main(
        "let (a, b) = (1, 2, 3);",
        1,
        &["expected 2 values to unpack, found 3"],
    );
    rejects_main(
        "let (a, b): tuple<int, int, int> = (1, 2, 3);",
        1,
        &["a tuple pattern of 2 names needs a `tuple` of 2 members"],
    );
    rejects_main("let (a, b): int = 1;", 1, &["needs a `tuple` of 2 members"]);
    rejects_main(
        "let (x, x) = (1, 2);\nprint(x);",
        1,
        &["the name `x` is bound more than once in this pattern"],
    );
    // The names are bound anyway, so using them adds nothing.
    rejects_main("let (a, b) = 1;\nprint(a, b);", 1, &["cannot unpack"]);
}

#[test]
fn a_one_tuple_pattern() {
    let dump = ok_main("let (only,) = (99,);\nprint(only);");
    assert!(dump.contains("local only: int"), "{dump}");
}

// ---------------------------------------------------------------------------
// Narrowing and shadowing in loops (RFC-0003 §4.5 #2)
// ---------------------------------------------------------------------------

const NODE: &str = "struct Node {\n    value: int\n}\n\n";

#[test]
fn a_shadowing_local_in_a_loop_keeps_the_outer_narrowing() {
    // Assigning the inner `x` must not forget that the outer one is a `Node`.
    ok(&format!(
        "{NODE}fn f(n: Node | None) -> int {{\n    let x = n;\n    if x is None {{\n        return 0;\n    }}\n    let mut total = 0;\n    for i in range(2) {{\n        let mut x = i;\n        x = x + 1;\n        total = total + x;\n    }}\n    let mut k = 0;\n    while k < 2 {{\n        let mut x = k;\n        x = x * 2;\n        k = k + 1;\n    }}\n    return total + x.value;\n}}\n\nfn main() {{\n    print(f(Node(value=1)));\n}}\n"
    ));
}

#[test]
fn a_for_variable_does_not_forget_an_outer_narrowing() {
    // DESIGN §3.8 as superseded by RFC-0003 §4.8: a `for` that reuses the
    // name binds a fresh local, the outer one stays narrowed.
    ok(&format!(
        "{NODE}fn f(n: Node | None, xs: list<int>) -> int {{\n    let x = n;\n    if x is None {{\n        return 0;\n    }}\n    for x in xs {{\n        print(x);\n    }}\n    return x.value;\n}}\n\nfn main() {{\n    print(f(Node(value=1), [2]));\n}}\n"
    ));
}

#[test]
fn reassigning_the_outer_local_in_a_loop_still_forgets_the_narrowing() {
    rejects(
        &format!(
            "{NODE}fn f(n: Node | None) -> int {{\n    let mut x = n;\n    if x is None {{\n        return 0;\n    }}\n    for i in range(2) {{\n        if i == 1 {{\n            let y = 1;\n            print(y);\n        }}\n        x = None;\n    }}\n    return x.value;\n}}\n\nfn main() {{\n    print(f(Node(value=1)));\n}}\n"
        ),
        1,
        &["`Node | None` may be `None` here"],
    );
    // An inner `let x` in a nested block does not hide a later assignment of
    // the outer `x` in the enclosing body.
    rejects(
        &format!(
            "{NODE}fn f(n: Node | None) -> int {{\n    let mut x = n;\n    if x is None {{\n        return 0;\n    }}\n    let mut k = 0;\n    while k < 2 {{\n        if k == 0 {{\n            let x = 5;\n            print(x);\n        }}\n        x = None;\n        k = k + 1;\n    }}\n    return x.value;\n}}\n\nfn main() {{\n    print(f(Node(value=1)));\n}}\n"
        ),
        1,
        &["`Node | None` may be `None` here"],
    );
}

#[test]
fn shadowing_locks_a_narrowed_optional() {
    // `let mut hit = hit` binds an `int`: assigning it in a loop never brings
    // the `None` back.
    let dump = ok(
        "fn find(n: int) -> int | None {\n    if n > 0 {\n        return n;\n    }\n    return None;\n}\n\nfn main() {\n    let hit = find(3);\n    if hit is None {\n        return;\n    }\n    let mut hit = hit;\n    while hit < 5 {\n        hit = hit + 1;\n    }\n    print(hit);\n}\n",
    );
    assert!(dump.contains("local hit: int | None"), "{dump}");
    assert!(dump.contains("local hit-1: int"), "{dump}");
}
