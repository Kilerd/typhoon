//! Unit tests of the `Diagnostic` builder, its labels and the `Diagnostics` collector.

use super::*;
use crate::span::FileId;

const F: FileId = FileId(0);

fn span(start: u32, end: u32) -> Span {
    Span::new(F, start, end)
}

#[test]
fn level_names() {
    assert_eq!(Level::Error.as_str(), "error");
    assert_eq!(Level::Warning.as_str(), "warning");
}

#[test]
fn builder_fills_every_field() {
    let d = Diagnostic::error("boom")
        .with_code("E0001")
        .with_label(span(0, 1), "here")
        .with_secondary(span(4, 5), "and here")
        .with_note("a note")
        .with_note("another note")
        .with_help("a help");
    assert_eq!(d.level, Level::Error);
    assert_eq!(d.code.as_deref(), Some("E0001"));
    assert_eq!(d.message, "boom");
    assert_eq!(d.labels.len(), 2);
    assert!(d.labels[0].primary);
    assert!(!d.labels[1].primary);
    assert_eq!(d.labels[1].message, "and here");
    assert_eq!(
        d.notes,
        vec!["a note".to_string(), "another note".to_string()]
    );
    assert_eq!(d.help, vec!["a help".to_string()]);
    assert!(d.is_error());
}

#[test]
fn warning_is_not_an_error() {
    let d = Diagnostic::warning("careful");
    assert_eq!(d.level, Level::Warning);
    assert!(!d.is_error());
}

#[test]
fn span_prefers_the_primary_label() {
    let d = Diagnostic::error("boom")
        .with_secondary(span(10, 12), "secondary first")
        .with_label(span(0, 1), "primary");
    assert_eq!(d.span(), Some(span(0, 1)));
}

#[test]
fn span_falls_back_to_first_label() {
    let d = Diagnostic::error("boom").with_secondary(span(10, 12), "only secondary");
    assert_eq!(d.span(), Some(span(10, 12)));
}

#[test]
fn span_is_none_without_labels() {
    assert_eq!(Diagnostic::error("boom").span(), None);
}

#[test]
fn label_constructors() {
    assert!(Label::primary(span(0, 1), "p").primary);
    assert!(!Label::secondary(span(0, 1), "s").primary);
}

#[test]
fn collector_basics() {
    let mut diags = Diagnostics::new();
    assert!(diags.is_empty());
    assert_eq!(diags.len(), 0);
    assert!(!diags.has_errors());

    diags.push(Diagnostic::warning("w"));
    assert!(!diags.has_errors());
    assert_eq!(diags.len(), 1);
    assert!(!diags.is_empty());

    diags.push(Diagnostic::error("e"));
    assert!(diags.has_errors());
    assert_eq!(diags.len(), 2);
    assert_eq!(
        diags.iter().map(|d| d.message.as_str()).collect::<Vec<_>>(),
        ["w", "e"]
    );

    diags.truncate(1);
    assert_eq!(diags.len(), 1);
    assert!(!diags.has_errors());
}

#[test]
fn collector_extend_and_into_vec() {
    let mut a = Diagnostics::new();
    a.push(Diagnostic::error("one"));
    let mut b = Diagnostics::new();
    b.push(Diagnostic::error("two"));
    a.extend(b);
    let v = a.into_vec();
    assert_eq!(v.len(), 2);
    assert_eq!(v[1].message, "two");
}

#[test]
fn collector_iteration_traits() {
    let diags: Diagnostics = [Diagnostic::error("a"), Diagnostic::warning("b")]
        .into_iter()
        .collect();
    assert_eq!(diags.as_slice().len(), 2);
    let by_ref: Vec<&Diagnostic> = (&diags).into_iter().collect();
    assert_eq!(by_ref.len(), 2);
    let owned: Vec<Diagnostic> = diags.into_iter().collect();
    assert_eq!(owned[1].message, "b");
}
