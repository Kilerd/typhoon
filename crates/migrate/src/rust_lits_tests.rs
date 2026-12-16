use super::{RustStr, Tok, doc_comments, lex};

fn strings(src: &str) -> Vec<RustStr> {
    lex(src).strs
}

fn values(src: &str) -> Vec<String> {
    strings(src).into_iter().map(|s| s.value).collect()
}

/// The source text an edit after decoded byte `n - 1` lands behind.
fn before_end<'a>(src: &'a str, lit: &RustStr, n: usize) -> &'a str {
    &src[..lit.ends[n - 1]]
}

#[test]
fn a_cooked_string_is_decoded_and_mapped_back() {
    let src = r#"let s = "a\n\"b\" \u{e9}x";"#;
    let lits = strings(src);
    assert_eq!(lits.len(), 1);
    let lit = &lits[0];
    assert_eq!(lit.value, "a\n\"b\" éx");
    // After the decoded `\n`, the source is just past the escape.
    assert!(before_end(src, lit, 2).ends_with(r"a\n"));
    // After `é` (two bytes), past the whole `\u{e9}`.
    assert!(before_end(src, lit, 8).ends_with(r"\u{e9}"));
    assert!(before_end(src, lit, lit.value.len()).ends_with('x'));
    assert!(src[lit.start..].starts_with(r#""a\n"#));
}

#[test]
fn a_line_continuation_decodes_to_nothing() {
    let src = "f(\"a\\\n    b\", \"c\\\r\n  d\")";
    let lits = strings(src);
    assert_eq!(lits[0].value, "ab");
    assert_eq!(&src[..lits[0].ends[0]], "f(\"a");
    assert_eq!(lits[1].value, "cd");
}

#[test]
fn unicode_escapes_may_hold_underscores() {
    assert_eq!(values(r#""\u{0_031}\u{1F_600}\x41""#), ["1😀A"]);
}

#[test]
fn an_invalid_escape_is_reported_and_never_decoded() {
    // `\x` takes two hex digits of an ASCII value; `\u{...}` cannot start
    // with `_` or name a surrogate; `\q` is no escape. None of them may
    // stop the lexer inside a character.
    for bad in [
        "\"\\x中\"",
        "\"\\x8\"",
        "\"\\x80\"",
        "\"\\u{_31}\"",
        "\"\\u{d800}\"",
        "\"\\u{1234567}\"",
        "\"\\u{31\"",
        "\"\\q\"",
    ] {
        let src = format!("let s = {bad}; let t = \"ok\";");
        let lexed = lex(&src);
        assert_eq!(lexed.bad.len(), 1, "{bad}");
        let found = &lexed.bad[0];
        assert_eq!(&src[found.start..found.end], bad);
        assert_eq!(&src[found.escape..found.escape + 1], "\\");
        let kept: Vec<&str> = lexed.strs.iter().map(|s| s.value.as_str()).collect();
        assert_eq!(kept, ["ok"], "{bad}");
    }
}

#[test]
fn raw_strings_keep_their_text() {
    let src = r####"x(r#"fn main() { "q" }"#, r"y")"####;
    assert_eq!(values(src), ["fn main() { \"q\" }", "y"]);
}

#[test]
fn comments_chars_lifetimes_and_byte_strings_are_skipped() {
    let src = "// \"no\"\n/* \"no\" /* \"no\" */ */ let c = '\"'; let d = '\\''; \
               fn f<'a>(x: &'a str) {} let b = b\"no\\xff\"; let r#type = 1; let s = \"yes\";";
    assert_eq!(values(src), ["yes"]);
    let lexed = lex(src);
    let names: Vec<&Tok> = lexed.tokens.iter().map(|t| &t.tok).collect();
    assert!(names.contains(&&Tok::Ident("type".to_string())));
}

#[test]
fn brackets_are_tokens() {
    let kinds: Vec<Tok> = lex("concat![\"a\"]{}")
        .tokens
        .into_iter()
        .map(|t| t.tok)
        .collect();
    assert_eq!(
        kinds,
        [
            Tok::Ident("concat".to_string()),
            Tok::Punct(b'!'),
            Tok::Open(b'['),
            Tok::Str(0),
            Tok::Close(b']'),
            Tok::Open(b'{'),
            Tok::Close(b'}'),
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

#[test]
fn doc_comment_markers_in_strings_and_block_comments_are_no_docs() {
    let src = "fn t() {\n    let expected = r\"\n/// ```typhoon\n/// fn main() { print(1) }\n\
               /// ```\n\";\n    /* \n/// x\n */\n    let s = \"\n//! y\n\"; /// z\n}\n";
    assert!(doc_comments(src).is_empty(), "{:?}", doc_comments(src));
}
