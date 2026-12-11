use super::*;
use crate::str_new;

fn slice(text: &str, a: i64, b: i64) -> String {
    unsafe {
        let s = str_new(text.as_bytes());
        let out = ty_str_slice(s, a, b);
        let bytes = str_bytes(out);
        assert_eq!(
            str_char_len(out),
            crate::char_count(bytes),
            "char_len of {text:?}[{a}:{b}]"
        );
        String::from_utf8(bytes.to_vec()).unwrap()
    }
}

#[test]
fn ascii_slices_follow_python() {
    assert_eq!(slice("typhoon", 1, 4), "yph");
    assert_eq!(slice("typhoon", 0, i64::MAX), "typhoon");
    assert_eq!(slice("typhoon", -4, i64::MAX), "hoon");
    assert_eq!(slice("typhoon", 0, -1), "typhoo");
    assert_eq!(slice("typhoon", 5, 2), "");
    assert_eq!(slice("typhoon", 100, 200), "");
    assert_eq!(slice("typhoon", -100, 2), "ty");
    assert_eq!(slice("typhoon", 3, 4), "h");
    assert_eq!(slice("", 0, i64::MAX), "");
    assert_eq!(slice("x", i64::MIN, i64::MAX), "x");
}

#[test]
fn non_ascii_slices_count_code_points() {
    assert_eq!(slice("台风typhoon", 0, 2), "台风");
    assert_eq!(slice("台风typhoon", 1, 3), "风t");
    assert_eq!(slice("héllo", -3, i64::MAX), "llo");
    assert_eq!(slice("héllo", 1, 2), "é");
    assert_eq!(slice("a😀b", 1, 2), "😀");
    assert_eq!(slice("a😀b", 2, 3), "b");
}
