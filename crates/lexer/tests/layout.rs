//! Layout: line-start marks, blank/comment lines, tabs, CRLF, and line breaks inside delimiters.

mod common;

use common::{content_kinds, dump, kinds, lex, lex_ok, marks, messages};
use typhoon_lexer::TokenKind as K;

/// Line breaks produce no token; the first token of each line is marked, and
/// `Eof` has an empty span.
#[test]
fn line_starts_are_marked_and_eof_is_empty() {
    let tokens = lex_ok("if a {\n    b;\n}\n");
    assert_eq!(
        dump("if a {\n    b;\n}\n"),
        "If @0..2 line_start\n\
         Ident `a` @3..4\n\
         LBrace @5..6\n\
         Ident `b` @11..12 line_start\n\
         Semi @12..13\n\
         RBrace @14..15 line_start\n\
         Eof @16..16 line_start"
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
        marks("fn f() {\n    if x {\n        y;\n    }\n}\n"),
        vec![
            (K::Fn, true),
            (K::Ident("f".into()), false),
            (K::LParen, false),
            (K::RParen, false),
            (K::LBrace, false),
            (K::If, true),
            (K::Ident("x".into()), false),
            (K::LBrace, false),
            (K::Ident("y".into()), true),
            (K::Semi, false),
            (K::RBrace, true),
            (K::RBrace, true),
            (K::Eof, true),
        ]
    );
}

#[test]
fn line_breaks_inside_delimiters_only_mark_the_next_token() {
    // The lexer treats every line break alike; the parser decides which of
    // the marks matter (RFC-0015 §4.4).
    assert_eq!(
        marks("xs = [\n    1,\n    2,\n];\n"),
        vec![
            (K::Ident("xs".into()), true),
            (K::Eq, false),
            (K::LBracket, false),
            (K::Int(1), true),
            (K::Comma, false),
            (K::Int(2), true),
            (K::Comma, false),
            (K::RBracket, true),
            (K::Semi, false),
            (K::Eof, true),
        ]
    );
}

#[test]
fn several_statements_on_one_line_share_their_line_start() {
    assert_eq!(
        marks("a; b;\nc;"),
        vec![
            (K::Ident("a".into()), true),
            (K::Semi, false),
            (K::Ident("b".into()), false),
            (K::Semi, false),
            (K::Ident("c".into()), true),
            (K::Semi, false),
            (K::Eof, false),
        ]
    );
}

#[test]
fn a_stray_closing_delimiter_keeps_the_next_line_start() {
    assert_eq!(
        marks(")\nx\n"),
        vec![
            (K::RParen, true),
            (K::Ident("x".into()), true),
            (K::Eof, true),
        ]
    );
}

#[test]
fn blank_and_comment_lines_between_tokens_mark_once() {
    let src = "x\n\n# first\n   \n    # second\ny\n";
    assert_eq!(
        marks(src),
        vec![
            (K::Ident("x".into()), true),
            (K::Ident("y".into()), true),
            (K::Eof, true),
        ]
    );
}

#[test]
fn blank_lines_produce_nothing() {
    assert_eq!(kinds("\n\n\n"), vec![K::Eof]);
    assert_eq!(kinds("   \n\t\n"), vec![K::Eof]);
    assert_eq!(marks(""), vec![(K::Eof, true)]);
}

#[test]
fn a_file_may_start_with_blank_lines_and_comments() {
    let tokens = lex_ok("\n# hi\n\nx\n");
    assert_eq!(tokens[0].kind, K::Ident("x".into()));
    assert_eq!(tokens[0].span.start, 7);
    assert!(tokens[0].line_start);
}

#[test]
fn trailing_whitespace_is_ignored() {
    let src = "x = 1   \ny = 2\n";
    let tokens = lex_ok(src);
    let one = &tokens[2];
    assert_eq!(one.kind, K::Int(1));
    assert!(!one.line_start);
    let y = &tokens[3];
    assert_eq!(&src[y.span.range()], "y");
    assert_eq!(y.span.start, 9);
    assert!(y.line_start);
}

#[test]
fn file_without_a_trailing_newline() {
    assert_eq!(
        dump("x = 1"),
        "Ident `x` @0..1 line_start\nEq @2..3\nInt 1 @4..5\nEof @5..5"
    );
}

#[test]
fn crlf_line_breaks() {
    let src = "fn f() {\r\n    return;\r\n}\r\n";
    let tokens = lex_ok(src);
    let ret = tokens
        .iter()
        .find(|t| t.kind == K::Return)
        .expect("a `return`");
    assert_eq!(ret.span.start, 14);
    assert_eq!(
        marks(src),
        vec![
            (K::Fn, true),
            (K::Ident("f".into()), false),
            (K::LParen, false),
            (K::RParen, false),
            (K::LBrace, false),
            (K::Return, true),
            (K::Semi, false),
            (K::RBrace, true),
            (K::Eof, true),
        ]
    );
    let eof = tokens.last().expect("an `Eof`");
    assert_eq!(eof.span.start as usize, src.len());
}

#[test]
fn crlf_blank_lines_and_comments() {
    assert_eq!(
        marks("\r\n# c\r\nx\r\n"),
        vec![(K::Ident("x".into()), true), (K::Eof, true)]
    );
}

#[test]
fn a_lone_carriage_return_is_ordinary_whitespace() {
    assert_eq!(
        content_kinds("a\rb"),
        vec![K::Ident("a".into()), K::Ident("b".into())]
    );
    assert_eq!(
        marks("a\rb"),
        vec![
            (K::Ident("a".into()), true),
            (K::Ident("b".into()), false),
            (K::Eof, false),
        ]
    );
    assert_eq!(
        marks("a\n\rb\n"),
        vec![
            (K::Ident("a".into()), true),
            (K::Ident("b".into()), true),
            (K::Eof, true),
        ]
    );
}

#[test]
fn tabs_are_accepted_as_ordinary_whitespace_everywhere() {
    assert!(messages("fn main() {\n\tx = 1;\n\t\ty = 2;\n}\n").is_empty());
    assert!(messages("   \n\t\n\t# comment\nx\t= 1;\n").is_empty());
    assert_eq!(
        marks("\tx\n\t\ty\n"),
        vec![
            (K::Ident("x".into()), true),
            (K::Ident("y".into()), true),
            (K::Eof, true),
        ]
    );
}

#[test]
fn a_line_of_only_invalid_characters_marks_nothing_itself() {
    let (tokens, diags) = lex("x\n$\ny\n");
    assert_eq!(diags.len(), 1);
    let marks: Vec<_> = tokens.into_iter().map(|t| (t.kind, t.line_start)).collect();
    assert_eq!(
        marks,
        vec![
            (K::Ident("x".into()), true),
            (K::Ident("y".into()), true),
            (K::Eof, true),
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
