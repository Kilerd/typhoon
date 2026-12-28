//! Unit tests for the standard library I/O runtime (UTF-8 validation, lossy args, stdin buffering, and error formatting).

use std::cell::Cell;
use std::ffi::c_char;
use std::io;

use super::{
    IO_CHUNK_SIZE, IoErrKind, Staging, StdinReader, build_args_bytes_list, build_args_list,
    io_error_new, is_own_allocation_failure, ty_env_args, ty_env_args_bytes, ty_fs_read_text,
    ty_io_error_message, ty_print_io_error, ty_rt_set_args,
};
use crate::bytes::bytes_slice;
use crate::str_build::{
    str_from_utf8, str_from_utf8_lossy, validate_pieces, validate_utf8_and_count,
};
use crate::{TyList, str_bytes, str_char_len, str_new, ty_repr_begin, ty_repr_end};

/// The payload of `s`, a `str` that a runtime function has just returned.
fn payload(s: *const u8) -> &'static [u8] {
    assert!(!s.is_null(), "expected a str, got null");
    // SAFETY: `s` is non-null, and every caller passes a `str` that a runtime
    // function has just built: a well-formed header followed by its payload,
    // in memory the test allocator never frees (`raw_alloc` leaks).
    unsafe { str_bytes(s) }
}

/// The code point count in the header of `s`, a `str` that a runtime
/// function has just returned.
fn char_len(s: *const u8) -> i64 {
    assert!(!s.is_null(), "expected a str, got null");
    // SAFETY: `s` is non-null, and every caller passes a `str` that a runtime
    // function has just built, whose header the test allocator never frees.
    unsafe { str_char_len(s) }
}

/// The message of `err`, an `IoError` that a runtime function has just
/// returned.
fn message(err: *const super::TyIoError) -> &'static [u8] {
    assert!(!err.is_null(), "expected an IoError, got null");
    // SAFETY: `err` is non-null, and every caller passes an `IoError` record
    // that `io_error_new` has just built, which the test allocator never frees.
    payload(unsafe { ty_io_error_message(err) })
}

#[test]
fn validator_counts_code_points_and_matches_std_utf8() {
    let valid_cases: &[&str] = &[
        "",
        "hello",
        "0123456789abcdef0123456789abcdef", // exercises 8-byte ASCII fast path
        "naïve café",
        "台风 🌪️ typhoon",
        "\u{FEFF}leading BOM",
        "\u{007F}\u{0080}\u{07FF}\u{0800}\u{D7FF}\u{E000}\u{FFFF}\u{10000}\u{10FFFF}",
    ];
    for case in valid_cases {
        let count = validate_utf8_and_count(case.as_bytes()).expect("valid UTF-8");
        assert_eq!(count, case.chars().count() as i64, "case {case:?}");
        let s = str_from_utf8(case.as_bytes()).expect("constructs str");
        assert_eq!(payload(s), case.as_bytes());
        assert_eq!(char_len(s), case.chars().count() as i64);
    }

    let invalid_cases: &[&[u8]] = &[
        b"\x80",                 // lone continuation
        b"\xC0\xAF",             // overlong 2-byte '/'
        b"\xC1\xBF",             // overlong 2-byte
        b"\xC2",                 // truncated 2-byte
        b"\xE0\x9F\x80",         // overlong 3-byte
        b"\xE0\xA0",             // truncated 3-byte
        b"\xED\xA0\x80",         // UTF-16 surrogate U+D800
        b"\xED\xBF\xBF",         // UTF-16 surrogate U+DFFF
        b"\xF0\x8F\xBF\xBF",     // overlong 4-byte
        b"\xF4\x90\x80\x80",     // above U+10FFFF
        b"\xF5\x80\x80\x80",     // invalid lead byte
        b"0123456789abcdef\xFF", // valid 8-byte chunks then invalid tail
        b"caf\xE9\n",            // Latin-1 'é'
    ];
    for case in invalid_cases {
        assert_eq!(
            validate_utf8_and_count(case),
            None,
            "should reject {case:?}"
        );
        assert!(str_from_utf8(case).is_none());
    }
}

