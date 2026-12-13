//! Unit tests for `bytes`, `ord`, `chr`, and `read_bytes` path checks
//! (RFC-0009 §4.15 #1).

use super::*;
use crate::io::{IoErrKind, read_bytes_with_path_check};
use crate::str_build::validate_utf8_and_count;
use crate::str_new;

#[test]
fn printed_form_covers_every_byte_value() {
    for b in 0u8..=255 {
        let mut out = Vec::new();
        write_bytes_repr(&mut out, &[b]).unwrap();
        let text = String::from_utf8(out).expect("bytes repr is always ASCII");
        assert!(text.is_ascii(), "byte {b:#04x} produced non-ASCII {text:?}");
        let expected = match b {
            b'\\' => r#"b"\\""#.to_string(),
            b'"' => r#"b"\"""#.to_string(),
            b'\n' => r#"b"\n""#.to_string(),
            b'\t' => r#"b"\t""#.to_string(),
            b'\r' => r#"b"\r""#.to_string(),
            0x20..=0x7E => format!("b\"{}\"", b as char),
            _ => format!("b\"\\x{b:02x}\""),
        };
        assert_eq!(text, expected, "mismatch for byte {b:#04x}");
    }
}

#[test]
fn find_covers_start_end_overlapping_empty_and_absent() {
    assert_eq!(bytes_find(b"", b""), 0);
    assert_eq!(bytes_find(b"abc", b""), 0);
    assert_eq!(bytes_find(b"", b"a"), -1);
    assert_eq!(bytes_find(b"abcdef", b"abc"), 0);
    assert_eq!(bytes_find(b"abcdef", b"def"), 3);
    assert_eq!(bytes_find(b"abcdef", b"f"), 5);
    assert_eq!(bytes_find(b"ababa", b"aba"), 0);
    assert_eq!(bytes_find(b"aabaaab", b"aaab"), 3);
    assert_eq!(bytes_find(b"aaa", b"aaaa"), -1);
    assert_eq!(bytes_find(b"abc", b"xyz"), -1);
    assert_eq!(bytes_find(b"\x00\xff\x00\xff", b"\xff\x00"), 1);
}

#[test]
fn growth_from_zero_and_self_extend_across_growth() {
    let b = ty_list_new(1, 1, 0);
    unsafe {
        assert_eq!((*b).len, 0);
        assert_eq!((*b).cap, 0);
        assert!((*b).data.is_null());

        // Extending an empty buffer with empty bytes touches nothing.
        ty_bytes_extend(b, std::ptr::null(), 0);
        assert_eq!((*b).len, 0);
        assert!((*b).data.is_null());

        // First growth from capacity 0 allocates at least 4 bytes.
        ty_bytes_extend(b, b"hi".as_ptr(), 2);
        assert_eq!((*b).len, 2);
        assert!((*b).cap >= 4);
        assert_eq!(bytes_slice(b), b"hi");

        // Self-extend without growth (`len` 2 -> 4, `cap` 4).
        ty_bytes_extend(b, (*b).data, (*b).len);
        assert_eq!(bytes_slice(b), b"hihi");

        // Self-extend across growth (`len` 4 -> 8, `cap` 4 -> 8).
        ty_bytes_extend(b, (*b).data, (*b).len);
        assert_eq!(bytes_slice(b), b"hihihihi");
        assert!((*b).cap >= 8);

        // One more self-extend across growth (`len` 8 -> 16).
        ty_bytes_extend(b, (*b).data, (*b).len);
        assert_eq!(bytes_slice(b), b"hihihihihihihihi");
    }
}

