use super::*;

/// The data layouts both backends hard-code (DESIGN §4.1, §6.2.1).
///
/// The `const` block next to [`TyList`] checks the same offsets at compile
/// time — including when the crate is compiled for `wasm32-unknown-unknown`
/// in CI, where the pointer is four bytes wide. This test is the runtime
/// half: it also pins the values a code generator writes into a `str`
/// header, which no compile-time assertion can observe.
#[test]
fn abi_layouts_are_pinned() {
    assert_eq!(LIST_LEN_OFFSET, 0);
    assert_eq!(LIST_CAP_OFFSET, 8);
    assert_eq!(LIST_DATA_OFFSET, 16);
    assert_eq!(size_of::<TyList>(), 24);
    assert_eq!(align_of::<TyList>(), 8);
    assert_eq!(STR_HEADER, 16);
    assert_eq!(STR_CHAR_LEN_OFFSET, 8);

    // A string really is `{ byte_len, char_len, bytes }` at those offsets.
    let s = str_new("héllo".as_bytes());
    unsafe {
        assert_eq!(std::ptr::read_unaligned(s as *const i64), 6);
        assert_eq!(
            std::ptr::read_unaligned(s.add(STR_CHAR_LEN_OFFSET) as *const i64),
            5
        );
        assert_eq!(
            std::slice::from_raw_parts(s.add(STR_HEADER), 6),
            "héllo".as_bytes()
        );
    }

    // And a list header really is `{ len, cap, data }`.
    let list = ty_list_new(8, 1, 4);
    unsafe {
        let raw = list as *const u8;
        assert_eq!(
            std::ptr::read_unaligned(raw.add(LIST_LEN_OFFSET) as *const i64),
            0
        );
        assert_eq!(
            std::ptr::read_unaligned(raw.add(LIST_CAP_OFFSET) as *const i64),
            4
        );
        assert_eq!(
            std::ptr::read_unaligned(raw.add(LIST_DATA_OFFSET) as *const *mut u8),
            (*list).data
        );
    }
}

/// General `**` on floats goes through `ty_float_pow` (`libm::pow`) on both
/// backends and in compile-time constant folding. Pin exact bits so a `libm`
/// change cannot silently drift results.
#[test]
fn float_pow_matches_libm() {
    assert_eq!(ty_float_pow(2.0, 10.0), 1024.0);
    assert_eq!(ty_float_pow(9.0, 0.5), 3.0);
    assert_eq!(ty_float_pow(2.0, -1.0), 0.5);
    assert_eq!(ty_float_pow(1.0, f64::NAN), 1.0);
    assert!(ty_float_pow(f64::NAN, 2.0).is_nan());
    assert_eq!(ty_float_pow(0.0, 0.0), 1.0);
    // Pairs where host libm (glibc / macOS) and `libm::pow` differ by 1 ULP.
    assert_eq!(
        ty_float_pow(2.1, 1.3).to_bits(),
        2.623524251755434_f64.to_bits()
    );
    assert_eq!(
        ty_float_pow(2.1, 2.3).to_bits(),
        5.509400928686411_f64.to_bits()
    );
    assert_eq!(
        ty_float_pow(1.001604938257, 1482.69).to_bits(),
        10.78027816183485_f64.to_bits()
    );
    // Special IEEE 754 / C99 pow values.
    assert_eq!(ty_float_pow(-0.0, 0.5).to_bits(), 0.0_f64.to_bits());
    assert_eq!(ty_float_pow(f64::NEG_INFINITY, 0.5), f64::INFINITY);
    assert_eq!(ty_float_pow(-0.0, -1.0), f64::NEG_INFINITY);
    assert_eq!(ty_float_pow(-0.0, -2.0), f64::INFINITY);
    assert_eq!(
        ty_float_pow(f64::INFINITY, -1.0).to_bits(),
        0.0_f64.to_bits()
    );
    assert!(ty_float_pow(-2.0, 0.5).is_nan());
    assert!(ty_float_pow(-2.5, 1.3).is_nan());
}

fn rendered(f: impl FnOnce(&mut Vec<u8>) -> std::io::Result<()>) -> String {
    let mut buf = Vec::new();
    f(&mut buf).unwrap();
    String::from_utf8(buf).unwrap()
}

// -- format_float --------------------------------------------------

#[test]
fn float_repr_matches_python() {
    let cases: &[(f64, &str)] = &[
        (5.0, "5.0"),
        (3.5, "3.5"),
        (0.1, "0.1"),
        (1.0 / 3.0, "0.3333333333333333"),
        (1e15, "1000000000000000.0"),
        (1e16, "1e+16"),
        (1e-4, "0.0001"),
        (1e-5, "1e-05"),
        (2.5e-10, "2.5e-10"),
        (1.5e300, "1.5e+300"),
        (123456789.123, "123456789.123"),
        (0.0, "0.0"),
        (-0.0, "-0.0"),
        (100.0, "100.0"),
        (1e22, "1e+22"),
    ];
    for (value, expected) in cases {
        assert_eq!(format_float(*value), *expected, "repr({value:?})");
    }
}

#[test]
fn float_repr_sqrt_two() {
    assert_eq!(format_float(2.0f64.powf(0.5)), "1.4142135623730951");
}

#[test]
fn float_repr_non_finite() {
    assert_eq!(format_float(f64::INFINITY), "inf");
    assert_eq!(format_float(f64::NEG_INFINITY), "-inf");
    assert_eq!(format_float(f64::NAN), "nan");
    assert_eq!(format_float(-f64::NAN), "nan");
}

#[test]
fn float_repr_negatives() {
    assert_eq!(format_float(-5.0), "-5.0");
    assert_eq!(format_float(-0.1), "-0.1");
    assert_eq!(format_float(-1e16), "-1e+16");
    assert_eq!(format_float(-1e-5), "-1e-05");
}

#[test]
fn float_repr_boundaries() {
    // The fixed/exponent switch lives at decpt == 16.
    assert_eq!(format_float(9999999999999998.0), "9999999999999998.0");
    assert_eq!(format_float(1e17), "1e+17");
    assert_eq!(format_float(0.001), "0.001");
    assert_eq!(format_float(0.0001), "0.0001");
    assert_eq!(format_float(0.00001), "1e-05");
    assert_eq!(format_float(1.5e-5), "1.5e-05");
}

#[test]
fn float_repr_breaks_exact_ties_to_even() {
    // The exact value is `...27.25`: both `...27.2` and `...27.3` are
    // 17 digits and round-trip. CPython picks the even last digit; Rust's
    // own shortest formatter would pick `...3`.
    assert_eq!(format_float(-2227059643032627.2), "-2227059643032627.2");
    assert_eq!(format_float(2160375749930557.2), "2160375749930557.2");
    assert_eq!(format_float(-246856750993115.62), "-246856750993115.62");
    assert_eq!(format_float(1181537280768007.2), "1181537280768007.2");
}

