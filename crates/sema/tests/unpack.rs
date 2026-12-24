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

/// The one mistake of `main` must have the labels `expected`, each a part of the program and
/// what is said about it.
#[track_caller]
fn points_at(body: &str, expected: &[(&str, &str)]) {
    let err = check(body).expect_err("expected the program to be rejected");
    assert_eq!(err.matches("error: ").count(), 1, "{err}");
    let text = err.lines().find(|line| line.contains(" | "));
    let lines: Vec<&str> = err.lines().collect();
    let text = text.expect("the line is shown");
    let marks = lines[lines.iter().position(|line| *line == text).unwrap() + 1];
    for (part, label) in expected {
        let column = text.find(part).expect("the part is on the line");
        let mark = marks.get(column..column + part.len()).unwrap_or_default();
        assert!(
            mark.chars().all(|c| c == '^' || c == '-') && !mark.is_empty(),
            "`{part}` is not marked in\n{err}"
        );
        assert!(err.contains(label), "missing `{label}` in\n{err}");
    }
    let marked = marks.chars().filter(|c| matches!(c, '^' | '-')).count();
    let parts: usize = expected.iter().map(|(part, _)| part.len()).sum();
    assert_eq!(marked, parts, "{err}");
}

#[test]
fn a_value_that_cannot_be_unpacked_is_the_one_pointed_at() {
    // The member of a tuple that is written out, at any level.
    points_at(
        "let mut a = 0;\na, (a, a) = (1, 2_0);",
        &[("2_0", "this is an `int`")],
    );
    points_at(
        "let mut a = 0;\na, (a, (a, a)) = (1, (2, True));",
        &[("True", "this is a `bool`")],
    );
    points_at(
        "let mut a = 0;\na, (a, a) = (1, (2, 3, 4));",
        &[
            ("(a, a)", "2 target(s) here"),
            ("(2, 3, 4)", "this is `tuple<int, int, int>`"),
        ],
    );
    // Any other value is pointed at as a whole.
    points_at(
        "let mut a = 0;\nlet pair = (1, 2);\na, (a, a) = pair;",
        &[("pair", "a member of this is an `int`")],
    );
    points_at(
        "let mut a = 0;\nlet pair = (1, 2);\na, (a, (a, a)) = (1, pair);",
        &[("pair", "a member of this is an `int`")],
    );
    points_at("let mut a = 0;\na, a = 17;", &[("17", "this is an `int`")]);
}

#[test]
fn a_descriptor_among_the_targets_is_reported_like_a_single_one() {
    let head = "let mut a = 0;\nconst for f in @fields(Point) {\n";
    let immutable = "cannot assign to compile-time descriptor `f`";
    let read_only = "cannot assign to compile-time descriptor property `f.name`";
    rejects(
        &format!("{head}f = 1;\nf.name = \"a\";\n}}"),
        &[immutable, read_only],
    );
    rejects(
        &format!("{head}a, f = (1, 2);\na, (f.name, a) = (1, (\"a\", 2));\n}}"),
        &[immutable, read_only],
    );
    // The other targets are checked as well, and so are all of them without a value.
    rejects(
        &format!("{head}(f, missing), a = ((1, 2), \"a\");\n}}"),
        &[
            immutable,
            "cannot assign to undeclared variable `missing`",
            "mismatched types: expected `int`, found `str`",
        ],
    );
    rejects(
        &format!("{head}f, (f.name, late) = 1;\nprint(late);\n}}"),
        &["cannot unpack an `int`", immutable, read_only],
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
