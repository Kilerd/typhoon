use super::*;

#[test]
fn split_follows_python() {
    let cases: &[(&str, &str, &[&str])] = &[
        ("a,b", ",", &["a", "b"]),
        ("", ",", &[""]),
        ("a,,b", ",", &["a", "", "b"]),
        (",a", ",", &["", "a"]),
        ("a,", ",", &["a", ""]),
        (",", ",", &["", ""]),
        ("abc", ",", &["abc"]),
        ("a::b::c", "::", &["a", "b", "c"]),
        ("aaa", "aa", &["", "a"]),
        ("台,风", ",", &["台", "风"]),
        ("a台b", "台", &["a", "b"]),
        ("ab", "abc", &["ab"]),
    ];
    for (s, sep, expected) in cases {
        let parts = split_ranges(s.as_bytes(), sep.as_bytes()).expect("a non-empty sep");
        let parts: Vec<&str> = parts.iter().map(|r| &s[r.clone()]).collect();
        assert_eq!(parts, *expected, "{s:?}.split({sep:?})");
    }
}

#[test]
fn an_empty_separator_has_no_split() {
    // `ty_str_split` turns this into `panic: empty separator`; the panic
    // exits the process, so only the inner function can be tested here.
    assert!(split_ranges(b"abc", b"").is_none());
    assert!(split_ranges(b"", b"").is_none());
    assert!(split_ranges(b"abc", b"b").is_some());
}
