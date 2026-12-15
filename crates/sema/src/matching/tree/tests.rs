use super::literal_words;

#[test]
fn literal_text_is_counted_in_words_of_eight_bytes_on_every_host() {
    // Counted in the host's words, a mebibyte would be 262,144 words on a
    // 32-bit host, such as the playground's, and the `match` that holds it
    // would be lowered arm by arm there and get a tree on a 64-bit one.
    assert_eq!(literal_words(0), 0);
    assert_eq!(literal_words(1), 1);
    assert_eq!(literal_words(8), 1);
    assert_eq!(literal_words(9), 2);
    assert_eq!(literal_words(1 << 20), 1 << 17);
}
