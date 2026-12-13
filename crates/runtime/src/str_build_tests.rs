use crate::str_build::{str_from_utf8, str_from_utf8_lossy, str_from_utf8_pieces};
use crate::{TyList, str_bytes, str_char_len, str_new, ty_list_new, ty_str_concat, ty_str_join};

fn read_str(p: *const u8) -> (Vec<u8>, i64) {
    // SAFETY: test helper called only on strings returned by runtime constructors.
    unsafe { (str_bytes(p).to_vec(), str_char_len(p)) }
}

fn make_str_list(items: &[&str]) -> *mut TyList {
    let list = ty_list_new(size_of::<*mut u8>() as i64, 0, items.len() as i64);
    // SAFETY: `ty_list_new` allocated `items.len()` pointer slots; each element
    // is initialised before setting `len`.
    unsafe {
        let data = (*list).data as *mut *mut u8;
        for (i, item) in items.iter().enumerate() {
            data.add(i).write(str_new(item.as_bytes()));
        }
        (*list).len = items.len() as i64;
    }
    list
}

#[test]
fn utf8_pieces_validates_cross_chunk_boundaries() {
    let text = "a台风🌀z";
    let bytes = text.as_bytes();
    for split in 0..=bytes.len() {
        let (a, b) = bytes.split_at(split);
        let s = str_from_utf8_pieces([a, b]).expect("valid UTF-8 across chunk split");
        assert_eq!(read_str(s), (bytes.to_vec(), 5));
    }
    // Single-byte chunks split every 3- and 4-byte code point completely.
    let singles: Vec<&[u8]> = bytes.chunks(1).collect();
    let s = str_from_utf8_pieces(singles).expect("valid UTF-8 across 1-byte chunks");
    assert_eq!(read_str(s), (bytes.to_vec(), 5));
}

#[test]
fn utf8_pieces_rejects_malformed_and_truncated_sequences() {
    assert!(str_from_utf8(b"\x80").is_none());
    assert!(str_from_utf8_pieces([&b"ok"[..], &b"\xE5\x8F"[..]]).is_none());
    assert!(str_from_utf8_pieces([&b"\xED"[..], &b"\xA0\x80"[..]]).is_none());
    assert!(str_from_utf8_pieces([&b"\xF4"[..], &b"\x90\x80\x80"[..]]).is_none());
}

#[test]
fn utf8_lossy_uses_unified_piece_entry_for_valid_and_invalid() {
    let valid = str_from_utf8_lossy("台风".as_bytes());
    assert_eq!(read_str(valid), ("台风".as_bytes().to_vec(), 2));

    let mixed = str_from_utf8_lossy(b"\xFFcaf\xE9\xE5\x8F!\xF0\x9F\x8C\x80\xFE");
    let expected = "\u{FFFD}caf\u{FFFD}\u{FFFD}!🌀\u{FFFD}";
    assert_eq!(
        read_str(mixed),
        (
            expected.as_bytes().to_vec(),
            expected.chars().count() as i64
        )
    );
}

#[test]
fn direct_join_handles_empty_single_non_ascii_and_large() {
    // SAFETY: all string and list pointers come from runtime constructors.
    unsafe {
        let empty = ty_str_join(str_new(b","), make_str_list(&[]));
        assert_eq!(read_str(empty), (Vec::new(), 0));

        let single = ty_str_join(str_new(b","), make_str_list(&["台风"]));
        assert_eq!(read_str(single), ("台风".as_bytes().to_vec(), 2));

        let no_sep = ty_str_join(str_new(b""), make_str_list(&["a", "台", "🌀"]));
        assert_eq!(read_str(no_sep), ("a台🌀".as_bytes().to_vec(), 3));

        let wide_sep = ty_str_join(str_new("—".as_bytes()), make_str_list(&["x", "", "台"]));
        assert_eq!(read_str(wide_sep), ("x——台".as_bytes().to_vec(), 4));

        let many_items: Vec<&str> = vec!["ab台"; 5000];
        let joined = ty_str_join(str_new(b"|"), make_str_list(&many_items));
        let (got, chars) = read_str(joined);
        assert_eq!(got.len(), 5000 * "ab台".len() + 4999);
        assert_eq!(chars, 5000 * 3 + 4999);
        assert!(got.starts_with("ab台|ab台".as_bytes()));
        assert!(got.ends_with("|ab台".as_bytes()));
    }
}

#[test]
fn direct_concat_preserves_bytes_and_char_len() {
    // SAFETY: all string pointers come from `str_new`.
    unsafe {
        let a = ty_str_concat(str_new(b""), str_new(b""));
        assert_eq!(read_str(a), (Vec::new(), 0));

        let b = ty_str_concat(str_new("台".as_bytes()), str_new("🌀!".as_bytes()));
        assert_eq!(read_str(b), ("台🌀!".as_bytes().to_vec(), 3));
    }
}
