//! Type-checker tests: what the checker accepts, what it rejects, and the
//! exact wording of the diagnostics it produces.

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

/// Type-checks `src`, which must succeed.
fn ok(src: &str) -> String {
    check(src).unwrap_or_else(|err| panic!("expected the program to check:\n{err}"))
}

/// Type-checks `src`, which must fail, and returns the rendered diagnostics.
fn err(src: &str) -> String {
    check(src).expect_err("expected the program to be rejected")
}

/// Asserts that the diagnostics of `src` contain every `wanted` substring.
#[track_caller]
fn rejects(src: &str, wanted: &[&str]) -> String {
    let rendered = err(src);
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
fn rejects_main(body: &str, wanted: &[&str]) -> String {
    rejects(&in_main(body), wanted)
}

// ---------------------------------------------------------------------------
// Types of expressions
// ---------------------------------------------------------------------------

#[test]
fn literals_have_the_expected_types() {
    let dump = ok_main("let a = 1;\nlet b = 1.5;\nlet c = True;\nlet d = \"s\";");
    assert!(dump.contains("local a: int"), "{dump}");
    assert!(dump.contains("local b: float"), "{dump}");
    assert!(dump.contains("local c: bool"), "{dump}");
    assert!(dump.contains("local d: str"), "{dump}");
}

#[test]
fn int_arithmetic_stays_int_but_division_is_float() {
    let dump =
        ok_main("let a = 7 + 1;\nlet b = 7 // 2;\nlet c = 7 % 2;\nlet d = 7 / 2;\nlet e = 2 ** 3;");
    assert!(dump.contains("local a: int"), "{dump}");
    assert!(dump.contains("local b: int"), "{dump}");
    assert!(dump.contains("local c: int"), "{dump}");
    // DESIGN 3.6: `/` on two ints is a float.
    assert!(dump.contains("local d: float"), "{dump}");
    assert!(dump.contains("local e: int"), "{dump}");
}

#[test]
fn comparisons_and_boolean_operators_yield_bool() {
    let dump =
        ok_main("let a = 1 < 2;\nlet b = a and True;\nlet c = not a;\nlet d = \"x\" == \"y\";");
    for name in ["a", "b", "c", "d"] {
        assert!(dump.contains(&format!("local {name}: bool")), "{dump}");
    }
}

#[test]
fn strings_concatenate_and_f_strings_are_str() {
    let dump = ok_main("let a = \"x\" + \"y\";\nlet b = f\"{a}!\";");
    assert!(dump.contains("local a: str"), "{dump}");
    assert!(dump.contains("local b: str"), "{dump}");
}

#[test]
fn conversions_have_the_documented_shape() {
    let dump = ok_main(
        "let a = float(1);\nlet b = int(1.5);\nlet c = float(1.5);\nlet d = abs(-1);\nlet e = min(1.0, 2.0);",
    );
    assert!(dump.contains("a = float(1:int):float"), "{dump}");
    assert!(dump.contains("b = int(1.5:float):int"), "{dump}");
    // `float(x)` on a float lowers to `FloatFence` (DESIGN §4.3).
    assert!(dump.contains("c = fence(1.5:float):float"), "{dump}");
    assert!(dump.contains("d = abs("), "{dump}");
    assert!(dump.contains("e = min("), "{dump}");
}

#[test]
fn powers_of_two_and_a_half_are_lowered_to_multiply_and_sqrt() {
    let dump = ok_main(
        "let x = 3.0;\nlet a = x ** 0.5;\nlet b = x ** 2.0;\nlet c = 3 ** 2;\nlet d = x ** 3.0;",
    );
    assert!(dump.contains("a = sqrt(x:float):float"), "{dump}");
    assert!(dump.contains("b = square(x:float):float"), "{dump}");
    assert!(dump.contains("c = square(3:int):int"), "{dump}");
    assert!(dump.contains("d = (x:float ** 3.0:float):float"), "{dump}");
}

#[test]
fn constants_are_folded_into_literals_at_every_use() {
    let dump = ok(
        "const LIMIT: int = 2 * 5;\nconst SCALE: float = 1.5;\n\nfn main() {\n    let n = LIMIT + 1;\n    let f = SCALE;\n}\n",
    );
    assert!(dump.contains("n = (10:int + 1:int):int"), "{dump}");
    assert!(dump.contains("f = 1.5:float"), "{dump}");
}

#[test]
fn a_constant_expression_may_use_earlier_constants_and_operators() {
    let dump = ok(
        "const A: int = 1 << 4;\nconst B: int = A - 6;\nconst C: float = 1.0 / 4.0;\nconst D: bool = A > B;\nconst E: str = \"a\" + \"b\";\n\nfn main() {\n    print(A, B, C, D, E);\n}\n",
    );
    assert!(
        dump.contains("print(16:int, 10:int, 0.25:float, True:bool, \"ab\":str)"),
        "{dump}"
    );
}

#[test]
fn main_is_mangled_and_returns_unit() {
    let src = "fn main() {}\n";
    let mut sources = SourceMap::new();
    let file = sources.add("main.ty", src);
    let mut diags = Diagnostics::new();
    let module = typhoon_parser::parse_module(file, src, &mut diags);
    let program = check_module(&module, file, &mut diags).unwrap();
    let main = program.function(program.main);
    assert_eq!(main.name, "main");
    assert_eq!(main.symbol, "ty_user_main");
    assert_eq!(main.ret, typhoon_sema::types::TypeId::UNIT);
    assert!(main.params.is_empty());
}

// ---------------------------------------------------------------------------
// Lowering
// ---------------------------------------------------------------------------

#[test]
fn elif_chains_become_nested_ifs() {
    let dump = ok_main(
        "let n = 1;\nif n > 1 {\n    print(1);\n} else if n > 0 {\n    print(2);\n} else {\n    print(3);\n}",
    );
    insta::assert_snapshot!(dump);
}

#[test]
fn for_range_carries_start_stop_and_step() {
    let dump = ok_main(
        "for i in range(10) {\n    print(i);\n}\nfor j in range(1, 10) {\n    print(j);\n}\nfor k in range(10, 0, -2) {\n    print(k);\n}",
    );
    insta::assert_snapshot!(dump);
}

#[test]
fn defaults_are_substituted_and_keywords_reordered() {
    let dump = ok(
        "fn scale(x: float, factor: float = 2.0) -> float {\n    return x * factor;\n}\n\nfn main() {\n    print(scale(1.0));\n    print(scale(factor=3.0, x=1.0));\n}\n",
    );
    insta::assert_snapshot!(dump);
}

#[test]
fn a_unit_function_call_is_a_statement() {
    let dump = ok("fn log(n: int) {\n    print(n);\n}\n\nfn main() {\n    log(1);\n}\n");
    assert!(dump.contains("log(1:int):None"), "{dump}");
}

// ---------------------------------------------------------------------------
// Definite assignment (DESIGN 3.4, RFC-0003 §4.4)
// ---------------------------------------------------------------------------

#[test]
fn assignment_in_both_branches_is_definite() {
    ok_main("let n = 1;\nlet v: int;\nif n > 0 {\n    v = 1;\n} else {\n    v = 2;\n}\nprint(v);");
}

#[test]
fn assignment_in_one_branch_is_not_definite() {
    rejects_main(
        "let n = 1;\nlet v: int;\nif n > 0 {\n    v = 1;\n}\nprint(v);",
        [
            "use of possibly-uninitialized variable `v`",
            "may be uninitialized here",
        ]
        .as_slice(),
    );
}

#[test]
fn a_diverging_branch_does_not_have_to_assign() {
    // The `return` path never reaches the read, so `v` is definite after the
    // `if` even though the `then` branch never assigns it.
    ok(
        "fn f(n: int) -> int {\n    let v: int;\n    if n > 0 {\n        return 0;\n    } else {\n        v = 1;\n    }\n    return v;\n}\n\nfn main() {\n    print(f(1));\n}\n",
    );
}

#[test]
fn a_loop_body_may_not_run() {
    rejects_main(
        "let mut last: int;\nfor i in range(3) {\n    last = i;\n}\nprint(last);",
        ["use of possibly-uninitialized variable `last`"].as_slice(),
    );
    rejects_main(
        "let n = 0;\nlet mut seen: int;\nwhile n > 0 {\n    seen = n;\n}\nprint(seen);",
        ["use of possibly-uninitialized variable `seen`"].as_slice(),
    );
}

#[test]
fn a_variable_assigned_before_the_loop_stays_definite() {
    ok_main("let mut last = -1;\nfor i in range(3) {\n    last = i;\n}\nprint(last);");
    // The loop variable is a fresh local: the outer `i` keeps its value.
    let dump = ok_main("let i = -1;\nfor i in range(3) {\n    print(i);\n}\nprint(i);");
    assert!(dump.contains("local i-1: int"), "{dump}");
}

#[test]
fn the_loop_variable_is_scoped_to_the_body() {
    rejects_main(
        "for i in range(3) {\n    print(i);\n}\nprint(i);",
        ["cannot find value `i` in this scope"].as_slice(),
    );
}

#[test]
fn a_variable_declared_in_a_branch_is_gone_afterwards() {
    // Block scope (RFC-0003 §4.2): the `let` inside the `if` ends with it.
    rejects_main(
        "let n = 1;\nif n > 0 {\n    let v = 1;\n    print(v);\n}\nprint(v);",
        ["cannot find value `v` in this scope"].as_slice(),
    );
    ok_main(
        "let n = 1;\nif n > 0 {\n    let v = 1;\n    print(v);\n} else {}\nlet v = 2;\nprint(v);",
    );
}

#[test]
fn the_loop_variable_has_the_element_type() {
    // The loop variable shadows the outer `i` with its own type.
    let dump = ok_main("let i = \"x\";\nfor i in range(3) {\n    print(i);\n}\nprint(i);");
    assert!(dump.contains("local i: str"), "{dump}");
    assert!(dump.contains("local i-1: int"), "{dump}");
    rejects_main(
        "let mut s = \"x\";\nfor i in range(3) {\n    s = i;\n}",
        ["mismatched types", "expected `str`, found `int`"].as_slice(),
    );
}

// ---------------------------------------------------------------------------
// Return analysis
// ---------------------------------------------------------------------------

#[test]
fn every_path_must_return() {
    rejects(
        "fn f(n: int) -> int {\n    if n > 0 {\n        return 1;\n    }\n}\n\nfn main() {\n    print(f(1));\n}\n",
        ["missing return in function `f` returning `int`"].as_slice(),
    );
    // An `if`/`else` where both arms return is enough.
    ok(
        "fn f(n: int) -> int {\n    if n > 0 {\n        return 1;\n    } else {\n        return 2;\n    }\n}\n\nfn main() {\n    print(f(1));\n}\n",
    );
    // A loop never counts as returning.
    rejects(
        "fn f(n: int) -> int {\n    while n > 0 {\n        return 1;\n    }\n}\n\nfn main() {\n    print(f(1));\n}\n",
        ["missing return"].as_slice(),
    );
}

#[test]
fn a_unit_function_needs_no_return() {
    ok(
        "fn log(n: int) {\n    if n > 0 {\n        return;\n    }\n    print(n);\n}\n\nfn main() {\n    log(1);\n}\n",
    );
}

#[test]
fn statements_after_a_return_are_dead_but_checked() {
    // Unreachable code is dropped from the IR, yet still type-checked.
    let dump =
        ok("fn f() -> int {\n    return 1;\n    return 2;\n}\n\nfn main() {\n    print(f());\n}\n");
    assert_eq!(dump.matches("return").count(), 1, "{dump}");
    rejects(
        "fn f() -> int {\n    return 1;\n    return \"x\";\n}\n\nfn main() {\n    print(f());\n}\n",
        ["mismatched types"].as_slice(),
    );
}

// ---------------------------------------------------------------------------
// Loops
// ---------------------------------------------------------------------------

#[test]
fn break_and_continue_need_a_loop() {
    rejects_main("break;", ["`break` outside of a loop"].as_slice());
    rejects_main("continue;", ["`continue` outside of a loop"].as_slice());
    ok_main("while True {\n    break;\n}");
    ok_main("for i in range(3) {\n    continue;\n}");
}

#[test]
fn range_takes_one_to_three_arguments() {
    rejects_main(
        "for i in range() {\n    print(i);\n}",
        ["`range` takes 1, 2 or 3 arguments"].as_slice(),
    );
    rejects_main(
        "for i in range(1, 2, 3, 4) {\n    print(i);\n}",
        ["`range` takes 1, 2 or 3 arguments"].as_slice(),
    );
    rejects_main(
        "for i in range(1.0) {\n    print(i);\n}",
        ["mismatched types", "expected `int`, found `float`"].as_slice(),
    );
}

// ---------------------------------------------------------------------------
// Calls
// ---------------------------------------------------------------------------

#[test]
fn arguments_are_checked_against_the_signature() {
    let program = "fn add(a: int, b: int) -> int {\n    return a + b;\n}\n\nfn main() {\n";
    rejects(
        &format!("{program}    print(add(1));\n}}\n"),
        ["missing argument `b`"].as_slice(),
    );
    rejects(
        &format!("{program}    print(add(1, 2, 3));\n}}\n"),
        ["`add` takes 2 arguments but 3 were supplied"].as_slice(),
    );
    rejects(
        &format!("{program}    print(add(1, c=2));\n}}\n"),
        ["`add` has no parameter named `c`"].as_slice(),
    );
    rejects(
        &format!("{program}    print(add(1, a=2));\n}}\n"),
        ["argument `a` specified twice"].as_slice(),
    );
    rejects(
        &format!("{program}    print(add(1, 2.0));\n}}\n"),
        ["mismatched types", "expected `int`, found `float`"].as_slice(),
    );
    ok(&format!("{program}    print(add(b=2, a=1));\n}}\n"));
}

#[test]
fn functions_are_not_values_and_values_are_not_functions() {
    rejects(
        "fn f() -> int {\n    return 1;\n}\n\nfn main() {\n    let g = f;\n}\n",
        ["`f` is a function, not a value"].as_slice(),
    );
    rejects_main(
        "let x = 1;\nprint(x(2));",
        ["cannot call a value of type `int`"].as_slice(),
    );
    rejects_main(
        "print(nope(1));",
        ["cannot find function `nope` in this scope"].as_slice(),
    );
}

#[test]
fn a_default_must_be_a_constant_of_the_parameter_type() {
    rejects(
        "fn f(a: int = 1.5) -> int {\n    return a;\n}\n\nfn main() {\n    print(f());\n}\n",
        ["mismatched types", "expected `int`, found `float`"].as_slice(),
    );
    rejects(
        "fn g() -> int {\n    return 1;\n}\n\nfn f(a: int = g()) -> int {\n    return a;\n}\n\nfn main() {\n    print(f());\n}\n",
        ["expected a constant expression"].as_slice(),
    );
    rejects(
        "fn f(a: int = 1, b: int) -> int {\n    return a + b;\n}\n\nfn main() {\n    print(f(1, 2));\n}\n",
        ["parameter `b` has no default but follows one that has"].as_slice(),
    );
}

#[test]
fn builtins_check_their_arguments() {
    rejects_main(
        "print(float(1, 2));",
        ["`float` takes 1 argument"].as_slice(),
    );
    rejects_main("print(min(1));", ["`min` takes 2 arguments"].as_slice());
    rejects_main("print(min(1, 2.0));", ["mismatched types"].as_slice());
    rejects_main(
        "print(abs(\"x\"));",
        ["`abs` cannot be applied to a value of type `str`"].as_slice(),
    );
    rejects_main(
        "print(float(x=1));",
        ["does not take keyword arguments"].as_slice(),
    );
    rejects_main(
        "let r = range(3);",
        ["`range` can only be used as the iterable of a `for` loop"].as_slice(),
    );
}

// ---------------------------------------------------------------------------
// Names
// ---------------------------------------------------------------------------

#[test]
fn names_must_resolve() {
    rejects_main(
        "print(total);",
        ["cannot find value `total` in this scope"].as_slice(),
    );
    rejects(
        "fn main() {\n    let x: Widget = 1;\n}\n",
        ["cannot find type `Widget` in this scope"].as_slice(),
    );
}

#[test]
fn a_name_may_only_be_declared_once() {
    rejects(
        "fn f() -> int {\n    return 1;\n}\n\nfn f() -> int {\n    return 2;\n}\n\nfn main() {\n    print(f());\n}\n",
        ["the name `f` is defined multiple times"].as_slice(),
    );
    rejects(
        "const N: int = 1;\n\nfn N() -> int {\n    return 1;\n}\n\nfn main() {\n    print(N());\n}\n",
        ["the name `N` is defined multiple times"].as_slice(),
    );
    // A `let` may shadow (RFC-0003 §4.2), but a pattern binds a name once.
    rejects_main(
        "let (x, x) = (1, 2);",
        ["the name `x` is bound more than once in this pattern"].as_slice(),
    );
    rejects(
        "fn f(a: int, a: int) -> int {\n    return a;\n}\n\nfn main() {\n    print(f(1, 2));\n}\n",
        ["the parameter `a` is declared twice"].as_slice(),
    );
}

#[test]
fn a_constant_is_not_a_variable() {
    rejects(
        "const LIMIT: int = 1;\n\nfn main() {\n    LIMIT = 2;\n}\n",
        ["cannot assign to the constant `LIMIT`"].as_slice(),
    );
}

#[test]
fn the_entry_point_is_checked() {
    rejects(
        "fn helper() -> int {\n    return 1;\n}\n",
        ["this program has no `main` function"].as_slice(),
    );
    rejects(
        "fn main(n: int) {\n    print(n);\n}\n",
        ["`main` must not take parameters"].as_slice(),
    );
    rejects(
        "fn main() -> int {\n    return 0;\n}\n",
        ["`main` must return nothing or `Result<None, E>`"].as_slice(),
    );
    rejects(
        "fn main() -> Result<int, str> {\n    return Ok(0);\n}\n",
        ["`main` must return nothing or `Result<None, E>`"].as_slice(),
    );
}

// ---------------------------------------------------------------------------
// No implicit conversions, no truthiness (DESIGN 3.6, 4.3)
// ---------------------------------------------------------------------------

#[test]
fn int_and_float_never_mix() {
    for source in [
        "let x = 1 + 1.0;",
        "let x = 1.0 - 1;",
        "let x = 1 * 1.0;",
        "let x = 1.0 / 1;",
        "let x = 1 // 1.0;",
        "let x = 1.0 % 1;",
        "let x = 1.0 ** 2;",
        "let x = 1 < 1.0;",
        "let x = min(1, 1.0);",
    ] {
        rejects_main(source, ["mismatched types"].as_slice());
    }
    // The help always points at the conversion that is missing.
    let rendered = rejects_main(
        "let x = 1.0 + 1;",
        ["expected `float`, found `int`"].as_slice(),
    );
    assert!(rendered.contains("use `float(x)`"), "{rendered}");
}

#[test]
fn a_local_keeps_the_type_of_its_first_assignment() {
    rejects_main(
        "let mut x = 1;\nx = 1.5;",
        [
            "mismatched types",
            "expected `int`, found `float`",
            "was declared with type `int` here",
        ]
        .as_slice(),
    );
    ok_main("let mut x = 1;\nx = 2;");
}

#[test]
fn conditions_must_be_bool() {
    rejects_main(
        "if 1 {}",
        ["expected `bool`, found `int`", "compare explicitly"].as_slice(),
    );
    rejects_main(
        "while 1.0 {}",
        ["expected `bool`, found `float`"].as_slice(),
    );
    rejects_main(
        "let x = 1;\nif x and True {}",
        ["expected `bool`, found `int`"].as_slice(),
    );
    rejects_main(
        "print(not 1);",
        ["`not` cannot be applied to a value of type `int`"].as_slice(),
    );
}

#[test]
fn operators_are_defined_per_type() {
    rejects_main(
        "print(\"a\" - \"b\");",
        ["`-` cannot be applied to `str` and `str`"].as_slice(),
    );
    rejects_main(
        "print([1] < [2]);",
        ["`<` cannot be applied to `list<int>` and `list<int>`"].as_slice(),
    );
    rejects_main(
        "print(1.0 & 2.0);",
        ["bitwise operators require `int` operands"].as_slice(),
    );
    rejects_main(
        "print(~1.5);",
        ["`~` cannot be applied to a value of type `float`"].as_slice(),
    );
    ok_main("print(\"a\" == \"b\", True != False);");
    // `str` gained the ordering operators in M2 (code point order).
    ok_main("print(\"a\" < \"b\", \"a\" >= \"b\");");
    // `bool` is `Ord` in M3, `False < True` (DESIGN §3.11).
    ok_main("print(True < False, False <= True);");
}

#[test]
fn unit_values_are_not_values() {
    rejects(
        "fn log(n: int) {\n    print(n);\n}\n\nfn main() {\n    let x = log(1);\n}\n",
        ["cannot declare `x` with type `None`"].as_slice(),
    );
    rejects(
        "fn log(n: int) {\n    print(n);\n}\n\nfn main() {\n    print(log(1));\n}\n",
        ["cannot print a value of type `None`"].as_slice(),
    );
    rejects_main(
        "let x = None;",
        ["cannot declare `x` with type `None`"].as_slice(),
    );
}

// ---------------------------------------------------------------------------
// f-strings (DESIGN 3.7)
// ---------------------------------------------------------------------------

#[test]
fn format_specs_are_checked_against_the_value() {
    ok_main(
        "let n = 1;\nlet f = 1.5;\nlet s = \"x\";\nlet b = True;\nprint(f\"{n} {f} {s} {b}\");",
    );
    ok_main("let n = 1;\nprint(f\"{n:d}\");");
    ok_main("let s = \"x\";\nprint(f\"{s:s}\");");
    ok_main("let f = 1.5;\nprint(f\"{f:.3f}\");");
    rejects_main(
        "let n = 1;\nprint(f\"{n:.2f}\");",
        [
            "the format spec `.2f` requires a `float`, found `int`",
            "use `float(x)`",
        ]
        .as_slice(),
    );
    rejects_main(
        "let f = 1.5;\nprint(f\"{f:d}\");",
        ["the format spec `d` requires an `int`, found `float`"].as_slice(),
    );
    rejects_main(
        "let n = 1;\nprint(f\"{n:x}\");",
        ["unsupported format spec `x`"].as_slice(),
    );
    rejects_main(
        "let f = 1.5;\nprint(f\"{f:.99f}\");",
        ["invalid format spec `.99f`"].as_slice(),
    );
}

// ---------------------------------------------------------------------------
// Constant expressions
// ---------------------------------------------------------------------------

#[test]
fn constant_initializers_are_evaluated_at_compile_time() {
    rejects(
        "const N: int = 1 // 0;\n\nfn main() {\n    print(N);\n}\n",
        ["division by zero in a constant expression"].as_slice(),
    );
    rejects(
        "const N: int = 2 ** -1;\n\nfn main() {\n    print(N);\n}\n",
        ["negative exponent in an integer power"].as_slice(),
    );
    rejects(
        "const N: int = M + 1;\nconst M: int = 1;\n\nfn main() {\n    print(N);\n}\n",
        [
            "expected a constant expression",
            "only constants declared earlier",
        ]
        .as_slice(),
    );
    rejects(
        "const N: float = 1;\n\nfn main() {\n    print(N);\n}\n",
        ["mismatched types", "expected `float`, found `int`"].as_slice(),
    );
}

// ---------------------------------------------------------------------------
// Features of later milestones
// ---------------------------------------------------------------------------

#[test]
fn later_milestones_are_named_in_the_diagnostic() {
    let cases: &[(&str, &str)] = &[
        ("let x = 1;\nlet y = x[0];", "`int` cannot be indexed"),
        ("let x = 1;\nlet y = x.field;", "`int` has no field `field`"),
        (
            "let x = 1;\nlet y = x is None;",
            "`int` can never be `None`",
        ),
        (
            "let x = 1;\nlet y = x in \"a\";",
            "`in` on a `str` tests for a substring, found `int`",
        ),
        (
            "let x: i32 = 1;",
            "the fixed-width type `i32` is not supported yet (planned for M3)",
        ),
        (
            "for c in 5 {\n    print(1);\n}",
            "cannot iterate over an `int`",
        ),
    ];
    for (body, wanted) in cases {
        rejects_main(body, [*wanted].as_slice());
    }

    rejects(
        "fn f(a: int) -> int | str {\n    return a;\n}\n\nfn main() {}\n",
        ["`int | str` is not a valid optional type"].as_slice(),
    );
    rejects(
        "fn f(self) -> int {\n    return 1;\n}\n\nfn main() {}\n",
        ["`self` is only allowed on a method of a struct"].as_slice(),
    );
}

#[test]
fn one_mistake_is_one_diagnostic() {
    // A rejected initializer poisons the variable, so reading it later adds
    // nothing (the count is of `error: ` headlines).
    let rendered = err("fn main() {\n    let x = 1 + 1.0;\n    print(x);\n    print(x + 1);\n}\n");
    assert_eq!(rendered.matches("error: ").count(), 1, "{rendered}");

    let rendered = err("const LIMIT: int = nope();\n\nfn main() {\n    print(LIMIT);\n}\n");
    assert_eq!(rendered.matches("error: ").count(), 1, "{rendered}");

    let rendered = err("fn main() {\n    let xs = [1];\n    print(xs[\"a\"]);\n}\n");
    assert_eq!(rendered.matches("error: ").count(), 1, "{rendered}");
}

// ---------------------------------------------------------------------------
// M2: `list<T>` (DESIGN 4.1, 4.4, 4.6)
// ---------------------------------------------------------------------------

#[test]
fn a_list_literal_infers_its_element_type() {
    let dump = ok_main("let xs = [1, 2, 3];\nlet ys = [\"a\"];\nlet zs = [1.5];\nlet bs = [True];");
    assert!(dump.contains("local xs: list<int>"), "{dump}");
    assert!(dump.contains("local ys: list<str>"), "{dump}");
    assert!(dump.contains("local zs: list<float>"), "{dump}");
    assert!(dump.contains("local bs: list<bool>"), "{dump}");
    assert!(
        dump.contains("xs = [1:int, 2:int, 3:int]:list<int>"),
        "{dump}"
    );
}

#[test]
fn a_list_of_lists_nests() {
    let dump = ok_main("let grid = [[1, 2], [3]];\nlet row = grid[0];\nlet n = row[1];");
    assert!(dump.contains("local grid: list<list<int>>"), "{dump}");
    assert!(dump.contains("local row: list<int>"), "{dump}");
    assert!(dump.contains("local n: int"), "{dump}");
}

#[test]
fn an_empty_list_literal_takes_its_type_from_the_annotation() {
    // DESIGN 4.4: inference is local, so an empty container needs the hint.
    let dump = ok_main(
        "let xs: list<int> = [];\nxs.append(1);\nlet grid: list<list<int>> = [];\ngrid.append(xs);\nprint(len(grid));",
    );
    assert!(dump.contains("local xs: list<int>"), "{dump}");
    assert!(dump.contains("local grid: list<list<int>>"), "{dump}");
    assert!(dump.contains("xs = []:list<int>"), "{dump}");
    rejects_main(
        "let xs = [];",
        [
            "cannot infer the element type of an empty list",
            "annotate the variable, e.g. `xs: list<int> = []`",
        ]
        .as_slice(),
    );
}

#[test]
fn the_elements_of_a_list_literal_must_agree() {
    rejects_main(
        "let xs = [1, 2.0];",
        [
            "mismatched types: expected `int`, found `float`",
            "every element of a list literal must have the same type",
        ]
        .as_slice(),
    );
    rejects_main(
        "let xs = [\"a\", 1];",
        ["expected `str`, found `int`"].as_slice(),
    );
    // The inferred element type of the first row is the expected type of the
    // rows after it, so the mismatch is reported at the offending element.
    rejects_main(
        "let xs = [[1], [\"a\"]];",
        ["expected `int`, found `str`"].as_slice(),
    );
    // An inner empty literal takes its type from the row before it.
    ok_main(
        "let xs = [[1], []];
print(xs);",
    );
}

#[test]
fn a_list_of_ints_is_not_a_list_of_floats() {
    rejects_main(
        "let xs = [1];\nlet ys: list<float> = xs;",
        ["expected `list<float>`, found `list<int>`"].as_slice(),
    );
    // The hint reaches the elements of a literal argument, so the complaint is
    // about the element, not the list.
    rejects(
        "fn total(xs: list<float>) -> float {\n    return xs[0];\n}\n\nfn main() {\n    print(total([1]));\n}\n",
        ["expected `float`, found `int`"].as_slice(),
    );
    rejects(
        "fn total(xs: list<float>) -> float {\n    return xs[0];\n}\n\nfn main() {\n    let ys = [1];\n    print(total(ys));\n}\n",
        ["expected `list<float>`, found `list<int>`"].as_slice(),
    );
}

#[test]
fn the_list_methods_have_the_documented_types() {
    let dump = ok_main(
        "let xs = [1, 2];\nxs.append(3);\nlet last = xs.pop();\nxs.insert(0, 9);\nlet n = len(xs);\nlet first = xs[0];\nxs[1] = 7;\nlet both = xs + [4];\nlet has = 3 in xs;\nlet missing = 3 not in xs;\nxs.clear();",
    );
    for (name, ty) in [
        ("last", "int"),
        ("n", "int"),
        ("first", "int"),
        ("both", "list<int>"),
        ("has", "bool"),
        ("missing", "bool"),
    ] {
        assert!(dump.contains(&format!("local {name}: {ty}")), "{dump}");
    }
    // `append`, `insert` and `clear` produce no value, so they are statements.
    assert!(dump.contains(".append(3:int):None"), "{dump}");
    assert!(dump.contains(".insert(0:int, 9:int):None"), "{dump}");
    assert!(dump.contains(".clear():None"), "{dump}");
    assert!(dump.contains("(3:int not in xs:list<int>):bool"), "{dump}");
}

#[test]
fn the_list_methods_check_their_arguments() {
    rejects_main(
        "let xs = [1];\nxs.append(\"a\");",
        ["expected `int`, found `str`"].as_slice(),
    );
    rejects_main(
        "let xs = [1];\nxs.append(1, 2);",
        ["`list<int>.append` takes 1 argument but 2 were supplied"].as_slice(),
    );
    rejects_main(
        "let xs = [1];\nxs.insert(\"a\", 1);",
        ["expected `int`, found `str`"].as_slice(),
    );
    rejects_main(
        "let xs = [1];\nprint(xs.first());",
        [
            "`list<int>` has no method `first`",
            "`list` has `append`, `pop`, `insert` and `clear`",
        ]
        .as_slice(),
    );
    rejects_main(
        "let xs = [1];\nprint(xs[\"a\"]);",
        ["a list index must be an `int`, found `str`"].as_slice(),
    );
    rejects_main(
        "let xs = [1];\nlet ys = [\"a\"];\nprint(xs + ys);",
        ["expected `list<int>`, found `list<str>`"].as_slice(),
    );
    rejects_main(
        "let xs = [1];\nprint(xs < xs);",
        ["`list<int>` values cannot be ordered"].as_slice(),
    );
    rejects_main(
        "let xs = [1];\nprint(\"a\" in xs);",
        ["expected `int`, found `str`"].as_slice(),
    );
    // A method that yields no value is not a value.
    rejects_main(
        "let xs = [1];\nlet n = xs.append(2);",
        ["cannot declare `n` with type `None`"].as_slice(),
    );
}

#[test]
fn a_container_of_none_has_no_values() {
    rejects_main(
        "let xs: list<None> = [];",
        ["`list<None>` has no values"].as_slice(),
    );
    rejects_main(
        "let t: tuple<int, None> = (1, 2);",
        ["a tuple member cannot have type `None`"].as_slice(),
    );
    rejects_main(
        "let xs: list = [];",
        ["`list` takes exactly one type argument, e.g. `list<int>`"].as_slice(),
    );
    rejects_main(
        "let t: tuple = (1,);",
        ["`tuple` takes at least one type argument, e.g. `tuple<int, str>`"].as_slice(),
    );
}

// ---------------------------------------------------------------------------
// M2: `tuple<A, B, …>` (DESIGN 4.1, 4.2)
// ---------------------------------------------------------------------------

#[test]
fn tuple_literals_and_annotations_agree() {
    let dump = ok_main(
        "let t = (1, \"a\", True);\nlet u: tuple<int, str> = (1, \"a\");\nlet nested = ((1, 2), 3);\nlet single = (1,);",
    );
    assert!(dump.contains("local t: tuple<int, str, bool>"), "{dump}");
    assert!(dump.contains("local u: tuple<int, str>"), "{dump}");
    assert!(
        dump.contains("local nested: tuple<tuple<int, int>, int>"),
        "{dump}"
    );
    // Python spells a one-member tuple `(1,)`, and so does typhoon.
    assert!(dump.contains("local single: tuple<int>"), "{dump}");
}

#[test]
fn a_tuple_index_is_a_constant_checked_at_compile_time() {
    let dump = ok_main("let t = (1, \"a\");\nlet n = t[0];\nlet s = t[1];\nlet last = t[-1];");
    assert!(dump.contains("local n: int"), "{dump}");
    assert!(dump.contains("local s: str"), "{dump}");
    assert!(dump.contains("local last: str"), "{dump}");
    // A negative index is resolved at compile time.
    assert!(dump.contains("last = t:tuple<int, str>[1]:str"), "{dump}");

    rejects_main(
        "let t = (1, \"a\");\nlet i = 0;\nprint(t[i]);",
        [
            "a tuple index must be a constant",
            "has to be known at compile time",
        ]
        .as_slice(),
    );
    rejects_main(
        "let t = (1, \"a\");\nprint(t[2]);",
        ["tuple index 2 is out of range for `tuple<int, str>`"].as_slice(),
    );
    rejects_main(
        "let t = (1, \"a\");\nprint(t[-3]);",
        ["tuple index -3 is out of range"].as_slice(),
    );
    rejects_main(
        "let t = (1, \"a\");\nt[0] = 2;",
        [
            "cannot assign through an index into `tuple<int, str>`",
            "tuples are values and cannot be mutated",
        ]
        .as_slice(),
    );
}

#[test]
fn len_of_a_tuple_is_folded_into_a_literal() {
    // A tuple's arity is part of its type, so `len(t)` costs nothing.
    let dump = ok_main("let t = (1, \"a\", True);\nlet n = len(t);");
    assert!(dump.contains("n = 3:int"), "{dump}");
}

#[test]
fn the_empty_tuple_is_rejected() {
    rejects_main(
        "let t = ();",
        [
            "the empty tuple `()` has no type",
            "a tuple needs at least one member",
        ]
        .as_slice(),
    );
    let dump = ok_main("let t = (1,);\nprint(len(t), t[0]);");
    assert!(dump.contains("local t: tuple<int>"), "{dump}");
    assert!(dump.contains("t = (1:int):tuple<int>"), "{dump}");
}

#[test]
fn a_tuple_is_a_value_that_is_passed_and_returned() {
    let dump = ok(
        "fn swap(t: tuple<int, str>) -> tuple<str, int> {\n    return (t[1], t[0]);\n}\n\nfn main() {\n    let (a, b) = swap((1, \"x\"));\n    print(a, b);\n}\n",
    );
    assert!(
        dump.contains("fn swap(t: tuple<int, str>) -> tuple<str, int>"),
        "{dump}"
    );
    assert!(dump.contains("local a: str"), "{dump}");
    assert!(dump.contains("local b: int"), "{dump}");
}

// ---------------------------------------------------------------------------
// M2: `str` (DESIGN 4.6)
// ---------------------------------------------------------------------------

#[test]
fn the_str_methods_have_the_documented_result_types() {
    let dump = ok_main(
        "let s = \"Hello World\";\nlet n = len(s);\nlet u = s.upper();\nlet l = s.lower();\nlet stripped = s.strip();\nlet parts = s.split(\" \");\nlet joined = \",\".join(parts);\nlet starts = s.startswith(\"He\");\nlet ends = s.endswith(\"ld\");\nlet at = s.find(\"o\");\nlet replaced = s.replace(\"l\", \"L\");",
    );
    for (name, ty) in [
        ("n", "int"),
        ("u", "str"),
        ("l", "str"),
        ("stripped", "str"),
        ("parts", "list<str>"),
        ("joined", "str"),
        ("starts", "bool"),
        ("ends", "bool"),
        ("at", "int"),
        ("replaced", "str"),
    ] {
        assert!(dump.contains(&format!("local {name}: {ty}")), "{dump}");
    }
    assert!(dump.contains("n = len(s:str):int"), "{dump}");
    assert!(dump.contains("s:str.split(\" \":str):list<str>"), "{dump}");
}

#[test]
fn the_str_methods_check_their_arguments() {
    rejects_main(
        "let s = \"a\";\nprint(s.upper(1));",
        ["`str.upper` takes 0 arguments but 1 was supplied"].as_slice(),
    );
    rejects_main(
        "let s = \"a\";\nprint(s.replace(\"a\"));",
        ["`str.replace` takes 2 arguments but 1 was supplied"].as_slice(),
    );
    rejects_main(
        "let s = \"a\";\nprint(s.split(1));",
        ["expected `str`, found `int`"].as_slice(),
    );
    rejects_main(
        "let s = \"a\";\nprint(s.join([1]));",
        ["expected `str`, found `int`"].as_slice(),
    );
    rejects_main(
        "let s = \"a\";\nprint(s.nope());",
        ["`str` has no method `nope`", "`str` has `upper`, `lower`"].as_slice(),
    );
}

#[test]
fn strings_are_ordered_and_searched() {
    // DESIGN 3.6: `str` compares in code point order, `in` is a substring test.
    let dump = ok_main(
        "let a = \"a\" < \"b\";\nlet b = \"a\" >= \"b\";\nlet c = \"b\" in \"abc\";\nlet d = \"z\" not in \"abc\";",
    );
    for name in ["a", "b", "c", "d"] {
        assert!(dump.contains(&format!("local {name}: bool")), "{dump}");
    }
    assert!(dump.contains("(\"b\":str in \"abc\":str):bool"), "{dump}");
}

#[test]
fn str_converts_every_scalar() {
    let dump =
        ok_main("let a = str(1);\nlet b = str(1.5);\nlet c = str(True);\nlet d = str(\"x\");");
    assert!(dump.contains("a = str(1:int):str"), "{dump}");
    assert!(dump.contains("b = str(1.5:float):str"), "{dump}");
    assert!(dump.contains("c = str(True:bool):str"), "{dump}");
    // `str(s)` on a `str` is the identity, so it leaves no node behind.
    assert!(dump.contains("d = \"x\":str"), "{dump}");
    // A container is its `repr` (DESIGN §3.11); a class inside one still
    // needs a `__repr__`.
    let dump = ok_main("let xs = [1];\nlet e = str(xs);");
    assert!(dump.contains("e = repr(xs:list<int>):str"), "{dump}");
    rejects(
        &format!("{POINT}fn main() {{\n    print(str([Point(x=1.0)]));\n}}\n"),
        ["`str` is not defined for `list<Point>`"].as_slice(),
    );
}

#[test]
fn a_str_cannot_be_indexed_by_position() {
    rejects_main(
        "let s = \"abc\";\nprint(s[0]);",
        ["`str` has no positional indexing"].as_slice(),
    );
    rejects_main(
        "let s = \"abc\";\ns[0] = \"x\";",
        [
            "cannot assign through an index into `str`",
            "`str` is immutable",
        ]
        .as_slice(),
    );
}

// ---------------------------------------------------------------------------
// M2: classes (DESIGN 3.8)
// ---------------------------------------------------------------------------

/// A class with a default, a method that calls another one, and a mutator.
const POINT: &str = "struct Point {
    x: float
    y: float = 0.0
}