#[test]
fn lossy_decoding_matches_std_and_preserves_valid_utf8() {
    let cases: &[&[u8]] = &[
        b"",
        b"plain ascii",
        "台风".as_bytes(),
        b"a\xFFb",
        b"\xE0\x80\x80x",
        b"caf\xE9",
        b"\xF0\x90\x80",
    ];
    for case in cases {
        let want = String::from_utf8_lossy(case);
        let got = str_from_utf8_lossy(case);
        assert_eq!(payload(got), want.as_bytes());
        assert_eq!(char_len(got), want.chars().count() as i64);
    }

    let list = build_args_list(&[b"ok", b"bad\xFFarg", b""]);
    // SAFETY: `build_args_list` returns a `list[str]` whose `data` holds `len`
    // pointers to `str`s, none of which the test allocator ever frees.
    let args = unsafe {
        std::slice::from_raw_parts((*list).data as *const *const u8, (*list).len as usize)
    };
    let args: Vec<&[u8]> = args.iter().map(|&arg| payload(arg)).collect();
    assert_eq!(args, [b"ok" as &[u8], "bad\u{FFFD}arg".as_bytes(), b""]);
}

/// The pointers in `list`, a list of `str` or `bytes` that a runtime function
/// has just returned.
fn elements(list: *const TyList) -> &'static [*mut u8] {
    // SAFETY: `list` holds `len` pointers at `data`, never freed by the test
    // allocator.
    unsafe {
        match (*list).len as usize {
            0 => &[],
            len => std::slice::from_raw_parts((*list).data as *const *mut u8, len),
        }
    }
}

/// The items of `list`, a `list<bytes>` that a runtime function has just
/// returned.
fn byte_items(list: *const TyList) -> Vec<&'static [u8]> {
    let items = elements(list).iter();
    // SAFETY: Every element is a `bytes`, never freed by the test allocator.
    items
        .map(|&item| unsafe { bytes_slice(item as *const TyList) })
        .collect()
}

#[test]
fn raw_argument_lists_keep_every_byte() {
    let every_byte: Vec<u8> = (1..=255).collect();
    let cases: &[&[&[u8]]] = &[
        &[],
        &[b""],
        &[b"plain", b"", "台风".as_bytes(), b""],
        &[b"caf\xE9", b"\xFF\xFE", b"\xE0\x80", b"\xED\xA0\x80"],
        &[&every_byte],
    ];
    for case in cases {
        assert_eq!(byte_items(build_args_bytes_list(case)), *case);
    }
}

/// The only test that sets the arguments, which are those of the process.
#[test]
fn env_args_and_env_args_bytes_read_the_same_arguments() {
    assert_eq!(byte_items(ty_env_args_bytes()), [b""; 0]);

    // The program name is no argument, and a null counts as an empty one.
    let argv: &'static [*const c_char; 5] = Box::leak(Box::new([
        c"program".as_ptr(),
        c"caf\xE9".as_ptr(),
        c"".as_ptr(),
        std::ptr::null(),
        c"\xE5\x8F\xB0".as_ptr(),
    ]));
    // SAFETY: `argv` holds 5 pointers, each null or to a C string, and all of
    // them live as long as the process.
    unsafe { ty_rt_set_args(5, argv.as_ptr()) };

    let expected: [&[u8]; 4] = [b"caf\xE9", b"", b"", b"\xE5\x8F\xB0"];
    let first = ty_env_args_bytes();
    assert_eq!(byte_items(first), expected);

    // Neither the list nor its items are shared with another call.
    // SAFETY: `first` and its first item are lists with a length above 0.
    unsafe {
        let item = elements(first)[0] as *mut TyList;
        (*item).data.write(b'X');
        assert_eq!(byte_items(first)[0], b"Xaf\xE9");
        (*first).len = 1;
    }
    assert_eq!(byte_items(ty_env_args_bytes()), expected);

    let text: Vec<&[u8]> = elements(ty_env_args())
        .iter()
        .map(|&arg| payload(arg))
        .collect();
    assert_eq!(text, ["caf\u{FFFD}".as_bytes(), b"", b"", "台".as_bytes()]);
}

