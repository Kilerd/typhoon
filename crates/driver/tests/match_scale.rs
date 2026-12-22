//! `match` at sizes no hand-written case reaches (RFC-0008 §4.4 #3, §4.8
//! #2): thousands of arms, a `|` of ten thousand alternatives, a tuple of
//! thousands of members, a `|` in each of thirty columns, thousands of
//! arms that each test a value inside a constructor, a payload of
//! thousands of fields that no arm names, and hundreds of bindings asked
//! about against hundreds of wide arms; wide values tested or read on the
//! many paths of a decision tree, `match`es nested in the arms of others,
//! and a thousand `match`es in one function. Each program is compiled for both backends, and none may run
//! the compiler's stack out, cost more than a little work per arm,
//! alternative or column, or take wasm locals in proportion to its arms or
//! to the members it reads, or more for its trees than were counted for
//! them; nor may a `match` be counted as costing more arm by arm than
//! lowering it so emits. A smaller program of the same shape is run on
//! both.

mod common;

use common::run_native;
use common::wasm::{compile_and_run, is_available};

/// Compiles `source` to LLVM IR and to wasm; both must succeed.
fn compiles(name: &str, source: &str) {
    if let Err(err) = typhoon_driver::compile_to_ir(name, source) {
        panic!("{name} did not compile to LLVM IR: {err}");
    }
    compiles_to_wasm(name, source);
}

/// Runs `source` on both backends; both must exit with 0 and print
/// `expect`. The native build is not optimized: what is measured here is
/// the compiler, not `clang`.
fn both(name: &str, source: &str, expect: &str) {
    trees_counted(name, source);
    let (status, stdout) = run_native(name, source, 0);
    assert_eq!(
        (status, String::from_utf8_lossy(&stdout).as_ref()),
        (0, expect),
        "{name}: native"
    );
    if !is_available() {
        return;
    }
    let wasm = compile_and_run(&format!("{name}.ty"), source)
        .unwrap_or_else(|err| panic!("{name} did not run on wasm: {err}"));
    assert_eq!(
        (wasm.status, wasm.stdout_text()),
        (0, expect),
        "{name}: wasm"
    );
}

/// `count` items made by `item`, joined by `sep`.
fn join(count: usize, sep: &str, item: impl Fn(usize) -> String) -> String {
    (0..count).map(item).collect::<Vec<_>>().join(sep)
}

/// A `match` of `count` `int` arms and a fallback, run on every arm and
/// one value past them; what it prints.
fn int_arms(count: usize) -> (String, String) {
    let arms = join(count, "\n", |n| {
        format!("        {n} => {{ return {}; }}", n * 7)
    });
    let source = format!(
        "fn code(n: int) -> int {{\n    match n {{\n{arms}\n        _ => {{ return -1; }}\n    }}\n}}\n\n\
         fn main() {{\n    let mut total = 0;\n    for n in range({}) {{\n        total = total + code(n);\n    }}\n    print(total);\n}}\n",
        count + 1
    );
    let total: usize = (0..count).map(|n| n * 7).sum();
    (source, format!("{}\n", total - 1))
}

/// A `|` of `count` `int` literals and a fallback arm.
fn alternatives(count: usize) -> String {
    let alternatives = join(count, " | ", |n| n.to_string());
    format!(
        "fn small(n: int) -> str {{\n    match n {{\n        {alternatives} => {{ return \"small\"; }}\n        _ => {{ return \"large\"; }}\n    }}\n}}\n\n\
         fn main() {{\n    print(small(0), small({}), small({}), small({count}), small(-1));\n}}\n",
        count / 2,
        count - 1
    )
}