#[test]
fn float_repr_extremes() {
    assert_eq!(format_float(f64::MIN_POSITIVE), "2.2250738585072014e-308");
    assert_eq!(format_float(5e-324), "5e-324");
    assert_eq!(format_float(f64::MAX), "1.7976931348623157e+308");
}

#[test]
fn float_repr_always_has_dot_or_exponent() {
    let samples = [
        0.0, -0.0, 1.0, -1.0, 42.0, 1e15, 1e16, 1e-4, 1e-5, 2.5e-10, 1e300, 6.02e23,
    ];
    for v in samples {
        let s = format_float(v);
        assert!(s.contains('.') || s.contains('e'), "{v} formatted as {s}");
    }
}

#[test]
fn float_repr_round_trips() {
    let samples = [
        0.1,
        1.0 / 3.0,
        2.0f64.sqrt(),
        std::f64::consts::PI,
        1e-5,
        1e16,
        1.5e300,
        5e-324,
        f64::MAX,
        f64::MIN_POSITIVE,
        -123456789.123,
    ];
    for v in samples {
        let s = format_float(v);
        let back: f64 = s.parse().unwrap();
        assert_eq!(back.to_bits(), v.to_bits(), "{s} did not round-trip");
    }
}

// -- write_* -------------------------------------------------------

#[test]
fn writes_ints() {
    assert_eq!(rendered(|w| write_int(w, 0)), "0");
    assert_eq!(rendered(|w| write_int(w, 7)), "7");
    assert_eq!(rendered(|w| write_int(w, -42)), "-42");
    assert_eq!(rendered(|w| write_int(w, i64::MAX)), "9223372036854775807");
    assert_eq!(rendered(|w| write_int(w, i64::MIN)), "-9223372036854775808");
}

#[test]
fn writes_floats() {
    assert_eq!(rendered(|w| write_float(w, 5.0)), "5.0");
    assert_eq!(rendered(|w| write_float(w, -0.0)), "-0.0");
    assert_eq!(rendered(|w| write_float(w, 1e16)), "1e+16");
}

#[test]
fn writes_bools() {
    assert_eq!(rendered(|w| write_bool(w, 1)), "True");
    assert_eq!(rendered(|w| write_bool(w, 0)), "False");
    // Any non-zero byte is truthy.
    assert_eq!(rendered(|w| write_bool(w, 255)), "True");
}

#[test]
fn writes_strings_verbatim() {
    assert_eq!(
        rendered(|w| write_str(w, b"Hello, Typhoon!")),
        "Hello, Typhoon!"
    );
    assert_eq!(rendered(|w| write_str(w, b"")), "");
    assert_eq!(rendered(|w| write_str(w, "台风".as_bytes())), "台风");
    // No quoting, no escaping.
    assert_eq!(rendered(|w| write_str(w, b"a\"b\\c")), "a\"b\\c");
}

#[test]
fn writes_none_sep_end() {
    assert_eq!(rendered(write_none), "None");
    assert_eq!(rendered(write_sep), " ");
    assert_eq!(rendered(write_end), "\n");
}

#[test]
fn writes_panic_message() {
    assert_eq!(
        rendered(|w| write_panic(w, b"index out of range")),
        "panic: index out of range\n"
    );
}

#[test]
fn print_lowering_of_two_arguments() {
    // `print(-42, 5.0)` lowers to int / sep / float / end.
    let s = rendered(|w| {
        write_int(w, -42)?;
        write_sep(w)?;
        write_float(w, 5.0)?;
        write_end(w)
    });
    assert_eq!(s, "-42 5.0\n");
}

#[test]
fn print_lowering_of_mixed_arguments() {
    let s = rendered(|w| {
        write_str(w, b"x")?;
        write_sep(w)?;
        write_bool(w, 1)?;
        write_sep(w)?;
        write_none(w)?;
        write_end(w)
    });
    assert_eq!(s, "x True None\n");
}

// -- allocation ----------------------------------------------------

#[test]
fn gc_init_sets_divisor_and_interior_pointers_before_init_and_verifies_after() {
    let events = std::cell::RefCell::new(Vec::new());
    let ok = gc::init_gc_with(
        || {
            events.borrow_mut().push(("is_init_called", 0));
            0
        },
        |value| {
            events
                .borrow_mut()
                .push(("set_divisor", i32::try_from(value).unwrap()));
        },
        |enable| events.borrow_mut().push(("set_interior", enable)),
        || events.borrow_mut().push(("init", 0)),
        || {
            events.borrow_mut().push(("get_interior", 0));
            1
        },
    );
    assert!(ok);
    assert_eq!(
        *events.borrow(),
        vec![
            ("is_init_called", 0),
            (
                "set_divisor",
                i32::try_from(gc::DEFAULT_FREE_SPACE_DIVISOR).unwrap()
            ),
            ("set_interior", 1),
            ("init", 0),
            ("get_interior", 0),
        ],
    );

    let failed = gc::init_gc_with(|| 0, |_| {}, |_| {}, || {}, || 0);
    assert!(!failed);

    ty_rt_init();
    assert_ne!(gc::all_interior_pointers(), 0);
}

#[test]
fn gc_init_skips_divisor_when_collector_is_already_initialised() {
    let events = std::cell::RefCell::new(Vec::new());
    let ok = gc::init_gc_with(
        || {
            events.borrow_mut().push("is_init_called");
            1
        },
        |_| events.borrow_mut().push("set_divisor"),
        |_| events.borrow_mut().push("set_interior"),
        || events.borrow_mut().push("init"),
        || {
            events.borrow_mut().push("get_interior");
            1
        },
    );
    assert!(ok);
    assert_eq!(
        *events.borrow(),
        vec!["is_init_called", "set_interior", "init", "get_interior"],
        "set_divisor must not run when the collector is already initialised",
    );
}

#[test]
fn gc_init_default_divisor_is_one() {
    // Boehm's own default is 3; our low default (1) reduces how often full
    // collections run on a large heap.
    assert_eq!(gc::DEFAULT_FREE_SPACE_DIVISOR, 1);
}

#[test]
fn ty_alloc_fixed_returns_zeroed_blocks_under_test_cfg() {
    // The scanned custom kind is created with `GC_new_kind(.., clear = 1)` in
    // `gc::init_fixed` so a freshly-popped block is all zero, which the LLVM
    // `allockind("alloc,zeroed")` attribute advertises to the optimizer. Under
    // `cfg(test)` the custom kinds are unavailable; `fixed_alloc` falls back
    // to `std::alloc::alloc_zeroed`, so every byte of a scanned block must
    // read as zero before any store. The atomic path keeps the `uninitialized`
    // contract and is not checked here.
    ty_rt_init();
    for size in [1usize, 8, 16, 24, 32, 48, 64, 128, 160, 1024] {
        let p = ty_alloc_fixed(size);
        assert!(!p.is_null(), "ty_alloc_fixed({size}) returned null");
        for i in 0..size {
            let byte = unsafe { *p.add(i) };
            assert_eq!(
                byte, 0,
                "ty_alloc_fixed({size}) must return zero at byte {i}, got {byte:#x}"
            );
        }
    }
}

