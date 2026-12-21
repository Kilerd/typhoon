//! Unit tests of the token dump: variant names, payload heads and the line layout.

use typhoon_diag::{FileId, Span};

use super::*;

const F: FileId = FileId(0);

fn span(start: u32, end: u32) -> Span {
    Span::new(F, start, end)
}

#[test]
fn variant_names() {
    assert_eq!(variant_name(&TokenKind::Fn), "Fn");
    assert_eq!(variant_name(&TokenKind::Ident("x".into())), "Ident");
    assert_eq!(variant_name(&TokenKind::Int(1)), "Int");
    assert_eq!(variant_name(&TokenKind::Str("a(b".into())), "Str");
    assert_eq!(variant_name(&TokenKind::FString(vec![])), "FString");
    assert_eq!(variant_name(&TokenKind::GtGt), "GtGt");
    assert_eq!(variant_name(&TokenKind::Eof), "Eof");
}

#[test]
fn heads_carry_the_payload() {
    assert_eq!(head(&TokenKind::Fn), "Fn");
    assert_eq!(head(&TokenKind::Ident("main".into())), "Ident `main`");
    assert_eq!(head(&TokenKind::Int(-3)), "Int -3");
    assert_eq!(head(&TokenKind::Float(1.5)), "Float 1.5");
    assert_eq!(head(&TokenKind::Float(2.0)), "Float 2.0");
    assert_eq!(head(&TokenKind::Str("a\nb".into())), "Str \"a\\nb\"");
}

#[test]
fn empty_input_is_an_empty_dump() {
    assert_eq!(dump_tokens(&[]), "");
}

#[test]
fn one_token_per_line_without_a_trailing_newline() {
    let tokens = vec![
        Token::new(TokenKind::Fn, span(0, 2)).with_line_start(true),
        Token::new(TokenKind::Semi, span(2, 3)),
        Token::new(TokenKind::Eof, span(4, 4)).with_line_start(true),
    ];
    assert_eq!(
        dump_tokens(&tokens),
        "Fn @0..2 line_start\nSemi @2..3\nEof @4..4 line_start"
    );
}

#[test]
fn f_string_parts_are_indented_continuation_lines() {
    let tokens = vec![Token::new(
        TokenKind::FString(vec![
            RawFStringPart::Literal {
                value: "i=".into(),
                span: span(2, 4),
            },
            RawFStringPart::Expr {
                text: "i".into(),
                span: span(5, 6),
                spec: None,
                spec_span: None,
                full_span: span(4, 7),
            },
            RawFStringPart::Expr {
                text: "x".into(),
                span: span(8, 9),
                spec: Some(".2f".into()),
                spec_span: Some(span(10, 13)),
                full_span: span(7, 14),
            },
        ]),
        span(0, 15),
    )];
    assert_eq!(
        dump_tokens(&tokens),
        "FString @0..15\n    \
             Literal \"i=\" @2..4\n    \
             Expr \"i\" @5..6 full @4..7\n    \
             Expr \"x\" @8..9 spec \".2f\" @10..13 full @7..14"
    );
}

#[test]
fn an_f_string_without_parts_takes_one_line() {
    let tokens = vec![Token::new(TokenKind::FString(vec![]), span(0, 3))];
    assert_eq!(dump_tokens(&tokens), "FString @0..3");
}
