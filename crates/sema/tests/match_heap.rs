//! What checking a `match` takes from the heap, measured from its source
//! text to the end of its checks (RFC-0008 §4.4 #3), on each shape that
//! once took more than its source and the limit account for: a wide tuple
//! whose arms share many positions with a binding arm; a `|` of 50,000
//! equal literals; a payload of 10,000 fields that no arm names; 10,000
//! alternatives that each leave out 9,999 named fields; 30,000 arms that
//! each declare a local; a 64 KiB name repeated in the help of 10,000
//! unreachable arms; a 1 MiB `str` literal; 10,000 arms naming a variant
//! that an enum of 10,000 does not have, or a field that a variant of 16
//! long names does not have; the 10,000 fields of a variant written last
//! first, and in order; alternatives with `..` over long field names; a
//! tuple that holds two of a tuple, thirty-one deep; a tuple of 100,000
//! members that 2,000 `match`es read; a missing value that names a union of
//! a 96 KiB name in each of 1,024 columns; and patterns that name such a
//! union 1,024 times.
//!
//! This is an empirical bound on the shapes known to stress the checks,
//! not a proof that no other shape exceeds it: the peak of the heap is at
//! most [`PER_SOURCE_BYTE`] bytes for each byte of source, for the tokens,
//! the syntax tree and the checked program, plus what the checks of one
//! `match` may pay for out of their budget, and a constant.

#[path = "../src/matching/usefulness/tests/heap.rs"]
mod heap;
#[path = "common/source.rs"]
mod source;

use heap::Heap;
use source::join;
use typhoon_diag::{Diagnostics, FileId};

/// The heap a byte of source may take, in bytes: its tokens, its syntax
/// tree, the checked program, and what checking a `match` keeps for each
/// arm (its lowered tests and locals). Of the programs below, those of a
/// megabyte of source or more, where the source and not what the checks
/// pay for decides the heap, take at most 159 bytes per byte at the peak,
/// all their checks included (the 30,000 arms). 256 leaves room for that
/// to grow by half, and is far below the 1,004 bytes per byte that the
/// 30,000 arms took when each arm's state was kept to the end.
const PER_SOURCE_BYTE: usize = 256;
/// What all the checks of a program may allocate over time, in bytes for
/// each byte of source, beyond what they pay for. The alternatives with
/// `..` below allocate 13 per byte; listing the names each leaves out, as
/// the error of a pattern without `..` does, took 706.
const ALLOCATED_PER_SOURCE_BYTE: usize = 64;
/// The limit of the checks of one `match`, in steps, each word they pay
/// for one of them (RFC-0008 §4.4 #3).
const LIMIT: usize = 10_000_000;
/// The bytes the checks may hold for what they paid for: each word paid
/// for may be held twice, while a list that grows is copied to its next
/// block.
const PAID: usize = 2 * 8 * LIMIT;
/// The bytes of everything that does not grow with the source: a program
/// of only `main` takes 16 KB at the peak.
const FIXED: usize = 1 << 20;

/// Parses and checks `src`, with the `main` every program needs, measuring
/// the heap from its text to the end of the checks: the messages of its
/// diagnostics, and the heap.
fn check(src: &str) -> (Vec<String>, Heap) {
    let src = format!("{src}\nfn main() {{}}\n");
    let ((messages, checked), heap) = heap::measure(|| {
        let file = FileId(0);
        let mut diags = Diagnostics::new();
        let module = typhoon_parser::parse_module(file, &src, &mut diags);
        assert!(!diags.has_errors(), "the test program must parse");
        let program = typhoon_sema::check_module(&module, file, &mut diags);
        let messages: Vec<String> = diags.iter().map(|d| d.message.clone()).collect();
        (messages, program.is_some())
    });
    let bound = PER_SOURCE_BYTE * src.len() + PAID + FIXED;
    eprintln!(
        "{} bytes of source: {} allocated, {} at the peak, bound {bound}",
        src.len(),
        heap.allocated,
        heap.peak
    );
    assert!(
        heap.peak <= bound,
        "{heap:?} for {} bytes of source, past {bound}",
        src.len()
    );
    assert_eq!(checked, messages.is_empty(), "{:?}", distinct(&messages));
    (messages, heap)
}

/// The messages `messages` is made of, once each, in order.
fn distinct(messages: &[String]) -> Vec<&str> {
    let mut seen: Vec<&str> = Vec::new();
    for message in messages {
        if !seen.contains(&message.as_str()) {
            seen.push(message);
        }
    }
    seen
}

const TOO_COMPLEX: &str = "this `match` is too complex to check";

