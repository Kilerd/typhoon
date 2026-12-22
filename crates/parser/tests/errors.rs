//! Error reporting and recovery: every diagnostic must be reported, parsing
//! must continue, and the parser must never loop forever.

mod common;

use common::{messages, module_with_diags, rendered_errors};
use typhoon_ast::Item;

/// Asserts that parsing `src` reports exactly one diagnostic containing
/// `needle`.
fn one_error(src: &str, needle: &str) {
    let messages = messages(src);
    assert_eq!(
        messages.len(),
        1,
        "expected exactly one diagnostic, got {messages:?}"
    );
    assert!(
        messages[0].contains(needle),
        "expected a diagnostic containing {needle:?}, got {messages:?}"
    );
}

/// Asserts that at least one diagnostic contains `needle`.
fn has_error(src: &str, needle: &str) {
    let messages = messages(src);
    assert!(
        messages.iter().any(|m| m.contains(needle)),
        "expected a diagnostic containing {needle:?}, got {messages:?}"
    );
}

#[test]
fn def_is_not_a_keyword() {
    has_error("def main() {}\n", "unknown keyword `def`");
    let (_, diags) = module_with_diags("def main() {}\n");
    let help = &diags.iter().next().expect("a diagnostic").help;
    assert_eq!(help, &vec!["use `fn` to declare a function".to_string()]);
}

#[test]
fn colon_block_headers_are_rejected_with_migration_help() {
    for src in [
        "fn main():\n    print(1);\n",
        "fn main() {\n    if x:\n        print(1);\n}\n",
        "fn main() {\n    while x:\n        print(1);\n}\n",
        "fn main() {\n    for i in xs:\n        print(i);\n}\n",
        "struct C:\n    x: int\n",
        "impl C:\n    fn f(self) {}\n",
        "impl T for C:\n    fn f(self) {}\n",
        "trait T:\n    fn f(self);\n",
    ] {
        let (_, diags) = module_with_diags(src);
        let has_brace_help = diags.iter().any(|d| {
            d.help
                .iter()
                .any(|h| h.contains("brace blocks `{ ... }`, not `:` and indentation"))
        });
        assert!(
            has_brace_help,
            "expected the brace migration help for {src:?}, got {diags:?}"
        );
    }
    // Nested `if cond:` must not cascade into extra diagnostics.
    let msgs = messages("fn main() {\n    if x:\n        if y:\n            print(1);\n}\n");
    assert_eq!(msgs.len(), 2, "expected 2 colon diagnostics, got {msgs:?}");
}

#[test]
fn allman_newline_before_lbrace_is_diagnosed_and_recovered() {
    one_error(
        "fn main()\n{\n    print(1);\n}\n",
        "opening `{` must be on the same line as the header",
    );
    one_error(
        "fn main() {\n    if True\n    {\n        print(1);\n    }\n}\n",
        "opening `{` must be on the same line as the header",
    );
    let (module, diags) = module_with_diags(
        "trait Shape {\n    fn describe(self) -> str\n    {\n        return \"x\";\n    }\n}\n",
    );
    assert_eq!(diags.len(), 1, "{diags:?}");
    let Item::Trait(tr) = &module.items[0] else {
        panic!("expected trait")
    };
    assert_eq!(tr.methods.len(), 1);
    assert!(tr.methods[0].has_body);
}

#[test]
fn standalone_block_is_diagnosed_and_recovered() {
    one_error(
        "fn main() {\n    {\n        x = 1;\n    }\n    print(2);\n}\n",
        "standalone blocks are not supported",
    );
}

#[test]
fn retired_elif_and_pass_are_rejected_with_help() {
    let (_, diags) = module_with_diags(
        "fn main() {\n    if a {\n        print(1);\n    } elif b {\n        print(2);\n    } else {\n        print(3);\n    }\n}\n",
    );
    assert_eq!(diags.len(), 1, "{diags:?}");
    let diag = diags.iter().next().expect("one diagnostic");
    assert_eq!(diag.message, "unknown keyword `elif`");
    assert!(diag.help.iter().any(|h| h.contains("else if")), "{diag:?}");

    let (_, diags) = module_with_diags("fn main() {\n    pass\n}\n");
    assert_eq!(diags.len(), 1, "{diags:?}");
    let diag = diags.iter().next().expect("one diagnostic");
    assert_eq!(diag.message, "unknown keyword `pass`");
    assert!(diag.help.iter().any(|h| h.contains("{}")), "{diag:?}");
}

