use super::{code_like, is_word, may_hold_program};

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
