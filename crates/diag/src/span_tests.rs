//! Unit tests of `Span`: bound ordering, merging, shrinking, slicing and display.

use super::*;

const F0: FileId = FileId(0);
const F1: FileId = FileId(1);

#[test]
fn new_orders_bounds() {
    let s = Span::new(F0, 5, 2);
    assert_eq!((s.start, s.end), (2, 5));
}

#[test]
fn len_and_empty() {
    assert_eq!(Span::new(F0, 3, 7).len(), 4);
    assert!(Span::new(F0, 3, 3).is_empty());
    assert!(!Span::new(F0, 3, 4).is_empty());
}

#[test]
fn merge_covers_both() {
    let a = Span::new(F0, 2, 5);
    let b = Span::new(F0, 10, 12);
    assert_eq!(a.merge(b), Span::new(F0, 2, 12));
    assert_eq!(b.merge(a), Span::new(F0, 2, 12));
}

#[test]
fn merge_nested() {
    let outer = Span::new(F0, 0, 20);
    let inner = Span::new(F0, 5, 6);
    assert_eq!(outer.merge(inner), outer);
}

#[test]
fn merge_with_dummy_returns_other() {
    let a = Span::new(F0, 2, 5);
    assert_eq!(a.merge(Span::dummy()), a);
    assert_eq!(Span::dummy().merge(a), a);
    assert!(Span::dummy().merge(Span::dummy()).is_dummy());
}

#[test]
fn merge_across_files_keeps_self() {
    let a = Span::new(F0, 2, 5);
    let b = Span::new(F1, 0, 1);
    assert_eq!(a.merge(b), a);
}

#[test]
fn shrink() {
    let s = Span::new(F0, 4, 9);
    assert_eq!(s.shrink_to_start(), Span::new(F0, 4, 4));
    assert_eq!(s.shrink_to_end(), Span::new(F0, 9, 9));
}

#[test]
fn range_slices_source() {
    let text = "hello world";
    let s = Span::new(F0, 6, 11);
    assert_eq!(&text[s.range()], "world");
}

#[test]
fn dummy_is_dummy() {
    assert!(Span::dummy().is_dummy());
    assert!(!Span::new(F0, 0, 0).is_dummy());
}

#[test]
fn display() {
    assert_eq!(Span::new(F0, 1, 4).to_string(), "1..4");
    assert_eq!(F1.to_string(), "file#1");
}
