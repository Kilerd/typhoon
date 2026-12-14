//! Unit tests for `std.env.get` name validation and the pending-result protocol
//! (RFC-0010 §4.6, §4.13 #2, §4.20 #4).

use std::cell::Cell;

use super::{is_valid_env_name, take_pending_with};
use crate::io::{
    HOST_ERR_NOT_FOUND, HOST_ERR_OTHER, HOST_ERR_PERMISSION_DENIED, HOST_ERR_TOO_LONG, IoErrKind,
};

#[test]
fn env_name_validation_rejects_empty_equals_and_nul() {
    assert!(!is_valid_env_name(b""));
    assert!(!is_valid_env_name(b"A=B"));
    assert!(!is_valid_env_name(b"="));
    assert!(!is_valid_env_name(b"A\0B"));
    assert!(!is_valid_env_name(b"\0"));
    assert!(is_valid_env_name(b"PATH"));
    assert!(is_valid_env_name(b"toString"));
    assert!(is_valid_env_name(b"TYPHOON_PORT_1"));
}

#[test]
fn pending_result_protocol_handles_zero_positive_missing_and_too_long() {
    assert_eq!(IoErrKind::from_host_code(HOST_ERR_OTHER), IoErrKind::Other);
    // Missing (-1) and other negative codes return `Err(code)` without calling `take` or `on_oom`.
    for code in [
        HOST_ERR_NOT_FOUND,
        HOST_ERR_PERMISSION_DENIED,
        HOST_ERR_OTHER,
        -99,
    ] {
        let taken = Cell::new(false);
        let oom = Cell::new(false);
        let res = take_pending_with(|| code, |_| taken.set(true), || oom.set(true));
        assert_eq!(res, Err(code));
        assert!(!taken.get());
        assert!(!oom.get());
    }

    // `-6` triggers out-of-memory without calling `take`.
    let taken = Cell::new(false);
    let oom = Cell::new(false);
    let res = take_pending_with(|| HOST_ERR_TOO_LONG, |_| taken.set(true), || oom.set(true));
    assert_eq!(res, Err(HOST_ERR_TOO_LONG));
    assert!(!taken.get());
    assert!(oom.get());

    // Zero length MUST still call `take` so the host clears its pending slot.
    let taken = Cell::new(false);
    let oom = Cell::new(false);
    let res = take_pending_with(
        || 0,
        |buf| {
            assert!(buf.is_empty());
            taken.set(true);
        },
        || oom.set(true),
    );
    assert_eq!(res, Ok(Vec::new()));
    assert!(taken.get());
    assert!(!oom.get());

    // Non-empty result copies bytes cleanly.
    let res = take_pending_with(
        || 5,
        |buf| buf.copy_from_slice(b"hello"),
        || panic!("unexpected oom"),
    );
    assert_eq!(res, Ok(b"hello".to_vec()));
}