#[test]
fn host_error_codes_and_os_errors_map_to_fixed_table() {
    assert_eq!(IoErrKind::from_host_code(-1), IoErrKind::NotFound);
    assert_eq!(IoErrKind::from_host_code(-2), IoErrKind::PermissionDenied);
    assert_eq!(IoErrKind::from_host_code(-3), IoErrKind::IsADirectory);
    assert_eq!(IoErrKind::from_host_code(-4), IoErrKind::NotSupported);
    assert_eq!(IoErrKind::from_host_code(-5), IoErrKind::Other);
    assert_eq!(IoErrKind::from_host_code(-99), IoErrKind::Other);

    assert_eq!(
        IoErrKind::from_io_error(&io::Error::from(io::ErrorKind::NotFound)),
        IoErrKind::NotFound
    );
    assert_eq!(
        IoErrKind::from_io_error(&io::Error::from(io::ErrorKind::NotADirectory)),
        IoErrKind::NotFound
    );
    assert_eq!(
        IoErrKind::from_io_error(&io::Error::from(io::ErrorKind::PermissionDenied)),
        IoErrKind::PermissionDenied
    );
    assert_eq!(
        IoErrKind::from_io_error(&io::Error::from(io::ErrorKind::IsADirectory)),
        IoErrKind::IsADirectory
    );
    assert_eq!(
        IoErrKind::from_io_error(&io::Error::from(io::ErrorKind::InvalidInput)),
        IoErrKind::Other
    );

    assert_eq!(IoErrKind::NotFound.reason(), "not found");
    assert_eq!(IoErrKind::PermissionDenied.reason(), "permission denied");
    assert_eq!(IoErrKind::IsADirectory.reason(), "is a directory");
    assert_eq!(IoErrKind::InvalidUtf8.reason(), "invalid UTF-8");
    assert_eq!(
        IoErrKind::NotSupported.reason(),
        "not supported on this host"
    );
    assert_eq!(IoErrKind::Other.reason(), "other error");
}

#[test]
fn io_error_message_and_repr_escape_special_characters() {
    let err = io_error_new(IoErrKind::NotFound, b"a\"b\\c\nd");
    assert_eq!(message(err), b"read a\"b\\c\nd: not found");

    ty_repr_begin();
    // SAFETY: `err` is the `IoError` record `io_error_new` just built.
    unsafe { ty_print_io_error(err) };
    assert_eq!(
        payload(ty_repr_end()),
        b"IoError(\"read a\\\"b\\\\c\\nd: not found\")"
    );
}

#[test]
fn nul_byte_in_path_returns_not_found() {
    let path = str_new(b"foo\0bar");
    let mut out = std::ptr::null_mut();
    // SAFETY: `path` is the `str` `str_new` just built, and `out` a local
    // pointer slot that outlives the call.
    let err = unsafe { ty_fs_read_text(path, &mut out) };
    assert!(!err.is_null());
    assert!(out.is_null());
    // SAFETY: `err` is non-null and is the record `ty_fs_read_text` just built.
    assert_eq!(unsafe { (*err).kind }, IoErrKind::NotFound as i64);
    assert_eq!(message(err), b"read foo\0bar: not found");
}

