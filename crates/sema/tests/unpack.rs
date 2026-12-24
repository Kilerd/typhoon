//! Assignments that unpack a tuple into places (DESIGN 4.1): a tuple among the targets is
//! unpacked in turn, and what a target is made of is checked whether or not it is stored to.

use typhoon_diag::{Diagnostics, SourceMap, render_all};
use typhoon_sema::{check_module, dump_program};

/// The dumped IR of a `main` with this body, or the rendered diagnostics.
fn check(body: &str) -> Result<String, String> {
    let src = format!("struct Point {{\n    x: int\n}}\n\nfn main() {{\n{body}\n}}\n");
    let mut sources = SourceMap::new();
    let file = sources.add("main.ty", src.as_str());
    let mut diags = Diagnostics::new();
    let module = typhoon_parser::parse_module(file, &src, &mut diags);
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

/// `main` must check, and hold the lines `expected` one after the other.
#[track_caller]
fn stores(body: &str, expected: &[&str]) {
    let dump = check(body).unwrap_or_else(|err| panic!("expected the program to check:\n{err}"));
    let lines: Vec<&str> = dump.lines().map(str::trim).collect();
    assert!(
        lines.windows(expected.len()).any(|at| at == expected),
        "missing {expected:#?} in\n{dump}"
    );
}

/// `main` must be rejected with exactly the headlines `expected`, in this order.
#[track_caller]
fn rejects(body: &str, expected: &[&str]) {
    let err = check(body).expect_err("expected the program to be rejected");
    let found: Vec<&str> = err
        .lines()
        .filter_map(|line| line.strip_prefix("error: "))
        .collect();
    assert_eq!(found, expected, "{err}");
}

#[test]
fn a_tuple_among_the_targets_is_unpacked_in_turn() {
    stores(
        "let mut a = 0;\nlet mut b = 0;\nlet mut c = \"\";\na, (b, c) = (1, (2, \"z\"));\nprint(a, b, c);",
        &[
            "unpack.3 = (1:int, (2:int, \"z\":str):tuple<int, str>):tuple<int, tuple<int, str>>",
            "a = unpack.3:tuple<int, tuple<int, str>>[0]:int",
            "unpack.4 = unpack.3:tuple<int, tuple<int, str>>[1]:tuple<int, str>",
            "b = unpack.4:tuple<int, str>[0]:int",
            "c = unpack.4:tuple<int, str>[1]:str",
        ],
    );
}

#[test]
fn places_at_every_level_get_their_member() {
    stores(
        "let p = Point(x=0);\nlet xs = [0];\nlet d: dict<str, int | None> = {};\n(p.x, (xs[0], (d[\"k\"],))) = (1, (2, (3,)));",
        &[
            "unpack.3 = (1:int, (2:int, (3:int):tuple<int>):tuple<int, tuple<int>>):tuple<int, tuple<int, tuple<int>>>",
            "p:Point.x = unpack.3:tuple<int, tuple<int, tuple<int>>>[0]:int",
            "unpack.4 = unpack.3:tuple<int, tuple<int, tuple<int>>>[1]:tuple<int, tuple<int>>",
            "xs:list<int>[0:int] = unpack.4:tuple<int, tuple<int>>[0]:int",
            "unpack.5 = unpack.4:tuple<int, tuple<int>>[1]:tuple<int>",
            "d:dict<str, int | None>[\"k\":str] = some(unpack.5:tuple<int>[0]:int):int | None",
        ],
    );
}

#[test]
fn a_nested_store_assigns_and_narrows_like_a_plain_one() {
    // Every level assigns the names declared without a value.
    assert!(check("let a: int;\nlet b: int;\na, (b,) = (1, (2,));\nprint(a, b);").is_ok());
    // What a nested target stores ends the narrowing of its name.
    rejects(
        "let n: int | None = None;\nlet mut o: int | None = 1;\nlet mut a = 0;\nif o is not None {\n    a, (o,) = (1, (n,));\n    print(o + 1);\n}",
        &["`int | None` may be `None` here"],
    );
    // A name can be assigned once only, at any level.
    rejects(
        "let a = 1;\nlet mut b = 2;\nb, (a, b) = (1, (2, 3));",
        &["cannot assign twice to immutable variable `a`"],
    );
}

#[test]
fn a_nested_tuple_of_targets_is_checked_against_its_member() {
    rejects(
        "let mut a = 0;\na, (a, a) = (1, 2);",
        &["cannot unpack an `int`"],
    );
    rejects(
        "let mut a = 0;\na, (a, a) = (1, (2, 3, 4));",
        &["expected 2 values to unpack, found 3"],
    );
    rejects(
        "let mut a = 0;\na, (a, a) = (1, (2, \"x\"));",
        &["mismatched types: expected `int`, found `str`"],
    );
    rejects(
        "let mut a = 0;\na, (a, b) = (1, (2, 3));\nprint(b);",
        &["cannot assign to undeclared variable `b`"],
    );
}

#[test]
fn what_is_no_container_takes_no_item() {
    let head =
        "let mut a = 0;\nlet n = 1;\nlet s = \"abc\";\nlet t = (1, 2);\nlet p = Point(x=1);\n";
    for (target, ty) in [
        ("n[0]", "int"),
        ("s[0]", "str"),
        ("t[0]", "tuple<int, int>"),
        ("p[0]", "Point"),
    ] {
        rejects(
            &format!("{head}{target}, a = (1, 2);"),
            &[&format!("cannot assign through an index into `{ty}`")],
        );
    }
    // The base is a mistake already.
    rejects(
        "let mut a = 0;\ngone[0], a = (1, 2);",
        &["cannot find value `gone` in this scope"],
    );
}

#[test]
fn an_index_is_checked_whatever_becomes_of_the_target() {
    // There is no container to store into, or no value to store.
    rejects(
        "let x = 1;\nlet mut y = 0;\n(x[missing], y) = (1, 2);",
        &[
            "cannot assign through an index into `int`",
            "cannot find value `missing` in this scope",
        ],
    );
    rejects(
        "let mut y = 0;\n(gone[missing], y) = (1, 2);",
        &[
            "cannot find value `gone` in this scope",
            "cannot find value `missing` in this scope",
        ],
    );
    rejects(
        "let xs = [1];\nlet mut y = 0;\n(xs[missing], y) = 1;",
        &[
            "cannot unpack an `int`",
            "cannot find value `missing` in this scope",
        ],
    );
    rejects(
        "let xs = [1];\nlet mut y = 0;\n(y, (xs[missing], late)) = (1, 2);\nprint(late);",
        &[
            "cannot unpack an `int`",
            "cannot find value `missing` in this scope",
        ],
    );
    rejects(
        "let xs = [1];\nlet mut y = 0;\n(y, (xs[missing], late)) = 1;\nprint(late);",
        &[
            "cannot unpack an `int`",
            "cannot find value `missing` in this scope",
        ],
    );
    rejects(
        "let mut y = 0;\n(gone.x, y) = (1, 2, 3);",
        &[
            "expected 2 values to unpack, found 3",
            "cannot find value `gone` in this scope",
        ],
    );
}