impl Point {
    fn len2(self) -> float {
        return self.x * self.x + self.y * self.y;
    }

    fn norm(self) -> float {
        return self.len2() ** 0.5;
    }

    fn shift(self, dx: float) {
        self.x = self.x + dx;
    }
}

";

/// A self-referential class, for the `C | None` tests.
const NODE: &str = "struct Node {
    value: int
    next: Node | None = None
}

impl Node {
    fn get(self) -> int {
        return self.value;
    }
}

";

#[test]
fn a_class_has_a_generated_keyword_constructor() {
    let dump = ok(&format!(
        "{POINT}fn main() {{\n    let p = Point(x=3.0, y=4.0);\n    let q = Point(y=1.0, x=2.0);\n    let r = Point(x=1.0);\n    print(p.x, q.y, r.y);\n}}\n"
    ));
    assert!(dump.contains("local p: Point"), "{dump}");
    // Keyword arguments are order independent, and a default is filled in.
    assert!(
        dump.contains("q = Point(x=2.0:float, y=1.0:float):Point"),
        "{dump}"
    );
    assert!(
        dump.contains("r = Point(x=1.0:float, y=0.0:float):Point"),
        "{dump}"
    );
}

#[test]
fn a_method_may_call_another_method_on_self() {
    let dump = ok(&format!(
        "{POINT}fn main() {{\n    let p = Point(x=3.0, y=4.0);\n    print(p.norm());\n}}\n"
    ));
    assert!(
        dump.contains("fn Point.norm(self: Point) -> float"),
        "{dump}"
    );
    // `self` is the first argument of an ordinary function.
    assert!(dump.contains("Point.len2(self:Point):float"), "{dump}");
    assert!(dump.contains("Point.norm(p:Point):float"), "{dump}");
}