#[test]
fn stdin_line_splitting_across_refills_and_crlf_rules() {
    let chunks: Vec<&[u8]> = vec![
        b"hel",
        b"lo\r",
        b"\nsecond\n\r\n",
        b"lone\rcr\n",
        b"tail\r", // \r at EOF without \n must stay (RFC-0006 §4.3 #3)
    ];
    let mut idx = 0usize;
    let mut read_fn = |dst: &mut [u8]| -> Result<usize, IoErrKind> {
        if idx >= chunks.len() {
            return Ok(0);
        }
        let c = chunks[idx];
        idx += 1;
        dst[..c.len()].copy_from_slice(c);
        Ok(c.len())
    };
    let mut flush_fn = || {};

    let mut reader = StdinReader::new();
    let mut got = Vec::new();
    while let Some(line) = reader
        .read_line_with(&mut read_fn, &mut flush_fn)
        .expect("valid UTF-8")
    {
        got.push(payload(line).to_vec());
    }
    assert_eq!(
        got,
        vec![
            b"hello".to_vec(),
            b"second".to_vec(),
            b"".to_vec(),
            b"lone\rcr".to_vec(),
            b"tail\r".to_vec(),
        ]
    );
}

#[test]
fn stdin_refill_flushes_and_buffered_reads_do_not_and_eof_is_final() {
    let mut chunks = vec![b"line1\nline2\nrest".as_slice()].into_iter();
    let reads = Cell::new(0usize);
    let flushes = Cell::new(0usize);

    let mut read_fn = |dst: &mut [u8]| -> Result<usize, IoErrKind> {
        reads.set(reads.get() + 1);
        match chunks.next() {
            Some(c) => {
                dst[..c.len()].copy_from_slice(c);
                Ok(c.len())
            }
            None => Ok(0),
        }
    };
    let mut flush_fn = || {
        flushes.set(flushes.get() + 1);
    };

    let mut reader = StdinReader::new();

    // First line triggers one refill -> one flush.
    let l1 = reader
        .read_line_with(&mut read_fn, &mut flush_fn)
        .expect("ok")
        .expect("line 1");
    assert_eq!(payload(l1), b"line1");
    assert_eq!(reads.get(), 1);
    assert_eq!(flushes.get(), 1);

    // Second line is served entirely from the buffer -> no refill, no flush.
    let l2 = reader
        .read_line_with(&mut read_fn, &mut flush_fn)
        .expect("ok")
        .expect("line 2");
    assert_eq!(payload(l2), b"line2");
    assert_eq!(reads.get(), 1);
    assert_eq!(flushes.get(), 1);

    // Interleaved read_stdin gets the remainder and hits EOF (one more refill).
    let rest = reader
        .read_all_with(&mut read_fn, &mut flush_fn)
        .expect("ok");
    assert_eq!(payload(rest), b"rest");
    assert_eq!(reads.get(), 2);
    assert_eq!(flushes.get(), 2);

    // Once EOF is seen, neither read_line nor read_stdin asks the host or flushes again.
    assert!(
        reader
            .read_line_with(&mut read_fn, &mut flush_fn)
            .expect("ok")
            .is_none()
    );
    let empty = reader
        .read_all_with(&mut read_fn, &mut flush_fn)
        .expect("ok");
    assert_eq!(payload(empty), b"");
    assert_eq!(reads.get(), 2);
    assert_eq!(flushes.get(), 2);
}

#[test]
fn stdin_invalid_utf8_consumes_bad_line_and_continues() {
    let mut chunks = vec![b"bad\xFFline\ngood\n".as_slice()].into_iter();
    let mut read_fn = |dst: &mut [u8]| -> Result<usize, IoErrKind> {
        match chunks.next() {
            Some(c) => {
                dst[..c.len()].copy_from_slice(c);
                Ok(c.len())
            }
            None => Ok(0),
        }
    };
    let mut flush_fn = || {};
    let mut reader = StdinReader::new();

    assert_eq!(
        reader.read_line_with(&mut read_fn, &mut flush_fn),
        Err(IoErrKind::InvalidUtf8)
    );
    let good = reader
        .read_line_with(&mut read_fn, &mut flush_fn)
        .expect("ok")
        .expect("good line");
    assert_eq!(payload(good), b"good");
}