#[test]
fn a_program_of_only_main() {
    // What does not grow with the source, which `FIXED` bounds.
    let (messages, heap) = check("");
    assert!(messages.is_empty(), "{:?}", distinct(&messages));
    assert!(heap.peak <= FIXED, "{heap:?}, past {FIXED}");
}

#[test]
fn a_wide_tuple_whose_arms_share_positions_with_a_binding_arm() {
    // `(i, True, ..., None, ...)` for each `i`, on a tuple of 961 members,
    // then `(-1, True, ..., v0, ..., v479)`, whose bindings no earlier arm
    // meets.
    const ARMS: usize = 200;
    const WIDTH: usize = 480;
    let trues = join(WIDTH, ", ", |_| "True".to_string());
    let nones = join(WIDTH, ", ", |_| "None".to_string());
    let ty = format!(
        "tuple<int, {}, {}>",
        join(WIDTH, ", ", |_| "bool".to_string()),
        join(WIDTH, ", ", |_| "int | None".to_string())
    );
    let arms = join(ARMS, "\n", |i| {
        format!("        ({i}, {trues}, {nones}) => {{ return {i}; }}")
    });
    let binds = join(WIDTH, ", ", |k| format!("v{k}"));
    let src = format!(
        "fn code(t: {ty}) -> int {{\n    match t {{\n{arms}\n        (-1, {trues}, {binds}) => {{ return -1; }}\n        _ => {{ return -2; }}\n    }}\n}}\n"
    );
    let (messages, _) = check(&src);
    assert!(messages.is_empty(), "{:?}", distinct(&messages));
}

#[test]
fn fifty_thousand_equal_literals() {
    let zeros = join(50_000, " | ", |_| "0".to_string());
    let src = format!(
        "fn f(n: int) {{\n    match n {{\n        {zeros} => {{}}\n        _ => {{}}\n    }}\n}}\n"
    );
    let (messages, _) = check(&src);
    assert_eq!(messages.len(), 49_999);
    assert_eq!(distinct(&messages), ["unreachable pattern in `|`"]);
}

#[test]
fn a_payload_of_ten_thousand_fields_no_arm_names() {
    const MEMBERS: usize = 10_000;
    const FIELDS: usize = 10_000;
    let fields = join(FIELDS, ", ", |_| "int".to_string());
    let ty = join(MEMBERS, ", ", |_| "E".to_string());
    let arm = join(MEMBERS, ", ", |_| "E.A".to_string());
    let src = format!(
        "union E {{\n    A\n    B({fields})\n}}\n\nfn f(t: tuple<{ty}>) {{\n    match t {{\n        ({arm}) => {{}}\n    }}\n}}\n"
    );
    let (messages, _) = check(&src);
    assert_eq!(messages, ["non-exhaustive match"]);
}

#[test]
fn ten_thousand_alternatives_that_leave_out_named_fields() {
    // Each `E.V(k=i, ..)` leaves out 9,999 fields, whose wildcards would
    // take a word each for every alternative.
    const FIELDS: usize = 10_000;
    const ALTERNATIVES: usize = 10_000;
    let fields = join(FIELDS - 1, ", ", |i| format!("f{i}: int"));
    let alternatives = join(ALTERNATIVES, " | ", |i| format!("E.V(k={i}, ..)"));
    let src = format!(
        "union E {{\n    V(k: int, {fields})\n}}\n\nfn f(e: E) {{\n    match e {{\n        {alternatives} => {{}}\n        _ => {{}}\n    }}\n}}\n"
    );
    let (messages, _) = check(&src);
    assert_eq!(messages, [TOO_COMPLEX]);
}

#[test]
fn thirty_thousand_arms_that_each_declare_a_local() {
    // The state each arm leaves is joined as it is checked, over the
    // locals before the `match`, rather than kept, each as long as all the
    // locals declared before it.
    let arms = join(30_000, "\n", |i| {
        format!("        ({i}, _) => {{ let t = 0; }}")
    });
    let src = format!(
        "fn f(p: tuple<int, int>) {{\n    match p {{\n{arms}\n        _ => {{}}\n    }}\n}}\n"
    );
    let (messages, _) = check(&src);
    assert!(messages.is_empty(), "{:?}", distinct(&messages));
}

#[test]
fn a_long_name_in_the_help_of_many_unreachable_arms() {
    // A catch-all binding named like a variant: each of the 10,000 arms
    // after it is unreachable, and its help names the binding twice.
    let name = format!("R{}", "x".repeat((64 << 10) - 1));
    let arms = join(10_000, "\n", |_| "        _ => {}".to_string());
    let src = format!(
        "union Color {{\n    {name}\n    Blue\n}}\n\nfn f(c: Color) {{\n    match c {{\n        {name} => {{}}\n{arms}\n    }}\n}}\n"
    );
    let (messages, _) = check(&src);
    assert_eq!(messages, [TOO_COMPLEX]);
}

