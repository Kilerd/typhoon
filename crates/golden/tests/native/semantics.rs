//! The corners of the language that the golden files do not reach: the smallest
//! `int` divided by `-1`, a shift of 70, NaN on both sides of every comparison,
//! saturating `int(1e300)`, `-0.0`, a one-member tuple; and the raw bytes of
//! the standard streams (DESIGN §4.3, RFC-0010 §4.20 #2).

use std::process::Command;
use std::time::Duration;

use crate::compiler::Compiler;
use crate::proc::run_raw;
use crate::run::{Test, tests};
use crate::scratch::Scratch;

/// How long a program may run.
const LIMIT: Duration = Duration::from_secs(10);

/// The tests of this file.
pub(super) fn tests() -> Vec<Test> {
    tests![
        int_min_division_wraps,
        flooring_division_and_modulo_signs,
        shifts_beyond_the_word,
        a_negative_shift_panics,
        integer_powers,
        float_edge_values,
        float_division_and_modulo_signs,
        float_powers_and_roots,
        conversions_saturate,
        float_repr_matches,
        list_indexing_at_the_boundaries,
        an_out_of_range_index_panics,
        tuples_nested_and_printed,
        tuples_as_parameters_fields_and_elements,
        bools_are_one_byte_in_containers,
        unicode_strings,
        class_identity_and_aliasing,
        an_optional_class_reference_is_a_null_pointer,
        argument_evaluation_order,
        loops_with_every_exit,
        a_zero_range_step_panics,
        short_circuit_evaluation_order,
        raw_bytes_interleaved_on_stdout_and_stderr,
        output_without_trailing_newline_flushes_on_return_and_exit,
    ]
}

/// Runs `source`, optimized, and checks its exit code, and all of its stdout
/// and stderr.
fn check(cc: &Compiler, name: &str, source: &str, stdout: &[u8], stderr: &[u8], exit: i32) {
    let scratch = Scratch::new("semantics");
    let program = cc.build_source_with(name, source, scratch.path(), &["-O", "2"]);
    run_raw(&mut Command::new(&program), b"", LIMIT).assert_is(exit, stdout, stderr);
}

/// `prints!(test, program, stdout)` is a test that the program prints exactly
/// that, and ends with 0. With a message as fourth, the program panics with it
/// after that.
macro_rules! prints {
    ($name:ident, $source:expr, $expect:expr $(,)?) => {
        fn $name(cc: &Compiler) {
            check(cc, stringify!($name), $source, $expect.as_bytes(), b"", 0);
        }
    };
    ($name:ident, $source:expr, $expect:expr, $panic:expr $(,)?) => {
        fn $name(cc: &Compiler) {
            let stderr = concat!("panic: ", $panic, "\n");
            check(
                cc,
                stringify!($name),
                $source,
                $expect.as_bytes(),
                stderr.as_bytes(),
                101,
            );
        }
    };
}

// -- integers ---------------------------------------------------------------

prints!(
    int_min_division_wraps,
    "\
fn div(a: int, b: int) -> int {
    return a // b;
}

fn rem(a: int, b: int) -> int {
    return a % b;
}

fn main() {
    let lo = -9223372036854775807 - 1;
    print(div(lo, -1));
    print(rem(lo, -1));
    print(lo // -1, lo % -1);
    print(-lo);
    print(abs(lo));
    print(lo * -1);
}
",
    "-9223372036854775808\n0\n-9223372036854775808 0\n-9223372036854775808\n-9223372036854775808\n-9223372036854775808\n"
);

prints!(
    flooring_division_and_modulo_signs,
    "\
fn show(a: int, b: int) {
    print(a // b, a % b, a / b);
}

fn main() {
    show(7, 2);
    show(-7, 2);
    show(7, -2);
    show(-7, -2);
    show(6, 3);
    show(-6, 3);
    show(0, 5);
}
",
    "3 1 3.5\n-4 1 -3.5\n-4 -1 -3.5\n3 -1 3.5\n2 0 2.0\n-2 0 -2.0\n0 0 0.0\n"
);

prints!(
    shifts_beyond_the_word,
    "\
fn shl(a: int, b: int) -> int {
    return a << b;
}

fn shr(a: int, b: int) -> int {
    return a >> b;
}