#[test]
fn fields_are_read_and_written() {
    let dump = ok(&format!(
        "{POINT}fn main() {{\n    let p = Point(x=1.0);\n    p.x = p.x + 1.0;\n    p.shift(2.0);\n    print(p.x);\n}}\n"
    ));
    assert!(
        dump.contains("p:Point.x = (p:Point.x:float + 1.0:float):float"),
        "{dump}"
    );
    assert!(
        dump.contains("Point.shift(p:Point, 2.0:float):None"),
        "{dump}"
    );
    rejects(
        &format!("{POINT}fn main() {{\n    let p = Point(x=1.0);\n    p.x = 1;\n}}\n"),
        ["expected `float`, found `int`"].as_slice(),
    );
}

#[test]
fn a_class_field_may_have_any_m2_type() {
    let dump = ok(
        "struct Bag {\n    tag: str\n    counts: list<int>\n    pair: tuple<int, bool>\n    flag: bool = False\n}\n\nfn main() {\n    let b = Bag(tag=\"a\", counts=[1], pair=(1, True));\n    print(b.tag, b.counts, b.pair, b.flag);\n    b.flag = True;\n    b.counts.append(2);\n}\n",
    );
    assert!(dump.contains("local b: Bag"), "{dump}");
    assert!(dump.contains("b:Bag.counts:list<int>"), "{dump}");
    assert!(dump.contains("b:Bag.pair:tuple<int, bool>"), "{dump}");
}

