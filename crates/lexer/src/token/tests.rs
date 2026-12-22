use super::*;

#[test]
fn keywords_round_trip() {
    for text in [
        "fn", "struct", "union", "enum", "impl", "trait", "let", "mut", "const", "pub", "if",
        "elif", "else", "while", "for", "in", "not", "and", "or", "return", "break", "continue",
        "pass", "True", "False", "None", "Ok", "Err", "is", "import", "from", "try", "except",
        "finally", "raise", "match", "case", "as",
    ] {
        let kind = TokenKind::keyword(text).unwrap_or_else(|| panic!("`{text}` is not a keyword"));
        assert!(kind.is_keyword(), "`{text}` should be a keyword");
        assert_eq!(kind.fixed_text(), Some(text));
    }
}

#[test]
fn non_keywords() {
    // `class` and `def` are not keywords: the parser explains them when
    // they start a declaration, and they stay usable as plain names.
    for text in [
        "def", "class", "self", "print", "iff", "Fn", "lambda", "int", "list", "Result", "ok",
        "err", "panic",
    ] {
        assert_eq!(
            TokenKind::keyword(text),
            None,
            "`{text}` must not be a keyword"
        );
    }
}

#[test]
fn identifiers_are_not_keywords() {
    assert!(!TokenKind::Ident("fnord".into()).is_keyword());
    assert_eq!(TokenKind::Ident("fnord".into()).ident_name(), Some("fnord"));
    assert_eq!(TokenKind::Int(1).ident_name(), None);
}

#[test]
fn describe_is_diagnostic_friendly() {
    assert_eq!(TokenKind::Colon.describe(), "`:`");
    assert_eq!(TokenKind::Fn.describe(), "`fn`");
    assert_eq!(TokenKind::Ident("x".into()).describe(), "`x`");
    assert_eq!(TokenKind::Int(42).describe(), "`42`");
    assert_eq!(TokenKind::Float(1.5).describe(), "`1.5`");
    assert_eq!(TokenKind::Str("hi".into()).describe(), "string literal");
    assert_eq!(TokenKind::FString(vec![]).describe(), "f-string");
    assert_eq!(
        TokenKind::IntMinMagnitude.describe(),
        "`9223372036854775808`"
    );
    assert_eq!(TokenKind::Eof.describe(), "end of file");
    assert_eq!(TokenKind::GtGt.to_string(), "`>>`");
}

#[test]
fn fixed_text_is_none_for_variable_tokens() {
    assert_eq!(TokenKind::Ident("x".into()).fixed_text(), None);
    assert_eq!(TokenKind::Int(1).fixed_text(), None);
    assert_eq!(TokenKind::IntMinMagnitude.fixed_text(), None);
    assert_eq!(TokenKind::Eof.fixed_text(), None);
}