#[test]
fn a_one_mebibyte_str_literal() {
    let text = "x".repeat(1 << 20);
    let src = format!(
        "fn f(s: str) {{\n    match s {{\n        \"{text}\" => {{}}\n        _ => {{}}\n    }}\n}}\n"
    );
    let (messages, _) = check(&src);
    assert!(messages.is_empty(), "{:?}", distinct(&messages));
}

#[test]
fn a_one_mebibyte_str_literal_past_many_forks() {
    // Nine columns of `0 | 1` before it: a decision tree would test it on
    // each of 512 paths, with a copy of it on each.
    let text = "x".repeat(1 << 20);
    let forks = ["0 | 1"; 9].join(", ");
    let ints = ["int"; 9].join(", ");
    let src = format!(
        "fn f(p: tuple<{ints}, str>) {{\n    match p {{\n        ({forks}, \"{text}\") => {{}}\n        _ => {{}}\n    }}\n}}\n"
    );
    let (messages, _) = check(&src);
    assert!(messages.is_empty(), "{:?}", distinct(&messages));
}

#[test]
fn a_tuple_of_two_of_the_last_thirty_one_deep() {
    // `v31` holds 2^31 `int`s in 32 tuple types: the wasm slots of the
    // field `x` are counted a type at a time, up to the bound of a
    // function's trees, not listed one by one.
    let lets = join(31, "\n", |i| format!("    let v{} = (v{i}, v{i});", i + 1));
    let src = format!(
        "fn f() {{\n    let v0 = 0;\n{lets}\n    match v31 {{\n        (x, _) => {{}}\n    }}\n}}\n"
    );
    let (messages, _) = check(&src);
    assert!(messages.is_empty(), "{:?}", distinct(&messages));
}

#[test]
fn a_wide_tuple_read_by_many_matches() {
    // Each `match` would read `w`, a tuple of 100,000 `int`s, into a local
    // of its tree, which is too wide for one: every `match` is lowered arm
    // by arm. Each tree counts the wasm slots of its type only up to one
    // past the bound of a function's trees. Counting every member, with a
    // list of them all, took 0.8 MB for each tree.
    const MEMBERS: usize = 100_000;
    const MATCHES: usize = 2_000;
    let ints = join(MEMBERS, ", ", |_| "int".to_string());
    let one = "    match p {\n        (0, w) => {}\n        _ => {}\n    }";
    let src = format!(
        "fn f(p: tuple<int, tuple<{ints}>>) {{\n{}\n}}\n",
        join(MATCHES, "\n", |_| one.to_string())
    );
    let (messages, heap) = check(&src);
    assert!(messages.is_empty(), "{:?}", distinct(&messages));
    let bound = ALLOCATED_PER_SOURCE_BYTE * src.len() + 2 * PAID + FIXED;
    assert!(heap.allocated <= bound, "{heap:?}, past {bound}");
}

#[test]
fn ten_thousand_arms_that_name_a_variant_the_enum_does_not_have() {
    // Each error lists the 10,000 variants the enum has.
    const VARIANTS: usize = 10_000;
    let variants = join(VARIANTS, "\n", |i| format!("    V{i}"));
    let arms = join(10_000, "\n", |_| "        E.Nope => {}".to_string());
    let src = format!(
        "union E {{\n{variants}\n}}\n\nfn f(e: E) {{\n    match e {{\n{arms}\n        _ => {{}}\n    }}\n}}\n"
    );
    let (messages, _) = check(&src);
    assert_eq!(messages, [TOO_COMPLEX]);
}

#[test]
fn ten_thousand_arms_that_name_a_field_the_variant_does_not_have() {
    // Each error lists the fields the variant has: 16 names of 4 KiB,
    // which the search of 16 fields for the name does not pay for.
    let fields = join(16, ", ", |i| format!("f{i}{}: int", "x".repeat(4 << 10)));
    let arms = join(10_000, "\n", |_| "        E.V(nope=0) => {}".to_string());
    let src = format!(
        "union E {{\n    V({fields})\n}}\n\nfn f(e: E) {{\n    match e {{\n{arms}\n        _ => {{}}\n    }}\n}}\n"
    );
    let (messages, _) = check(&src);
    assert_eq!(messages, [TOO_COMPLEX]);
}