#[test]
fn missing_control_flow_condition_before_brace() {
    one_error(
        "fn main() {\n    if { x = 1; }\n}\n",
        "missing condition before `{`",
    );
    one_error(
        "fn main() {\n    while { break; }\n}\n",
        "missing condition before `{`",
    );
    one_error(
        "fn main() {\n    for x in { print(x); }\n}\n",
        "missing iterable before `{`",
    );
}

#[test]
fn missing_lbrace_after_a_header() {
    has_error(
        "fn main()\n    print(1);\n",
        "expected `{` after the function header",
    );
    has_error(
        "fn main() {\n    if x\n        print(1);\n}\n",
        "expected `{` after the `if` condition",
    );
    has_error(
        "fn main() {\n    while x\n        print(1);\n}\n",
        "expected `{` after the `while` condition",
    );
    has_error(
        "fn main() {\n    for i in xs\n        print(i);\n}\n",
        "expected `{` after the `for` header",
    );
    has_error(
        "struct C\n    x: int\n",
        "expected `{` after the struct header",
    );
    has_error(
        "impl C\n    fn f(self) {}\n",
        "expected `{` after the `impl` header",
    );
}

#[test]
fn compound_assignment_rejects_tuple_unpacking_and_invalid_targets() {
    for (src, op) in [
        ("a, b += 1, 2", "+="),
        ("(a, b) -= (1, 2)", "-="),
        ("a, *= 2", "*="),
    ] {
        let src = format!("fn main() {{\n    {src};\n}}\n");
        let (_, diags) = module_with_diags(&src);
        assert_eq!(diags.len(), 1, "{src}: {diags:?}");
        let diag = diags.iter().next().expect("a diagnostic");
        assert_eq!(
            diag.message,
            "cannot use compound assignment with tuple unpacking"
        );
        assert!(
            diag.labels[0]
                .message
                .contains(&format!("tuple unpacking is not allowed with `{op}`")),
            "{diag:?}"
        );
        assert!(
            diag.help[0].contains("update each target on its own line"),
            "{diag:?}"
        );
    }
    for src in ["f() += 1", "(a + b) += 1", "1 += 2", "s[0:2] += \"x\""] {
        one_error(
            &format!("fn main() {{\n    {src};\n}}\n"),
            "invalid assignment target",
        );
    }
    one_error(
        "fn main() {\n    x += 1, 2;\n}\n",
        "expected `;` after an assignment, found `,`",
    );
    one_error(
        "fn main() {\n    a += b += 1;\n}\n",
        "expected `;` after an assignment, found `+=`",
    );
    has_error("fn main() {\n    let y = (x += 1);\n}\n", "expected `)`");
}

#[test]
fn semicolons_are_rejected_outside_statement_ends() {
    // A `;` ends a statement (RFC-0015 §4.3), but not a field (§4.10 #2).
    one_error(
        "struct P {\n    x: int;\n}\n",
        "expected `,` or a line break between fields, found `;`",
    );
    assert!(messages("fn main() {\n    x = 1;\n}\n").is_empty());
}

#[test]
fn several_statements_or_items_may_share_a_line() {
    // RFC-0015 §4.3 #3: a line break no longer ends anything.
    let (module, diags) = module_with_diags("fn a() {} fn b() {}\n");
    assert!(diags.is_empty(), "{diags:?}");
    assert_eq!(module.items.len(), 2);
    let (module, diags) =
        module_with_diags("fn main() {\n    if True { x = 1; } y = 2; print(y);\n}\n");
    assert!(diags.is_empty(), "{diags:?}");
    let Item::Fn(main) = &module.items[0] else {
        panic!("expected a function")
    };
    assert_eq!(main.body.stmts.len(), 3);
}

#[test]
fn stray_elif_and_else_without_if() {
    one_error("fn main() {\n    elif x {}\n}\n", "unknown keyword `elif`");
    one_error(
        "fn main() {\n    else {}\n}\n",
        "`else` without a matching `if`",
    );
}

