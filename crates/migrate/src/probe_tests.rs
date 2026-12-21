use super::{code_like, is_word, may_hold_program, needs_edit, parses, template_like};
use crate::edits;

#[test]
fn words_and_paths_hold_no_statement() {
    for word in ["int", "geo/shapes.ty", "memory-check", "x.y"] {
        assert!(is_word(word), "{word}");
        assert!(!may_hold_program(word), "{word}");
    }
    assert!(!is_word("x = 1"));
}

#[test]
fn statements_arms_and_modules_that_need_a_semicolon_may_hold_a_program() {
    for text in [
        "x = 1",
        "        Ok(_) => { return -1 }",
        "import foo",
        "fn main() { print((id<int>\n(42))); }",
    ] {
        assert!(may_hold_program(text), "{text}");
    }
    assert!(!may_hold_program("expected a name"));
    assert!(!may_hold_program("x = 1;\nf();"));
}

#[test]
fn a_template_is_code_when_it_parses_in_any_shape() {
    for text in [
        "(x, _) => {}",
        "        x => { let t = 0 }",
        "    print(x)\n    print(o(1, 2))",
    ] {
        assert!(code_like(text), "{text}");
    }
    // Text that only parses by accident, as an expression, is not code.
    for text in [
        "node-x",
        "x.ty",
        "cannot read x: x",
        "`x` did not compile:\nx",
        "x(x)",
        "(x, _)",
    ] {
        assert!(!code_like(text), "{text}");
    }
}

#[test]
fn a_hand_item_alone_needs_an_edit() {
    let text = "fn main() {\n    let r = (id<int>\n(42));\n}\n";
    let module = parses(text).expect("the text parses");
    let scan = edits::scan(&module, text);
    assert!(scan.inserts.is_empty(), "{:?}", scan.inserts);
    assert_eq!(scan.hand.len(), 1);
    assert!(needs_edit(text));
}

#[test]
fn a_template_that_declares_a_function_reads_as_code_with_its_holes_left_out() {
    // `crates/cli/tests/memory_limit.rs:49`: `{vis}fn f{level}<T>`.
    let text = "\nxfn fx<T>(x: T) -> int {\n    return fx((x, x))\n}\n";
    let bare = "\nfn f<T>(x: T) -> int {\n    return f((x, x))\n}\n";
    assert!(!code_like(text));
    assert!(template_like(text, bare));
    // A `return` line counts whether or not the template parses.
    assert!(template_like("x", "    return (\n"));
    assert!(!template_like("cannot read x: x", "cannot read : "));
}