/// The fields of the variant of [`every_field_of_a_wide_variant`].
const WIDE_FIELDS: usize = 10_000;

/// A variant of [`WIDE_FIELDS`] fields, and a `match` whose first arm
/// writes every one of them, the `k`th written being `f{order(k)}`.
fn every_field_of_a_wide_variant(order: impl Fn(usize) -> usize) -> String {
    let fields = join(WIDE_FIELDS, ", ", |i| format!("f{i}: int"));
    let written = join(WIDE_FIELDS, ", ", |k| format!("f{}=0", order(k)));
    format!(
        "union E {{\n    V({fields})\n}}\n\nfn f(e: E) {{\n    match e {{\n        E.V({written}) => {{}}\n        _ => {{}}\n    }}\n}}\n"
    )
}

#[test]
fn the_fields_of_a_wide_variant_written_in_order() {
    // Each field is found right after the one before it, with no search,
    // so the 10,000 of them are checked well within the limit.
    let (messages, _) = check(&every_field_of_a_wide_variant(|k| k));
    assert!(messages.is_empty(), "{:?}", distinct(&messages));
}

#[test]
fn the_fields_of_a_wide_variant_written_last_first() {
    // Each field is looked for among all 10,000 from the start: the search
    // is paid for, and so many of them are more than the limit.
    let src = every_field_of_a_wide_variant(|k| WIDE_FIELDS - 1 - k);
    let (messages, _) = check(&src);
    assert_eq!(messages, [TOO_COMPLEX]);
}

#[test]
fn alternatives_with_rest_list_no_missing_fields() {
    // `E.V(n0=i, ..)` over 1,000 fields of 4 KiB names: the names the
    // pattern leaves out are listed only for the error of a pattern without
    // `..`, so what all the checks take over time stays within a constant
    // per byte of source and what they pay for. Listing them for each of
    // the 300 alternatives would take 1.2 GB.
    const FIELDS: usize = 1_000;
    const ALTERNATIVES: usize = 300;
    let name = |i: usize| format!("n{i}{}", "x".repeat(4 << 10));
    let fields = join(FIELDS, ", ", |i| format!("{}: int", name(i)));
    let first = name(0);
    let alternatives = join(ALTERNATIVES, " | ", |i| format!("E.V({first}={i}, ..)"));
    let src = format!(
        "union E {{\n    V({fields})\n}}\n\nfn f(e: E) {{\n    match e {{\n        {alternatives} => {{}}\n        _ => {{}}\n    }}\n}}\n"
    );
    let (messages, heap) = check(&src);
    assert!(messages.is_empty(), "{:?}", distinct(&messages));
    let bound = ALLOCATED_PER_SOURCE_BYTE * src.len() + 2 * PAID + FIXED;
    assert!(heap.allocated <= bound, "{heap:?}, past {bound}");
}

/// A method of a union whose name is `name`, which its patterns write as
/// `Self`, with `body` as its own.
fn in_a_long_union(name: &str, body: &str) -> String {
    format!(
        "union {name} {{\n    A(int)\n    B(int)\n}}\n\nimpl {name} {{\n    fn f(self) {{\n{body}    }}\n}}\n"
    )
}

#[test]
fn missing_values_that_repeat_a_long_name() {
    // The three missing values listed would name the union 3,000 times:
    // 288 MB of text, which is measured and not made.
    const WIDTH: usize = 1024;
    let name = format!("U{}", "x".repeat((96 << 10) - 1));
    let selves = join(WIDTH, ", ", |_| "self".to_string());
    let pats = join(WIDTH, ", ", |_| "Self.A(_)".to_string());
    let body = format!(
        "        let t = ({selves});\n        match t {{\n            ({pats}) => {{}}\n        }}\n"
    );
    let (messages, heap) = check(&in_a_long_union(&name, &body));
    assert_eq!(messages, [TOO_COMPLEX]);
    // The text alone would have been more than twice this.
    assert!(heap.peak < 128 << 20, "{heap:?}");
}

#[test]
fn patterns_that_match_make_no_path_of_a_long_name() {
    // The path of each pattern would be 96 MB over time.
    const ARMS: usize = 1024;
    let name = format!("U{}", "x".repeat((96 << 10) - 1));
    let arms = join(ARMS, "\n", |i| format!("            Self.A({i}) => {{}}"));
    let body = format!("        match self {{\n{arms}\n            _ => {{}}\n        }}\n");
    let src = in_a_long_union(&name, &body);
    let (messages, heap) = check(&src);
    assert!(messages.is_empty(), "{:?}", distinct(&messages));
    assert!(heap.allocated < 64 << 20, "{heap:?}");
}