#[test]
fn top_level_statements_are_rejected() {
    has_error("print(1);\n", "top-level statements are not allowed");
    has_error("x = 1;\n", "top-level statements are not allowed");
    let (_, diags) = module_with_diags("print(1);\n");
    assert!(
        diags
            .iter()
            .any(|d| d.help.iter().any(|h| h.contains("fn main() {}")))
    );
}

#[test]
fn a_top_level_statement_does_not_hide_the_rest_of_the_file() {
    let (module, diags) = module_with_diags("print(1);\n\nfn main() {}\n");
    assert_eq!(diags.len(), 1);
    assert_eq!(module.items.len(), 1);
    assert_eq!(module.items[0].name().name, "main");
}

#[test]
fn two_independent_errors_are_both_reported() {
    let src = "fn a() {\n    x ++\n}\n\nfn b() {\n    y = = 2\n}\n";
    let (module, diags) = module_with_diags(src);
    assert!(
        diags.len() >= 2,
        "expected at least two diagnostics, got {diags:?}"
    );
    assert_eq!(module.items.len(), 2);
}

#[test]
fn an_error_inside_a_function_does_not_swallow_the_next_function() {
    let src = "fn broken() {\n    x = \n}\nfn ok() {}\n";
    let (module, diags) = module_with_diags(src);
    assert!(!diags.is_empty());
    assert_eq!(module.items.len(), 2);
    assert_eq!(module.items[1].name().name, "ok");
}

#[test]
fn unclosed_paren_inside_function_is_bounded_by_closing_brace() {
    let src = "fn broken() {\n    f(1\n}\nfn ok() {\n    print(2);\n}\n";
    let (module, diags) = module_with_diags(src);
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(module.items.len(), 2);
    assert_eq!(module.items[1].name().name, "ok");
}

#[test]
fn an_error_in_a_struct_body_does_not_swallow_the_next_item() {
    let src = "struct C {\n    1 + 1\n}\n\nfn main() {}\n";
    let (module, diags) = module_with_diags(src);
    assert!(!diags.is_empty());
    assert_eq!(module.items.len(), 2);
}

#[test]
fn positional_after_keyword_argument() {
    one_error(
        "fn main() {\n    f(a=1, 2);\n}\n",
        "positional argument follows keyword argument",
    );
}

#[test]
fn invalid_assignment_target() {
    one_error("fn main() {\n    1 = 2;\n}\n", "invalid assignment target");
    one_error(
        "fn main() {\n    f() = 2;\n}\n",
        "invalid assignment target",
    );
}

#[test]
fn local_declaration_without_let() {
    // RFC-0003 §4.6 #2: the declaration form before `let`.
    one_error(
        "fn main() {\n    x: int;\n}\n",
        "expected `let` to declare local variable `x`",
    );
    one_error(
        "fn main() {\n    x: int = 1;\n}\n",
        "expected `let` to declare local variable `x`",
    );
}

#[test]
fn struct_fields_may_omit_the_initializer() {
    let (_, diags) = module_with_diags("struct C {\n    x: int\n}\n");
    assert!(diags.is_empty(), "{diags:?}");
}

// ------------------------------------------------------- RFC-0001 migration

#[test]
fn class_is_retired_with_a_migration_hint() {
    let src = "class Point(Eq) {\n    x: int\n}\n";
    one_error(src, "unknown keyword `class`");
    let (_, diags) = module_with_diags(src);
    let help = &diags.iter().next().expect("a diagnostic").help;
    assert_eq!(
        help,
        &vec!["use `struct` to declare a data type; typhoon has no inheritance".to_string()]
    );
    // Inside a function too.
    has_error(
        "fn main() {\n    class P {}\n}\n",
        "unknown keyword `class`",
    );
}

#[test]
fn every_legacy_declaration_gets_its_own_diagnostic() {
    let src = "class A {\n    fn f(self) {}\n}\n\nclass B {}\n\ndef g() {}\n\nfn main() {}\n";
    let (module, diags) = module_with_diags(src);
    let messages: Vec<&str> = diags.iter().map(|d| d.message.as_str()).collect();
    assert_eq!(
        messages,
        [
            "unknown keyword `class`",
            "unknown keyword `class`",
            "unknown keyword `def`"
        ]
    );
    assert_eq!(module.items.len(), 1, "`main` survives");
}

