use super::templates::{placeholders, template_text};
use super::{Role, roles};
use crate::rust_lits::lex;
use crate::sinks::{Shape, Wrapper};

const MODULE: Role = Role::Source(Shape::Module);
const STATEMENTS: Role = Role::Source(Shape::Wrapped(Wrapper::Main));
const INDIRECT_MODULE: Role = Role::Indirect(Some(Shape::Module));
const INDIRECT_STATEMENTS: Role = Role::Indirect(Some(Shape::Wrapped(Wrapper::Main)));

/// The role of each literal of `src`, a file at `path`, by its value.
fn roles_of(path: &str, src: &str) -> Vec<(String, Role)> {
    let lexed = lex(src);
    let found = roles(path, &lexed);
    let values = lexed.strs.iter().map(|s| s.value.clone());
    values.zip(found.strs).collect()
}

fn role(found: &[(String, Role)], value: &str) -> Role {
    let role = found.iter().find(|(v, _)| v == value).map(|(_, r)| *r);
    role.unwrap_or_else(|| panic!("no literal {value:?} in {found:?}"))
}

/// The source text of each call that holds a program.
fn program_calls(path: &str, src: &str) -> Vec<String> {
    let found = roles(path, &lex(src));
    found
        .calls
        .iter()
        .map(|c| src[c.start..c.end].to_string())
        .collect()
}

#[test]
fn an_assertions_expected_text_is_data() {
    // `crates/parser/tests/modules.rs:58-66`: the span of the import is
    // compared with text that must stay without `;`.
    let src = "fn t() {\n    let src = \"import geo.shapes as sh\\n\";\n    \
               let m = module(src);\n    assert_eq!(&src[span..], \"import geo.shapes as sh\");\n}\n";
    let found = roles_of("crates/parser/tests/modules.rs", src);
    // Bound, and compared as well as parsed: reported, never rewritten.
    assert_eq!(role(&found, "import geo.shapes as sh\n"), INDIRECT_MODULE);
    assert_eq!(role(&found, "import geo.shapes as sh"), Role::Data);
}

#[test]
fn a_file_table_is_indirect_and_its_expected_labels_data() {
    // `crates/loader/tests/load.rs:215-226`.
    let src = "fn load_files(files: &[(&str, &str)]) {}\nfn t() {\n    let (_, diags) = load_files(&[\n        (\"main.ty\", \"import a\\n\\nfn main() {}\\n\"),\n        \
               (\"a.ty\", \"import b\\n\"),\n    ]);\n    \
               assert_eq!(labels, [(\"import a\", true), (\"import b\", false)]);\n}\n";
    let found = roles_of("crates/loader/tests/load.rs", src);
    assert_eq!(role(&found, "import a\n\nfn main() {}\n"), INDIRECT_MODULE);
    assert_eq!(role(&found, "import b\n"), INDIRECT_MODULE);
    assert_eq!(role(&found, "import a"), Role::Data);
    assert_eq!(role(&found, "import b"), Role::Data);
}

#[test]
fn a_value_formatted_into_a_program_is_never_source() {
    let src = "fn t() {\n    let s = format!(\"fn main() {{ print(\\\"{}\\\") }}\", \"import foo\");\n}\n";
    let path = "crates/driver/tests/x.rs";
    let found = roles_of(path, src);
    assert_eq!(role(&found, "import foo"), Role::InCall);
    assert_eq!(role(&found, "fn main() {{ print(\"{}\") }}"), Role::InCall);
    assert_eq!(program_calls(path, src).len(), 1);
}

#[test]
fn a_concat_call_is_a_program_whatever_its_brackets() {
    let path = "crates/sema/tests/matching.rs";
    for (open, close) in [("(", ")"), ("[", "]"), ("{", "}")] {
        let src = format!(
            "fn t() {{\n    ok(concat!{open}\n        \"fn f() {{\\n    match n {{\\n        0 => {{ return x }}\\n\",\n        \
             \"        _ => {{ return y }}\\n    }}\\n}}\\n\",\n    {close});\n}}\n"
        );
        let found = roles_of(path, &src);
        assert_eq!(
            role(&found, "        _ => { return y }\n    }\n}\n"),
            Role::InCall
        );
        let calls = program_calls(path, &src);
        assert_eq!(calls.len(), 1, "{src}");
        assert!(calls[0].starts_with(&format!("concat!{open}")), "{calls:?}");
        assert!(calls[0].ends_with(close), "{calls:?}");
    }
}

#[test]
fn a_template_is_a_program_where_its_result_goes() {
    // `crates/sema/tests/check.rs:1117-1119`: the template starts with a
    // constant program; `crates/sema/tests/match_heap.rs:228-230`: an inner
    // template builds statements that a closure joins into another.
    let src = "const POINT: &str = \"struct Point {\\n    x: float\\n}\\n\";\n\
               fn t() {\n    let dump = ok(&format!(\"{POINT}fn main() {{\\n    let p = 1\\n}}\\n\"));\n}\n\
               fn u() {\n    let lets = join(31, \"\\n\", |i| format!(\"    let v{} = (v{i}, v{i})\", i + 1));\n    \
               let src = format!(\"fn f() {{\\n{lets}\\n}}\\n\");\n    let (messages, _) = check(&src);\n}\n";
    let path = "crates/sema/tests/check.rs";
    let found = roles_of(path, src);
    assert_eq!(
        role(&found, "struct Point {\n    x: float\n}\n"),
        Role::Piece
    );
    assert_eq!(role(&found, "    let v{} = (v{i}, v{i})"), Role::InCall);
    assert_eq!(role(&found, "\n"), Role::Piece);
    let calls = program_calls(path, src);
    assert_eq!(calls.len(), 3, "{calls:?}");
    assert!(calls[1].contains("let v{}"), "{calls:?}");
}