/// A `match` on tuples of `width` members whose arms test only the ends,
/// so the checker walks every column of wildcards in between; the last
/// arm is wildcards as wide as the tuple.
fn wide_tuple(width: usize) -> String {
    let tuple = |item: &dyn Fn(usize) -> &'static str| {
        format!("({})", join(width, ", ", |i| item(i).to_string()))
    };
    let zeros = tuple(&|_| "0");
    let last = tuple(&|i| if i + 1 == width { "1" } else { "0" });
    let first = tuple(&|i| if i == 0 { "2" } else { "0" });
    let last_pattern = tuple(&|i| if i + 1 == width { "1" } else { "_" });
    let first_pattern = tuple(&|i| if i == 0 { "2" } else { "_" });
    let wild = tuple(&|_| "_");
    format!(
        "fn main() {{\n    for t in [{zeros}, {last}, {first}] {{\n        match t {{\n\
         {last_pattern} => {{ print(\"last\"); }}\n\
         {first_pattern} => {{ print(\"first\"); }}\n\
         {wild} => {{ print(\"other\"); }}\n\
         }}\n    }}\n}}\n"
    )
}

#[test]
fn thousands_of_arms() {
    let (source, _) = int_arms(5_000);
    compiles("five_thousand_arms", &source);
    let (source, expect) = int_arms(500);
    both("five_hundred_arms", &source, &expect);
}

#[test]
fn ten_thousand_alternatives() {
    compiles("ten_thousand_alternatives", &alternatives(10_000));
    both(
        "a_thousand_alternatives",
        &alternatives(1_000),
        "small small small large large\n",
    );
}

#[test]
fn a_tuple_of_three_thousand_members() {
    compiles("three_thousand_members", &wide_tuple(3_000));
    both(
        "two_hundred_members",
        &wide_tuple(200),
        "other\nlast\nfirst\n",
    );
}

#[test]
fn a_bar_in_each_of_thirty_columns() {
    const COLUMNS: usize = 30;
    let tuple_ty = format!("tuple<{}>", join(COLUMNS, ", ", |_| "bool".to_string()));
    let bars = join(COLUMNS, ", ", |_| "False | True".to_string());
    let value = join(COLUMNS, ", ", |i| {
        if i % 2 == 0 { "True" } else { "False" }.to_string()
    });
    let source = format!(
        "fn every(t: {tuple_ty}) -> str {{\n    match t {{\n        ({bars}) => {{ return \"all\"; }}\n    }}\n}}\n\n\
         fn main() {{\n    print(every(({value})));\n}}\n"
    );
    both("a_bar_in_each_of_thirty_columns", &source, "all\n");

    // Every `Ok` is covered, and `Ok` comes first: the missing `Err(_)` is
    // found without walking the ways `Ok` is covered.
    let source = format!(
        "fn only_ok(r: Result<{tuple_ty}, int>) {{\n    match r {{\n        Ok(({bars})) => {{}}\n    }}\n}}\n\n\
         fn main() {{}}\n"
    );
    let err = typhoon_driver::compile_to_ir("only_ok.ty", &source)
        .err()
        .map(|err| err.to_string())
        .unwrap_or_default();
    assert!(err.contains("missing pattern: `Err(_)`"), "{err}");
}

/// A `match` on tuples of `width` `int`s whose first arm tests every
/// member, so its test is one `and` of `width` comparisons.
fn every_member(width: usize) -> String {
    let tuple = |item: &dyn Fn(usize) -> String| format!("({})", join(width, ", ", item));
    let ty = format!("tuple<{}>", join(width, ", ", |_| "int".to_string()));
    let ones = tuple(&|_| "1".to_string());
    let zeros = tuple(&|_| "0".to_string());
    let last = tuple(&|i| if i + 1 == width { "0" } else { "1" }.to_string());
    format!(
        "fn kind(t: {ty}) -> str {{\n    match t {{\n        {ones} => {{ return \"ones\"; }}\n        _ => {{ return \"other\"; }}\n    }}\n}}\n\n\
         fn main() {{\n    print(kind({ones}), kind({zeros}), kind({last}));\n}}\n"
    )
}

/// The test of [`every_member`] on a tuple of `width` `int`s that is the
/// first member of a pair.
fn nested_member(width: usize) -> String {
    let ty = format!(
        "tuple<tuple<{}>, int>",
        join(width, ", ", |_| "int".to_string())
    );
    let ones = format!("({})", join(width, ", ", |_| "1".to_string()));
    format!(
        "fn kind(t: {ty}) -> str {{\n    match t {{\n        ({ones}, 0) => {{ return \"ones\"; }}\n        _ => {{ return \"other\"; }}\n    }}\n}}\n\n\
         fn main() {{\n    print(kind(({ones}, 0)), kind(({ones}, 1)));\n}}\n"
    )
}