#[test]
fn methods_inside_a_struct_body_are_rejected() {
    let src =
        "struct P {\n    x: int\n\n    fn get(self) -> int {\n        return self.x;\n    }\n}\n";
    one_error(src, "methods cannot be declared inside a `struct` body");
    let (module, diags) = module_with_diags(src);
    let help = &diags.iter().next().expect("a diagnostic").help;
    assert_eq!(
        help,
        &vec!["move methods into an `impl P { ... }` block".to_string()]
    );
    let Item::Struct(decl) = &module.items[0] else {
        panic!("expected a struct")
    };
    assert_eq!(decl.fields.len(), 1);
}

#[test]
fn a_struct_header_takes_no_trait_list() {
    one_error(
        "struct Point(Eq, Shape) {\n    x: int\n}\n",
        "a `struct` header does not take a trait or base-class list",
    );
}

#[test]
fn derive_attribute_errors() {
    one_error("@inline\nstruct P {}\n", "unknown attribute `@inline`");
    one_error("@derive()\nstruct P {}\n", "`@derive()` lists no traits");
    one_error(
        "@derive(Eq)\n@derive(Repr)\nstruct P {}\n",
        "only one `@derive(...)` may precede a struct",
    );
    one_error(
        "@derive(Eq)\nfn main() {}\n",
        "`@derive(...)` can only be applied to a `struct`",
    );
    one_error(
        "@derive(Eq) struct P {}\n",
        "`@derive(...)` must be on a line of its own",
    );
    has_error("@derive(Eq)\n", "can only be applied to a `struct`");
    has_error(
        "fn main() {\n    @derive(Eq)\n}\n",
        "attributes are only allowed on top-level structs",
    );
}

#[test]
fn an_attribute_shares_its_line_with_no_other_attribute_or_item() {
    // RFC-0015 §4.4 #6: one error, and what follows is still parsed.
    let (module, diags) = module_with_diags("@derive(Eq) pub struct P {}\n");
    let found: Vec<&str> = diags.iter().map(|d| d.message.as_str()).collect();
    assert_eq!(found, ["`@derive(...)` must be on a line of its own"]);
    assert!(matches!(&module.items[0], Item::Struct(d) if d.is_pub && d.derives.len() == 1));

    let (module, diags) = module_with_diags("@derive(Eq) @derive(Repr)\nstruct P {}\n");
    let found: Vec<&str> = diags.iter().map(|d| d.message.as_str()).collect();
    assert_eq!(
        found,
        [
            "`@derive(...)` must be on a line of its own",
            "only one `@derive(...)` may precede a struct",
        ]
    );
    assert!(matches!(&module.items[0], Item::Struct(d) if d.derives.len() == 2));

    let (module, diags) = module_with_diags("@link(\"a.c\") @link(\"b.c\")\nextern helpers {}\n");
    let found: Vec<&str> = diags.iter().map(|d| d.message.as_str()).collect();
    assert_eq!(found, ["`@link(...)` must be on a line of its own"]);
    assert!(matches!(&module.items[0], Item::Extern(d) if d.links.len() == 2));

    // At the end of the file only the missing item is reported.
    assert_eq!(
        messages("@derive(Eq)"),
        ["`@derive(...)` can only be applied to a `struct`, `union`, or `enum`, found end of file"]
    );
}

#[test]
fn stacked_derives_are_merged_after_the_error() {
    let (module, _) = module_with_diags("@derive(Eq)\n@derive(Repr)\nstruct P {}\n");
    let Item::Struct(decl) = &module.items[0] else {
        panic!("expected a struct")
    };
    let derives: Vec<&str> = decl.derives.iter().map(|d| d.as_str()).collect();
    assert_eq!(derives, ["Eq", "Repr"]);
}

#[test]
fn impl_block_errors() {
    one_error(
        "impl P {\n    x: int\n}\n",
        "fields cannot be declared in an `impl` block",
    );
    one_error(
        "impl<T> Into<T> for P {}\n",
        "generic traits are not supported",
    );
    has_error("impl P {\n    1 + 1\n}\n", "expected a method declaration");
    has_error("impl int | None {}\n", "expected a struct name");
}

#[test]
fn nested_structs_and_impls_are_rejected() {
    has_error(
        "fn main() {\n    struct P {}\n}\n",
        "nested structs are not supported",
    );
    has_error(
        "fn main() {\n    impl P {}\n}\n",
        "nested impl blocks are not supported",
    );
}