#[test]
fn class_instances_have_identity_but_no_equality() {
    let dump = ok(&format!(
        "{POINT}fn main() {{\n    let p = Point(x=1.0);\n    let q = Point(x=1.0);\n    print(p is q, p is not q);\n}}\n"
    ));
    assert!(dump.contains("(p:Point is q:Point):bool"), "{dump}");
    assert!(dump.contains("(p:Point is not q:Point):bool"), "{dump}");
    rejects(
        &format!("{POINT}fn main() {{\n    let p = Point(x=1.0);\n    print(p == p);\n}}\n"),
        [
            "`Point` values cannot be compared with `==`",
            "use `is` to compare identity",
        ]
        .as_slice(),
    );
    rejects(
        &format!("{POINT}fn main() {{\n    print(Point(x=1.0));\n}}\n"),
        ["cannot print a `Point`"].as_slice(),
    );
}

#[test]
fn the_generated_constructor_checks_its_arguments() {
    let program = format!("{POINT}fn main() {{\n");
    rejects(
        &format!("{program}    let p = Point(1.0);\n}}\n"),
        [
            "the constructor of `Point` only takes keyword arguments",
            "name the field, e.g. `x=1`",
        ]
        .as_slice(),
    );
    rejects(
        &format!("{program}    let p = Point(x=1.0, x=2.0);\n}}\n"),
        ["field `x` specified twice"].as_slice(),
    );
    rejects(
        &format!("{program}    let p = Point();\n}}\n"),
        ["missing field `x` in the constructor of `Point`"].as_slice(),
    );
    rejects(
        &format!("{program}    let p = Point(x=1.0, z=1.0);\n}}\n"),
        ["`Point` has no field `z`"].as_slice(),
    );
    rejects(
        &format!("{program}    let p = Point(x=1);\n}}\n"),
        ["expected `float`, found `int`"].as_slice(),
    );
}