#[test]
fn allocation_returns_distinct_writable_blocks() {
    ty_rt_init();
    let mut blocks = Vec::new();
    for i in 1..=64usize {
        let size = i * 1024;
        let p = ty_alloc(size);
        assert!(!p.is_null());
        assert_eq!(p as usize % 8, 0, "blocks are at least 8-byte aligned");
        unsafe { std::ptr::write_bytes(p, 0xAB, size) };
        assert_eq!(unsafe { *p }, 0xAB);

        let q = ty_alloc_atomic(size);
        assert!(!q.is_null());
        unsafe { std::ptr::write_bytes(q, 0xCD, size) };
        assert_eq!(unsafe { *q.add(size - 1) }, 0xCD);

        blocks.push((p, size));
    }
    // Nothing overlaps, and the first write is still there.
    for (p, size) in &blocks {
        assert_eq!(unsafe { **p }, 0xAB);
        assert_eq!(unsafe { *p.add(size - 1) }, 0xAB);
    }
}

// -- str -----------------------------------------------------------

/// Reads back a string value built by the runtime.
fn read(s: *const u8) -> String {
    String::from_utf8(unsafe { str_bytes(s) }.to_vec()).unwrap()
}

/// The payload length recorded in a string header.
fn byte_len(s: *const u8) -> i64 {
    unsafe { std::ptr::read_unaligned(s as *const i64) }
}

/// What [`str_cmp`] has to agree with: Rust's own ordering of two `str`s.
fn str_cmp_reference(a: &str, b: &str) -> i64 {
    match a.cmp(b) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    }
}

/// The elements of a `list<int>`.
unsafe fn list_i64s(list: *const TyList) -> Vec<i64> {
    unsafe {
        let data = (*list).data as *const i64;
        (0..(*list).len as usize)
            .map(|i| std::ptr::read(data.add(i)))
            .collect()
    }
}

/// The elements of a `list<str>`, decoded.
unsafe fn list_strings(list: *const TyList) -> Vec<String> {
    unsafe {
        let data = (*list).data as *const *const u8;
        (0..(*list).len as usize)
            .map(|i| read(std::ptr::read(data.add(i))))
            .collect()
    }
}

/// A `list<int>` holding `values`.
fn i64_list(values: &[i64]) -> *mut TyList {
    let list = ty_list_new(8, 1, values.len() as i64);
    unsafe {
        let data = (*list).data as *mut i64;
        for (i, v) in values.iter().enumerate() {
            std::ptr::write(data.add(i), *v);
        }
        (*list).len = values.len() as i64;
    }
    list
}

/// A `list<str>` holding `parts` — the shape [`ty_str_join`] consumes.
fn str_list(parts: &[&str]) -> *mut TyList {
    let list = ty_list_new(8, 0, parts.len() as i64);
    unsafe {
        let data = (*list).data as *mut *mut u8;
        for (i, part) in parts.iter().enumerate() {
            std::ptr::write(data.add(i), str_new(part.as_bytes()));
        }
        (*list).len = parts.len() as i64;
    }
    list
}

#[test]
fn strings_round_trip_through_the_heap() {
    ty_rt_init();
    for text in ["", "a", "Hello, Typhoon!", "台风", "\0\u{1}"] {
        let s = str_new(text.as_bytes());
        assert_eq!(read(s), text);
        // The header holds the byte length first, the code point count
        // second.
        assert_eq!(byte_len(s), text.len() as i64);
        assert_eq!(unsafe { str_char_len(s) }, text.chars().count() as i64);
    }
}

#[test]
fn concatenation_allocates_a_new_string() {
    ty_rt_init();
    let a = str_new(b"Hello, ");
    let b = str_new("Typhoon 台风".as_bytes());
    let c = unsafe { ty_str_concat(a, b) };
    assert_eq!(read(c), "Hello, Typhoon 台风");
    // The operands are untouched: `str` is immutable.
    assert_eq!(read(a), "Hello, ");
    assert_eq!(read(b), "Typhoon 台风");

    let empty = str_new(b"");
    assert_eq!(read(unsafe { ty_str_concat(empty, empty) }), "");
    assert_eq!(read(unsafe { ty_str_concat(empty, a) }), "Hello, ");
    assert_eq!(read(unsafe { ty_str_concat(a, empty) }), "Hello, ");
}

#[test]
fn string_equality_is_by_bytes() {
    ty_rt_init();
    let a = str_new(b"abc");
    let b = str_new(b"abc");
    let c = str_new(b"abd");
    let d = str_new(b"ab");
    assert_eq!(unsafe { ty_str_eq(a, b) }, 1);
    assert_eq!(unsafe { ty_str_eq(a, a) }, 1);
    assert_eq!(unsafe { ty_str_eq(a, c) }, 0);
    assert_eq!(unsafe { ty_str_eq(a, d) }, 0);
    let empty = str_new(b"");
    assert_eq!(unsafe { ty_str_eq(empty, empty) }, 1);
    assert_eq!(unsafe { ty_str_eq(empty, a) }, 0);
}

#[test]
fn values_render_the_way_print_does() {
    ty_rt_init();
    assert_eq!(read(ty_str_from_int(-42)), "-42");
    assert_eq!(read(ty_str_from_int(i64::MIN)), "-9223372036854775808");
    assert_eq!(read(ty_str_from_float(5.0)), "5.0");
    assert_eq!(read(ty_str_from_float(1e16)), "1e+16");
    assert_eq!(read(ty_str_from_float(f64::NAN)), "nan");
    assert_eq!(read(ty_str_from_bool(1)), "True");
    assert_eq!(read(ty_str_from_bool(0)), "False");
}

#[test]
fn fixed_precision_matches_python_format() {
    assert_eq!(format_fixed(3.5, 2), "3.50");
    assert_eq!(format_fixed(-0.0, 1), "-0.0");
    assert_eq!(format_fixed(2.675, 2), "2.67"); // the double is below 2.675
    assert_eq!(format_fixed(0.125, 2), "0.12"); // exact tie, rounds to even
    assert_eq!(format_fixed(0.375, 2), "0.38"); // exact tie, rounds to even
    assert_eq!(format_fixed(1.0, 0), "1");
    assert_eq!(format_fixed(1.5, 0), "2");
    assert_eq!(format_fixed(2.5, 0), "2");
    assert_eq!(format_fixed(1234.5678, 3), "1234.568");
    assert_eq!(format_fixed(f64::INFINITY, 2), "inf");
    assert_eq!(format_fixed(f64::NAN, 2), "nan");
    // Out-of-range precisions are clamped rather than panicking.
    assert_eq!(format_fixed(1.0, -3), "1");
    assert_eq!(format_fixed(1.0, 1000).len(), 34);
}