#[test]
fn parameter_without_a_type_annotation() {
    has_error("fn f(a) {}\n", "needs a type annotation");
}

#[test]
fn unclosed_delimiters_terminate() {
    for src in [
        "fn main() {\n    f(1\n}\n",
        "fn main() {\n    xs = [1, 2\n}\n",
        "fn main() {\n    d = {1: 2\n}\n",
        "fn main() {\n    print(1)\n",
    ] {
        let (_, diags) = module_with_diags(src);
        assert!(!diags.is_empty(), "expected a diagnostic for {src:?}");
    }
}

#[test]
fn reserved_but_unimplemented_keywords() {
    has_error(
        "fn main() {\n    raise x;\n}\n",
        "`raise` is not supported yet",
    );
    has_error(
        "fn main() {\n    try {\n        print(1);\n    }\n}\n",
        "`try` is not supported yet",
    );
    // RFC-0008 §4.11 #2: `match` is a statement now, and `case` has a
    // migration diagnostic of its own.
    let messages = messages("fn main() {\n    match x {\n        _ => {}\n    }\n}\n");
    assert!(messages.is_empty(), "{messages:?}");
    one_error(
        "fn main() {\n    case x\n}\n",
        "`case` is not used in `match`",
    );
}

#[test]
fn nested_functions_are_rejected() {
    has_error(
        "fn main() {\n    fn inner() {}\n}\n",
        "nested functions are not supported",
    );
}

#[test]
fn garbage_input_terminates_and_reports() {
    let inputs = [
        ")))",
        "((((",
        "fn fn fn",
        ":::",
        "fn main(:\n",
        "class:\n",
        "struct:\n",
        "impl\n",
        "impl<T> for {}\n",
        "@\n",
        "@derive(\n",
        "fn main() {\n",
        "]]]]",
        "= = =",
        "fn <T>() {}\n",
        "fn main() {\n    x = (((\n}\n",
        "\u{1}\u{2}",
    ];
    for src in inputs {
        let (_, diags) = module_with_diags(src);
        assert!(!diags.is_empty(), "expected a diagnostic for {src:?}");
    }
}

#[test]
fn random_token_soup_always_terminates() {
    let pieces = [
        "fn",
        "class",
        "struct",
        "impl",
        "@",
        "derive",
        "if",
        "elif",
        "else",
        "while",
        "for",
        "in",
        "not",
        "and",
        "or",
        "return",
        "break",
        "continue",
        "pass",
        "True",
        "False",
        "None",
        "is",
        "x",
        "y",
        "1",
        "2.5",
        "\"s\"",
        "f\"{x}\"",
        "+",
        "-",
        "*",
        "/",
        "//",
        "%",
        "**",
        "==",
        "!=",
        "<",
        "<=",
        ">",
        ">=",
        "=",
        ":",
        ",",
        ".",
        "(",
        ")",
        "[",
        "]",
        "{",
        "}",
        "->",
        "|",
        "&",
        "^",
        "~",
        "<<",
        ">>",
        "+=",
        ";",
        "\n",
        "\n    ",
        "\n        ",
        "#c\n",
    ];
    let mut state: u64 = 0x2545_F491_4F6C_DD1D;
    for case in 0..300 {
        let mut src = String::new();
        let len = 3 + (case % 40);
        for _ in 0..len {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let index = ((state >> 33) as usize) % pieces.len();
            src.push_str(pieces[index]);
            src.push(' ');
        }
        let mut diags = typhoon_diag::Diagnostics::new();
        let _ = typhoon_parser::parse_module(common::FILE, &src, &mut diags);
    }
}

#[test]
fn moderately_nested_input_parses() {
    let src = format!(
        "fn main() {{\n    x = {}1{};\n}}\n",
        "(".repeat(30),
        ")".repeat(30)
    );
    let (_, diags) = module_with_diags(&src);
    assert!(diags.is_empty(), "{diags:?}");
}

#[test]
fn absurdly_nested_input_is_rejected_instead_of_overflowing_the_stack() {
    let src = format!(
        "fn main() {{\n    x = {}1{};\n}}\n",
        "(".repeat(5_000),
        ")".repeat(5_000)
    );
    let messages = messages(&src);
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert!(messages[0].contains("nested too deeply"), "{messages:?}");
}