fn main() {
    print(1 << 62, 1 << 63);
    print(shl(1, 64), shl(1, 70), shl(-1, 64));
    print(shr(-1, 70), shr(1024, 70), shr(-1024, 3));
    print(1 << 64, 5 >> 64, -5 >> 64);
    print(~0, ~-1, 5 & 3, 5 | 8, 5 ^ 1);
}
",
    "4611686018427387904 -9223372036854775808\n0 0 0\n-1 0 -128\n0 0 -1\n-1 0 1 13 4\n"
);

prints!(
    a_negative_shift_panics,
    "\
fn shl(a: int, b: int) -> int {
    return a << b;
}

fn main() {
    print(1);
    print(shl(1, -1));
}
",
    "1\n",
    "negative shift amount"
);

prints!(
    integer_powers,
    "\
fn pow(a: int, b: int) -> int {
    return a ** b;
}

fn main() {
    print(2 ** 10, 2 ** 62, 0 ** 0, (0 - 2) ** 3);
    # `3 ** 40` overflows an i64 and wraps (DESIGN 4.3).
    print(pow(2, 63), pow(3, 40), pow(1, 100));
    let n = 5;
    print(n ** 2, n ** 3);
}
",
    "1024 4611686018427387904 1 -8\n-9223372036854775808 -6289078614652622815 1\n25 125\n"
);

// -- floats -----------------------------------------------------------------

prints!(
    float_edge_values,
    "\
fn div(a: float, b: float) -> float {
    return a / b;
}

fn main() {
    let zero = 0.0;
    print(div(1.0, zero), div(-1.0, zero));
    let nan = div(zero, zero);
    print(nan);
    print(nan == nan, nan != nan, nan < 1.0, nan > 1.0, nan <= nan);
    # `min`/`max` select on an ordered comparison, so a NaN on the left wins
    # and a NaN on the right loses.
    print(min(nan, 1.0), max(nan, 1.0), min(1.0, nan), max(1.0, nan));
    print(-zero, zero == -zero);
    print(1e308 * 10.0);
}
",
    "inf -inf\nnan\nFalse True False False False\nnan nan 1.0 1.0\n-0.0 True\ninf\n"
);

prints!(
    float_division_and_modulo_signs,
    "\
fn show(a: float, b: float) {
    print(a // b, a % b);
}

fn main() {
    show(7.0, 2.0);
    show(-7.0, 2.0);
    show(7.0, -2.0);
    show(-7.0, -2.0);
    show(4.0, -2.0);
    show(-4.0, 2.0);
    show(5.5, 2.5);
}
",
    "3.0 1.0\n-4.0 1.0\n-4.0 -1.0\n3.0 -1.0\n-2.0 -0.0\n-2.0 0.0\n2.0 0.5\n"
);

prints!(
    float_powers_and_roots,
    "\
fn pow(a: float, b: float) -> float {
    return a ** b;
}

fn main() {
    let x = 2.0;
    print(x ** 0.5, x ** 2.0, x ** 3.0);
    print(pow(9.0, 0.5), pow(2.0, 1024.0), pow(0.0, 0.0));
    print(pow(-8.0, 2.0), pow(1.0, 0.0));
}
",
    "1.4142135623730951 4.0 8.0\n3.0 inf 1.0\n64.0 1.0\n"
);

prints!(
    conversions_saturate,
    "\
fn to_int(x: float) -> int {
    return int(x);
}

fn main() {
    print(to_int(1.9), to_int(-1.9), to_int(0.0));
    print(to_int(1e300), to_int(-1e300));
    let zero = 0.0;
    print(to_int(zero / zero));
    print(float(3), float(-3));
    let big = 9007199254740993;
    print(float(big));
}
",
    "1 -1 0\n9223372036854775807 -9223372036854775808\n0\n3.0 -3.0\n9007199254740992.0\n"
);

prints!(
    float_repr_matches,
    "\
fn main() {
    print(0.1 + 0.2);
    print(1.0, 100.0, 1e16, 1e17, 1e-5, 1.5e-7);
    print(1.0 / 3.0);
    print(f\"{1.0 / 3.0:.6f} {0.5:.0f} {2.675:.2f}\");
}
",
    "0.30000000000000004\n1.0 100.0 1e+16 1e+17 1e-05 1.5e-07\n0.3333333333333333\n0.333333 0 2.67\n"
);

// -- containers -------------------------------------------------------------

