use super::{FileKind, Origin, fences, looks_like_typhoon, sources};
use crate::locked::Kind;

#[test]
fn a_typhoon_file_is_one_source() {
    let src = "fn main() {\n    print(1)\n}\n";
    let found = sources(FileKind::Typhoon, "a.ty", src).units;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].text, src);
    assert_eq!(found[0].origin, Origin::Source);
    // Text inserted after `)` goes just past it in the file.
    let at = src.find(')').map(|i| i + 1);
    assert_eq!(at.and_then(|at| found[0].file_offset(at)), at);
}

#[test]
fn markdown_keeps_only_typhoon_blocks() {
    let src = "# T\n\n```typhoon\nfn main() {}\n```\n\n```sh\nls\n```\n";
    let found = sources(FileKind::Markdown, "README.md", src).units;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].text, "fn main() {}\n");
    assert_eq!(found[0].line, 4);
    assert_eq!(
        found[0].file_offset(found[0].text.len()),
        src.find("}\n```").map(|i| i + 2)
    );
}

#[test]
fn fences_report_their_info_and_content() {
    let found = fences("a\n``` rust,no_run\nx\n```\n```\nopen");
    assert_eq!(found.len(), 2);
    assert_eq!(found[0].info, "rust,no_run");
    assert_eq!(found[1].info, "");
}

#[test]
fn a_fragment_is_wrapped_and_mapped_into_its_literal() {
    let src = "fn t() {\n    ok_main(\"x = 1\\nprint(x)\");\n}\nfn ok_main(body: &str) {}\n";
    let found = sources(FileKind::Rust, "crates/sema/tests/check.rs", src).units;
    assert_eq!(found.len(), 1);
    let unit = &found[0];
    assert_eq!(unit.origin, Origin::Source);
    assert_eq!(unit.text, "fn main() {\nx = 1\nprint(x)\n}\n");
    assert_eq!(unit.own(), "x = 1\nprint(x)");
    assert_eq!(unit.line, 2);
    // After `x = 1` in the fragment: just before the `\n` escape.
    let at = unit.text.find("1\n").map(|i| i + 1);
    let file = at.and_then(|at| unit.file_offset(at));
    assert_eq!(
        file.map(|f| &src[..f]),
        Some("fn t() {\n    ok_main(\"x = 1")
    );
    // The wrapper maps nowhere.
    assert_eq!(unit.file_offset(3), None);
}

#[test]
fn doc_code_blocks_are_read_as_rust() {
    let src = "//! ```\n//! let src = \"fn main() {\\n    print(1)\\n}\\n\";\n\
               //! let module = typhoon_parser::parse_module(file, src, &mut diags);\n//! ```\n\
               //! ```text\n//! \"no\"\n//! ```\n";
    let found = sources(FileKind::Rust, "crates/sema/src/lib.rs", src).units;
    assert_eq!(found.len(), 1);
    // Bound to a name, it is reported, not rewritten.
    assert_eq!(found[0].origin, Origin::Indirect { shaped: true });
    assert_eq!(found[0].text, "fn main() {\n    print(1)\n}\n");
    assert_eq!(found[0].line, 2);
    let at = found[0].text.rfind(')').map(|i| i + 1);
    let file = at.and_then(|at| found[0].file_offset(at));
    assert!(file.is_some_and(|f| src[..f].ends_with("print(1)")));
}

#[test]
fn an_invalid_escape_is_reported_in_code_and_in_docs() {
    // A `compile_fail` block may hold what the Rust lexer rejects.
    let src = "/// ```compile_fail\n/// let s = \"\\x中\";\n/// ```\nfn f() {}\n\
               fn g() {\n    let t = \"\\u{_1}\";\n}\n";
    let found = sources(FileKind::Rust, "crates/x/src/lib.rs", src);
    let notes: Vec<(usize, Kind, &str)> = found
        .notes
        .iter()
        .map(|n| (n.line, n.kind, n.text.as_str()))
        .collect();
    assert_eq!(
        notes,
        [
            (2, Kind::SyntaxError, "\"\\x中\""),
            (6, Kind::SyntaxError, "\"\\u{_1}\""),
        ]
    );
}

#[test]
fn calls_that_hold_a_program_are_notes_and_their_strings_no_source() {
    let src = "fn t() {\n    let s = format!(\"fn main() {{\\n    {}\\n}}\\n\", x);\n    \
               let c = concat!(\"x\", \"fn f() {\\n\");\n    let n = format!(\"{} items\", n);\n}\n";
    let found = sources(FileKind::Rust, "crates/x/tests/t.rs", src);
    assert!(found.units.is_empty(), "{:?}", found.units);
    let notes: Vec<(usize, Kind)> = found.notes.iter().map(|n| (n.line, n.kind)).collect();
    assert_eq!(notes, [(2, Kind::FormatTemplate), (3, Kind::Concatenated)]);
    assert!(found.notes[1].text.starts_with("concat!(\"x\""));
}

#[test]
fn strings_of_unknown_use_are_kept_to_be_judged() {
    let src = "fn t() {\n    frobnicate(\"import a\\n\");\n    assert_eq!(x, \"import b\");\n}\n";
    let found = sources(FileKind::Rust, "crates/x/tests/t.rs", src).units;
    let origins: Vec<(&str, Origin)> = found.iter().map(|u| (u.own(), u.origin)).collect();
    assert_eq!(origins, [("import a\n", Origin::Unknown)]);
}

#[test]
fn programs_are_told_from_other_text() {
    assert!(looks_like_typhoon("fn main() {\n    x = \n}\n"));
    assert!(looks_like_typhoon("pub struct P {"));
    assert!(!looks_like_typhoon("expected `fn` here"));
    assert!(!looks_like_typhoon("2 |     x = 1;"));
}