#[test]
fn deeply_nested_blocks_are_rejected_instead_of_overflowing_the_stack() {
    let mut src = String::from("fn main() {\n");
    for _ in 0..2_000 {
        src.push_str("if x {\n");
    }
    for _ in 0..2_000 {
        src.push_str("}\n");
    }
    src.push_str("}\n");
    let messages = messages(&src);
    assert!(
        messages.iter().any(|m| m.contains("nested too deeply")),
        "{:?}",
        &messages[..messages.len().min(5)]
    );
}

#[test]
fn empty_file_is_an_empty_module() {
    let (module, diags) = module_with_diags("");
    assert!(module.items.is_empty());
    assert!(diags.is_empty());
    let (module, diags) = module_with_diags("\n\n# just a comment\n\n");
    assert!(module.items.is_empty());
    assert!(diags.is_empty());
}

#[test]
fn recovery_keeps_the_good_parts_of_a_struct_and_an_impl() {
    let src = "struct C {\n    x: int\n    1 + 1\n    y: int\n}\n\nimpl C {\n    1 + 1\n    fn m(self) {}\n}\n";
    let (module, diags) = module_with_diags(src);
    assert!(!diags.is_empty());
    let Item::Struct(decl) = &module.items[0] else {
        panic!("expected a struct")
    };
    assert_eq!(decl.fields.len(), 2);
    let Item::Impl(block) = &module.items[1] else {
        panic!("expected an impl block")
    };
    assert_eq!(block.methods.len(), 1);
}

#[test]
fn rendered_diagnostics_snapshot() {
    insta::assert_snapshot!(rendered_errors("def main() {}\n"));
}

#[test]
fn rendered_class_diagnostic_snapshot() {
    insta::assert_snapshot!(rendered_errors(
        "class Point(Eq) {\n    x: int\n}\n\nstruct Line {\n    fn len(self) -> int {\n        return 0\n    }\n}\n"
    ));
}

#[test]
fn rendered_colon_diagnostic_snapshot() {
    insta::assert_snapshot!(rendered_errors("fn main():\n    print(1)\n"));
}

#[test]
fn rendered_augmented_assignment_snapshot() {
    insta::assert_snapshot!(rendered_errors("fn main() {\n    a, b += 1, 2;\n}\n"));
}

#[test]
fn rendered_top_level_statement_snapshot() {
    insta::assert_snapshot!(rendered_errors("print(1)\n"));
}

#[test]
fn rendered_two_errors_snapshot() {
    insta::assert_snapshot!(rendered_errors(
        "fn a() {\n    x = \n}\n\nstruct B {\n    y: int;\n}\n"
    ));
}

#[test]
fn lexer_diagnostics_reach_the_caller() {
    let messages = messages("fn main() {\n    x = 0x\n}\n");
    assert!(
        messages
            .iter()
            .any(|m| m.contains("missing digits after the `0x` base prefix")),
        "{messages:?}"
    );
}

#[test]
fn parsing_continues_after_a_lexer_error() {
    let (module, diags) = module_with_diags("fn main() {\n    x = \"unterminated\n    y = 1\n}\n");
    assert!(!diags.is_empty());
    let Item::Fn(decl) = &module.items[0] else {
        panic!("expected a function")
    };
    assert_eq!(decl.body.stmts.len(), 2);
}

#[test]
fn an_unknown_character_does_not_derail_the_parse() {
    let (module, diags) = module_with_diags("fn main() {\n    x = 1 $ 2\n    y = 2\n}\n");
    assert!(!diags.is_empty());
    let Item::Fn(decl) = &module.items[0] else {
        panic!("expected a function")
    };
    assert_eq!(decl.name.name, "main");
    assert!(!decl.body.stmts.is_empty());
}

#[test]
fn f_string_hole_errors_point_into_the_file() {
    let src = "fn main() {\n    print(f\"{1 +}\")\n}\n";
    let (_, diags) = module_with_diags(src);
    let diag = diags.iter().next().expect("a diagnostic");
    let span = diag.span().expect("a span");
    assert!(span.start > 20, "{diag:?}");
    assert!(span.end as usize <= src.len(), "{diag:?}");
}