#[test]
fn an_arm_that_tests_every_member_of_a_wide_tuple() {
    // A `match` reads each member of a tuple it holds in a local where the
    // local holds it, so the wasm backend takes no locals in proportion to
    // the members read: 1,000 members compile for both backends, and so do
    // 256 inside the first member of a pair, which is read once into a
    // local of its own. The programs run with 100.
    compiles("every_member", &every_member(1_000));
    compiles("nested_member", &nested_member(256));
    both("every_member", &every_member(100), "ones other other\n");
    both("nested_member", &nested_member(100), "ones other\n");
}

#[test]
fn a_payload_no_arm_names() {
    // Only `(W.A, ..., W.A)` is matched, and `W.B` carries 2,000 fields:
    // each missing value ends in `W.B(_, ..., _)`, whose fields are built
    // only for the values listed.
    const MEMBERS: usize = 2_000;
    const FIELDS: usize = 2_000;
    let fields = join(FIELDS, ", ", |_| "int".to_string());
    let ty = format!("tuple<{}>", join(MEMBERS, ", ", |_| "W".to_string()));
    let arm = format!("({})", join(MEMBERS, ", ", |_| "W.A".to_string()));
    let source = format!(
        "union W {{\n    A\n    B({fields})\n}}\n\n\
         fn f(t: {ty}) {{\n    match t {{\n        {arm} => {{}}\n    }}\n}}\n\nfn main() {{}}\n"
    );
    let err = typhoon_driver::compile_to_ir("payload.ty", &source)
        .err()
        .map(|err| err.to_string())
        .unwrap_or_default();
    let blanks = join(FIELDS, ", ", |_| "_".to_string());
    assert!(err.contains("non-exhaustive match"), "{err}");
    assert!(err.contains(&format!(", W.B({blanks}))`")), "{err}");
}

/// A `match` on a tuple of an `int`, `width` `bool`s and `width`
/// `optional`s: `count` arms `(i, True, ..., True, None, ..., None)`, then
/// the arms `rest`, then `(-1, True, ..., True, v0, ...)`, whose bindings
/// are each asked whether `None` reaches them, then `_`.
fn binds_after(count: usize, width: usize, optional: &str, rest: &str) -> String {
    let trues = join(width, ", ", |_| "True".to_string());
    let nones = join(width, ", ", |_| "None".to_string());
    let arms = join(count, "\n", |i| {
        format!("        ({i}, {trues}, {nones}) => {{ return {i}; }}")
    });
    let binds = join(width, ", ", |j| format!("v{j}"));
    let ty = format!(
        "tuple<int, {}, {}>",
        join(width, ", ", |_| "bool".to_string()),
        join(width, ", ", |_| optional.to_string())
    );
    format!(
        "fn code(t: {ty}) -> int {{\n    match t {{\n{arms}\n{rest}        (-1, {trues}, {binds}) => {{ return -1; }}\n        _ => {{ return -2; }}\n    }}\n}}\n\nfn main() {{}}\n"
    )
}

#[test]
fn arms_that_share_many_positions_with_later_queries() {
    // 300 arms on 200 `bool`s and 200 `bool | None`s, and one, `(-1, True,
    // ..., True, True, None, ...)`, that agrees with the arm of bindings
    // after it: each binding is asked whether `None` reaches it, sharing a
    // different set of positions with the 300 arms. A view of the arms by
    // each set would cost more than the checks may take, so the arms are
    // scanned, each until its first member differs.
    const WIDTH: usize = 200;
    let trues = join(WIDTH, ", ", |_| "True".to_string());
    let nones = join(WIDTH - 1, ", ", |_| "None".to_string());
    let agrees = format!("        (-1, {trues}, True, {nones}) => {{ return -3; }}\n");
    compiles("shared", &binds_after(300, WIDTH, "bool | None", &agrees));
}