#[test]
fn fixed_precision_allocates_a_string() {
    ty_rt_init();
    assert_eq!(read(ty_str_from_float_fixed(1.23456, 2)), "1.23");
    assert_eq!(read(ty_str_from_float_fixed(1.23456, 0)), "1");
}

// -- int_pow -------------------------------------------------------

#[test]
fn integer_power_by_squaring() {
    assert_eq!(int_pow_checked(2, 10), Some(1024));
    assert_eq!(int_pow_checked(3, 5), Some(243));
    assert_eq!(int_pow_checked(-2, 3), Some(-8));
    assert_eq!(int_pow_checked(-2, 4), Some(16));
    assert_eq!(int_pow_checked(7, 0), Some(1));
    assert_eq!(int_pow_checked(0, 0), Some(1));
    assert_eq!(int_pow_checked(0, 5), Some(0));
    assert_eq!(int_pow_checked(1, i64::MAX), Some(1));
    for base in [-5i64, -1, 0, 1, 2, 3, 10] {
        for exp in 0..12u32 {
            assert_eq!(
                int_pow_checked(base, i64::from(exp)),
                Some(base.wrapping_pow(exp)),
                "{base} ** {exp}"
            );
        }
    }
}

#[test]
fn integer_power_wraps_instead_of_trapping() {
    assert_eq!(int_pow_checked(2, 63), Some(i64::MIN));
    assert_eq!(int_pow_checked(2, 64), Some(0));
    assert_eq!(int_pow_checked(10, 19), Some(10i64.wrapping_pow(19)));
    assert_eq!(
        int_pow_checked(i64::MAX, 2),
        Some(i64::MAX.wrapping_mul(i64::MAX))
    );
}

#[test]
fn a_negative_exponent_has_no_value() {
    // `ty_int_pow` turns this into `panic: negative exponent in integer
    // power`; the panic itself exits the process, so only the inner
    // function can be tested here.
    assert_eq!(int_pow_checked(2, -1), None);
    assert_eq!(int_pow_checked(0, i64::MIN), None);
    assert_eq!(ty_int_pow(2, 10), 1024);
}

#[test]
fn zero_length_string_is_safe() {
    let s = unsafe { bytes(std::ptr::null(), 0) };
    assert!(s.is_empty());
}

// -- code points ---------------------------------------------------

#[test]
fn char_count_counts_code_points() {
    assert_eq!(char_count(b""), 0);
    assert_eq!(char_count(b"abc"), 3);
    assert_eq!(char_count("台风".as_bytes()), 2);
    assert_eq!(char_count("héllo".as_bytes()), 5);
    assert_eq!(char_count("🌀".as_bytes()), 1);
    assert_eq!(char_count("a🌀台b".as_bytes()), 4);
    assert_eq!(char_count(b"\x00\x7f"), 2);
    // The count is the code point count, never the byte count.
    assert_eq!("台风".len(), 6);
    assert_eq!("🌀".len(), 4);
}

#[test]
fn utf8_sequence_lengths_come_from_the_lead_byte() {
    assert_eq!(utf8_seq_len(b'a'), 1);
    assert_eq!(utf8_seq_len(0x00), 1);
    assert_eq!(utf8_seq_len(0x7f), 1);
    assert_eq!(utf8_seq_len(0xC3), 2); // é
    assert_eq!(utf8_seq_len(0xE5), 3); // 台
    assert_eq!(utf8_seq_len(0xF0), 4); // 🌀
    // Continuation bytes and invalid lead bytes advance by one.
    assert_eq!(utf8_seq_len(0x80), 1);
    assert_eq!(utf8_seq_len(0xBF), 1);
    assert_eq!(utf8_seq_len(0xF8), 1);
    assert_eq!(utf8_seq_len(0xFF), 1);
}

#[test]
fn walking_by_sequence_length_visits_every_code_point() {
    for text in ["", "a", "台风", "a🌀b", "héllo, world"] {
        let bytes = text.as_bytes();
        let (mut at, mut seen) = (0usize, 0i64);
        while at < bytes.len() {
            at += utf8_seq_len(bytes[at]);
            seen += 1;
        }
        assert_eq!(at, bytes.len(), "{text:?} ended mid-sequence");
        assert_eq!(seen, char_count(bytes), "{text:?}");
    }
}

// -- str header ----------------------------------------------------

#[test]
fn the_header_holds_both_lengths() {
    ty_rt_init();
    for text in ["", "a", "Hello, Typhoon!", "台风", "a🌀b", "\0\u{1}"] {
        let s = str_new(text.as_bytes());
        assert_eq!(byte_len(s), text.len() as i64, "byte_len of {text:?}");
        assert_eq!(
            unsafe { str_char_len(s) },
            text.chars().count() as i64,
            "char_len of {text:?}"
        );
        assert_eq!(read(s), text);
        assert_eq!(s as usize % 8, 0, "the payload stays 8-byte aligned");
    }
}

#[test]
fn a_known_char_len_is_stored_verbatim() {
    ty_rt_init();
    let s = str_new_with_char_len(b"abc", 3);
    assert_eq!(read(s), "abc");
    assert_eq!(byte_len(s), 3);
    assert_eq!(unsafe { str_char_len(s) }, 3);
    let empty = str_new_with_char_len(b"", 0);
    assert_eq!(read(empty), "");
    assert_eq!(unsafe { str_char_len(empty) }, 0);
}

#[test]
fn concatenation_sums_the_character_counts() {
    ty_rt_init();
    let a = str_new("台风".as_bytes());
    let b = str_new(b"!");
    let c = unsafe { ty_str_concat(a, b) };
    assert_eq!(read(c), "台风!");
    assert_eq!(byte_len(c), 7);
    assert_eq!(unsafe { str_char_len(c) }, 3);
    let empty = str_new(b"");
    assert_eq!(unsafe { str_char_len(ty_str_concat(empty, empty)) }, 0);
    assert_eq!(unsafe { str_char_len(ty_str_concat(empty, a)) }, 2);
    assert_eq!(unsafe { str_char_len(ty_str_concat(a, empty)) }, 2);
}

#[test]
fn rendered_values_know_their_length() {
    ty_rt_init();
    let s = ty_str_from_int(-42);
    assert_eq!(byte_len(s), 3);
    assert_eq!(unsafe { str_char_len(s) }, 3);
    assert_eq!(unsafe { str_char_len(ty_str_from_bool(0)) }, 5);
    assert_eq!(unsafe { str_char_len(ty_str_from_float(5.0)) }, 3);
    assert_eq!(unsafe { str_char_len(ty_str_from_float_fixed(1.5, 3)) }, 5);
}

// -- str comparison ------------------------------------------------

