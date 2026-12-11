//! Unit tests of the `SourceMap`: file ids, line and column lookup, line text and span text.

use super::*;

#[test]
fn add_returns_increasing_ids() {
    let mut sm = SourceMap::new();
    let a = sm.add("a.ty", "a");
    let b = sm.add("b.ty", "b");
    assert_eq!((a, b), (FileId(0), FileId(1)));
    assert_eq!(sm.len(), 2);
    assert!(!sm.is_empty());
    assert!(SourceMap::new().is_empty());
}

#[test]
fn name_and_text_round_trip() {
    let mut sm = SourceMap::new();
    let f = sm.add("main.ty", "fn main() {}\n");
    assert_eq!(sm.name(f), "main.ty");
    assert_eq!(sm.text(f), "fn main() {}\n");
    assert_eq!(sm.try_name(FileId(7)), None);
    assert_eq!(sm.try_text(FileId(7)), None);
}

#[test]
fn line_col_single_line() {
    let mut sm = SourceMap::new();
    let f = sm.add("a.ty", "abcdef");
    assert_eq!(sm.line_col(f, 0), (1, 1));
    assert_eq!(sm.line_col(f, 3), (1, 4));
    assert_eq!(sm.line_col(f, 6), (1, 7));
}

#[test]
fn line_col_multi_line() {
    let mut sm = SourceMap::new();
    //              0123 4567 89
    let f = sm.add("a.ty", "abc\ndef\ngh");
    assert_eq!(sm.line_col(f, 0), (1, 1));
    assert_eq!(sm.line_col(f, 3), (1, 4)); // the '\n' itself
    assert_eq!(sm.line_col(f, 4), (2, 1));
    assert_eq!(sm.line_col(f, 6), (2, 3));
    assert_eq!(sm.line_col(f, 8), (3, 1));
    assert_eq!(sm.line_col(f, 9), (3, 2));
}

#[test]
fn line_col_empty_lines() {
    let mut sm = SourceMap::new();
    let f = sm.add("a.ty", "\n\nx\n");
    assert_eq!(sm.line_col(f, 0), (1, 1));
    assert_eq!(sm.line_col(f, 1), (2, 1));
    assert_eq!(sm.line_col(f, 2), (3, 1));
    assert_eq!(sm.line_col(f, 3), (3, 2));
}

#[test]
fn line_col_counts_characters_not_bytes() {
    let mut sm = SourceMap::new();
    // "héllo" -> h(1) é(2 bytes) l l o
    let f = sm.add("a.ty", "héllo\nwörld");
    assert_eq!(sm.line_col(f, 0), (1, 1));
    assert_eq!(sm.line_col(f, 1), (1, 2)); // start of 'é'
    assert_eq!(sm.line_col(f, 3), (1, 3)); // 'l', one char after 'é'
    assert_eq!(sm.line_col(f, 6), (1, 6)); // '\n'
    assert_eq!(sm.line_col(f, 7), (2, 1)); // 'w'
    assert_eq!(sm.line_col(f, 10), (2, 3)); // 'r' after two-byte 'ö'
    assert_eq!(sm.line_col(f, 9), (2, 2)); // inside 'ö', snapped to its start
}

#[test]
fn line_col_with_astral_chars() {
    let mut sm = SourceMap::new();
    // 🌀 is 4 bytes.
    let f = sm.add("a.ty", "🌀x");
    assert_eq!(sm.line_col(f, 0), (1, 1));
    assert_eq!(sm.line_col(f, 4), (1, 2));
    assert_eq!(sm.line_col(f, 5), (1, 3));
}

#[test]
fn line_col_clamps_past_end() {
    let mut sm = SourceMap::new();
    let f = sm.add("a.ty", "ab\ncd");
    assert_eq!(sm.line_col(f, 100), (2, 3));
}

#[test]
fn line_col_empty_file() {
    let mut sm = SourceMap::new();
    let f = sm.add("a.ty", "");
    assert_eq!(sm.line_col(f, 0), (1, 1));
}

#[test]
fn line_col_crlf_text() {
    let mut sm = SourceMap::new();
    let f = sm.add("a.ty", "ab\r\ncd");
    assert_eq!(sm.line_col(f, 2), (1, 3)); // '\r'
    assert_eq!(sm.line_col(f, 4), (2, 1)); // 'c'
}

#[test]
fn line_starts_are_recorded() {
    let mut sm = SourceMap::new();
    let f = sm.add("a.ty", "abc\ndef\n");
    assert_eq!(sm.line_starts(f), &[0, 4, 8]);
}

#[test]
fn line_text_strips_line_endings() {
    let mut sm = SourceMap::new();
    let f = sm.add("a.ty", "abc\r\ndef\nghi");
    assert_eq!(sm.line_text(f, 1), Some("abc"));
    assert_eq!(sm.line_text(f, 2), Some("def"));
    assert_eq!(sm.line_text(f, 3), Some("ghi"));
    assert_eq!(sm.line_text(f, 4), None);
    assert_eq!(sm.line_text(f, 0), None);
}

#[test]
fn span_text_extracts_source() {
    let mut sm = SourceMap::new();
    let f = sm.add("a.ty", "fn main() {}");
    assert_eq!(sm.span_text(Span::new(f, 3, 7)), Some("main"));
    assert_eq!(sm.span_text(Span::new(f, 3, 100)), None);
    assert_eq!(sm.span_text(Span::dummy()), None);
}

#[test]
#[should_panic(expected = "unknown FileId")]
fn unknown_file_panics() {
    let sm = SourceMap::new();
    sm.text(FileId(3));
}
