use typhoon_diag::{Diagnostics, FileId};

use super::{Cursor, MAX_DEPTH, MAX_UNITS, scan};

/// The text of `src` with a `;` at every insert, and the hand items as
/// `(line, what)`.
fn migrate(src: &str) -> (String, Vec<(usize, &'static str)>) {
    let mut diags = Diagnostics::new();
    let module = typhoon_parser::parse_module(FileId(0), src, &mut diags);
    assert!(!diags.has_errors(), "{src:?} does not parse");
    let found = scan(&module, src);
    let mut out = src.to_string();
    for &at in found.inserts.iter().rev() {
        out.insert(at, ';');
    }
    let hand = found
        .hand
        .iter()
        .map(|item| (src[..item.at].lines().count().max(1), item.what))
        .collect();
    (out, hand)
}

/// Every kind of statement and bodiless declaration, without `;`.
const OLD: &str = "\
import std.env
const N: int = 1

trait T {
    fn f(self) -> int
    fn g(self) {
        print(1)
    }
}

extern libc {
    fn abs(n: c_int) -> c_int
}

fn main() {
    let x = 1  # a comment stays after the `;`
    let y: int
    y = 2
    x += 1
    let (a, b) = 1,
    if x > 0 { return }
    while True {
        break
    }
    for i in xs {
        continue
    }
    match x {
        _ => {
            f(
                1,
            )
        }
    }
    return a, b
}
";

/// [`OLD`] as the rewriter leaves it.
const NEW: &str = "\
import std.env;
const N: int = 1;

trait T {
    fn f(self) -> int;
    fn g(self) {
        print(1);
    }
}

extern libc {
    fn abs(n: c_int) -> c_int;
}

fn main() {
    let x = 1;  # a comment stays after the `;`
    let y: int;
    y = 2;
    x += 1;
    let (a, b) = 1,;
    if x > 0 { return; }
    while True {
        break;
    }
    for i in xs {
        continue;
    }
    match x {
        _ => {
            f(
                1,
            );
        }
    }
    return a, b;
}
";

#[test]
fn every_simple_statement_and_bodiless_declaration_gets_a_semicolon() {
    let (out, hand) = migrate(OLD);
    assert_eq!(out, NEW);
    assert!(hand.is_empty(), "{hand:?}");
    // A second run adds nothing.
    assert_eq!(migrate(&out).0, NEW);
}

#[test]
fn a_statement_that_has_its_semicolon_is_left_alone() {
    let src = "fn main() {\n    x = 1 ;\n    y = 2\n}\n";
    assert_eq!(migrate(src).0, "fn main() {\n    x = 1 ;\n    y = 2;\n}\n");
}

#[test]
fn a_postfix_that_starts_a_line_inside_brackets_is_a_hand_item() {
    // `tests/run/brace_syntax.ty:99-100`: the generic call continues on the
    // next line only because the old parser skips line breaks in brackets.
    let src = "fn main() {\n    print((id<int>\n        (42)))\n    print(xs\n        [0])\n}\n";
    let (_, hand) = migrate(src);
    assert_eq!(
        hand,
        [
            (3, "a generic call's `(` starts a line"),
            (5, "an index's `[` starts a line"),
        ]
    );
}

#[test]
fn a_comparison_chain_split_after_its_lt_is_a_hand_item() {
    // Outside brackets the old parser stops speculating at the line break,
    // so this is `a < b > (c)`; `tests/run/brace_syntax.ty:97-98` keeps
    // `<b>` on one line and is not reported.
    let src = "fn main() {\n    let r = a <\n        b > (c)\n    let s = a<b>\n(c)\n    print(a >\n        (c))\n}\n";
    let (_, hand) = migrate(src);
    assert_eq!(
        hand,
        [(
            2,
            "a comparison chain split across lines becomes a generic call"
        )]
    );
}

const CHAIN: &str = "a comparison chain split across lines becomes a generic call";

#[test]
fn generic_speculation_starts_at_each_candidate_name() {
    // The second `<` of `0 < a < b > (c)` follows `a`; a bare tuple's `,`
    // inside the brackets is a type list's; `(a)` cannot take type
    // arguments, as `crates/parser/src/exprs.rs` rules.
    let src = "fn main() {\n    let r = 0 < a <\n        b > (c)\n    let t = a <\n        b, c > (d)\n    \
               let u = (a) <\n        b > (c)\n}\n";
    let (_, hand) = migrate(src);
    assert_eq!(hand, [(2, CHAIN), (4, CHAIN)]);
}

/// `let t = a <` and, on the next line, `n` names, `>`, and `(d)`: a bare
/// tuple to the old parser and a generic call to the strict one.
fn long_chain(n: usize) -> String {
    let names: Vec<String> = (0..n).map(|i| format!("b{i}")).collect();
    format!(
        "fn main() {{\n    let t = a <\n        {} > (d)\n}}\n",
        names.join(", ")
    )
}

const TOO_LONG: &str = "a comparison chain split across lines is too long to judge";

#[test]
fn a_long_type_list_is_read_to_its_end() {
    // 256 names put the `(` at the 513th unit after the `<`.
    let (_, hand) = migrate(&long_chain(256));
    assert_eq!(hand, [(2, CHAIN)]);
}

#[test]
fn speculation_past_its_limit_is_reported_to_be_checked() {
    // `n` names, their `,`, the `>`, and the `(` are 2n + 1 units.
    let n = (MAX_UNITS - 1) / 2;
    let (_, hand) = migrate(&long_chain(n));
    assert_eq!(hand, [(2, CHAIN)]);
    let (_, hand) = migrate(&long_chain(n + 1));
    assert_eq!(hand, [(2, TOO_LONG)]);
}

/// The construct of each hand item of `src`.
fn constructs(src: &str) -> Vec<String> {
    let mut diags = Diagnostics::new();
    let module = typhoon_parser::parse_module(FileId(0), src, &mut diags);
    scan(&module, src)
        .hand
        .into_iter()
        .map(|item| item.text)
        .collect()
}

#[test]
fn a_hand_item_of_a_generic_call_covers_the_whole_call() {
    // Past the `,` of the bare tuple the old parser reads, to the `)`.
    let src = "fn main() {\n    let t = a <\n        b, c > (d)\n}\n";
    assert_eq!(constructs(src), ["a <\n        b, c > (d)"]);
    // A list too long to judge covers its whole statement.
    let long = long_chain((MAX_UNITS - 1) / 2 + 1);
    let statement = long.lines().skip(1).take(2).collect::<Vec<_>>().join("\n");
    assert_eq!(constructs(&long), [statement.trim_start()]);
}

#[test]
fn nesting_past_its_limit_is_reported_to_be_checked() {
    // What follows the `<` of `a <`: `n` nested lists, the outer `>`, and
    // `(d)`.
    let speculate = |n: usize| {
        let text = format!("{}c{} (d)", "c<".repeat(n), ">".repeat(n + 1));
        let tokens = typhoon_lexer::tokenize(FileId(0), &text, &mut Diagnostics::new());
        let mut cursor = Cursor::new(&tokens, 0);
        (cursor.type_args_call(false), cursor.over)
    };
    assert_eq!(speculate(MAX_DEPTH), (true, false));
    assert_eq!(speculate(MAX_DEPTH + 1), (false, true));
}

#[test]
fn a_comma_that_ends_a_line_in_a_bare_tuple_stops_speculation() {
    // Inside brackets both parsers read `a<b, c>(d)`, so nothing changes.
    let src =
        "fn main() {\n    let t = a < b,\n        c > (d)\n    print(a < b,\n        c > (d))\n}\n";
    let (_, hand) = migrate(src);
    assert!(hand.is_empty(), "{hand:?}");
}

#[test]
fn a_semicolon_after_blanks_the_lexer_skips_is_found() {
    // A lone carriage return is a blank to the lexer; a line ending in
    // `\r\n` gets its `;` before the `\r`.
    let src = "fn main() {\r\n    return\r;\r\n    x = 1\r\n}\r\n";
    assert_eq!(
        migrate(src).0,
        "fn main() {\r\n    return\r;\r\n    x = 1;\r\n}\r\n"
    );
}

#[test]
fn a_postfix_is_found_past_any_type_arguments_and_in_defaults() {
    let src = "fn f(x: int = g\n    (1)) {}\n\nfn main() {\n    let x = (id<int,>\n        (42))\n    \
               let y = (id<list<int>>\n        (42))\n}\n";
    let (_, hand) = migrate(src);
    assert_eq!(
        hand,
        [
            (2, "a call's `(` starts a line"),
            (6, "a generic call's `(` starts a line"),
            (8, "a generic call's `(` starts a line"),
        ]
    );
}