prints!(
    list_indexing_at_the_boundaries,
    "\
fn main() {
    let xs = [10, 20, 30];
    print(xs[0], xs[2], xs[-1], xs[-3]);
    xs.insert(-100, 5);
    xs.insert(100, 40);
    print(xs);
    xs[-1] = 41;
    print(xs, len(xs));
    print(xs.pop(), xs);
    let ys: list<int> = [];
    ys.append(1);
    print(ys + xs, [1, 2] == [1, 2], [1, 2] == [1, 3]);
}
",
    "10 30 30 10\n[5, 10, 20, 30, 40]\n[5, 10, 20, 30, 41] 5\n41 [5, 10, 20, 30]\n[1, 5, 10, 20, 30] True False\n"
);

prints!(
    an_out_of_range_index_panics,
    "\
fn get(xs: list<int>, i: int) -> int {
    return xs[i];
}

fn main() {
    let xs = [1, 2];
    print(get(xs, -2));
    print(get(xs, -3));
}
",
    "1\n",
    "list index out of range"
);

prints!(
    tuples_nested_and_printed,
    "\
fn one() -> tuple<int> {
    return (7,);
}

fn nested() -> tuple<int, tuple<bool, str>> {
    return (1, (True, \"x\"));
}

fn main() {
    print(one(), one() == (7,));
    print(nested());
    let (a, b) = nested();
    print(a, b);
    print(nested() == (1, (True, \"x\")), nested() != (1, (False, \"x\")));
    let pairs = [(1, True), (2, False)];
    print(pairs, pairs[1], pairs == [(1, True), (2, False)]);
}
",
    "(7,) True\n(1, (True, \"x\"))\n1 (True, \"x\")\nTrue True\n[(1, True), (2, False)] (2, False) True\n"
);

prints!(
    tuples_as_parameters_fields_and_elements,
    "struct Pair {\n    p: tuple<int, bool>\n    n: int\n}\n\nfn add(p: tuple<int, int>, q: tuple<int, int>) -> tuple<int, int> {\n    let (a, b) = p;\n    let (c, d) = q;\n    return (a + c, b + d);\n}\n\nfn label(t: tuple<tuple<int, bool>, str>) -> str {\n    let (inner, name) = t;\n    let (v, flag) = inner;\n    return f\"{name}:{v}:{flag}\";\n}\n\nfn main() {\n    print(add((1, 2), (3, 4)));\n    print(label(((7, True), \"x\")));\n    let box = Pair(p=(1, False), n=9);\n    print(box.p, box.n);\n    box.p = (2, True);\n    print(box.p, box.p == (2, True));\n    let grid = [(1, (2, 3)), (4, (5, 6))];\n    print(grid, grid[1], grid[0] == (1, (2, 3)));\n}\n",
    "(4, 6)\nx:7:True\n(1, False) 9\n(2, True) True\n[(1, (2, 3)), (4, (5, 6))] (4, (5, 6)) True\n"
);

prints!(
    bools_are_one_byte_in_containers,
    "struct Flags {\n    a: bool\n    n: int\n    b: bool\n}\n\nfn main() {\n    let flags = [True, False, True];\n    print(flags, flags[0] and flags[2], flags[1] or flags[0]);\n    let f = Flags(a=True, n=-1, b=False);\n    print(f.a, f.n, f.b);\n    f.b = True;\n    print(f.a and f.b, (True, False, True));\n    print(True in flags, False in flags);\n}\n",
    "[True, False, True] True True\nTrue -1 False\nTrue (True, False, True)\nTrue True\n"
);

prints!(
    unicode_strings,
    "\
fn main() {
    let s = \"héllo, 台风!\";
    print(s, len(s));
    # `upper` is ASCII-only (DESIGN 4.6), so the `é` is left alone.
    print(s.upper(), s.find(\"台\"), \"台\" in s);
    print(s.replace(\"台风\", \"typhoon\"));
    for ch in \"aé台\" {
        print(ch, len(ch));
    }
    let parts = \"a,é,台\".split(\",\");
    print(parts, \"-\".join(parts));
    print(\"a\" < \"b\", \"é\" < \"台\", \"\" == \"\");
}
",
    "héllo, 台风! 10\nHéLLO, 台风! 7 True\nhéllo, typhoon!\na 1\né 1\n台 1\n[\"a\", \"é\", \"台\"] a-é-台\nTrue True True\n"
);

prints!(
    class_identity_and_aliasing,
    "struct Node {\n    value: int\n    tag: str = \"n\"\n}\n\nfn main() {\n    let a = Node(value=1);\n    let b = a;\n    let c = Node(value=1);\n    b.value = 2;\n    print(a.value, b.value, c.value);\n    print(a is b, a is not c, a is c);\n    print(a.tag, c.tag);\n}\n",
    "2 2 1\nTrue True False\nn n\n"
);

prints!(
    an_optional_class_reference_is_a_null_pointer,
    "struct Node {\n    value: int\n}\n\nfn pick(flag: bool) -> Node | None {\n    if flag {\n        return Node(value=7);\n    }\n    return None;\n}\n\nfn describe(n: Node | None) -> str {\n    if n is None {\n        return \"none\";\n    }\n    return \"some\";\n}\n\nfn main() {\n    let a = pick(True);\n    let b = pick(False);\n    print(describe(a), describe(b));\n    print(a is None, b is None, a is not None);\n    if a is not None {\n        print(a.value);\n    }\n}\n",
    "some none\nFalse True True\n7\n"
);

// -- control flow and calls --------------------------------------------------

prints!(
    argument_evaluation_order,
    "\
fn note(n: int) -> int {
    print(n);
    return n;
}

fn three(a: int, b: int, c: int = 9) -> int {
    return a * 100 + b * 10 + c;
}

fn main() {
    print(three(b=note(1), a=note(2)));
    print(three(note(3), note(4), note(5)));
}
",
    "1\n2\n219\n3\n4\n5\n345\n"
);

prints!(
    loops_with_every_exit,
    "\
fn main() {
    let mut total = 0;
    for i in range(10, 0, -3) {
        if i == 4 {
            continue;
        }
        total = total + i;
    }
    print(total);
    let step = -3;
    for j in range(10, 0, step) {
        total = total + j;
    }
    print(total);
    let mut i = 0;
    while True == True {
        i = i + 1;
        if i > 3 {
            break;
        }
    }
    print(i);
    let xs = [1, 2, 3, 4];
    let mut seen = 0;
    for x in xs {
        if x == 2 {
            continue;
        }
        if x == 4 {
            break;
        }
        seen = seen + x;
    }
    print(seen);
}
",
    "18\n40\n4\n4\n"
);

prints!(
    a_zero_range_step_panics,
    "\
fn main() {
    print(1);
    let step = 0;
    for i in range(0, 10, step) {
        print(i);
    }
}
",
    "1\n",
    "range() step must not be zero"
);

prints!(
    short_circuit_evaluation_order,
    "\
fn note(n: int, value: bool) -> bool {
    print(n);
    return value;
}

fn main() {
    print(note(1, False) and note(2, True));
    print(note(3, True) or note(4, False));
    print(note(5, True) and note(6, False));
    print(not note(7, True));
}
",
    "1\nFalse\n3\nTrue\n5\n6\nFalse\n7\nFalse\n"
);

// -- standard streams and process.exit (RFC-0010 §4.20 #2) -------------------

fn raw_bytes_interleaved_on_stdout_and_stderr(cc: &Compiler) {
    let source = r#"
import std.io;

fn main() {
    io.write(b"\x00\xff\xfe");
    print("after-raw");
    io.write_err(b"\xc3\x28");
    eprint("err-line");
    io.write("tail-no-nl");
    io.write_err(b"\x00\x01");
}
"#;
    check(
        cc,
        "raw_bytes_interleaved",
        source,
        b"\x00\xff\xfeafter-raw\ntail-no-nl",
        b"\xc3(err-line\n\x00\x01",
        0,
    );
}

fn output_without_trailing_newline_flushes_on_return_and_exit(cc: &Compiler) {
    let on_return = r#"
import std.io;

fn main() {
    io.write("no-newline");
}
"#;
    check(cc, "no_nl_return", on_return, b"no-newline", b"", 0);

    let on_exit = r#"
import std.io;
import std.process;

fn main() {
    io.write("before-exit");
    io.write_err("err-before-exit");
    process.exit(3);
}
"#;
    check(
        cc,
        "no_nl_exit",
        on_exit,
        b"before-exit",
        b"err-before-exit",
        3,
    );
}
