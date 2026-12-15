use typhoon_diag::{Diagnostics, FileId};

use super::*;
use crate::token::TokenKind as K;

/// Runs [`Scanner::pick_repeat_eq`] on `src` after its first character, and
/// returns the token, if any, and the rest of the input.
fn repeat_eq(src: &str) -> (Option<TokenKind>, &str) {
    let mut diags = Diagnostics::new();
    let mut scanner = Scanner::new(FileId(0), src, 0, &mut diags);
    let c = scanner.bump().expect("a non-empty source");
    let kind = scanner.pick_repeat_eq(c);
    let rest = &src[scanner.pos..];
    assert!(diags.is_empty(), "{src:?}");
    (kind, rest)
}

#[test]
fn single_char_token_covers_every_lone_punctuation() {
    for (c, kind) in [
        (':', K::Colon),
        (',', K::Comma),
        (';', K::Semi),
        ('@', K::At),
        ('?', K::Question),
        ('~', K::Tilde),
        ('(', K::LParen),
        ('[', K::LBracket),
        ('{', K::LBrace),
        (')', K::RParen),
        (']', K::RBracket),
        ('}', K::RBrace),
    ] {
        assert_eq!(single_char_token(c), Some(kind), "{c:?}");
    }
}

#[test]
fn single_char_token_leaves_other_characters_alone() {
    for c in [
        '+', '-', '*', '/', '%', '=', '!', '<', '>', '.', '|', '&', '^', '$', '`', '\\', 'a', '1',
        '"', ' ', '\n', 'é',
    ] {
        assert_eq!(single_char_token(c), None, "{c:?}");
    }
}

#[test]
fn pick_repeat_eq_picks_each_of_the_four_spellings() {
    for (src, kind, rest) in [
        ("*", K::Star, ""),
        ("*=", K::StarEq, ""),
        ("**", K::StarStar, ""),
        ("**=", K::StarStarEq, ""),
        ("/", K::Slash, ""),
        ("/=", K::SlashEq, ""),
        ("//", K::SlashSlash, ""),
        ("//=", K::SlashSlashEq, ""),
        ("<", K::Lt, ""),
        ("<=", K::LtEq, ""),
        ("<<", K::LtLt, ""),
        ("<<=", K::LtLtEq, ""),
        (">", K::Gt, ""),
        (">=", K::GtEq, ""),
        (">>", K::GtGt, ""),
        (">>=", K::GtGtEq, ""),
    ] {
        assert_eq!(repeat_eq(src), (Some(kind), rest), "{src:?}");
    }
}

#[test]
fn pick_repeat_eq_stops_at_the_longest_operator() {
    for (src, kind, rest) in [
        ("* x", K::Star, " x"),
        ("*=*", K::StarEq, "*"),
        ("***", K::StarStar, "*"),
        ("**==", K::StarStarEq, "="),
        ("/=/", K::SlashEq, "/"),
        ("<=<", K::LtEq, "<"),
        ("<=>", K::LtEq, ">"),
        ("<<<", K::LtLt, "<"),
        ("<<=<", K::LtLtEq, "<"),
        ("<>", K::Lt, ">"),
        (">=>", K::GtEq, ">"),
        (">>>=", K::GtGt, ">="),
        ("><", K::Gt, "<"),
    ] {
        assert_eq!(repeat_eq(src), (Some(kind), rest), "{src:?}");
    }
}

#[test]
fn pick_repeat_eq_leaves_other_characters_unconsumed() {
    for (src, rest) in [
        ("++", "+"),
        ("+=", "="),
        ("--", "-"),
        ("==", "="),
        ("!=", "="),
        ("%=", "="),
        ("..", "."),
        ("|=", "="),
        ("&&", "&"),
        ("^=", "="),
        ("::", ":"),
        ("((", "("),
        ("{=", "="),
        ("$$", "$"),
        ("é=", "="),
    ] {
        assert_eq!(repeat_eq(src), (None, rest), "{src:?}");
    }
}