#[test]
fn stdin_read_error_yields_other_and_ends_stream() {
    let calls = Cell::new(0usize);
    let mut read_fn = |_dst: &mut [u8]| -> Result<usize, IoErrKind> {
        calls.set(calls.get() + 1);
        Err(IoErrKind::PermissionDenied)
    };
    let mut flush_fn = || {};
    let mut reader = StdinReader::new();

    assert_eq!(
        reader.read_line_with(&mut read_fn, &mut flush_fn),
        Err(IoErrKind::Other)
    );
    assert_eq!(calls.get(), 1);
    assert!(
        reader
            .read_line_with(&mut read_fn, &mut flush_fn)
            .expect("eof after error")
            .is_none()
    );
    assert_eq!(calls.get(), 1);
}

/// The validator agrees with `std::str::from_utf8` on every 1- and 2-byte
/// input, every 3-byte input with a 3-byte lead, and 4-byte leads paired with
/// every second byte, most also behind an ASCII prefix that takes the 8-byte
/// fast path first.
#[test]
fn validator_agrees_with_std_on_short_inputs() {
    let check = |bytes: &[u8]| {
        let want = std::str::from_utf8(bytes)
            .ok()
            .map(|s| s.chars().count() as i64);
        assert_eq!(validate_utf8_and_count(bytes), want, "{bytes:02x?}");
    };
    let mut prefixed = b"01234567".to_vec();
    let mut check_both = |bytes: &[u8]| {
        check(bytes);
        prefixed.truncate(8);
        prefixed.extend_from_slice(bytes);
        let want = std::str::from_utf8(&prefixed)
            .ok()
            .map(|s| s.chars().count() as i64);
        assert_eq!(validate_utf8_and_count(&prefixed), want, "{prefixed:02x?}");
    };
    for a in 0..=255u8 {
        check_both(&[a]);
        for b in 0..=255u8 {
            check_both(&[a, b]);
            if (0xE0..=0xEF).contains(&a) {
                for c in 0..=255u8 {
                    check(&[a, b, c]);
                }
            }
            if a >= 0xF0 {
                for (c, d) in [(0x80, 0x80), (0xBF, 0xBF), (0x7F, 0x80), (0x80, 0xC0)] {
                    check_both(&[a, b, c, d]);
                }
            }
        }
    }
}

/// Reads `input` through a reader whose host delivers `chunk` bytes at a time.
fn chunked_reader(input: &[u8], chunk: usize) -> impl FnMut(&mut [u8]) -> Result<usize, IoErrKind> {
    let mut rest = input.to_vec();
    move |dst: &mut [u8]| {
        let n = chunk.min(rest.len()).min(dst.len());
        dst[..n].copy_from_slice(&rest[..n]);
        rest.drain(..n);
        Ok(n)
    }
}

#[test]
fn multi_byte_characters_split_across_refills_survive() {
    let text = "台风 café\n🌪️ naïve\nend";
    for chunk in 1..=4 {
        let mut read_fn = chunked_reader(text.as_bytes(), chunk);
        let mut reader = StdinReader::new();
        let first = reader
            .read_line_with(&mut read_fn, &mut || {})
            .expect("valid UTF-8")
            .expect("a line");
        assert_eq!(payload(first), "台风 café".as_bytes());
        let rest = reader
            .read_all_with(&mut read_fn, &mut || {})
            .expect("valid UTF-8");
        assert_eq!(payload(rest), "🌪️ naïve\nend".as_bytes());
        assert_eq!(char_len(rest), "🌪️ naïve\nend".chars().count() as i64);
    }
}

