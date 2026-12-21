use super::{Entry, Found, Kind, LockedList, fingerprint};

fn entry(path: &str, line: Option<usize>, kind: Kind, source: Option<&str>) -> Entry {
    Entry {
        path: path.to_string(),
        line,
        kind,
        source: source.map(str::to_string),
        anchor: None,
        reason: "test".to_string(),
    }
}

fn found<'a>(path: &'a str, line: usize, kind: Kind, source: &'a str) -> Found<'a> {
    Found {
        path,
        line,
        kind,
        source,
    }
}

#[test]
fn an_entry_covers_only_its_kind_line_and_source() {
    let source = fingerprint("only(\"x\")");
    let list = LockedList {
        entries: vec![entry(
            "crates/parser/tests/stmts.rs",
            Some(220),
            Kind::Hand,
            Some(&source),
        )],
    };
    let path = "crates/parser/tests/stmts.rs";
    assert_eq!(
        list.covering(&found(path, 220, Kind::Hand, &source), &[]),
        Some(0)
    );
    // The same line with another kind, or another source on it, is new.
    let other = fingerprint("only(\"y\")");
    assert_eq!(
        list.covering(&found(path, 220, Kind::SyntaxError, &source), &[]),
        None
    );
    assert_eq!(
        list.covering(&found(path, 220, Kind::Hand, &other), &[]),
        None
    );
    assert_eq!(
        list.covering(&found(path, 221, Kind::Hand, &source), &[]),
        None
    );
}

#[test]
fn an_entry_a_source_has_taken_covers_no_other() {
    let path = "crates/parser/tests/modules.rs";
    let source = fingerprint("import a, b\n");
    let one = entry(path, Some(97), Kind::SyntaxError, Some(&source));
    let list = LockedList {
        entries: vec![one.clone(), one],
    };
    let named = found(path, 97, Kind::SyntaxError, &source);
    assert_eq!(list.covering(&named, &[]), Some(0));
    assert_eq!(list.covering(&named, &[true]), Some(1));
    assert_eq!(list.covering(&named, &[true, true]), None);
}

#[test]
fn only_a_ty_files_syntax_error_covers_the_whole_file() {
    let list = LockedList {
        entries: vec![entry("tests/fail/x.ty", None, Kind::SyntaxError, None)],
    };
    assert!(list.validate().is_ok());
    let fp = fingerprint("anything");
    assert_eq!(
        list.covering(&found("tests/fail/x.ty", 9, Kind::SyntaxError, &fp), &[]),
        Some(0)
    );
    // A hand item in that file is not covered by it.
    assert_eq!(
        list.covering(&found("tests/fail/x.ty", 9, Kind::Hand, &fp), &[]),
        None
    );
    for bad in [
        entry(
            "crates/parser/tests/stmts.rs",
            None,
            Kind::SyntaxError,
            None,
        ),
        entry("tests/run/x.ty", None, Kind::Hand, None),
        entry("tests/run/x.ty", Some(3), Kind::Hand, None),
    ] {
        let list = LockedList { entries: vec![bad] };
        assert!(list.validate().is_err(), "{:?}", list.entries);
    }
}

#[test]
fn every_entry_needs_a_reason_and_an_embedded_one_an_anchor() {
    let mut no_reason = entry("tests/fail/x.ty", None, Kind::SyntaxError, None);
    no_reason.reason = "  ".to_string();
    let mut embedded = entry("web/main.js", None, Kind::Embedded, None);
    let without_anchor = LockedList {
        entries: vec![embedded.clone()],
    };
    embedded.anchor = Some("const FALLBACK_SOURCE".to_string());
    let with_anchor = LockedList {
        entries: vec![embedded],
    };
    assert_eq!(
        LockedList {
            entries: vec![no_reason]
        }
        .validate(),
        Err((0, "has no reason"))
    );
    assert!(without_anchor.validate().is_err());
    assert!(with_anchor.validate().is_ok());
}

#[test]
fn a_fingerprint_is_sixteen_hex_digits_of_the_text() {
    let fp = fingerprint("import a\n");
    assert_eq!(fp.len(), 16);
    assert!(fp.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_ne!(fp, fingerprint("import a;\n"));
}

#[test]
fn only_one_entry_may_name_an_embedded_program() {
    let mut embedded = entry("web/main.js", None, Kind::Embedded, None);
    embedded.anchor = Some("const FALLBACK_SOURCE = `fn main() {".to_string());
    let mut other = embedded.clone();
    other.anchor = Some("let src = `fn f() {".to_string());
    let list = LockedList {
        entries: vec![embedded.clone(), other],
    };
    assert!(list.validate().is_ok());
    let list = LockedList {
        entries: vec![embedded.clone(), embedded],
    };
    assert_eq!(
        list.validate(),
        Err((1, "another entry names the same embedded program"))
    );
}