#[test]
fn the_bindings_of_an_arm_no_earlier_arm_meets() {
    // No earlier arm agrees with `(-1, True, ..., True, v0, ..., v999)`,
    // so none can match it with `None` at a binding either, and its 1,000
    // bindings are not asked about one by one, which would cost more than
    // the checks may take. A wasm function takes no parameter of 3,001
    // slots, so only the LLVM IR is built.
    let source = binds_after(10, 1_000, "int | None", "");
    if let Err(err) = typhoon_driver::compile_to_ir("unmet", &source) {
        panic!("unmet did not compile to LLVM IR: {err}");
    }
    arm_by_arm_counted("unmet", &source);
}

#[test]
fn the_missing_values_of_a_wide_tuple() {
    // Only `(True, ..., True)` is matched: the missing values start
    // `(False, _, ...)`, `(True, False, _, ...)` and so on, each found down
    // a path through every column.
    const WIDTH: usize = 3_000;
    let ty = format!("tuple<{}>", join(WIDTH, ", ", |_| "bool".to_string()));
    let trues = format!("({})", join(WIDTH, ", ", |_| "True".to_string()));
    let source = format!(
        "fn f(t: {ty}) {{\n    match t {{\n        {trues} => {{}}\n    }}\n}}\n\nfn main() {{}}\n"
    );
    let blanks = |n: usize| join(n, ", ", |_| "_".to_string());
    let first = format!("`(False, {})`", blanks(WIDTH - 1));
    let second = format!("`(True, False, {})`", blanks(WIDTH - 2));
    let native = typhoon_driver::compile_to_ir("missing.ty", &source)
        .err()
        .map(|err| err.to_string())
        .unwrap_or_default();
    let wasm = typhoon_codegen_wasm::compile_to_wasm("missing.ty", &source)
        .err()
        .map(|diagnostics| diagnostics.join("\n"))
        .unwrap_or_default();
    for err in [native, wasm] {
        assert!(err.contains("non-exhaustive match"), "{err}");
        assert!(
            err.contains(&format!("missing patterns: {first}, {second}, ")),
            "{err}"
        );
        assert!(err.contains(", and more"), "{err}");
    }
}

/// A `match` on a `subject` whose `count` arms each return `k` for the
/// pattern `arm(k)`, followed by the arms `rest`; `main` prints what
/// `code` returns for each of `probes`.
fn inside(
    subject: &str,
    count: usize,
    arm: &dyn Fn(usize) -> String,
    rest: &str,
    probes: &str,
) -> String {
    let arms = join(count, "\n", |k| {
        format!("        {} => {{ return {k}; }}", arm(k))
    });
    format!(
        "fn code(v: {subject}) -> int {{\n    match v {{\n{arms}\n{rest}\n    }}\n}}\n\n\
         fn main() {{\n    print({probes});\n}}\n"
    )
}

/// Compiles `source` to wasm, which validates the module.
fn compiles_to_wasm(name: &str, source: &str) {
    if let Err(diagnostics) = typhoon_codegen_wasm::compile_to_wasm(name, source) {
        panic!("{name} did not compile to wasm: {}", diagnostics.join("\n"));
    }
    trees_counted(name, source);
}

/// Checks that the trees of each function of `source` take no more wasm
/// locals than were counted for them, and that no `match` of it was
/// counted as costing more arm by arm than lowering it so emits.
fn trees_counted(name: &str, source: &str) {
    if let Err(diagnostics) = typhoon_codegen_wasm::tree_locals_of(name, source) {
        panic!("{name}: {}", diagnostics.join("\n"));
    }
    arm_by_arm_counted(name, source);
}

/// Checks that no `match` of `source` was counted as costing more arm by
/// arm than lowering it so emits.
fn arm_by_arm_counted(name: &str, source: &str) {
    match typhoon_sema::arm_by_arm(|| typhoon_driver::compile_to_ir(name, source)) {
        (Err(err), _) => panic!("{name} did not compile to LLVM IR: {err}"),
        (Ok(_), Err(over)) => {
            panic!("{name}: counted as costing more arm by arm than it emits: {over:?}")
        }
        (Ok(_), Ok(_)) => {}
    }
}

// Each arm below tests the payload of an `Ok`, the `int` of an `int | None`
// or the first member of a pair. The wasm backend copies a value into
// locals of its own each time it reads a part of it, so the part, and the
// tag that tells its constructors apart, are read once before the arms
// rather than once per arm.

