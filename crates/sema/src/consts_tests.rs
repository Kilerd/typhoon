//! The integer arithmetic constants fold with, which must match Python.

use super::*;

#[test]
fn floor_division_matches_python() {
    assert_eq!(floor_div(7, 2), 3);
    assert_eq!(floor_div(-7, 2), -4);
    assert_eq!(floor_div(7, -2), -4);
    assert_eq!(floor_div(-7, -2), 3);
    assert_eq!(floor_div(6, 3), 2);
    assert_eq!(floor_div(-6, 3), -2);
    assert_eq!(floor_div(i64::MIN, -1), i64::MIN);
}

#[test]
fn floor_modulo_matches_python() {
    assert_eq!(floor_mod(7, 2), 1);
    assert_eq!(floor_mod(-7, 2), 1);
    assert_eq!(floor_mod(7, -2), -1);
    assert_eq!(floor_mod(-7, -2), -1);
    assert_eq!(floor_mod(6, 3), 0);
    assert_eq!(floor_mod(i64::MIN, -1), 0);
}

#[test]
fn integer_power_wraps() {
    assert_eq!(int_pow(2, 10), 1024);
    assert_eq!(int_pow(3, 0), 1);
    assert_eq!(int_pow(-2, 3), -8);
    assert_eq!(int_pow(0, 0), 1);
    assert_eq!(int_pow(2, 63), i64::MIN);
    assert_eq!(int_pow(10, 19), 10i64.wrapping_pow(19));
}