#[test]
fn comparison_is_lexicographic_by_bytes() {
    assert_eq!(str_cmp(b"a", b"b"), -1);
    assert_eq!(str_cmp(b"b", b"a"), 1);
    assert_eq!(str_cmp(b"a", b"a"), 0);
    assert_eq!(str_cmp(b"", b""), 0);
    assert_eq!(str_cmp(b"", b"a"), -1);
    assert_eq!(str_cmp(b"a", b""), 1);
    assert_eq!(str_cmp(b"ab", b"b"), -1);
    assert_eq!(str_cmp(b"abc", b"ab"), 1);
    // UTF-8 byte order is code point order.
    assert_eq!(str_cmp("é".as_bytes(), "台".as_bytes()), -1);
    assert_eq!(str_cmp(b"z", "é".as_bytes()), -1);
    assert_eq!(str_cmp("台风".as_bytes(), "台".as_bytes()), 1);
}

#[test]
fn ty_str_cmp_agrees_with_the_helper() {
    ty_rt_init();
    let words = ["", "a", "ab", "b", "abc", "台", "台风", "é", "🌀"];
    for a in words {
        for b in words {
            let expected = str_cmp(a.as_bytes(), b.as_bytes());
            let got = unsafe { ty_str_cmp(str_new(a.as_bytes()), str_new(b.as_bytes())) };
            assert_eq!(got, expected, "{a:?} <=> {b:?}");
            // And it agrees with Rust's own ordering of the `str`s.
            assert_eq!(got, str_cmp_reference(a, b), "{a:?} <=> {b:?}");
        }
    }
}

// -- str queries ---------------------------------------------------

#[test]
fn find_returns_a_byte_offset() {
    assert_eq!(str_find_bytes(b"hello", b"ll"), Some(2));
    assert_eq!(str_find_bytes(b"hello", b"h"), Some(0));
    assert_eq!(str_find_bytes(b"hello", b"o"), Some(4));
    assert_eq!(str_find_bytes(b"hello", b"z"), None);
    assert_eq!(str_find_bytes(b"hello", b""), Some(0));
    assert_eq!(str_find_bytes(b"", b""), Some(0));
    assert_eq!(str_find_bytes(b"", b"a"), None);
    assert_eq!(str_find_bytes(b"ab", b"abc"), None);
    assert_eq!(str_find_bytes(b"aaa", b"aa"), Some(0));
    assert_eq!(str_find_bytes("台风".as_bytes(), "风".as_bytes()), Some(3));
}

#[test]
fn find_reports_code_point_indices() {
    assert_eq!(str_find_chars(b"hello", b"l"), 2);
    assert_eq!(str_find_chars("台风x".as_bytes(), b"x"), 2);
    assert_eq!(str_find_chars("a🌀b".as_bytes(), b"b"), 2);
    assert_eq!(str_find_chars("héllo".as_bytes(), b"llo"), 2);
    assert_eq!(str_find_chars(b"abc", b"z"), -1);
    assert_eq!(str_find_chars(b"abc", b""), 0);
    assert_eq!(str_find_chars(b"", b""), 0);
    assert_eq!(str_find_chars(b"", b"a"), -1);
}

#[test]
fn substring_queries_over_string_values() {
    ty_rt_init();
    let s = str_new("台风 warning".as_bytes());
    let empty = str_new(b"");
    unsafe {
        assert_eq!(ty_str_contains(s, str_new("风".as_bytes())), 1);
        assert_eq!(ty_str_contains(s, str_new(b"warn")), 1);
        assert_eq!(ty_str_contains(s, empty), 1);
        assert_eq!(ty_str_contains(empty, empty), 1);
        assert_eq!(ty_str_contains(empty, s), 0);
        assert_eq!(ty_str_contains(s, str_new(b"typhoon")), 0);
        assert_eq!(ty_str_find(s, str_new(b"warning")), 3);
        assert_eq!(ty_str_find(s, str_new("风".as_bytes())), 1);
        assert_eq!(ty_str_find(s, str_new(b"x")), -1);
        assert_eq!(ty_str_find(s, empty), 0);
    }
}

#[test]
fn prefixes_and_suffixes() {
    ty_rt_init();
    let s = str_new("台风 warning".as_bytes());
    let empty = str_new(b"");
    unsafe {
        assert_eq!(ty_str_startswith(s, str_new("台".as_bytes())), 1);
        assert_eq!(ty_str_startswith(s, s), 1);
        assert_eq!(ty_str_startswith(s, empty), 1);
        assert_eq!(ty_str_startswith(s, str_new(b"warning")), 0);
        assert_eq!(ty_str_startswith(empty, str_new(b"a")), 0);
        assert_eq!(ty_str_endswith(s, str_new(b"warning")), 1);
        assert_eq!(ty_str_endswith(s, s), 1);
        assert_eq!(ty_str_endswith(s, empty), 1);
        assert_eq!(ty_str_endswith(s, str_new(b"Warning")), 0);
        assert_eq!(ty_str_endswith(empty, empty), 1);
    }
}

// -- str transforms ------------------------------------------------

#[test]
fn case_mapping_is_ascii_only() {
    ty_rt_init();
    let s = str_new("héllo, 台风 42!".as_bytes());
    let upper = unsafe { ty_str_upper(s) };
    assert_eq!(read(upper), "HéLLO, 台风 42!");
    let lower = unsafe { ty_str_lower(upper) };
    assert_eq!(read(lower), "héllo, 台风 42!");
    // Both lengths survive an ASCII case mapping...
    for mapped in [upper, lower] {
        assert_eq!(byte_len(mapped), byte_len(s));
        assert_eq!(unsafe { str_char_len(mapped) }, unsafe { str_char_len(s) });
    }
    // ... and the operand is untouched: `str` is immutable.
    assert_eq!(read(s), "héllo, 台风 42!");
}

#[test]
fn case_mapping_of_an_empty_string() {
    ty_rt_init();
    let empty = str_new(b"");
    assert_eq!(read(unsafe { ty_str_upper(empty) }), "");
    assert_eq!(read(unsafe { ty_str_lower(empty) }), "");
    assert_eq!(unsafe { str_char_len(ty_str_upper(empty)) }, 0);
}

#[test]
fn case_mapping_leaves_every_non_ascii_byte_alone() {
    ty_rt_init();
    let source: Vec<u8> = (0u8..=255).collect();
    let s = str_new_with_char_len(&source, source.len() as i64);
    let upper = unsafe { str_bytes(ty_str_upper(s)) };
    let lower = unsafe { str_bytes(ty_str_lower(s)) };
    for (i, b) in source.iter().enumerate() {
        assert_eq!(upper[i], b.to_ascii_uppercase());
        assert_eq!(lower[i], b.to_ascii_lowercase());
        if !b.is_ascii() {
            assert_eq!(upper[i], *b);
            assert_eq!(lower[i], *b);
        }
    }
}