#[test]
fn ten_thousand_arms_inside_ok() {
    let source = |count: usize| {
        let probes = format!(
            "code(Ok(0)), code(Ok({})), code(Ok({count})), code(Err(\"e\"))",
            count - 1
        );
        let rest = "        Ok(_) => { return -1; }\n        Err(_) => { return -2; }";
        inside(
            "Result<int, str>",
            count,
            &|k| format!("Ok({k})"),
            rest,
            &probes,
        )
    };
    compiles_to_wasm("ok_arms", &source(10_000));
    both("few_ok_arms", &source(100), "0 99 -1 -2\n");
}

#[test]
fn fifteen_thousand_arms_on_an_optional() {
    let source = |count: usize| {
        let probes = format!("code(0), code({}), code({count}), code(None)", count - 1);
        let rest = "        None => { return -2; }\n        _ => { return -1; }";
        inside("int | None", count, &|k| k.to_string(), rest, &probes)
    };
    compiles_to_wasm("optional_arms", &source(15_000));
    both("few_optional_arms", &source(100), "0 99 -1 -2\n");
}

#[test]
fn thirty_thousand_arms_on_a_pair() {
    let source = |count: usize| {
        let probes = format!("code((0, 5)), code(({}, 5)), code(({count}, 5))", count - 1);
        inside(
            "tuple<int, int>",
            count,
            &|k| format!("({k}, _)"),
            "        _ => { return -1; }",
            &probes,
        )
    };
    compiles_to_wasm("pair_arms", &source(30_000));
    both("few_pair_arms", &source(100), "0 99 -1\n");
}

#[test]
fn a_pattern_nested_sixty_deep() {
    // `Ok(Ok(...Ok(1)...))`: every level is tested, and its payload read,
    // once; read from the subject at each level, the copies would grow
    // with the cube of the depth.
    const DEPTH: usize = 60;
    let ty = (0..DEPTH).fold("int".to_string(), |inner, _| {
        format!("Result<{inner}, str>")
    });
    let nest = |inner: &str| (0..DEPTH).fold(inner.to_string(), |inner, _| format!("Ok({inner})"));
    let source = format!(
        "fn code(v: {ty}) -> int {{\n    match v {{\n        {} => {{ return 1; }}\n        _ => {{ return 0; }}\n    }}\n}}\n\n\
         fn main() {{\n    print(code({}), code({}));\n}}\n",
        nest("1"),
        nest("1"),
        nest("2"),
    );
    both("nested_sixty_deep", &source, "1 0\n");
}

// A decision tree tests and reads a part of the subject on each path that
// reaches it, and the wasm backend copies a value it tests or reads a part
// of, unless the value is a tuple or a scalar. Each program below would
// take such a copy, or a field, on hundreds of paths; its trees must stay
// within the wasm locals of one function, or it is lowered arm by arm.

/// `count` copies of `item`, joined by `, `.
fn repeat(count: usize, item: &str) -> String {
    join(count, ", ", |_| item.to_string())
}

