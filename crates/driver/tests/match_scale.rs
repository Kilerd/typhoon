//! `match` at sizes no hand-written case reaches (RFC-0008 §4.4 #3, §4.8
//! #2): thousands of arms, a `|` of ten thousand alternatives, a tuple of
//! thousands of members, a `|` in each of thirty columns, and thousands of
//! arms that each test a value inside a constructor. Each program is
//! compiled for both backends, and none may run the compiler's stack out,
//! cost more than a little work per arm, alternative or column, or take
//! wasm locals in proportion to its arms; a smaller program of the same
//! shape is run on both.

mod common;

use common::run_native;
use common::wasm::{compile_and_run, is_available};

/// Compiles `source` to LLVM IR and to wasm; both must succeed.
fn compiles(name: &str, source: &str) {
    if let Err(err) = typhoon_driver::compile_to_ir(name, source) {
        panic!("{name} did not compile to LLVM IR: {err}");
    }
    if let Err(diagnostics) = typhoon_codegen_wasm::compile_to_wasm(name, source) {
        panic!("{name} did not compile to wasm: {}", diagnostics.join("\n"));
    }
}

/// Runs `source` on both backends; both must exit with 0 and print
/// `expect`. The native build is not optimized: what is measured here is
/// the compiler, not `clang`.
fn both(name: &str, source: &str, expect: &str) {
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
        format!("        {n} => {{ return {} }}", n * 7)
    });
    let source = format!(
        "fn code(n: int) -> int {{\n    match n {{\n{arms}\n        _ => {{ return -1 }}\n    }}\n}}\n\n\
         fn main() {{\n    let mut total = 0\n    for n in range({}) {{\n        total = total + code(n)\n    }}\n    print(total)\n}}\n",
        count + 1
    );
    let total: usize = (0..count).map(|n| n * 7).sum();
    (source, format!("{}\n", total - 1))
}

/// A `|` of `count` `int` literals and a fallback arm.
fn alternatives(count: usize) -> String {
    let alternatives = join(count, " | ", |n| n.to_string());
    format!(
        "fn small(n: int) -> str {{\n    match n {{\n        {alternatives} => {{ return \"small\" }}\n        _ => {{ return \"large\" }}\n    }}\n}}\n\n\
         fn main() {{\n    print(small(0), small({}), small({}), small({count}), small(-1))\n}}\n",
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
         {last_pattern} => {{ print(\"last\") }}\n\
         {first_pattern} => {{ print(\"first\") }}\n\
         {wild} => {{ print(\"other\") }}\n\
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
        "fn every(t: {tuple_ty}) -> str {{\n    match t {{\n        ({bars}) => {{ return \"all\" }}\n    }}\n}}\n\n\
         fn main() {{\n    print(every(({value})))\n}}\n"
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
        "fn kind(t: {ty}) -> str {{\n    match t {{\n        {ones} => {{ return \"ones\" }}\n        _ => {{ return \"other\" }}\n    }}\n}}\n\n\
         fn main() {{\n    print(kind({ones}), kind({zeros}), kind({last}))\n}}\n"
    )
}

#[test]
fn an_arm_that_tests_every_member_of_a_wide_tuple() {
    // Both backends read a tuple member by copying the whole tuple, so the
    // code of reading every member grows with the square of the width: the
    // LLVM IR is built for 1,000 members, and the programs run with 100,
    // which stay within the locals a wasm function may have.
    let source = every_member(1_000);
    if let Err(err) = typhoon_driver::compile_to_ir("every_member", &source) {
        panic!("every_member did not compile to LLVM IR: {err}");
    }
    both("every_member", &every_member(100), "ones other other\n");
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
        format!("        {} => {{ return {k} }}", arm(k))
    });
    format!(
        "fn code(v: {subject}) -> int {{\n    match v {{\n{arms}\n{rest}\n    }}\n}}\n\n\
         fn main() {{\n    print({probes})\n}}\n"
    )
}

/// Compiles `source` to wasm, which validates the module.
fn compiles_to_wasm(name: &str, source: &str) {
    if let Err(diagnostics) = typhoon_codegen_wasm::compile_to_wasm(name, source) {
        panic!("{name} did not compile to wasm: {}", diagnostics.join("\n"));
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
        let rest = "        Ok(_) => { return -1 }\n        Err(_) => { return -2 }";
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
        let rest = "        None => { return -2 }\n        _ => { return -1 }";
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
            "        _ => { return -1 }",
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
        "fn code(v: {ty}) -> int {{\n    match v {{\n        {} => {{ return 1 }}\n        _ => {{ return 0 }}\n    }}\n}}\n\n\
         fn main() {{\n    print(code({}), code({}))\n}}\n",
        nest("1"),
        nest("1"),
        nest("2"),
    );
    both("nested_sixty_deep", &source, "1 0\n");
}
