//! Direct tests of `bytes_eq`, whose tail compare a dict lookup can only
//! reach after a full 64-bit hash match.

use super::bytes_eq;

/// Lengths around the 8-byte word loop: below one word, exactly one, one
/// past, and the same around two words.
const LENGTHS: [usize; 6] = [7, 8, 9, 15, 16, 17];

/// `len` distinct bytes starting at `offset` inside a larger buffer, so the
/// word reads are unaligned.
fn sample(len: usize, offset: usize) -> Vec<u8> {
    (0..len + offset).map(|i| b'a' + (i % 26) as u8).collect()
}

#[test]
fn equal_bytes_compare_equal() {
    for len in LENGTHS {
        for offset in [0, 1] {
            let a = sample(len, offset);
            let b = a.clone();
            assert!(
                bytes_eq(&a[offset..], &b[offset..]),
                "len {len}, offset {offset}"
            );
        }
    }
}

#[test]
fn a_difference_in_only_the_last_byte_is_found() {
    for len in LENGTHS {
        for offset in [0, 1] {
            let a = sample(len, offset);
            let mut b = a.clone();
            b[offset + len - 1] ^= 0x01;
            assert!(
                !bytes_eq(&a[offset..], &b[offset..]),
                "len {len}, offset {offset}"
            );
            assert!(
                !bytes_eq(&b[offset..], &a[offset..]),
                "len {len}, offset {offset}"
            );
        }
    }
}

#[test]
fn a_difference_in_only_the_first_byte_is_found() {
    for len in LENGTHS {
        let a = sample(len, 0);
        let mut b = a.clone();
        b[0] ^= 0x01;
        assert!(!bytes_eq(&a, &b), "len {len}");
    }
}

#[test]
fn a_shared_prefix_of_another_length_is_not_equal() {
    for len in LENGTHS {
        let a = sample(len, 0);
        assert!(!bytes_eq(&a, &a[..len - 1]), "len {len}");
        assert!(!bytes_eq(&a[..len - 1], &a), "len {len}");
    }
}