#[test]
fn unknown_fields_and_methods_are_rejected() {
    let program = format!("{POINT}fn main() {{\n    let p = Point(x=1.0);\n");
    rejects(
        &format!("{program}    print(p.z);\n}}\n"),
        [
            "`Point` has no field `z`",
            "`Point` has the fields `x`, `y`",
        ]
        .as_slice(),
    );
    rejects(
        &format!("{program}    print(p.dist());\n}}\n"),
        ["`Point` has no method `dist`"].as_slice(),
    );
    // A field is not a method, and a method is not a field.
    rejects(
        &format!("{program}    print(p.x());\n}}\n"),
        ["`Point` has no method `x`", "`x` is a field; drop the `()`"].as_slice(),
    );
    rejects(
        &format!("{program}    print(p.norm);\n}}\n"),
        ["`Point` has no field `norm`", "`norm` is a method; call it"].as_slice(),
    );
    rejects_main(
        "let n = 1;\nprint(n.bit_count());",
        ["`int` has no method `bit_count`"].as_slice(),
    );
}

#[test]
fn a_class_declaration_is_checked() {
    rejects(
        "struct Bad {\n    x: None\n}\n\nfn main() {}\n",
        ["the field `x` cannot have type `None`"].as_slice(),
    );
    rejects(
        "struct Bad {\n    x: int\n    x: int\n}\n\nfn main() {}\n",
        ["the field `x` is declared twice"].as_slice(),
    );
    rejects(
        "struct Bad {\n    x: int = 1.5\n}\n\nfn main() {}\n",
        ["expected `int`, found `float`"].as_slice(),
    );
    rejects(
        "struct Bad {\n    x: int\n}\n\nimpl Bad {\n    fn __neg__() -> Bad {\n        return Bad(x=0);\n    }\n}\n\nfn main() {}\n",
        ["the method `__neg__` must take `self` as its first parameter"].as_slice(),
    );
    rejects(
        "struct Bad {\n    x: int\n}\n\nimpl Bad {\n    fn f(self) -> int {\n        return 1;\n    }\n\n    fn f(self) -> int {\n        return 2;\n    }\n}\n\nfn main() {}\n",
        ["the method `f` is declared twice on `Bad`"].as_slice(),
    );
}

#[test]
fn containers_of_class_instances_are_neither_printed_nor_compared() {
    ok_main("print([1, 2], [[1]], (1, \"a\"), [\"a\"]);");
    let program = format!("{POINT}fn main() {{\n    let ps = [Point(x=1.0)];\n");
    rejects(
        &format!("{program}    print(ps);\n}}\n"),
        ["cannot print a `list<Point>`"].as_slice(),
    );
    rejects(
        &format!("{program}    print(ps == ps);\n}}\n"),
        ["`list<Point>` values cannot be compared"].as_slice(),
    );
    rejects(
        &format!("{POINT}fn main() {{\n    print((1, Point(x=1.0)));\n}}\n"),
        ["cannot print a `tuple<int, Point>`"].as_slice(),
    );
    rejects(
        &format!("{program}    print(f\"{{ps}}\");\n}}\n"),
        ["cannot interpolate a `list<Point>`"].as_slice(),
    );
    // Without a class inside, an f-string hole takes the container's `repr`.
    let dump = ok_main("let xs = [1];\nprint(f\"{xs}\");");
    assert!(dump.contains("repr(xs:list<int>):str"), "{dump}");
}

// ---------------------------------------------------------------------------
// M2: `C | None` and narrowing (DESIGN 3.8)
// ---------------------------------------------------------------------------

#[test]
fn none_and_a_class_both_convert_to_an_optional() {
    let dump = ok(&format!(
        "{NODE}fn main() {{\n    let empty: Node | None = None;\n    let one = Node(value=1);\n    let some: Node | None = one;\n    let linked = Node(value=2, next=one);\n    print(empty is None, some is None, linked.value);\n}}\n"
    ));
    assert!(dump.contains("local empty: Node | None"), "{dump}");
    assert!(dump.contains("local some: Node | None"), "{dump}");
    // `None` becomes the null reference, and a `Node` widens without a cast.
    assert!(dump.contains("empty = None:Node | None"), "{dump}");
    assert!(dump.contains("some = one:Node | None"), "{dump}");
    assert!(
        dump.contains("linked = Node(value=2:int, next=one:Node | None):Node"),
        "{dump}"
    );
}

#[test]
fn is_none_narrows_in_both_arms_of_an_if() {
    let dump = ok(&format!(
        "{NODE}fn main() {{\n    let n: Node | None = Node(value=1);\n    if n is None {{\n        print(0);\n    }} else {{\n        print(n.value);\n    }}\n    if n is not None {{\n        print(n.get());\n    }}\n}}\n"
    ));
    assert!(dump.contains("if (n:Node | None is None):bool:"), "{dump}");
    // Inside the narrowed arm the local reads as a plain `Node`.
    assert!(dump.contains("n:Node.value:int"), "{dump}");
    assert!(dump.contains("Node.get(n:Node):int"), "{dump}");
}

#[test]
fn an_early_return_narrows_the_rest_of_the_function() {
    let dump = ok(&format!(
        "{NODE}fn head(n: Node | None) -> int {{\n    if n is None {{\n        return 0;\n    }}\n    return n.value;\n}}\n\nfn main() {{\n    print(head(Node(value=1)));\n    print(head(None));\n}}\n"
    ));
    assert!(dump.contains("return n:Node.value:int"), "{dump}");
    assert!(dump.contains("head(None:Node | None):int"), "{dump}");
}

#[test]
fn an_optional_must_be_narrowed_before_it_is_used() {
    let program = format!("{NODE}fn main() {{\n    let n: Node | None = Node(value=1);\n");
    for snippet in ["print(n.value);", "print(n.get());", "n.value = 2;"] {
        rejects(
            &format!("{program}    {snippet}\n}}\n"),
            [
                "`Node | None` may be `None` here",
                "this is `Node | None`, not `Node`",
            ]
            .as_slice(),
        );
    }
    // The `else` arm of `is not None` knows nothing.
    rejects(
        &format!(
            "{program}    if n is not None {{\n        print(n.value);\n    }} else {{\n        print(n.value);\n    }}\n}}\n"
        ),
        ["`Node | None` may be `None` here"].as_slice(),
    );
}

