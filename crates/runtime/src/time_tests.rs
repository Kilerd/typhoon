//! Unit tests for `std.time` nanosecond-to-second conversion and monotonicity
//! (RFC-0010 §4.7, §4.20 #4).

use super::{ns_to_secs, ty_time_ns, ty_time_secs};

#[test]
fn ns_to_secs_matches_rfc_conversion_including_negative_and_large() {
    assert_eq!(ns_to_secs(0).to_bits(), 0.0_f64.to_bits());
    assert_eq!(ns_to_secs(1_000_000_000), 1.0);
    assert_eq!(ns_to_secs(1_500_000_000), 1.5);
    assert_eq!(ns_to_secs(-250_000_000), -0.25);
    assert_eq!(ns_to_secs(-1_234_567_890), -1_234_567_890_f64 / 1e9);
    // Past 2^53 nanoseconds (~104 days): exact round-to-nearest-f64 then divide.
    let large: i64 = 1_700_000_000_123_456_789;
    assert_eq!(
        ns_to_secs(large).to_bits(),
        ((large as f64) / 1e9).to_bits()
    );
    assert_eq!(
        ns_to_secs(i64::MAX).to_bits(),
        ((i64::MAX as f64) / 1e9).to_bits()
    );
    assert_eq!(
        ns_to_secs(i64::MIN).to_bits(),
        ((i64::MIN as f64) / 1e9).to_bits()
    );
}

#[test]
fn monotonic_clock_never_decreases_and_brackets_secs() {
    let a = ty_time_ns(1);
    let b = ty_time_secs(1);
    let c = ty_time_ns(1);
    assert!(a <= c, "monotonic_ns went backwards: {a} > {c}");
    assert!(
        ns_to_secs(a) <= b && b <= ns_to_secs(c),
        "monotonic() {b} not bracketed by [{}, {}]",
        ns_to_secs(a),
        ns_to_secs(c)
    );
}
