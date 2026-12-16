use super::{Context, doc_comments, string_literals};

/// The source text an edit after decoded byte `n - 1` lands behind.
fn before_end<'a>(src: &'a str, lit: &super::RustStr, n: usize) -> &'a str {
    &src[..lit.ends[n - 1]]
}

#[test]
fn a_cooked_string_is_decoded_and_mapped_back() {
    let src = r#"let s = "a\n\"b\" \u{e9}x";"#;
    let lits = string_literals(src);
    assert_eq!(lits.len(), 1);
    let lit = &lits[0];
    assert_eq!(lit.value, "a\n\"b\" éx");
    // After the decoded `\n`, the source is just past the escape.
    assert!(before_end(src, lit, 2).ends_with(r"a\n"));
    // After `é` (two bytes), past the whole `\u{e9}`.
    assert!(before_end(src, lit, 8).ends_with(r"\u{e9}"));
    assert!(before_end(src, lit, lit.value.len()).ends_with('x'));
}

#[test]
fn a_line_continuation_decodes_to_nothing() {
    let src = "f(\"a\\\n    b\")";
    let lit = &string_literals(src)[0];
    assert_eq!(lit.value, "ab");
    assert_eq!(&src[..lit.ends[0]], "f(\"a");
}

#[test]
fn raw_strings_keep_their_text() {
    let src = r####"x(r#"fn main() { "q" }"#, r"y")"####;
    let values: Vec<String> = string_literals(src).into_iter().map(|l| l.value).collect();
    assert_eq!(values, ["fn main() { \"q\" }", "y"]);
}

#[test]
fn comments_chars_lifetimes_and_byte_strings_are_skipped() {
    let src = "// \"no\"\n/* \"no\" /* \"no\" */ */ let c = '\"'; let d = '\\''; \
               fn f<'a>(x: &'a str) {} let b = b\"no\"; let r#type = 1; let s = \"yes\";";
    let values: Vec<String> = string_literals(src).into_iter().map(|l| l.value).collect();
    assert_eq!(values, ["yes"]);
}

#[test]
fn the_context_names_the_call_or_macro_and_the_argument() {
    let src = "ok_main(\n    \"a\",\n); t.stmts(\"b\"); format!(\"c\"); \
               writeln!(out, \"d {}\", f(1, \"e\")); [\"f\"]; concat!(\"g\", \"h\")";
    let contexts: Vec<Context> = string_literals(src)
        .into_iter()
        .map(|l| l.context)
        .collect();
    let call = |name: &str, arg| Context::Call {
        name: name.to_string(),
        arg,
    };
    let mac = |name: &str, arg| Context::Macro {
        name: name.to_string(),
        arg,
    };
    assert_eq!(
        contexts,
        [
            call("ok_main", 0),
            call("stmts", 0),
            mac("format", 0),
            mac("writeln", 1),
            call("f", 1),
            Context::Other,
            mac("concat", 0),
            mac("concat", 1),
        ]
    );
}

#[test]
fn doc_comment_runs_lose_their_markers() {
    let src = "//! a\n//!\n//!  b\nfn x() {}\n    /// c\n//// not a doc\n";
    let docs = doc_comments(src);
    let texts: Vec<&str> = docs.iter().map(|d| d.text.as_str()).collect();
    assert_eq!(texts, ["a\n\n b\n", "c\n"]);
    // Each byte maps to the byte just past it in the file.
    let first = &docs[0];
    assert_eq!(&src[..first.ends[0]], "//! a");
    let c = &docs[1];
    assert!(src[..c.ends[0]].ends_with("/// c"));
}
