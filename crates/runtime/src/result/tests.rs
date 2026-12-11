use super::*;

use crate::{str_char_len, str_new};

#[test]
fn int_parse_accepts_a_sign_and_digits() {
    assert_eq!(parse_int(b"42"), Ok(42));
    assert_eq!(parse_int(b"+42"), Ok(42));
    assert_eq!(parse_int(b"-42"), Ok(-42));
    assert_eq!(parse_int(b"007"), Ok(7));
    assert_eq!(parse_int(b"-0"), Ok(0));
    assert_eq!(parse_int(b"9223372036854775807"), Ok(i64::MAX));
    assert_eq!(parse_int(b"-9223372036854775808"), Ok(i64::MIN));
}

#[test]
fn int_parse_checks_the_grammar_before_the_range() {
    assert_eq!(parse_int(b""), Err(ParseError::Empty));
    for text in [
        &b"-"[..],
        b"+",
        b" 1",
        b"1 ",
        b"1_000",
        b"0x10",
        b"1.0",
        b"--1",
        "４２".as_bytes(),
        b"99999999999999999999x",
    ] {
        assert_eq!(parse_int(text), Err(ParseError::InvalidDigit), "{text:?}");
    }
    assert_eq!(
        parse_int(b"9223372036854775808"),
        Err(ParseError::OutOfRange)
    );
    assert_eq!(
        parse_int(b"-9223372036854775809"),
        Err(ParseError::OutOfRange)
    );
    assert_eq!(
        parse_int(b"99999999999999999999"),
        Err(ParseError::OutOfRange)
    );
}

#[test]
fn float_parse_accepts_decimal_literals() {
    assert_eq!(parse_float(b"2.5"), Ok(2.5));
    assert_eq!(parse_float(b"-2.5"), Ok(-2.5));
    assert_eq!(parse_float(b"+.5"), Ok(0.5));
    assert_eq!(parse_float(b"5."), Ok(5.0));
    assert_eq!(parse_float(b"1e3"), Ok(1000.0));
    assert_eq!(parse_float(b"1E-2"), Ok(0.01));
    assert_eq!(parse_float(b"7"), Ok(7.0));
    assert_eq!(parse_float(b"1e999"), Ok(f64::INFINITY));
    assert_eq!(parse_float(b"-1e999"), Ok(f64::NEG_INFINITY));
    let tiny = parse_float(b"-1e-999");
    assert!(matches!(tiny, Ok(v) if v == 0.0 && v.is_sign_negative()));
    // Correctly rounded: 0.1 + 0.2 is not 0.3.
    assert_eq!(parse_float(b"0.30000000000000004"), Ok(0.1 + 0.2));
}

#[test]
fn float_parse_accepts_inf_and_nan_in_any_case() {
    assert_eq!(parse_float(b"inf"), Ok(f64::INFINITY));
    assert_eq!(parse_float(b"-Infinity"), Ok(f64::NEG_INFINITY));
    assert_eq!(parse_float(b"+INF"), Ok(f64::INFINITY));
    assert!(matches!(parse_float(b"nan"), Ok(v) if v.is_nan()));
    assert!(matches!(parse_float(b"-NaN"), Ok(v) if v.is_nan()));
}

#[test]
fn float_parse_rejects_everything_else() {
    assert_eq!(parse_float(b""), Err(ParseError::Empty));
    for text in [
        &b"."[..],
        b"-",
        b"e5",
        b"1e",
        b"1e+",
        b" 1.0",
        b"1.0 ",
        b"1_0.0",
        b"0x1p3",
        b"infinit",
        b"nanx",
        b"1.2.3",
        "１.０".as_bytes(),
    ] {
        assert_eq!(parse_float(text), Err(ParseError::InvalidFloat), "{text:?}");
    }
}

#[test]
fn the_entry_points_write_the_cell_or_return_a_static_message() {
    let mut cell: i64 = 0;
    let error = unsafe { ty_int_parse(str_new(b"-17"), &mut cell) };
    assert!(error.is_null());
    assert_eq!(cell, -17);

    let mut cell: i64 = 5;
    let error = unsafe { ty_int_parse(str_new(b"12a"), &mut cell) };
    assert_eq!(unsafe { str_bytes(error) }, b"invalid digit");
    assert_eq!(unsafe { str_char_len(error) }, 13);
    assert_eq!(cell, 5, "a failure leaves the cell untouched");

    let mut cell = 0.0;
    let error = unsafe { ty_float_parse(str_new(b"0.25"), &mut cell) };
    assert!(error.is_null());
    assert_eq!(cell, 0.25);

    let error = unsafe { ty_float_parse(str_new(b""), &mut cell) };
    assert_eq!(unsafe { str_bytes(error) }, b"empty string");
}

#[test]
fn every_message_is_a_well_formed_str() {
    for (error, text) in [
        (ParseError::Empty, "empty string"),
        (ParseError::InvalidDigit, "invalid digit"),
        (ParseError::OutOfRange, "out of range"),
        (ParseError::InvalidFloat, "invalid float literal"),
    ] {
        let value = error.as_str();
        assert_eq!(unsafe { str_bytes(value) }, text.as_bytes());
        assert_eq!(unsafe { str_char_len(value) }, text.len() as i64);
        assert_eq!(value.align_offset(8), 0);
    }
}

#[test]
fn main_error_report_format() {
    let mut out = Vec::new();
    write_main_error(&mut out, b"\"invalid digit\"").expect("writing to a Vec");
    assert_eq!(out, b"error: \"invalid digit\"\n");
}
