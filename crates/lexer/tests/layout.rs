//! Layout: newlines, blank/comment lines, tabs, CRLF, and raw newlines inside delimiters.

mod common;

use common::{content_kinds, dump, kinds, lex, lex_ok, messages};
use typhoon_lexer::TokenKind as K;

/// `Eof` spans must be empty, `Newline` spans must cover the line break.
#[test]
fn layout_token_spans() {
    let tokens = lex_ok("if a {\n    b\n}\n");
    let dump = dump("if a {\n    b\n}\n");
    assert_eq!(
        dump,
        "If @0..2\n\
         Ident `a` @3..4\n\
         LBrace @5..6\n\
         Newline @6..7\n\
         Ident `b` @11..12\n\
         Newline @12..13\n\
         RBrace @13..14\n\
         Newline @14..15\n\
         Eof @15..15"
    );
    for token in &tokens {
        if matches!(token.kind, K::Eof) {
            assert!(token.span.is_empty(), "{token:?} must have an empty span");
        }
    }
}

#[test]
fn nested_brace_blocks_emit_no_indent_tokens() {
    assert_eq!(
        kinds("fn f() {\n    if x {\n        y\n    }\n}\n"),
        vec![
            K::Fn,
            K::Ident("f".into()),
            K::LParen,
            K::RParen,
            K::LBrace,
            K::Newline,
            K::If,
            K::Ident("x".into()),
            K::LBrace,
            K::Newline,
            K::Ident("y".into()),
            K::Newline,
            K::RBrace,
            K::Newline,
            K::RBrace,
            K::Newline,
            K::Eof,
        ]
    );
}

#[test]
fn newlines_inside_delimiters_are_emitted_for_the_parser() {
    // The lexer does not suppress `Newline` inside `()`, `[]`, or `{}`; the
    // parser decides whether a delimiter is an expression or a block.
    assert_eq!(
        kinds("xs = [\n    1,\n    2,\n]\n"),
        vec![
            K::Ident("xs".into()),
            K::Eq,
            K::LBracket,
            K::Newline,
            K::Int(1),
            K::Comma,
            K::Newline,
            K::Int(2),
            K::Comma,
            K::Newline,
            K::RBracket,
            K::Newline,
            K::Eof,
        ]
    );
}

#[test]
fn stray_closing_delimiter_leaves_newlines_intact() {
    assert_eq!(
        kinds(")\nx\n"),
        vec![
            K::RParen,
            K::Newline,
            K::Ident("x".into()),
            K::Newline,
            K::Eof,
        ]
    );
}

#[test]
fn at_most_one_newline_between_tokens_across_blank_and_comment_lines() {
    let src = "x\n\n# first\n   \n    # second\ny\n";
    assert_eq!(
        kinds(src),
        vec![
            K::Ident("x".into()),
            K::Newline,
            K::Ident("y".into()),
            K::Newline,
            K::Eof,
        ]
    );
}

#[test]
fn blank_lines_produce_nothing() {
    assert_eq!(kinds("\n\n\n"), vec![K::Eof]);
    assert_eq!(kinds("   \n\t\n"), vec![K::Eof]);
    assert_eq!(kinds(""), vec![K::Eof]);
}

#[test]
fn a_file_may_start_with_blank_lines_and_comments() {
    let tokens = lex_ok("\n# hi\n\nx\n");
    assert_eq!(tokens[0].kind, K::Ident("x".into()));
    assert_eq!(tokens[0].span.start, 7);
}

#[test]
fn trailing_whitespace_is_ignored() {
    let src = "x = 1   \ny = 2\n";
    let tokens = lex_ok(src);
    let newline = tokens
        .iter()
        .find(|t| t.kind == K::Newline)
        .expect("a newline");
    assert_eq!(&src[newline.span.range()], "\n");
    assert_eq!(newline.span.start, 8);
}

#[test]
fn file_without_a_trailing_newline() {
    assert_eq!(
        dump("x = 1"),
        "Ident `x` @0..1\nEq @2..3\nInt 1 @4..5\nNewline @5..5\nEof @5..5"
    );
}

#[test]
fn crlf_line_breaks() {
    let src = "fn f() {\r\n    return\r\n}\r\n";
    let tokens = lex_ok(src);
    let newline = tokens
        .iter()
        .find(|t| t.kind == K::Newline)
        .expect("a newline");
    assert_eq!(&src[newline.span.range()], "\r\n");
    assert_eq!(
        kinds(src),
        vec![
            K::Fn,
            K::Ident("f".into()),
            K::LParen,
            K::RParen,
            K::LBrace,
            K::Newline,
            K::Return,
            K::Newline,
            K::RBrace,
            K::Newline,
            K::Eof,
        ]
    );
}

#[test]
fn crlf_blank_lines_and_comments() {
    assert_eq!(
        kinds("\r\n# c\r\nx\r\n"),
        vec![K::Ident("x".into()), K::Newline, K::Eof]
    );
}

#[test]
fn a_lone_carriage_return_is_ordinary_whitespace() {
    assert_eq!(
        content_kinds("a\rb"),
        vec![K::Ident("a".into()), K::Ident("b".into())]
    );
    assert_eq!(
        kinds("a\n\rb\n"),
        vec![
            K::Ident("a".into()),
            K::Newline,
            K::Ident("b".into()),
            K::Newline,
            K::Eof,
        ]
    );
}

#[test]
fn tabs_are_accepted_as_ordinary_whitespace_everywhere() {
    assert!(messages("fn main() {\n\tx = 1\n\t\ty = 2\n}\n").is_empty());
    assert!(messages("   \n\t\n\t# comment\nx\t= 1\n").is_empty());
    assert_eq!(
        kinds("\tx\n\t\ty\n"),
        vec![
            K::Ident("x".into()),
            K::Newline,
            K::Ident("y".into()),
            K::Newline,
            K::Eof,
        ]
    );
}

#[test]
fn a_line_of_only_invalid_characters_emits_no_newline() {
    let (tokens, diags) = lex("x\n@\ny\n");
    assert_eq!(diags.len(), 1);
    let kinds: Vec<_> = tokens.into_iter().map(|t| t.kind).collect();
    assert_eq!(
        kinds,
        vec![
            K::Ident("x".into()),
            K::Newline,
            K::Ident("y".into()),
            K::Newline,
            K::Eof,
        ]
    );
}

#[test]
fn retired_keywords_elif_and_pass_remain_lexed_as_keywords() {
    assert_eq!(content_kinds("elif pass"), vec![K::Elif, K::Pass]);
}

#[test]
fn deeply_nested_braces_and_brackets_terminate() {
    let braces = format!("{}{}\n", "{".repeat(500), "}".repeat(500));
    let kinds_b = kinds(&braces);
    assert_eq!(kinds_b.iter().filter(|k| **k == K::LBrace).count(), 500);
    assert_eq!(kinds_b.iter().filter(|k| **k == K::RBrace).count(), 500);

    let parens = format!("x = {}{}\n", "(".repeat(500), ")".repeat(500));
    let kinds_p = kinds(&parens);
    assert_eq!(kinds_p.iter().filter(|k| **k == K::LParen).count(), 500);
}
