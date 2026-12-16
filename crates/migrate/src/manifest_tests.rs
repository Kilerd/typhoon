use super::{directives, normalized_ast, strip_spans};

#[test]
fn spans_are_left_out_of_the_ast_dump() {
    let dump = "Module @0..12\n  FnDecl `main` @0..12\n    Str \"a @1..2\" @5..13\n";
    assert_eq!(
        strip_spans(dump),
        "Module\n  FnDecl `main`\n    Str \"a @1..2\""
    );
}

#[test]
fn a_semicolon_leaves_the_normalized_ast_unchanged() {
    let old = normalized_ast("fn main() {\n    let x = 1\n    print(x)\n}\n");
    let new = normalized_ast("fn main() {\n    let x = 1;\n    print(x);\n}\n");
    assert_eq!(old, new);
    assert!(old.contains("FnDecl `main`"), "{old}");
    assert_eq!(
        normalized_ast("fn main() {\n    x = \n}\n"),
        "<does not parse>"
    );
}

#[test]
fn only_golden_directives_are_recorded() {
    let source =
        "# A note: not a directive.\n# milestone: M4\n# expect: 1\n  # error: x\nfn main() {}\n";
    assert_eq!(
        directives(source),
        "# milestone: M4\n# expect: 1\n# error: x"
    );
}