#[test]
fn a_loop_that_reassigns_the_local_forgets_the_narrowing() {
    let program = format!("{NODE}fn main() {{\n    let mut cur: Node | None = Node(value=1);\n");
    // DESIGN 3.8: the body may run again after the assignment, so what the
    // condition proved on entry no longer holds anywhere inside it.
    rejects(
        &format!(
            "{program}    while cur is not None {{\n        print(cur.value);\n        cur = cur.next;\n    }}\n}}\n"
        ),
        ["`Node | None` may be `None` here"].as_slice(),
    );
    rejects(
        &format!(
            "{program}    if cur is not None {{\n        for i in range(2) {{\n            print(cur.value);\n            cur = None;\n        }}\n    }}\n}}\n"
        ),
        ["`Node | None` may be `None` here"].as_slice(),
    );
    // A body that never touches the local keeps what the `if` proved.
    ok(&format!(
        "{program}    if cur is not None {{\n        for i in range(2) {{\n            print(cur.value);\n        }}\n    }}\n}}\n"
    ));
    ok(&format!(
        "{program}    if cur is not None {{\n        while cur.value > 0 {{\n            print(cur.value);\n            break;\n        }}\n    }}\n}}\n"
    ));
}

#[test]
fn every_type_may_be_optional() {
    // DESIGN 3.10: `T | None` for every `T`. A reference keeps its pointer
    // (`None` is null); anything else is a `{ tag, T }` pair, whose widening
    // is an explicit `some(...)` in the IR.
    let dump = ok(&format!(
        "{NODE}fn main() {{\n    let a: int | None = 1;\n    let b: float | None = None;\n    let c: bool | None = True;\n    let d: str | None = \"s\";\n    let e: list<int> | None = [];\n    let f: tuple<int, str> | None = (1, \"t\");\n    let g: Node | None = Node(value=1);\n    print(a, b, c, d, e, f);\n}}\n"
    ));
    assert!(dump.contains("local a: int | None"), "{dump}");
    assert!(dump.contains("a = some(1:int):int | None"), "{dump}");
    assert!(dump.contains("b = None:float | None"), "{dump}");
    assert!(dump.contains("c = some(True:bool):bool | None"), "{dump}");
    assert!(dump.contains("d = \"s\":str | None"), "{dump}");
    assert!(dump.contains("e = []:list<int> | None"), "{dump}");
    assert!(
        dump.contains("f = some((1:int, \"t\":str):tuple<int, str>):tuple<int, str> | None"),
        "{dump}"
    );
    assert!(dump.contains("local g: Node | None"), "{dump}");
    // `T | None | None` is `T | None`; a parameter default may be `None`.
    let dump = ok(
        "fn f(a: int | None | None = None, b: int | None = 3) -> int | None {\n    return a;\n}\n\nfn main() {\n    print(f());\n}\n",
    );
    assert!(
        dump.contains("fn f(a: int | None, b: int | None) -> int | None"),
        "{dump}"
    );
    assert!(
        dump.contains("f(None:int | None, some(3:int):int | None)"),
        "{dump}"
    );
}

#[test]
fn a_narrowed_optional_reads_as_its_payload() {
    let dump = ok(
        "fn f(n: int | None, s: str | None) -> int {\n    if n is None {\n        return 0;\n    }\n    if s is not None {\n        print(s.upper());\n    }\n    return n + 1;\n}\n\nfn main() {\n    print(f(1, None));\n}\n",
    );
    // A tagged optional is unwrapped, a reference is the same pointer.
    assert!(
        dump.contains("return (value(n:int | None):int + 1:int):int"),
        "{dump}"
    );
    assert!(dump.contains("s:str.upper()"), "{dump}");
    // `is None` on a narrowed local still tests the local.
    ok_main(
        "let n: int | None = 1;\nif n is not None {\n    print(n + 1);\n    if n is None {\n        print(0);\n    }\n}",
    );
}

#[test]
fn an_unnarrowed_optional_is_not_its_payload() {
    let program = "fn find(n: int) -> int | None {\n    if n > 0 {\n        return n;\n    }\n    return None;\n}\n\nfn take(n: int) -> int {\n    return n;\n}\n\nfn main() {\n    let n = find(1);\n    let xs: list<int> | None = [1];\n    let s: str | None = \"a\";\n";
    for snippet in [
        "print(n + 1);",
        "print(-n);",
        "print(n < 3);",
        "print(1 <= n);",
        "print(len(xs));",
        "print(xs[0]);",
        "print(1 in xs);",
        "print(s.upper());",
        "for x in xs {\n        print(x);\n    }",
        "print([x for x in xs]);",
    ] {
        rejects(
            &format!("{program}    {snippet}\n}}\n"),
            ["may be `None` here", "narrow it first"].as_slice(),
        );
    }
    rejects(
        &format!("{program}    print(take(n));\n}}\n"),
        [
            "mismatched types: expected `int`, found `int | None`",
            "narrow it first: test it with `x is None`",
        ]
        .as_slice(),
    );
}

#[test]
fn none_is_compared_with_is_not_equality() {
    for (snippet, wanted) in [
        (
            "print(n == None);",
            "use `is None` to compare with `None`, not `==`",
        ),
        (
            "print(None == n);",
            "use `is None` to compare with `None`, not `==`",
        ),
        (
            "print(n != None);",
            "use `is not None` to compare with `None`, not `!=`",
        ),
        (
            "print(0 < 1 == None);",
            "use `is None` to compare with `None`, not `==`",
        ),
    ] {
        rejects_main(
            &format!("let n: int | None = 1;\n{snippet}"),
            [wanted].as_slice(),
        );
    }
    // `==` between a `T | None` and a `T` widens the `T`.
    let dump = ok_main("let n: int | None = 1;\nprint(n == 1, 2 != n, n == n);");
    assert!(
        dump.contains("(n:int | None == some(1:int):int | None):bool"),
        "{dump}"
    );
    assert!(
        dump.contains("(some(2:int):int | None != n:int | None):bool"),
        "{dump}"
    );
    // ... but a class keeps comparing by identity only.
    rejects(
        &format!("{NODE}fn main() {{\n    let a: Node | None = None;\n    print(a == a);\n}}\n"),
        ["use `is` to compare identity"].as_slice(),
    );
}

#[test]
fn the_only_union_is_t_or_none() {
    rejects_main(
        "let x: int | str = 1;",
        [
            "`int | str` is not a valid optional type",
            "only `T | None` is allowed with `|`",
        ]
        .as_slice(),
    );
    rejects(
        "fn f(a: int | float | None) -> int {\n    return 1;\n}\n\nfn main() {}\n",
        ["`int | float` is not a valid optional type"].as_slice(),
    );
    rejects_main(
        "let x: None | None = None;",
        [
            "`None | None` is not a type",
            "an optional type needs a member besides `None`",
        ]
        .as_slice(),
    );
}

#[test]
fn narrowing_stays_inside_the_if() {
    let program = "fn find(n: int) -> int | None {\n    if n > 0 {\n        return n;\n    }\n    return None;\n}\n\nfn main() {\n    let mut n = find(1);\n";
    for body in [
        // Not across the operands of `and` / `or` (DESIGN 3.8).
        "if n is not None and n > 0 {\n        print(1);\n    }",
        "if n is None or n > 0 {\n        print(1);\n    }",
        // Not out of a loop that may run zero times.
        "for i in range(3) {\n        if n is None {\n            return;\n        }\n    }\n    print(n + 1);",
        // Not from a loop condition whose body reassigns the local.
        "while n is not None {\n        print(n + 1);\n        n = find(0);\n    }",
        // Not after the loop a `while` condition guarded.
        "while n is None {\n        n = find(2);\n    }\n    print(n + 1);",
        // Not past a reassignment.
        "if n is not None {\n        n = find(0);\n        print(n + 1);\n    }",
        // Not out of the arm that tested it.
        "if n is not None {\n        print(n + 1);\n    }\n    print(n + 1);",
    ] {
        rejects(
            &format!("{program}    {body}\n}}\n"),
            ["`int | None` may be `None` here"].as_slice(),
        );
    }
    // The early-return form narrows the rest of the function.
    ok(&format!(
        "{program}    if n is None {{\n        return;\n    }}\n    print(n + 1);\n}}\n"
    ));
}

#[test]
fn optionals_print_and_interpolate_as_their_value_or_none() {
    let dump = ok_main(
        "let n: int | None = None;\nlet s: str | None = \"a\";\nprint(n, s, [n], (n, s));\nprint(f\"{n}/{s}\", str(n));",
    );
    assert!(dump.contains("str(n:int | None):str"), "{dump}");
    rejects_main(
        "let n: float | None = 1.5;\nprint(f\"{n:.2f}\");",
        ["the format spec `.2f` requires a `float`, found `float | None`"].as_slice(),
    );
    rejects(
        &format!("{NODE}fn main() {{\n    let a: Node | None = None;\n    print(a);\n}}\n"),
        ["cannot print a `Node | None`"].as_slice(),
    );
}

#[test]
fn a_comparison_chain_evaluates_each_middle_operand_once() {
    // DESIGN 3.6: `a < f() < c` is `a < t and t < c` with `t = f()` once.
    let dump = ok(
        "fn f() -> int {\n    return 2;\n}\n\nfn main() {\n    let a = 1;\n    print(a < f() <= 3);\n}\n",
    );
    assert!(dump.contains("local chain."), "{dump}");
    assert!(
        dump.contains("((a:int < { chain.1 = f():int; chain.1:int }:int):bool and (chain.1:int <= 3:int):bool):bool"),
        "{dump}"
    );
    // A local or a literal in the middle needs no temporary.
    let dump = ok_main("let a = 1;\nlet b = 2;\nprint(a < b < 3 == 3);");
    assert!(!dump.contains("chain."), "{dump}");
    assert!(
        dump.contains(
            "((a:int < b:int):bool and ((b:int < 3:int):bool and (3:int == 3:int):bool):bool):bool"
        ),
        "{dump}"
    );
    // Every operator a lone comparison has.
    ok_main(
        "let xs = [1, 2];\nlet s = \"b\";\nlet n: int | None = None;\nprint(0 < 1 in xs, 3 not in xs != [], \"a\" < s <= \"c\", n is None is None);",
    );
}

#[test]
fn every_link_of_a_chain_is_type_checked() {
    rejects_main(
        "print(1 < 2.0 < 3);",
        ["mismatched types: expected `int`, found `float`"].as_slice(),
    );
    rejects_main(
        "print(1 < 2 < \"x\");",
        ["mismatched types: expected `int`, found `str`"].as_slice(),
    );
    rejects_main(
        "print([1] < [2] < [3]);",
        ["`<` cannot be applied to `list<int>` and `list<int>`"].as_slice(),
    );

    // One mistake in the middle is reported once, not once per link.
    let rendered = err(&in_main("print(1 < nope < 3);"));
    assert_eq!(rendered.matches("error: ").count(), 1, "{rendered}");
}