#[test]
fn strip_removes_ascii_whitespace_at_both_ends() {
    assert_eq!(str_strip(b"  a  "), b"a".as_slice());
    assert_eq!(str_strip(b"\t\n\r\x0b\x0ca\x0c\x0b\r\n\t"), b"a".as_slice());
    assert_eq!(str_strip(b"   "), b"".as_slice());
    assert_eq!(str_strip(b""), b"".as_slice());
    assert_eq!(str_strip(b"a b"), b"a b".as_slice());
    assert_eq!(str_strip(b" a b "), b"a b".as_slice());
    assert_eq!(str_strip(b"abc"), b"abc".as_slice());
    // A NUL is not whitespace, and neither is a non-breaking space.
    assert_eq!(str_strip(b"\0a\0"), b"\0a\0".as_slice());
    assert_eq!(
        str_strip("\u{a0}x\u{a0}".as_bytes()),
        "\u{a0}x\u{a0}".as_bytes()
    );
}

#[test]
fn every_ascii_space_is_recognised() {
    for b in 0u8..=255 {
        let expected = matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c);
        assert_eq!(is_ascii_space(b), expected, "byte {b:#04x}");
    }
}

#[test]
fn ty_str_strip_keeps_the_char_count_consistent() {
    ty_rt_init();
    let s = str_new("  台风 \n".as_bytes());
    let stripped = unsafe { ty_str_strip(s) };
    assert_eq!(read(stripped), "台风");
    assert_eq!(byte_len(stripped), 6);
    assert_eq!(unsafe { str_char_len(stripped) }, 2);
    // The operand is untouched.
    assert_eq!(read(s), "  台风 \n");

    let blank = str_new(b" \t\n\x0b\x0c");
    let empty = unsafe { ty_str_strip(blank) };
    assert_eq!(read(empty), "");
    assert_eq!(unsafe { str_char_len(empty) }, 0);

    let untouched = str_new("a🌀b".as_bytes());
    assert_eq!(unsafe { str_char_len(ty_str_strip(untouched)) }, 3);
}

#[test]
fn replace_follows_python() {
    let cases: &[(&str, &str, &str, &str)] = &[
        ("hello", "l", "L", "heLLo"),
        ("hello", "ll", "LL", "heLLo"),
        ("aaa", "aa", "b", "ba"),
        ("aaaa", "aa", "b", "bb"),
        ("banana", "a", "", "bnn"),
        ("aaa", "a", "aa", "aaaaaa"),
        ("abc", "z", "y", "abc"),
        ("abc", "abcd", "x", "abc"),
        ("", "a", "b", ""),
        ("ab", "", "-", "-a-b-"),
        ("", "", "-", "-"),
        ("a", "", "", "a"),
        ("台风", "台", "大", "大风"),
        ("台风", "", "-", "-台-风-"),
        ("a🌀b", "🌀", "-", "a-b"),
    ];
    for (s, old, new, expected) in cases {
        let got = str_replace(s.as_bytes(), old.as_bytes(), new.as_bytes());
        assert_eq!(
            String::from_utf8(got).unwrap(),
            *expected,
            "{s:?}.replace({old:?}, {new:?})"
        );
    }
}

#[test]
fn ty_str_replace_counts_the_new_code_points() {
    ty_rt_init();
    let out = unsafe { ty_str_replace(str_new(b"a-b"), str_new(b"-"), str_new("台".as_bytes())) };
    assert_eq!(read(out), "a台b");
    assert_eq!(byte_len(out), 5);
    assert_eq!(unsafe { str_char_len(out) }, 3);

    let deleted = unsafe {
        ty_str_replace(
            str_new("台风".as_bytes()),
            str_new("风".as_bytes()),
            str_new(b""),
        )
    };
    assert_eq!(read(deleted), "台");
    assert_eq!(unsafe { str_char_len(deleted) }, 1);
}

// -- split / join --------------------------------------------------

#[test]
fn ty_str_split_builds_a_list_of_strings() {
    ty_rt_init();
    let list = unsafe { ty_str_split(str_new(b"a,,b"), str_new(b",")) };
    unsafe {
        assert_eq!((*list).len, 3);
        assert!((*list).cap >= 3);
        assert_eq!(list_strings(list), ["a", "", "b"]);
    }
    // Every element is a proper string value with its own code point count.
    let list = unsafe { ty_str_split(str_new("台,风".as_bytes()), str_new(b",")) };
    unsafe {
        assert_eq!(list_strings(list), ["台", "风"]);
        let data = (*list).data as *const *const u8;
        for i in 0..2 {
            let part = std::ptr::read(data.add(i));
            assert_eq!(byte_len(part), 3);
            assert_eq!(str_char_len(part), 1);
        }
    }
    // A string without the separator splits into itself.
    let list = unsafe { ty_str_split(str_new(b""), str_new(b",")) };
    unsafe {
        assert_eq!((*list).len, 1);
        assert_eq!(list_strings(list), [""]);
    }
}

#[test]
fn join_places_the_separator_between_parts() {
    ty_rt_init();
    fn join(sep: &str, parts: &[&str]) -> (String, i64) {
        // SAFETY: `str_new` and `str_list` build well-formed runtime values.
        unsafe {
            let out = ty_str_join(str_new(sep.as_bytes()), str_list(parts));
            (read(out), str_char_len(out))
        }
    }
    assert_eq!(join(", ", &["a", "b", "c"]), ("a, b, c".into(), 7));
    assert_eq!(join(", ", &[]), ("".into(), 0));
    assert_eq!(join(", ", &["only"]), ("only".into(), 4));
    assert_eq!(join("", &["a", "b"]), ("ab".into(), 2));
    assert_eq!(join(",", &["", ""]), (",".into(), 1));
    assert_eq!(join("台", &["a", "b"]), ("a台b".into(), 3));
    assert_eq!(join(", ", &["台风", "🌀"]), ("台风, 🌀".into(), 5));
}

#[test]
fn ty_str_join_walks_a_list_of_strings() {
    ty_rt_init();
    unsafe {
        let out = ty_str_join(str_new(b", "), str_list(&["a", "b", "c"]));
        assert_eq!(read(out), "a, b, c");
        assert_eq!(str_char_len(out), 7);

        let none = ty_str_join(str_new(b","), str_list(&[]));
        assert_eq!(read(none), "");
        assert_eq!(str_char_len(none), 0);

        let one = ty_str_join(str_new(b","), str_list(&["台风"]));
        assert_eq!(read(one), "台风");
        assert_eq!(str_char_len(one), 2);

        let wide = ty_str_join(str_new("台".as_bytes()), str_list(&["a", "b"]));
        assert_eq!(read(wide), "a台b");
        assert_eq!(byte_len(wide), 5);
        assert_eq!(str_char_len(wide), 3);
    }
}

#[test]
fn split_and_join_round_trip() {
    ty_rt_init();
    for text in ["a,台,,b", "", ",", "no separator here"] {
        unsafe {
            let sep = str_new(b",");
            let parts = ty_str_split(str_new(text.as_bytes()), sep);
            let back = ty_str_join(sep, parts);
            assert_eq!(read(back), text);
            assert_eq!(str_char_len(back), text.chars().count() as i64);
        }
    }
}