/// A `match` whose first arm tests `columns` `int`s for `0 | 1`, then the
/// last member, of type `last_ty`, against `last`, returning `value`; the
/// last arm returns `-1`. `main` prints the `match` on each of `probes`.
fn forked(columns: usize, last_ty: &str, last: &str, value: &str, probes: &[String]) -> String {
    let ints = repeat(columns, "int");
    let forks = repeat(columns, "0 | 1");
    let calls = probes
        .iter()
        .map(|probe| format!("f({probe})"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "fn f(p: tuple<{ints}, {last_ty}>) -> int {{\n    match p {{\n        ({forks}, {last}) => {{ return {value}; }}\n        _ => {{ return -1; }}\n    }}\n}}\n\n\
         fn main() {{\n    print({calls});\n}}\n"
    )
}

/// A tuple literal of `width` `int`s, the first `first` and the rest `0`.
fn ints_literal(width: usize, first: i64) -> String {
    let rest = repeat(width - 1, "0");
    format!("({first}, {rest})")
}

#[test]
fn a_wide_payload_read_past_many_forks() {
    // A tuple of 256 `int`s, read on each of the 256 paths of the first
    // eight columns, would take 65,536 wasm locals.
    let source = |width: usize| {
        let wide = format!("tuple<{}>", repeat(width, "int"));
        let probes = [
            format!("(0, 1, 0, 1, 0, 1, 0, 1, ({}, 0))", ints_literal(width, 5)),
            format!("(2, 0, 0, 0, 0, 0, 0, 0, ({}, 0))", ints_literal(width, 5)),
        ];
        forked(8, &format!("tuple<{wide}, int>"), "(x, _)", "x[0]", &probes)
    };
    compiles_to_wasm("wide_payload_forks", &source(256));
    both("narrow_payload_forks", &source(4), "5 -1\n");
}

#[test]
fn a_wide_optional_tested_past_many_forks() {
    // A tuple of 128 `int`s or `None`, tested on each of the 512 paths of
    // the first nine columns, would take 66,048 wasm locals.
    let source = |width: usize| {
        let optional = format!("tuple<{}> | None", repeat(width, "int"));
        let probes = [
            "(0, 1, 0, 1, 0, 1, 0, 1, 0, None)".to_string(),
            format!("(0, 0, 0, 0, 0, 0, 0, 0, 0, {})", ints_literal(width, 1)),
        ];
        forked(9, &optional, "None", "1", &probes)
    };
    compiles_to_wasm("wide_optional_forks", &source(128));
    both("narrow_optional_forks", &source(4), "1 -1\n");
}

#[test]
fn a_wide_optional_tested_under_each_of_hundreds_of_cases() {
    // `(k, None)`: each case of the `int` tests the optional, a tuple of
    // 128 `int`s or `None`, which 400 copies of would take 51,600 wasm
    // locals.
    let source = |count: usize, width: usize| {
        let optional = format!("tuple<{}> | None", repeat(width, "int"));
        let probes = format!(
            "code((0, None)), code(({}, None)), code((0, {}))",
            count - 1,
            ints_literal(width, 1)
        );
        inside(
            &format!("tuple<int, {optional}>"),
            count,
            &|k| format!("({k}, None)"),
            "        _ => { return -1; }",
            &probes,
        )
    };
    compiles_to_wasm("optional_cases", &source(400, 128));
    both("few_optional_cases", &source(8, 4), "0 7 -1\n");
}

#[test]
fn matches_nested_sixty_deep_in_their_first_arms() {
    // Each `match` tests 31 `bool`s one after another, so its tree nests
    // 31 deep, and the next `match` runs inside its first arm.
    const LEVELS: usize = 60;
    let all_true = format!("({})", repeat(31, "True"));
    let mut body = "return 1;".to_string();
    for _ in 0..LEVELS {
        body = format!("match t {{\n{all_true} => {{\n{body}\n}}\n_ => {{ return 0; }}\n}}");
    }
    let one_false = format!("(False, {})", repeat(30, "True"));
    let source = format!(
        "fn f(t: tuple<{}>) -> int {{\n{body}\n}}\n\nfn main() {{\n    print(f({all_true}), f({one_false}));\n}}\n",
        repeat(31, "bool")
    );
    both("nested_matches", &source, "1 0\n");
}

#[test]
fn a_thousand_matches_of_two_arms_in_one_function() {
    // `(100, 100, _, _)`, then 64 `(i, j, _, _)` and `_` in one arm: arm by
    // arm only the first arm is tested, while each tree tests the 64 pairs.
    // The trees of a function share 4,096 nodes, so most of the 1,024
    // `match`es are tested arm by arm.
    let source = |copies: usize| {
        let pairs = join(64, " | ", |k| format!("({}, {}, _, _)", k / 8, k % 8));
        let one = format!(
            "    match t {{\n        (100, 100, _, _) => {{ r = r + 7; }}\n        {pairs} | _ => {{ r = r + 1; }}\n    }}\n"
        );
        format!(
            "fn f(t: tuple<int, int, int, int>) -> int {{\n    let mut r = 0;\n{}    return r;\n}}\n\n\
             fn main() {{\n    print(f((0, 1, 2, 3)), f((100, 100, 3, 3)));\n}}\n",
            one.repeat(copies)
        )
    };
    compiles_to_wasm("many_matches", &source(1_024));
    both("few_matches", &source(4), "4 28\n");
}