#[test]
fn a_constant_may_be_a_comparison_chain() {
    let dump = ok(
        "const OK: bool = 1 < 2 <= 2;\nconst NO: bool = 1 < 3 < 2;\n\nfn main() {\n    print(OK, NO);\n}\n",
    );
    assert!(dump.contains("print(True:bool, False:bool)"), "{dump}");
}

#[test]
fn a_list_comprehension_has_the_type_of_its_element() {
    let dump = ok_main(
        "let xs = [1, 2, 3];\nlet sq = [x * x for x in xs];\nlet ev = [x for x in range(10) if x % 2 == 0];\nlet cs = [c for c in \"ab\"];\nlet pairs = [(x, y) for x in xs for y in cs];",
    );
    assert!(dump.contains("local sq: list<int>"), "{dump}");
    assert!(dump.contains("local ev: list<int>"), "{dump}");
    assert!(dump.contains("local cs: list<str>"), "{dump}");
    assert!(
        dump.contains("local pairs: list<tuple<int, str>>"),
        "{dump}"
    );
    // A lone `for` with a known length allocates once, at that length.
    assert!(
        dump.contains("comp.1 = list(capacity=len(xs:list<int>):int)"),
        "{dump}"
    );
    assert!(dump.contains("comp.4 = []:list<int>"), "{dump}");
    // An annotation widens the element, as for a list literal.
    let dump = ok_main("let xs: list<int | None> = [x for x in range(3)];");
    assert!(dump.contains(".append(some(x.1:int):int | None)"), "{dump}");
}

#[test]
fn comprehension_variables_are_scoped_to_the_comprehension() {
    // `x` is gone afterwards, so a later `x` is a new variable of any type.
    ok_main("let ys = [x + 1 for x in range(3)];\nlet x = \"after\";\nprint(ys, x);");
    rejects_main(
        "let ys = [x for x in range(3)];\nprint(x);",
        ["cannot find value `x` in this scope"].as_slice(),
    );
    // A comprehension variable may reuse an outer name (Python 3 scoping):
    // it is a fresh local, and the outer one reads as before afterwards.
    let dump = ok_main("let x = \"outer\";\nlet ys = [x * 2 for x in range(3)];\nprint(x, ys);");
    assert!(dump.contains("local x: str"), "{dump}");
    assert!(dump.contains("local x.2: int"), "{dump}");
    assert!(dump.contains("print(x:str, ys:list<int>)"), "{dump}");
    // ... a narrowed outer variable stays narrowed ...
    ok_main(
        "let n: int | None = 1;\nif n is not None {\n    let ys = [n for n in [\"a\"]];\n    print(n + 1, ys);\n}",
    );
    // ... and so may a constant's name or another comprehension's variable.
    ok("const K: int = 3;\n\nfn main() {\n    print([K for K in [\"k\"]], K + 1);\n}\n");
    ok_main("let m = [[1], [2]];\nprint([[x * 2 for x in x] for x in m]);");
    // A later clause sees an earlier variable.
    ok_main("let m = [[1], [2, 3]];\nprint([y for row in m for y in row]);");
}

#[test]
fn comprehension_clauses_follow_the_statement_rules() {
    rejects_main(
        "print([x for x in 5]);",
        ["cannot iterate over an `int`"].as_slice(),
    );
    rejects_main(
        "print([x for x in range(3) if x]);",
        ["mismatched types: expected `bool`, found `int`"].as_slice(),
    );
    rejects_main(
        "print([print(x) for x in range(3)]);",
        ["a list element cannot have type `None`"].as_slice(),
    );
    rejects_main(
        "let xs: list<str> = [x for x in range(3)];",
        ["mismatched types: expected `str`, found `int`"].as_slice(),
    );
    // An `if` clause narrows the clauses after it and the element.
    let dump = ok(
        "fn f(n: int) -> int | None {\n    return None;\n}\n\nfn main() {\n    let ys = [v + 1 for v in [f(1), f(2)] if v is not None];\n    print(ys);\n}\n",
    );
    assert!(dump.contains("local ys: list<int>"), "{dump}");
}

// ---------------------------------------------------------------------------
// M2: `for x in <list>` and `for c in <str>` (DESIGN 3.5)
// ---------------------------------------------------------------------------

#[test]
fn the_foreach_loop_variable_has_the_element_type() {
    let dump = ok_main(
        "let xs = [1, 2];\nfor x in xs {\n    print(x + 1);\n}\nfor c in \"ab\" {\n    print(c.upper());\n}\nlet grid = [[1]];\nfor row in grid {\n    print(len(row));\n}",
    );
    assert!(dump.contains("local x: int"), "{dump}");
    assert!(dump.contains("local c: str"), "{dump}");
    assert!(dump.contains("local row: list<int>"), "{dump}");
    assert!(dump.contains("for x in list xs:list<int>:"), "{dump}");
    assert!(dump.contains("for c in str \"ab\":str:"), "{dump}");
}

#[test]
fn only_a_list_a_str_or_a_range_can_be_iterated() {
    rejects_main(
        "for x in 5 {\n    print(x);\n}",
        [
            "cannot iterate over an `int`",
            "`for` walks a `range(...)`, a `list<T>`, a `str`, `bytes`",
        ]
        .as_slice(),
    );
    rejects_main(
        "let t = (1, 2);\nfor x in t {\n    print(x);\n}",
        ["cannot iterate over a `tuple<int, int>`"].as_slice(),
    );
    // The loop variable is a fresh local (RFC-0003 §4.2 #3): an outer
    // variable of another type is shadowed, not assigned.
    let dump = ok_main("let x = 1;\nfor x in [\"a\"] {\n    print(x);\n}\nprint(x);");
    assert!(dump.contains("local x-1: str"), "{dump}");
    assert!(dump.contains("print(x:int)"), "{dump}");
    // The body of a rejected loop is still checked.
    rejects_main(
        "for x in 5 {\n    print(nope);\n}",
        ["cannot iterate over an `int`", "cannot find value `nope`"].as_slice(),
    );
}

#[test]
fn the_foreach_variable_is_an_ordinary_local() {
    // RFC-0003 §4.2 #3: the loop variable belongs to the body; after the
    // loop the name denotes the outer variable again, or nothing.
    let dump = ok_main("let x = 0;\nfor x in [1, 2] {\n    print(x);\n}\nprint(x);");
    assert!(dump.contains("print(x:int)"), "{dump}");
    assert!(dump.contains("print(x-1:int)"), "{dump}");
    rejects_main(
        "for x in [1, 2] {\n    print(x);\n}\nprint(x);",
        ["cannot find value `x` in this scope"].as_slice(),
    );
}

#[test]
fn a_foreach_body_may_not_run() {
    // DESIGN 3.4: the M1 rule holds for the new loop form too.
    rejects_main(
        "let xs = [1];\nlet mut last: int;\nfor x in xs {\n    last = x;\n}\nprint(last);",
        ["use of possibly-uninitialized variable `last`"].as_slice(),
    );
    rejects_main(
        "let mut seen: str;\nfor c in \"ab\" {\n    seen = c;\n}\nprint(seen);",
        ["use of possibly-uninitialized variable `seen`"].as_slice(),
    );
    ok_main("let xs = [1];\nlet mut last = -1;\nfor x in xs {\n    last = x;\n}\nprint(last);");
    // `break` and `continue` work in a `for … in` loop as well.
    ok_main("for x in [1, 2] {\n    if x == 1 {\n        continue;\n    }\n    break;\n}");
}

// ---------------------------------------------------------------------------
// M2: tuple unpacking (DESIGN 4.2)
// ---------------------------------------------------------------------------

#[test]
fn a_tuple_unpacks_into_new_and_existing_locals() {
    let dump = ok_main(
        "let t = (1, \"a\");\nlet (a, b) = t;\nlet (mut c, mut d) = 1, 2;\nc, d = d, c;\nprint(a, b, c, d);",
    );
    assert!(dump.contains("local a: int"), "{dump}");
    assert!(dump.contains("local b: str"), "{dump}");
    assert!(dump.contains("local c: int"), "{dump}");
    assert!(dump.contains("local d: int"), "{dump}");
    // The right-hand side is evaluated once, into a compiler-made temporary.
    assert!(dump.contains("local unpack."), "{dump}");
}

#[test]
fn unpacking_checks_the_shape() {
    rejects_main(
        "let t = (1, 2);\nlet (a, b, c) = t;",
        ["expected 3 values to unpack, found 2"].as_slice(),
    );
    rejects_main(
        "let t = (1, 2, 3);\nlet (a, b) = t;",
        ["expected 2 values to unpack, found 3"].as_slice(),
    );
    rejects_main(
        "let xs = [1, 2];\nlet (a, b) = xs;",
        [
            "cannot unpack a `list<int>`",
            "only a tuple can be unpacked",
        ]
        .as_slice(),
    );
    rejects_main("let (a, b) = 1;", ["cannot unpack an `int`"].as_slice());
    // The member types have to match locals that already exist.
    rejects_main(
        "let mut a = 1;\nlet mut b = 2;\nlet t = (1, \"x\");\na, b = t;",
        ["expected `int`, found `str`"].as_slice(),
    );
}

// ---------------------------------------------------------------------------
// M2: lowering
// ---------------------------------------------------------------------------

#[test]
fn a_foreach_loop_records_what_it_walks() {
    let dump = ok_main(
        "let mut total = 0;\nfor n in [1, 2, 3] {\n    total = total + n;\n}\nfor c in \"ab\" {\n    print(c);\n}",
    );
    insta::assert_snapshot!(dump);
}

#[test]
fn unpacking_lowers_to_a_temporary_and_member_reads() {
    let dump = ok_main("let t = (1, \"a\");\nlet (n, s) = t;");
    insta::assert_snapshot!(dump);
}

#[test]
fn a_class_lowers_to_a_constructor_call_and_plain_functions() {
    let dump = ok(
        "struct Counter {\n    n: int = 0\n}\n\nimpl Counter {\n    fn bump(self, by: int) {\n        self.n = self.n + by;\n    }\n\n    fn value(self) -> int {\n        return self.n;\n    }\n}\n\nfn main() {\n    let c = Counter();\n    c.bump(2);\n    print(c.value());\n}\n",
    );
    insta::assert_snapshot!(dump);
}