// -- char_at -------------------------------------------------------

#[test]
fn char_at_returns_one_code_point() {
    ty_rt_init();
    let s = str_new("a台🌀".as_bytes());
    unsafe {
        let a = ty_str_char_at(s, 0);
        assert_eq!(read(a), "a");
        assert_eq!(byte_len(a), 1);
        assert_eq!(str_char_len(a), 1);

        let wide = ty_str_char_at(s, 1);
        assert_eq!(read(wide), "台");
        assert_eq!(byte_len(wide), 3);
        assert_eq!(str_char_len(wide), 1);

        let widest = ty_str_char_at(s, 4);
        assert_eq!(read(widest), "🌀");
        assert_eq!(byte_len(widest), 4);
        assert_eq!(str_char_len(widest), 1);
    }
}

#[test]
fn char_at_walks_a_whole_string() {
    ty_rt_init();
    for text in ["", "abc", "héllo 台风 🌀!", "\0\u{1}\u{7f}"] {
        let s = str_new(text.as_bytes());
        let mut at = 0i64;
        let mut seen = String::new();
        while at < text.len() as i64 {
            let c = unsafe { ty_str_char_at(s, at) };
            seen.push_str(&read(c));
            assert_eq!(unsafe { str_char_len(c) }, 1);
            at += byte_len(c);
        }
        assert_eq!(seen, text);
        assert_eq!(seen.chars().count() as i64, unsafe { str_char_len(s) });
    }
}

#[test]
fn a_truncated_sequence_never_runs_past_the_end() {
    ty_rt_init();
    // A lead byte announcing four bytes, with only two of them present.
    let s = str_new_with_char_len(b"\xf0\x9f", 1);
    let c = unsafe { ty_str_char_at(s, 0) };
    assert_eq!(byte_len(c), 2);
    assert_eq!(unsafe { str_bytes(c) }, b"\xf0\x9f".as_slice());
    // A stray continuation byte advances by one.
    let s = str_new_with_char_len(b"\x9f\x9f", 2);
    assert_eq!(byte_len(unsafe { ty_str_char_at(s, 0) }), 1);
}

#[test]
fn ascii_characters_come_from_the_static_table() {
    ty_rt_init();
    let text = str_new(b"aa");
    let first = unsafe { ty_str_char_at(text, 0) };
    let second = unsafe { ty_str_char_at(text, 1) };
    // The very same static entry: iterating ASCII allocates nothing.
    assert_eq!(first, second);
    assert_eq!(first, unsafe { ty_str_char_at(str_new(b"xa"), 1) });
    assert_eq!(read(first), "a");

    // Every ASCII byte has an entry laid out like a heap string.
    for b in 0u8..0x80 {
        let s = str_new_with_char_len(&[b], 1);
        let c = unsafe { ty_str_char_at(s, 0) };
        assert_eq!(byte_len(c), 1, "entry {b:#04x}");
        assert_eq!(unsafe { str_char_len(c) }, 1, "entry {b:#04x}");
        assert_eq!(unsafe { str_bytes(c) }, [b].as_slice());
        assert_eq!(c as usize % 8, 0, "entries stay 8-byte aligned");
    }

    // A non-ASCII code point is copied onto the heap instead.
    let wide = str_new("台".as_bytes());
    let a = unsafe { ty_str_char_at(wide, 0) };
    let b = unsafe { ty_str_char_at(wide, 0) };
    assert_ne!(a, b);
    assert_eq!(read(a), read(b));
}

#[test]
fn char_at_past_end_and_large_offset_yields_empty_string() {
    ty_rt_init();
    let s = str_new(b"abc");
    for off in [3i64, 100, 1i64 << 32, i64::MAX] {
        let c = unsafe { ty_str_char_at(s, off) };
        assert_eq!(read(c), "");
        assert_eq!(byte_len(c), 0);
        assert_eq!(unsafe { str_char_len(c) }, 0);
    }
    assert_eq!(read(unsafe { ty_str_char_at(s, -5) }), "a");
    let empty = str_new(b"");
    assert_eq!(read(unsafe { ty_str_char_at(empty, 0) }), "");
}

// -- lists ---------------------------------------------------------

#[test]
fn the_list_header_is_twenty_four_bytes() {
    assert_eq!(size_of::<TyList>(), 24);
    assert_eq!(align_of::<TyList>(), 8);
    assert_eq!(std::mem::offset_of!(TyList, len), 0);
    assert_eq!(std::mem::offset_of!(TyList, cap), 8);
    assert_eq!(std::mem::offset_of!(TyList, data), 16);
}

#[test]
fn a_new_list_is_empty() {
    ty_rt_init();
    unsafe {
        let list = ty_list_new(8, 1, 0);
        assert_eq!((*list).len, 0);
        assert_eq!((*list).cap, 0);
        assert!((*list).data.is_null(), "capacity 0 allocates no buffer");

        let list = ty_list_new(8, 1, 4);
        assert_eq!((*list).len, 0);
        assert_eq!((*list).cap, 4);
        assert!(!(*list).data.is_null());
        assert_eq!((*list).data as usize % 8, 0);

        // A negative capacity is treated as zero.
        let list = ty_list_new(8, 1, -3);
        assert_eq!((*list).cap, 0);
        assert!((*list).data.is_null());
    }
}

#[test]
fn growth_from_zero_capacity_starts_at_four() {
    ty_rt_init();
    unsafe {
        let list = ty_list_new(8, 1, 0);
        ty_list_grow(list, 8, 1, 1);
        assert_eq!((*list).cap, 4);
        assert!(!(*list).data.is_null());

        // Already big enough: nothing moves.
        let data = (*list).data;
        ty_list_grow(list, 8, 1, 4);
        assert_eq!((*list).cap, 4);
        assert_eq!((*list).data, data);
        ty_list_grow(list, 8, 1, 0);
        assert_eq!((*list).cap, 4);

        // Doubling wins while it is enough...
        ty_list_grow(list, 8, 1, 5);
        assert_eq!((*list).cap, 8);
        // ... and `needed` wins when it is not.
        ty_list_grow(list, 8, 1, 100);
        assert_eq!((*list).cap, 100);
    }
}

#[test]
fn growth_preserves_the_elements() {
    ty_rt_init();
    let list = i64_list(&[1, 2, 3]);
    unsafe {
        ty_list_grow(list, 8, 1, 9);
        assert_eq!((*list).cap, 9);
        assert_eq!((*list).len, 3);
        assert_eq!(list_i64s(list), [1, 2, 3]);
    }
}

