use super::{FileKind, Origin, fences, looks_like_typhoon, units};

#[test]
fn a_typhoon_file_is_one_source() {
    let src = "fn main() {\n    print(1)\n}\n";
    let found = units(FileKind::Typhoon, src);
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
    let found = units(FileKind::Markdown, src);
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
    let src = "fn t() {\n    ok_main(\"x = 1\\nprint(x)\");\n}\n";
    let found = units(FileKind::Rust, src);
    assert_eq!(found.len(), 1);
    let unit = &found[0];
    assert_eq!(unit.origin, Origin::Fragment);
    assert_eq!(unit.text, "fn main() {\nx = 1\nprint(x)\n}\n");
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
fn doc_code_blocks_are_scanned_for_literals() {
    let src = "//! ```\n//! let src = \"fn main() {\\n    print(1)\\n}\\n\";\n//! ```\n//! ```text\n//! \"no\"\n//! ```\n";
    let found = units(FileKind::Rust, src);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].text, "fn main() {\n    print(1)\n}\n");
    assert_eq!(found[0].line, 2);
    let at = found[0].text.rfind(')').map(|i| i + 1);
    let file = at.and_then(|at| found[0].file_offset(at));
    assert!(file.is_some_and(|f| src[..f].ends_with("print(1)")));
}

#[test]
fn format_templates_are_kept_only_when_they_look_like_programs() {
    let src = "format!(\"fn main() {{\\n    {}\\n}}\\n\"); format!(\"{} items\"); \
               writeln!(out, \"fn {}({}) -> {}\", a, b, c); concat!(\"x\", \"fn f() {\\n\")";
    let origins: Vec<Origin> = units(FileKind::Rust, src)
        .into_iter()
        .map(|u| u.origin)
        .collect();
    assert_eq!(
        origins,
        [
            Origin::FormatTemplate,
            Origin::FormatTemplate,
            Origin::Concatenated
        ]
    );
}

#[test]
fn programs_are_told_from_other_text() {
    assert!(looks_like_typhoon("fn main() {\n    x = \n}\n"));
    assert!(looks_like_typhoon("pub struct P {"));
    assert!(!looks_like_typhoon("expected `fn` here"));
    assert!(!looks_like_typhoon("2 |     x = 1;"));
}
