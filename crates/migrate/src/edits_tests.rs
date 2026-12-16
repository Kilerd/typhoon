use typhoon_diag::{Diagnostics, FileId};

use super::scan;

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
