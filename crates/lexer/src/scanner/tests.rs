use super::*;

const F: FileId = FileId(7);

/// Runs the scanner over `src` and returns the tokens and diagnostics.
fn run(src: &str) -> (Vec<Token>, Diagnostics) {
    let mut diags = Diagnostics::new();
    let tokens = Scanner::new(F, src, 0, &mut diags).run();
    (tokens, diags)
}

/// A scanner over `src` with a fresh diagnostics sink.
fn scanner<'a>(src: &'a str, diags: &'a mut Diagnostics) -> Scanner<'a> {
    Scanner::new(F, src, 0, diags)
}

#[test]
fn ident_character_classes() {
    assert!(is_ident_start('a') && is_ident_start('Z') && is_ident_start('_'));
    assert!(!is_ident_start('1') && !is_ident_start('é') && !is_ident_start(' '));
    assert!(is_ident_continue('a') && is_ident_continue('9') && is_ident_continue('_'));
    assert!(!is_ident_continue('-') && !is_ident_continue('é'));
}

#[test]
fn quoted_escapes_control_characters() {
    assert_eq!(quoted('$'), "`$`");
    assert_eq!(quoted('é'), "`é`");
    assert_eq!(quoted('\u{7}'), "`\\u{7}`");
}

#[test]
fn cursor_walks_multi_byte_characters() {
    let mut diags = Diagnostics::new();
    let mut scanner = scanner("é1", &mut diags);
    assert_eq!(scanner.peek(), Some('é'));
    assert_eq!(scanner.peek_nth(1), Some('1'));
    assert_eq!(scanner.bump(), Some('é'));
    assert_eq!(scanner.pos, 2, "`é` is two bytes wide");
    assert!(scanner.eat('1'));
    assert!(scanner.at_eof());
    assert_eq!(scanner.bump(), None);
}

#[test]
fn line_break_recognition() {
    let mut diags = Diagnostics::new();

    let mut unix = scanner("\n", &mut diags);
    assert!(unix.at_line_break());
    unix.skip_line_break();
    assert_eq!(unix.pos, 1);

    let mut windows = scanner("\r\n", &mut diags);
    assert!(windows.at_line_break());
    windows.skip_line_break();
    assert_eq!(windows.pos, 2);

    let lone = scanner("\rx", &mut diags);
    assert!(!lone.at_line_break(), "a lone `\\r` is not a line break");
}

#[test]
fn inline_whitespace_skips_spaces_tabs_and_lone_cr() {
    let mut diags = Diagnostics::new();
    for (src, expected_pos) in [
        ("    x", 4),
        ("x", 0),
        (" \t x", 3),
        ("\t\tx", 2),
        ("\r  x", 3),
    ] {
        let mut s = scanner(src, &mut diags);
        s.skip_inline_whitespace();
        assert_eq!(s.pos, expected_pos, "{src:?}");
    }
    assert!(diags.is_empty());
}

#[test]
fn spans_are_shifted_by_the_base_offset() {
    let mut diags = Diagnostics::new();
    let scanner = Scanner::new(F, "abc", 100, &mut diags);
    assert_eq!(scanner.span(1, 2), Span::new(F, 101, 102));
}

#[test]
fn the_base_offset_saturates_instead_of_overflowing() {
    let mut diags = Diagnostics::new();
    let scanner = Scanner::new(F, "abc", u32::MAX, &mut diags);
    assert_eq!(scanner.span(1, 2), Span::new(F, u32::MAX, u32::MAX));
}

#[test]
fn blank_and_comment_lines_only_mark_the_next_token() {
    let (tokens, diags) = run("if a {\n\n    # comment\n    x\n}\n");
    assert!(diags.is_empty());
    let marks: Vec<(TokenKind, bool)> =
        tokens.into_iter().map(|t| (t.kind, t.line_start)).collect();
    assert_eq!(
        marks,
        vec![
            (TokenKind::If, true),
            (TokenKind::Ident("a".into()), false),
            (TokenKind::LBrace, false),
            (TokenKind::Ident("x".into()), true),
            (TokenKind::RBrace, true),
            (TokenKind::Eof, true),
        ]
    );
}

#[test]
fn run_produces_a_terminated_stream_for_the_empty_input() {
    let (tokens, diags) = run("");
    assert!(diags.is_empty());
    assert_eq!(
        tokens,
        vec![Token::new(TokenKind::Eof, Span::new(F, 0, 0)).with_line_start(true)]
    );
}

#[test]
fn take_digits_skips_separators() {
    let mut diags = Diagnostics::new();
    let mut scanner = scanner("1_2_3x", &mut diags);
    let mut out = String::new();
    assert_eq!(scanner.take_digits(&mut out), 3);
    assert_eq!(out, "123");
    assert_eq!(scanner.peek(), Some('x'));
}

#[test]
fn skip_nested_string_stops_at_the_line_break() {
    let mut diags = Diagnostics::new();
    let mut closed = scanner("'abc'x", &mut diags);
    assert!(closed.skip_nested_string('\''));
    assert_eq!(closed.peek(), Some('x'));

    let mut open = scanner("'abc\n", &mut diags);
    assert!(!open.skip_nested_string('\''));
    assert!(open.at_line_break());

    let mut escaped = scanner(r"'a\'b'x", &mut diags);
    assert!(escaped.skip_nested_string('\''));
    assert_eq!(escaped.peek(), Some('x'));
}

#[test]
fn every_token_of_a_realistic_line_is_emitted_in_order() {
    let (tokens, diags) = run("total = total + xs[i] * 2\n");
    assert!(diags.is_empty());
    let kinds: Vec<_> = tokens.iter().map(|t| t.kind.clone()).collect();
    assert_eq!(
        kinds,
        vec![
            TokenKind::Ident("total".into()),
            TokenKind::Eq,
            TokenKind::Ident("total".into()),
            TokenKind::Plus,
            TokenKind::Ident("xs".into()),
            TokenKind::LBracket,
            TokenKind::Ident("i".into()),
            TokenKind::RBracket,
            TokenKind::Star,
            TokenKind::Int(2),
            TokenKind::Eof,
        ]
    );
    for pair in tokens.windows(2) {
        assert!(
            pair[0].span.start <= pair[1].span.start,
            "tokens are not ordered"
        );
    }
}