#[test]
fn statements_that_reach_a_helper_through_bindings_and_tables_are_indirect() {
    // `crates/parser/tests/stmts.rs:47-52, 296-319, 437-452`,
    // `crates/parser/tests/bindings.rs:83-84`.
    let src = "fn only(body: &str) {}\n\
               fn a() {\n    for (body, expected) in [(\"p.x = 1.0\", \"Attribute\")] {\n        \
               let stmt = only(body);\n        assert_eq!(kind(&stmt), expected);\n    }\n}\n\
               fn b() {\n    let body = \"\\\n    let mut x: int = 1\\n    x = 2\";\n    let dump = stmts_dump(body);\n}\n\
               fn c() {\n    let cases = [(\"x += 1\", BinOp::Add)];\n    for (src, op) in cases {\n        \
               let stmt = only(src);\n    }\n}\n\
               fn d() {\n    for (src, want) in [(\"let mut n: int\", \"mut n\")] {\n        only(src);\n    }\n}\n";
    let found = roles_of("crates/parser/tests/stmts.rs", src);
    assert_eq!(role(&found, "p.x = 1.0"), INDIRECT_STATEMENTS);
    assert_eq!(role(&found, "Attribute"), Role::Data);
    assert_eq!(
        role(&found, "let mut x: int = 1\n    x = 2"),
        INDIRECT_STATEMENTS
    );
    assert_eq!(role(&found, "x += 1"), INDIRECT_STATEMENTS);
    assert_eq!(role(&found, "let mut n: int"), INDIRECT_STATEMENTS);
}

#[test]
fn only_a_literal_written_as_the_argument_is_source() {
    // `crates/sema/tests/check.rs:506-517`.
    let src = "fn rejects_main(body: &str, wanted: &[&str]) {}\n\
               fn t() {\n    for source in [\n        \"let x = 1 + 1.0\",\n    ] {\n        \
               rejects_main(source, [\"mismatched types\"].as_slice());\n    }\n    \
               let rendered = rejects_main(\n        \"let x = 1.0 + 1\",\n        [\"expected\"].as_slice(),\n    );\n}\n";
    let found = roles_of("crates/sema/tests/check.rs", src);
    assert_eq!(role(&found, "let x = 1 + 1.0"), INDIRECT_STATEMENTS);
    assert_eq!(role(&found, "let x = 1.0 + 1"), STATEMENTS);
}

#[test]
fn a_helper_means_what_its_crate_defines() {
    let src = "fn t() {\n    messages(\"fn main() {\\n    f()\\n}\\n\");\n}\n";
    let lexer = roles_of("crates/lexer/tests/layout.rs", src);
    assert_eq!(lexer[0].1, Role::Data);
    // Called by its bare name with no import, a shared helper is only
    // reported; imported, it is rewritten.
    let parser = roles_of("crates/parser/tests/errors.rs", src);
    assert_eq!(parser[0].1, INDIRECT_MODULE);
    let imported = format!("use common::{{messages, module}};\n{src}");
    let parser = roles_of("crates/parser/tests/errors.rs", &imported);
    assert_eq!(parser[0].1, MODULE);
}

#[test]
fn only_a_call_that_surely_names_a_sink_rewrites_its_literal() {
    let path = "crates/parser/tests/stmts.rs";
    let src = "use common::module;\nuse common::stype as messages;\nfn t() {\n    \
               module(\"import a\");\n    common::module(\"import b\");\n    \
               x::common::module(\"import c\");\n    other::only(\"x = 1\");\n    \
               p.module(\"import d\");\n    messages(\"y = 2\");\n    \
               std::fs::write(Path::new(\"main.ty\").with_extension(\"txt\"), \"import e\");\n    \
               other::fs::write(\"main.ty\", \"import f\");\n}\n";
    let found = roles_of(path, src);
    assert_eq!(role(&found, "import a"), MODULE);
    assert_eq!(role(&found, "import b"), MODULE);
    for value in [
        "import c", "x = 1", "import d", "y = 2", "import e", "import f",
    ] {
        assert!(
            !matches!(role(&found, value), Role::Source(_)),
            "{value}: {found:?}"
        );
    }
}

#[test]
fn a_string_used_as_a_program_and_as_a_piece_is_indirect() {
    let src = "const P: &str = \"struct P {}\\n\";\nfn t() {\n    ok(P);\n    \
               ok(&format!(\"{P}fn main() {{}}\"));\n}\n";
    let found = roles_of("crates/sema/tests/check.rs", src);
    assert_eq!(role(&found, "struct P {}\n"), INDIRECT_MODULE);
}

#[test]
fn a_string_written_to_a_ty_file_is_indirect_and_others_unknown() {
    let src = "fn t() {\n    std::fs::write(dir.join(\"main.ty\"), \"fn main() {}\\n\").expect(\"write\");\n    \
               let s = \"import a\\n\";\n    frobnicate(s);\n}\n";
    let found = roles_of("crates/cli/tests/x.rs", src);
    assert_eq!(role(&found, "fn main() {}\n"), INDIRECT_MODULE);
    assert_eq!(role(&found, "import a\n"), Role::Unknown);
    assert_eq!(role(&found, "write"), Role::Data);
}

#[test]
fn templates_are_read_for_captures_and_programs() {
    assert_eq!(placeholders("{a}{{b}}{c:?}{0}{}"), ["a", "c"]);
    assert_eq!(template_text("{POINT}fn main() {{}}"), "\nfn main() {}");
}