#[test]
fn appending_one_element_at_a_time_grows_geometrically() {
    ty_rt_init();
    let list = ty_list_new(8, 1, 0);
    let mut capacities = Vec::new();
    for i in 0..64i64 {
        unsafe {
            let slot = ty_list_insert_slot(list, i64::MAX, 8, 1) as *mut i64;
            std::ptr::write(slot, i * i);
            capacities.push((*list).cap);
        }
    }
    let expected: Vec<i64> = (0..64).map(|i| i * i).collect();
    assert_eq!(unsafe { list_i64s(list) }, expected);
    assert_eq!(unsafe { (*list).len }, 64);
    assert!(unsafe { (*list).cap } >= 64);
    // 4, 8, 16, 32, 64: five reallocations for 64 appends.
    capacities.dedup();
    assert_eq!(capacities, [4, 8, 16, 32, 64]);
}

#[test]
fn insert_uses_python_index_rules() {
    ty_rt_init();
    let list = i64_list(&[10, 20, 30]);
    unsafe {
        // In the middle.
        std::ptr::write(ty_list_insert_slot(list, 1, 8, 1) as *mut i64, 15);
        assert_eq!(list_i64s(list), [10, 15, 20, 30]);
        // A negative index counts from the end.
        std::ptr::write(ty_list_insert_slot(list, -1, 8, 1) as *mut i64, 25);
        assert_eq!(list_i64s(list), [10, 15, 20, 25, 30]);
        // Far too negative clamps to the front, far too large appends.
        std::ptr::write(ty_list_insert_slot(list, -100, 8, 1) as *mut i64, 5);
        std::ptr::write(ty_list_insert_slot(list, 100, 8, 1) as *mut i64, 35);
        assert_eq!(list_i64s(list), [5, 10, 15, 20, 25, 30, 35]);
        assert_eq!((*list).len, 7);
    }
}

#[test]
fn insert_into_an_empty_list() {
    ty_rt_init();
    unsafe {
        for index in [0i64, -1, 7, i64::MIN, i64::MAX] {
            let list = ty_list_new(8, 1, 0);
            let slot = ty_list_insert_slot(list, index, 8, 1) as *mut i64;
            std::ptr::write(slot, 42);
            assert_eq!(list_i64s(list), [42], "insert at {index}");
            assert_eq!((*list).cap, 4);
        }
    }
}

#[test]
fn insert_moves_single_byte_elements() {
    ty_rt_init();
    // `bool` elements are one byte wide.
    let list = ty_list_new(1, 1, 0);
    unsafe {
        for v in [1u8, 0, 1] {
            std::ptr::write(ty_list_insert_slot(list, i64::MAX, 1, 1), v);
        }
        std::ptr::write(ty_list_insert_slot(list, 1, 1, 1), 0);
        let data = std::slice::from_raw_parts((*list).data, (*list).len as usize);
        assert_eq!(data, [1u8, 0, 0, 1].as_slice());
    }
}

#[test]
fn concatenation_copies_both_lists() {
    ty_rt_init();
    let a = i64_list(&[1, 2, 3]);
    let b = i64_list(&[4, 5]);
    unsafe {
        let c = ty_list_concat(a, b, 8, 1);
        assert_eq!(list_i64s(c), [1, 2, 3, 4, 5]);
        assert_eq!((*c).len, 5);
        assert!((*c).cap >= 5);
        // The result is independent of both operands.
        std::ptr::write((*a).data as *mut i64, 99);
        assert_eq!(list_i64s(c), [1, 2, 3, 4, 5]);

        let empty = ty_list_new(8, 1, 0);
        assert!(list_i64s(ty_list_concat(empty, empty, 8, 1)).is_empty());
        assert_eq!((*ty_list_concat(empty, empty, 8, 1)).cap, 0);
        assert_eq!(list_i64s(ty_list_concat(empty, b, 8, 1)), [4, 5]);
        assert_eq!(list_i64s(ty_list_concat(a, empty, 8, 1)), [99, 2, 3]);
    }
}

#[test]
fn lists_of_strings_hold_pointers() {
    ty_rt_init();
    let a = str_list(&["a", "台"]);
    let b = str_list(&["b"]);
    unsafe {
        let c = ty_list_concat(a, b, 8, 0);
        assert_eq!(list_strings(c), ["a", "台", "b"]);
        // Inserting a string keeps the buffer a list of pointers.
        let slot = ty_list_insert_slot(c, 0, 8, 0) as *mut *mut u8;
        std::ptr::write(slot, str_new("🌀".as_bytes()));
        assert_eq!(list_strings(c), ["🌀", "a", "台", "b"]);
    }
}

// -- container printing --------------------------------------------

#[test]
fn str_repr_quotes_and_escapes() {
    let cases: &[(&str, &str)] = &[
        ("", "\"\""),
        ("abc", "\"abc\""),
        ("a\"b", "\"a\\\"b\""),
        ("a\\b", "\"a\\\\b\""),
        ("a\nb", "\"a\\nb\""),
        ("a\tb", "\"a\\tb\""),
        ("a\rb", "\"a\\rb\""),
        ("台风", "\"台风\""),
        ("🌀", "\"🌀\""),
        // Unlike Python's `repr`, the quote is always `"`.
        ("it's", "\"it's\""),
    ];
    for (input, expected) in cases {
        assert_eq!(
            rendered(|w| write_str_repr(w, input.as_bytes())),
            *expected,
            "repr({input:?})"
        );
    }
}

#[test]
fn str_repr_escapes_control_bytes_in_lower_case_hex() {
    assert_eq!(
        rendered(|w| write_str_repr(w, b"\x00\x01\x1f\x7f")),
        "\"\\x00\\x01\\x1f\\x7f\""
    );
    assert_eq!(
        rendered(|w| write_str_repr(w, b"\x0b\x0c")),
        "\"\\x0b\\x0c\""
    );
    assert_eq!(rendered(|w| write_str_repr(w, b"\x1b[0m")), "\"\\x1b[0m\"");
    // 0x20 and 0x7e are the printable boundaries and stay verbatim.
    assert_eq!(rendered(|w| write_str_repr(w, b" ~")), "\" ~\"");
    // A multi-byte sequence is written through byte for byte.
    assert_eq!(
        rendered(|w| write_str_repr(w, "\u{80}".as_bytes())),
        "\"\u{80}\""
    );
}

#[test]
fn str_repr_is_the_container_form_of_design_4_6() {
    let s = rendered(|w| {
        w.write_all(b"[")?;
        write_str_repr(w, b"a")?;
        w.write_all(b", ")?;
        write_str_repr(w, b"b")?;
        w.write_all(b"]")
    });
    assert_eq!(s, "[\"a\", \"b\"]");
}

#[test]
fn sizes_no_allocation_can_hold_fail_without_a_panic() {
    // Null, which `ty_alloc` and `ty_alloc_atomic` report as `out of memory`.
    assert!(raw_alloc(usize::MAX, true).is_null());
    assert!(raw_alloc(isize::MAX as usize, false).is_null());
    assert_eq!(str_size(5), Some(5 + STR_HEADER));
    assert_eq!(str_size(usize::MAX - STR_HEADER), Some(usize::MAX));
    assert_eq!(str_size(usize::MAX - STR_HEADER + 1), None);
}