#[test]
fn narrowing_lowers_to_a_null_test() {
    let dump = ok(
        "struct Node {\n    value: int\n}\n\nfn head(n: Node | None) -> int {\n    if n is None {\n        return 0;\n    }\n    return n.value;\n}\n\nfn main() {\n    print(head(None));\n}\n",
    );
    insta::assert_snapshot!(dump);
}

// ---------------------------------------------------------------------------
// Rendered diagnostics
// ---------------------------------------------------------------------------

macro_rules! snapshot_error {
    ($name:ident, $src:expr) => {
        #[test]
        fn $name() {
            insta::assert_snapshot!(err($src));
        }
    };
}

snapshot_error!(
    snapshot_mixed_arithmetic,
    "fn main() {\n    let total = 1 + 2.0;\n    print(total);\n}\n"
);
snapshot_error!(
    snapshot_reassignment_with_another_type,
    "fn main() {\n    let mut x = 1;\n    x = 1.5;\n    print(x);\n}\n"
);
snapshot_error!(
    snapshot_undefined_name,
    "fn main() {\n    print(total);\n}\n"
);
snapshot_error!(
    snapshot_possibly_uninitialized,
    "fn main() {\n    let n = 1;\n    let answer: int;\n    if n > 0 {\n        answer = 1;\n    }\n    print(answer);\n}\n"
);
snapshot_error!(
    snapshot_non_bool_condition,
    "fn main() {\n    let n = 3;\n    if n {\n        print(n);\n    }\n}\n"
);
snapshot_error!(snapshot_not_on_int, "fn main() {\n    print(not 1);\n}\n");
snapshot_error!(
    snapshot_wrong_arity,
    "fn add(a: int, b: int) -> int {\n    return a + b;\n}\n\nfn main() {\n    print(add(1, 2, 3));\n}\n"
);
snapshot_error!(
    snapshot_unknown_keyword_argument,
    "fn add(a: int, b: int) -> int {\n    return a + b;\n}\n\nfn main() {\n    print(add(a=1, c=2));\n}\n"
);
snapshot_error!(
    snapshot_missing_return,
    "fn classify(n: int) -> int {\n    if n > 0 {\n        return 1;\n    }\n}\n\nfn main() {\n    print(classify(0));\n}\n"
);
snapshot_error!(
    snapshot_return_value_from_unit_function,
    "fn log(n: int) {\n    return n;\n}\n\nfn main() {\n    log(1);\n}\n"
);
snapshot_error!(
    snapshot_return_without_value,
    "fn pick(n: int) -> int {\n    return;\n}\n\nfn main() {\n    print(pick(1));\n}\n"
);
snapshot_error!(
    snapshot_missing_main,
    "fn helper() -> int {\n    return 1;\n}\n"
);
snapshot_error!(
    snapshot_main_with_parameters,
    "fn main(argc: int) {\n    print(argc);\n}\n"
);
snapshot_error!(
    snapshot_unknown_field,
    "struct Point {\n    x: float\n}\n\nfn main() {\n    let p = Point(x=1.0);\n    print(p.z);\n}\n"
);
snapshot_error!(
    snapshot_missing_constructor_field,
    "struct Point {\n    x: float\n    y: float\n}\n\nfn main() {\n    let p = Point(x=1.0);\n    print(p.x);\n}\n"
);
snapshot_error!(
    snapshot_optional_needs_narrowing,
    "struct Node {\n    next: Node | None\n}\n\nfn main() {\n    let n = Node(next=None);\n    print(n.next.next);\n}\n"
);
snapshot_error!(
    snapshot_empty_list_without_annotation,
    "fn main() {\n    let xs = [];\n    print(len(xs));\n}\n"
);
snapshot_error!(
    snapshot_printing_a_class_instance,
    "struct Point {\n    x: float\n}\n\nfn main() {\n    print(Point(x=1.0));\n}\n"
);
snapshot_error!(
    snapshot_comparison_with_none,
    "fn main() {\n    let n: int | None = None;\n    print(n == None);\n}\n"
);
snapshot_error!(
    snapshot_range_outside_a_for_loop,
    "fn main() {\n    let r = range(10);\n}\n"
);
snapshot_error!(
    snapshot_bad_format_spec,
    "fn main() {\n    let n = 3;\n    print(f\"{n:.2f}\");\n}\n"
);
snapshot_error!(
    snapshot_non_constant_initializer,
    "fn compute() -> int {\n    return 42;\n}\n\nconst LIMIT: int = compute();\n\nfn main() {\n    print(LIMIT);\n}\n"
);
snapshot_error!(
    snapshot_assign_twice_to_immutable,
    "fn main() {\n    let x: int = 1;\n    let x: float = 2.0;\n    x = 3.0;\n    print(x);\n}\n"
);
snapshot_error!(
    snapshot_assign_to_undeclared,
    "fn main() {\n    let mut total = 0;\n    totla = total + 1;\n    print(totla);\n}\n"
);
snapshot_error!(
    snapshot_initialize_outer_immutable_in_a_loop,
    "fn main() {\n    let last: int;\n    for i in range(3) {\n        last = i;\n    }\n}\n"
);
snapshot_error!(
    snapshot_assign_to_immutable_parameter,
    "fn f(n: int) -> int {\n    n = n + 1;\n    return n;\n}\n\nfn main() {\n    print(f(1));\n}\n"
);
snapshot_error!(
    snapshot_duplicate_definition,
    "fn value() -> int {\n    return 1;\n}\n\nfn value() -> int {\n    return 2;\n}\n\nfn main() {\n    print(value());\n}\n"
);
snapshot_error!(
    snapshot_constructor_takes_keywords_only,
    "struct Point {\n    x: float\n    y: float\n}\n\nfn main() {\n    let p = Point(1.0, y=2.0);\n    print(p.x);\n}\n"
);
snapshot_error!(
    snapshot_unknown_method,
    "struct Point {\n    x: float\n}\n\nimpl Point {\n    fn norm(self) -> float {\n        return self.x;\n    }\n}\n\nfn main() {\n    let p = Point(x=1.0);\n    print(p.dist());\n}\n"
);
snapshot_error!(
    snapshot_list_element_mismatch,
    "fn main() {\n    let xs = [1, 2.0, 3];\n    print(xs);\n}\n"
);
snapshot_error!(
    snapshot_tuple_index_out_of_range,
    "fn main() {\n    let t = (1, \"a\");\n    print(t[2]);\n}\n"
);
snapshot_error!(
    snapshot_unpack_arity_mismatch,
    "fn main() {\n    let t = (1, 2);\n    let (a, b, c) = t;\n}\n"
);
snapshot_error!(
    snapshot_unpack_of_a_non_tuple,
    "fn main() {\n    let xs = [1, 2];\n    let (a, b) = xs;\n}\n"
);
snapshot_error!(
    snapshot_narrowing_lost_in_a_loop,
    "struct Node {\n    value: int\n    next: Node | None = None\n}\n\nfn main() {\n    let mut cur: Node | None = Node(value=1);\n    while cur is not None {\n        cur = cur.next;\n    }\n}\n"
);
snapshot_error!(
    snapshot_union_other_than_none,
    "fn main() {\n    let n: int | str = 1;\n    print(n);\n}\n"
);
snapshot_error!(
    snapshot_unnarrowed_optional,
    "fn main() {\n    let n: int | None = 1;\n    print(n + 1);\n}\n"
);
snapshot_error!(
    snapshot_str_has_no_positional_indexing,
    "fn main() {\n    let s = \"abc\";\n    print(s[0]);\n}\n"
);
snapshot_error!(
    snapshot_iterating_an_int,
    "fn main() {\n    for x in 5 {}\n}\n"
);
// RFC-0001 §4.5.2: the primary label is on the `impl` header, the secondary
// one on the `struct` header.
snapshot_error!(
    snapshot_impl_missing_bound,
    "struct Bag<T: Hash> {\n    items: list<T>\n}\n\nimpl<T> Bag<T> {\n    fn size(self) -> int {\n        return len(self.items);\n    }\n}\n\nfn main() {}\n"
);

#[test]
fn dict_and_set_keys_must_be_hashable() {
    let cases: &[(&str, &str)] = &[
        ("let x = {1.5: 2};", "`float` cannot be a dict key"),
        ("let x = {[1]: 2};", "`list<int>` cannot be a dict key"),
        (
            "let s: set<list<int>> = set();",
            "`list<int>` cannot be a set element",
        ),
        (
            "let x = {};",
            "cannot infer the key and value types of an empty dict",
        ),
        (
            "let s: set<int> = {};",
            "`{}` is an empty dict, not an empty set",
        ),
        ("print(sorted(1));", "`sorted` is not defined for `int`"),
        (
            "let d = {\"a\": 1};\nprint(d.get(\"a\", \"zero\"));",
            "mismatched types: expected `int`, found `str`",
        ),
        (
            "let s = \"abc\";\nprint(s[\"a\":]);",
            "a slice bound must be an `int`, found `str`",
        ),
        (
            "let xs = [1];\nprint(xs[0:1]);",
            "`list<int>` cannot be sliced",
        ),
    ];
    for (body, wanted) in cases {
        rejects_main(body, [*wanted].as_slice());
    }
}

#[test]
fn non_call_expression_statements_are_rejected() {
    for body in [
        "let a = 10;\nlet b = 3;\nlet total = a;\n    - b;",
        "let x = 1;\n(x);",
        "let xs = [1, 2];\n[0];",
        "return;\n42;",
        "{1, 2};",
    ] {
        rejects_main(
            body,
            [
                "value is not used",
                "only a call, or `?` applied to a call, can stand alone as a statement",
            ]
            .as_slice(),
        );
    }
    // Function and method calls whose return values are discarded remain allowed.
    ok(
        "fn make() -> int {\n    return 1;\n}\n\nfn main() {\n    make();\n    let xs = [1];\n    xs.pop();\n}\n",
    );
}

#[test]
fn the_unused_value_help_says_how_to_keep_the_expression() {
    // RFC-0015 §4.10 #16: a value can be bound to `_`; a `None`-typed `?`
    // needs an explicit check; a `None`-typed read can go.
    rejects_main(
        "let x = 1;\nx;",
        &["= help: write `let _ = ...;` to evaluate it and discard the value"],
    );
    rejects(
        "fn f(r: Result<None, str>) -> Result<None, str> {\n    r?;\n    return Ok(None);\n}\n\nfn main() {\n    let _ = f(Ok(None));\n}\n",
        &["= help: check it explicitly, e.g. `if r is Err { ... }`"],
    );
    rejects_main("None;", &["= help: remove it"]);
}