#[test]
fn read_stdin_spanning_many_buffers_is_complete() {
    let line = "ünïcödé line of text that does not fit the buffer evenly\n";
    let input = line.repeat(5000);
    assert!(input.len() > 4 * IO_CHUNK_SIZE);
    let mut read_fn = chunked_reader(input.as_bytes(), 7919);
    let mut reader = StdinReader::new();
    let head = reader
        .read_line_with(&mut read_fn, &mut || {})
        .expect("valid UTF-8")
        .expect("a line");
    assert_eq!(payload(head), line.trim_end().as_bytes());
    let rest = reader
        .read_all_with(&mut read_fn, &mut || {})
        .expect("valid UTF-8");
    assert_eq!(payload(rest), &input.as_bytes()[line.len()..]);
}

/// Checks [`validate_pieces`] against [`validate_utf8_and_count`] on `bytes`
/// cut into three pieces at every pair of positions, empty pieces included.
fn check_every_split(bytes: &[u8]) {
    let want = validate_utf8_and_count(bytes);
    for i in 0..=bytes.len() {
        for j in i..=bytes.len() {
            let pieces = [&bytes[..i], &bytes[i..j], &bytes[j..]];
            assert_eq!(
                validate_pieces(pieces),
                want,
                "{bytes:02x?} cut at {i}, {j}"
            );
        }
    }
}

#[test]
fn pieces_validate_like_the_joined_bytes() {
    for a in 0..=255u8 {
        for b in 0..=255u8 {
            check_every_split(&[a, b]);
        }
    }
    for a in (0xE0..=0xEF).chain(0xF0..=0xF5) {
        for b in 0..=255u8 {
            for c in [0x41, 0x7F, 0x80, 0xBF, 0xC0] {
                check_every_split(&[a, b, c]);
                check_every_split(&[a, b, c, 0x80]);
                check_every_split(&[b'x', a, b, c, 0xBF, b'y']);
            }
        }
    }
    for text in ["", "naïve café", "台风 🌪️ typhoon", "\u{10FFFF}\u{80}"] {
        check_every_split(text.as_bytes());
    }
    // A character cut off by the end of the last piece is malformed.
    assert_eq!(
        validate_pieces(["a\u{e9}".as_bytes(), b"\xF0\x9F".as_slice()]),
        None
    );
}

#[test]
fn staging_fills_each_chunk_before_opening_another() {
    let input: Vec<u8> = (0..3 * IO_CHUNK_SIZE + 5)
        .map(|i| b'a' + (i % 26) as u8)
        .collect();
    let mut staging = Staging::new();
    let mut read_fn = chunked_reader(&input, 1000);
    staging.read_to_end(&mut read_fn).expect("reads");
    // 1000-byte reads straddle chunk boundaries, yet only full chunks are
    // closed: the staged bytes take four chunks, not one per read.
    assert_eq!(staging.full.len(), 3);
    assert!(staging.full.iter().all(|c| c.len() == IO_CHUNK_SIZE));
    assert_eq!(staging.len(), input.len());
    assert_eq!(staging.pieces().collect::<Vec<_>>().concat(), input);
    let s = staging.to_str().expect("ASCII");
    assert_eq!(payload(s), &input[..]);
    assert_eq!(char_len(s), input.len() as i64);

    let mut copied = Staging::new();
    copied.extend_from_slice(&input[..IO_CHUNK_SIZE - 1]);
    copied.extend_from_slice(&input[IO_CHUNK_SIZE - 1..]);
    assert_eq!(copied.full.len(), 3);
    assert_eq!(copied.pieces().collect::<Vec<_>>().concat(), input);

    let whole = Staging::from_vec("台风".as_bytes().to_vec());
    let s = whole.to_str().expect("valid UTF-8");
    assert_eq!(payload(s), "台风".as_bytes());
    assert_eq!(char_len(s), 2);
    assert!(Staging::new().to_str().is_some());
}

