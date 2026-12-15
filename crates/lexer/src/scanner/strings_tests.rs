use typhoon_diag::{Diagnostics, FileId, Span};

use super::*;

const F: FileId = FileId(3);

/// The span `start..end` of the test file.
fn at(start: u32, end: u32) -> Span {
    Span::new(F, start, end)
}

/// Runs [`Scanner::finish_fstring_hole`] on `hole` of `src`, with the cursor
/// just after the closing `}` (the end of `src`), and returns what it pushed
/// and reported.
fn finish(src: &str, hole: FStringHole) -> (Vec<RawFStringPart>, Diagnostics) {
    let mut diags = Diagnostics::new();
    let mut parts = Vec::new();
    let mut scanner = Scanner::new(F, src, 0, &mut diags);
    scanner.pos = src.len();
    scanner.finish_fstring_hole(&mut parts, hole);
    (parts, diags)
}

#[test]
fn a_hole_without_a_spec_spans_its_expression_up_to_the_brace() {
    let hole = FStringHole {
        open: 0,
        expr_start: 1,
        expr_end: None,
        spec_start: None,
        close: 2,
    };
    let (parts, diags) = finish("{x}", hole);
    assert!(diags.is_empty());
    assert_eq!(
        parts,
        vec![RawFStringPart::Expr {
            text: "x".into(),
            span: at(1, 2),
            spec: None,
            spec_span: None,
            full_span: at(0, 3),
        }]
    );
}

#[test]
fn a_hole_with_a_spec_trims_the_expression_and_keeps_the_spec_raw() {
    let hole = FStringHole {
        open: 0,
        expr_start: 1,
        expr_end: Some(8),
        spec_start: Some(9),
        close: 12,
    };
    let (parts, diags) = finish("{ a + b :> 8}", hole);
    assert!(diags.is_empty());
    assert_eq!(
        parts,
        vec![RawFStringPart::Expr {
            text: "a + b".into(),
            span: at(2, 7),
            spec: Some("> 8".into()),
            spec_span: Some(at(9, 12)),
            full_span: at(0, 13),
        }]
    );
}

#[test]
fn an_empty_spec_is_kept_as_an_empty_string() {
    let hole = FStringHole {
        open: 0,
        expr_start: 1,
        expr_end: Some(2),
        spec_start: Some(3),
        close: 3,
    };
    let (parts, diags) = finish("{x:}", hole);
    assert!(diags.is_empty());
    assert_eq!(
        parts,
        vec![RawFStringPart::Expr {
            text: "x".into(),
            span: at(1, 2),
            spec: Some(String::new()),
            spec_span: Some(at(3, 3)),
            full_span: at(0, 4),
        }]
    );
}

#[test]
fn a_blank_expression_is_reported_over_the_whole_hole() {
    for (src, hole) in [
        (
            "{  }",
            FStringHole {
                open: 0,
                expr_start: 1,
                expr_end: None,
                spec_start: None,
                close: 3,
            },
        ),
        (
            "{ :>4}",
            FStringHole {
                open: 0,
                expr_start: 1,
                expr_end: Some(2),
                spec_start: Some(3),
                close: 5,
            },
        ),
    ] {
        let len = u32::try_from(src.len()).expect("a short source");
        let (parts, diags) = finish(src, hole);
        assert!(parts.is_empty(), "{src:?}");
        let [diag] = diags.as_slice() else {
            panic!("expected one diagnostic for {src:?}, got {diags:?}");
        };
        assert_eq!(diag.message, "empty expression in f-string", "{src:?}");
        assert_eq!(diag.span(), Some(at(0, len)), "{src:?}");
    }
}

#[test]
fn scanning_goes_on_after_a_blank_hole() {
    // Byte offsets: `前` 2..5, `{ :>4}` 5..11, `后` 11..14, `{x}` 14..17.
    let src = "f\"前{ :>4}后{x}\"";
    let mut diags = Diagnostics::new();
    let tokens = Scanner::new(F, src, 0, &mut diags).run();
    let [diag] = diags.as_slice() else {
        panic!("expected one diagnostic, got {diags:?}");
    };
    assert_eq!(diag.message, "empty expression in f-string");
    assert_eq!(diag.span(), Some(at(5, 11)));
    assert_eq!(
        tokens[0].kind,
        TokenKind::FString(vec![
            RawFStringPart::Literal {
                value: "前".into(),
                span: at(2, 5),
            },
            RawFStringPart::Literal {
                value: "后".into(),
                span: at(11, 14),
            },
            RawFStringPart::Expr {
                text: "x".into(),
                span: at(15, 16),
                spec: None,
                spec_span: None,
                full_span: at(14, 17),
            },
        ])
    );
    assert_eq!(tokens[0].span, at(0, 18));
}
