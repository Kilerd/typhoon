//! `TYPHOON_MEMORY_LIMIT`'s grammar, and how the bytes of source are counted.
//!
//! On Unix this test binary has the CLI's allocator installed; it never sets
//! a limit, so the allocator only counts.

use std::ffi::OsStr;
use std::io;
use std::path::Path;

use super::*;

fn parse(value: &str) -> Result<Limit, String> {
    Limit::parse(Some(OsStr::new(value)))
}

#[test]
fn unset_or_empty_is_the_default() {
    assert_eq!(Limit::parse(None), Ok(Limit::Grows));
    assert_eq!(parse(""), Ok(Limit::Grows));
}

#[test]
fn off_in_any_case_is_no_limit() {
    for value in ["off", "OFF", "Off", "oFf"] {
        assert_eq!(parse(value), Ok(Limit::Off), "{value:?}");
    }
}

#[test]
fn a_whole_number_is_that_many_mib() {
    assert_eq!(parse("1"), Ok(Limit::Fixed(1_048_576)));
    assert_eq!(parse("48"), Ok(Limit::Fixed(50_331_648)));
    assert_eq!(parse("0048"), Ok(Limit::Fixed(50_331_648)));
}

#[test]
fn anything_else_is_a_usage_error() {
    for value in [
        " ", " 1", "1 ", "\t1", "+1", "-1", "0", "000", "1.5", "1e3", "1_000", "12MiB", "lots",
        " off", "off ", "o ff", "１",
    ] {
        assert_eq!(
            parse(value),
            Err(format!(
                "TYPHOON_MEMORY_LIMIT must be a positive whole number of MiB, or `off`, \
                 not `{value}`"
            )),
            "{value:?}"
        );
    }
}

#[cfg(target_pointer_width = "64")]
#[test]
fn a_number_of_mib_too_large_to_count_in_bytes_is_a_usage_error() {
    // 2^44 - 1 MiB is 2^64 - 2^20 bytes, the most a 64-bit `usize` holds.
    assert_eq!(
        parse("17592186044415"),
        Ok(Limit::Fixed(18_446_744_073_708_503_040))
    );
    for value in [
        "17592186044416",
        "18446744073709551616",
        "99999999999999999999999",
    ] {
        assert_eq!(
            parse(value),
            Err(format!(
                "TYPHOON_MEMORY_LIMIT is too large: `{value}` MiB, where the most is \
                 17592186044415 MiB"
            )),
            "{value:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn a_value_that_is_not_utf8_is_a_usage_error() {
    use std::os::unix::ffi::OsStrExt;
    assert_eq!(
        Limit::parse(Some(OsStr::from_bytes(b"1\xff"))),
        Err(
            "TYPHOON_MEMORY_LIMIT must be a positive whole number of MiB, or `off`, not `1\u{fffd}`"
                .to_string()
        )
    );
}

/// Reads `path` through `ledger` as if the file had `size` bytes and the read
/// returned `read`; returns the totals the limit was raised to.
fn read(ledger: &mut Ledger, path: &str, size: usize, read: io::Result<&str>) -> Vec<usize> {
    let expected = read.as_ref().ok().map(|text| text.to_string());
    let mut totals = Vec::new();
    let text = ledger.read(
        Path::new(path),
        size,
        || read.map(str::to_string),
        |total| totals.push(total),
    );
    assert_eq!(text.ok(), expected, "the text read is handed on");
    totals
}

fn gone() -> io::Result<&'static str> {
    Err(io::Error::from(io::ErrorKind::NotFound))
}

#[test]
fn each_file_counts_its_size_while_it_is_read_then_its_length() {
    let mut ledger = Ledger::default();
    assert_eq!(read(&mut ledger, "main.ty", 5, Ok("hello")), [5, 5]);
    assert_eq!(read(&mut ledger, "a.ty", 3, Ok("abc")), [8, 8]);
}

#[test]
fn a_file_read_again_counts_once() {
    let mut ledger = Ledger::default();
    read(&mut ledger, "main.ty", 10, Ok("0123456789"));
    // The loader reads `a.ty` once to load it, and again for every bad
    // `import a.E.V` it explains.
    for _ in 0..3 {
        assert_eq!(read(&mut ledger, "a.ty", 4, Ok("abcd")), [14, 14]);
    }
    // Grown since: the larger size counts, once.
    assert_eq!(read(&mut ledger, "a.ty", 6, Ok("abcdef")), [16, 16]);
}

#[test]
fn a_read_that_fails_takes_back_what_it_counted_ahead() {
    let mut ledger = Ledger::default();
    read(&mut ledger, "main.ty", 10, Ok("0123456789"));
    assert_eq!(read(&mut ledger, "a.ty", 1000, gone()), [1010, 10]);
    // A file read before keeps its count when a later read fails.
    read(&mut ledger, "b.ty", 2, Ok("bb"));
    assert_eq!(read(&mut ledger, "b.ty", 2, gone()), [12, 12]);
}

#[test]
fn a_file_that_shrinks_while_it_is_read_counts_what_was_read() {
    let mut ledger = Ledger::default();
    assert_eq!(read(&mut ledger, "main.ty", 1000, Ok("short")), [1000, 5]);
    // Shrunk since an earlier read: the earlier text may still be in memory.
    assert_eq!(read(&mut ledger, "main.ty", 2, Ok("sh")), [5, 5]);
}

#[test]
fn a_size_too_large_to_count_saturates_and_a_failed_read_takes_it_back() {
    let mut ledger = Ledger::default();
    read(&mut ledger, "main.ty", 10, Ok("0123456789"));
    // A size past what a `usize` holds comes in as `usize::MAX`.
    assert_eq!(
        read(&mut ledger, "huge.ty", usize::MAX, gone()),
        [usize::MAX, 10]
    );
    // None of it stays: the next file counts from 10.
    assert_eq!(read(&mut ledger, "a.ty", 3, Ok("abc")), [13, 13]);
    // Read in the end, it counts the length read.
    assert_eq!(
        read(&mut ledger, "huge.ty", usize::MAX, Ok("big")),
        [usize::MAX, 16]
    );
}

#[test]
fn the_total_counts_every_path_once_at_its_largest() {
    let mut ledger = Ledger::default();
    let mut total = 0;
    for (path, text) in [
        ("main.ty", "0123456789"),
        ("a.ty", "abcd"),
        ("b/c.ty", "cc"),
        ("b/d.ty", "dddddd"),
    ] {
        total += text.len();
        assert_eq!(
            read(&mut ledger, path, text.len(), Ok(text)),
            [total, total],
            "{path}"
        );
    }
    assert_eq!(total, 22);
    // Read again, in another order and at other sizes: while a file is read
    // only what it may have grown by counts ahead, and afterwards only what
    // it did grow by stays.
    assert_eq!(read(&mut ledger, "b/c.ty", 9, Ok("cc")), [29, 22]);
    assert_eq!(read(&mut ledger, "main.ty", 1, Ok("0")), [22, 22]);
    assert_eq!(read(&mut ledger, "a.ty", 5, Ok("abcde")), [23, 23]);
    assert_eq!(read(&mut ledger, "b/d.ty", 6, gone()), [23, 23]);
}