#[test]
fn read_stdin_validates_characters_cut_by_a_chunk_boundary() {
    for ch in ["é", "台", "🌪"] {
        for shift in 1..ch.len() {
            let mut input = vec![b'a'; IO_CHUNK_SIZE - shift];
            input.extend_from_slice(ch.as_bytes());
            input.extend_from_slice(b"z");
            let mut read_fn = chunked_reader(&input, 4096);
            let text = StdinReader::new()
                .read_all_with(&mut read_fn, &mut || {})
                .expect("valid UTF-8");
            assert_eq!(payload(text), &input[..]);
            assert_eq!(char_len(text), (IO_CHUNK_SIZE - shift + 2) as i64);
        }
    }
    let mut input = vec![b'a'; IO_CHUNK_SIZE - 1];
    input.extend_from_slice(b"\xE2\x82z");
    let mut read_fn = chunked_reader(&input, 4096);
    assert_eq!(
        StdinReader::new().read_all_with(&mut read_fn, &mut || {}),
        Err(IoErrKind::InvalidUtf8)
    );
}

#[test]
fn a_line_spanning_refills_loses_exactly_one_cr() {
    let mut read_fn = chunked_reader(b"x\r\r\ny\r\n", 3);
    let mut reader = StdinReader::new();
    let mut lines = Vec::new();
    while let Some(line) = reader
        .read_line_with(&mut read_fn, &mut || {})
        .expect("valid UTF-8")
    {
        lines.push(payload(line).to_vec());
    }
    assert_eq!(lines, vec![b"x\r".to_vec(), b"y".to_vec()]);
}

#[cfg(unix)]
#[test]
fn an_enomem_from_the_os_is_other_error() {
    /// `ENOMEM`, the same on Linux and macOS.
    const ENOMEM: i32 = 12;
    let os = io::Error::from_raw_os_error(ENOMEM);
    assert_eq!(os.kind(), io::ErrorKind::OutOfMemory);
    assert!(!is_own_allocation_failure(&os));
    assert_eq!(IoErrKind::from_io_error(&os), IoErrKind::Other);
    // What `read_to_end` reports when the staging buffer cannot grow.
    assert!(is_own_allocation_failure(&io::Error::from(
        io::ErrorKind::OutOfMemory
    )));
}

#[test]
fn io_error_with_verb_formats_read_write_and_list() {
    use super::io_error_with_verb;

    let r = io_error_with_verb("read", IoErrKind::NotFound, b"a.txt");
    let w = io_error_with_verb("write", IoErrKind::PermissionDenied, b"b.txt");
    let l = io_error_with_verb("list", IoErrKind::InvalidUtf8, b"dir");
    assert_eq!(message(r), b"read a.txt: not found");
    assert_eq!(message(w), b"write b.txt: permission denied");
    assert_eq!(message(l), b"list dir: invalid UTF-8");
}

#[test]
fn read_all_bytes_shares_buffer_with_read_line_and_keeps_invalid_utf8() {
    let raw = b"first\r\n\x00\xff\xfehello";
    let mut read_fn = chunked_reader(raw, 4);
    let flushes = Cell::new(0usize);
    let mut flush = || flushes.set(flushes.get() + 1);
    let mut reader = StdinReader::new();

    let line = reader
        .read_line_with(&mut read_fn, &mut flush)
        .expect("valid first line")
        .expect("some line");
    assert_eq!(payload(line), b"first");

    let rest = reader
        .read_all_bytes_with(&mut read_fn, &mut flush)
        .expect("raw bytes never fail UTF-8");
    // SAFETY: `rest` is a valid `TyList` of bytes built by `to_bytes`.
    let got = unsafe {
        let len = (*rest).len as usize;
        if len == 0 {
            &[][..]
        } else {
            std::slice::from_raw_parts((*rest).data, len)
        }
    };
    assert_eq!(got, b"\x00\xff\xfehello");
    assert!(flushes.get() >= 2);

    // At EOF, a second call returns empty bytes without flushing again.
    let before = flushes.get();
    let again = reader
        .read_all_bytes_with(&mut read_fn, &mut flush)
        .expect("empty at EOF");
    // SAFETY: `again` is a valid `TyList` of bytes.
    assert_eq!(unsafe { (*again).len }, 0);
    assert_eq!(flushes.get(), before);
}