#[test]
fn decode_and_decode_lossy_match_validator() {
    let cases: &[(&[u8], Option<&str>, &str)] = &[
        (b"", Some(""), ""),
        (b"hello", Some("hello"), "hello"),
        ("héllo€🚀".as_bytes(), Some("héllo€🚀"), "héllo€🚀"),
        // Lone continuation byte.
        (b"a\x80b", None, "a\u{FFFD}b"),
        // Truncated 2-, 3-, and 4-byte sequences.
        (b"\xc3", None, "\u{FFFD}"),
        (b"\xe2\x82", None, "\u{FFFD}"),
        (b"\xf0\x9f\x9a", None, "\u{FFFD}"),
        // Overlong encoding of '/'.
        (b"\xc0\xaf", None, "\u{FFFD}\u{FFFD}"),
        // Encoded UTF-16 surrogate U+D800.
        (b"\xed\xa0\x80", None, "\u{FFFD}\u{FFFD}\u{FFFD}"),
        // Code point above U+10FFFF (U+110000).
        (
            b"\xf4\x90\x80\x80",
            None,
            "\u{FFFD}\u{FFFD}\u{FFFD}\u{FFFD}",
        ),
    ];
    for &(input, valid, lossy_expected) in cases {
        assert_eq!(validate_utf8_and_count(input).is_some(), valid.is_some());
        let b = bytes_from_slice(input);
        let mut out_slot: *mut u8 = std::ptr::null_mut();
        let err = unsafe { ty_bytes_decode(b, &mut out_slot) };
        match valid {
            Some(expected) => {
                assert!(err.is_null(), "expected Ok for {input:?}");
                assert_eq!(unsafe { str_bytes(out_slot) }, expected.as_bytes());
                assert_eq!(
                    unsafe { str_char_len(out_slot) },
                    expected.chars().count() as i64
                );
            }
            None => {
                assert!(!err.is_null(), "expected Err for {input:?}");
                assert!(out_slot.is_null());
                assert_eq!(unsafe { str_bytes(err) }, b"invalid UTF-8");
            }
        }
        let lossy = unsafe { ty_bytes_decode_lossy(b) };
        assert_eq!(unsafe { str_bytes(lossy) }, lossy_expected.as_bytes());
        assert_eq!(
            unsafe { str_char_len(lossy) },
            lossy_expected.chars().count() as i64
        );
    }
}

#[test]
fn ord_and_chr_boundaries() {
    let valid_chars = [
        ('\0', 0i64),
        ('A', 65),
        ('\x7f', 0x7F),
        ('\u{80}', 0x80),
        ('é', 0xE9),
        ('€', 0x20AC),
        ('\u{D7FF}', 0xD7FF),
        ('\u{E000}', 0xE000),
        ('🚀', 0x1F680),
        ('\u{10FFFF}', 0x10FFFF),
    ];
    for (ch, code) in valid_chars {
        assert_eq!(chr_scalar(code), Some(ch));
        let s = ty_chr(code);
        let mut buf = [0u8; 4];
        let encoded = ch.encode_utf8(&mut buf);
        unsafe {
            assert_eq!(str_bytes(s), encoded.as_bytes());
            assert_eq!(str_char_len(s), 1);
            assert_eq!(ty_ord(s), code);
        }
        if code < 128 {
            assert_eq!(s, ascii_str_value(code as u8));
        }
    }

    // Invalid scalar values for `chr`.
    for bad in [i64::MIN, -1, 0xD800, 0xDFFF, 0x110000, i64::MAX] {
        assert_eq!(chr_scalar(bad), None, "chr({bad:#x}) should be rejected");
    }

    // Wrong lengths for `ord`.
    assert_eq!(
        ord_checked(b"", 0),
        Err("ord() expected a character, but string of length 0 found".to_string())
    );
    assert_eq!(
        ord_checked(b"ab", 2),
        Err("ord() expected a character, but string of length 2 found".to_string())
    );
    let multi = str_new("é!".as_bytes());
    assert_eq!(
        unsafe { ord_checked(str_bytes(multi), str_char_len(multi)) },
        Err("ord() expected a character, but string of length 2 found".to_string())
    );
}

#[test]
fn read_bytes_nul_path_check_precedes_host_open() {
    let mut host_called = false;
    let res = read_bytes_with_path_check(b"a\0b", |_| {
        host_called = true;
        Err(IoErrKind::NotSupported)
    });
    assert!(!host_called, "host must not be asked for a NUL path");
    assert_eq!(res.err(), Some(IoErrKind::NotFound));

    let mut host_called = false;
    let res = read_bytes_with_path_check(b"data.bin", |_| {
        host_called = true;
        Err(IoErrKind::NotSupported)
    });
    assert!(host_called, "valid path must reach the host");
    assert_eq!(res.err(), Some(IoErrKind::NotSupported));
}
