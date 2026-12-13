use crate::ascii_str_value;
use crate::dict::{KEY_STR, ty_dict_find, ty_dict_insert, ty_dict_new};
use crate::dict_slice::{
    ty_dict_find_str_slice, ty_dict_get_str_slice, ty_dict_insert_str_slice, ty_dict_pop_str_slice,
};
use crate::str_new;

fn read_i64(p: *const u8) -> i64 {
    // SAFETY: caller passes a valid 8-byte value slot returned by `TyDict`.
    unsafe { std::ptr::read_unaligned(p as *const i64) }
}

fn write_i64(p: *mut u8, v: i64) {
    // SAFETY: caller passes a valid 8-byte value slot returned by `TyDict`.
    unsafe { std::ptr::write_unaligned(p as *mut i64, v) }
}

#[test]
fn heap_single_ascii_insert_then_slice_lookup_and_reverse() {
    let base = str_new(b"abac");
    let static_a = ascii_str_value(b'a');

    // Direction 1: insert non-static heap "a", then look up and update via single-char slice.
    let d1 = ty_dict_new(KEY_STR as i64, 8, 8, 1);
    let heap_a1 = str_new(b"a");
    assert_ne!(heap_a1 as *const u8, static_a);

    // SAFETY: `d1` is a `str`-keyed `dict<str, int>` and all strings are valid.
    unsafe {
        write_i64(ty_dict_insert(d1, heap_a1 as usize as i64), 11);
        let found0 = ty_dict_find_str_slice(d1, base, 0, 1);
        assert!(!found0.is_null());
        assert_eq!(read_i64(found0), 11);
        assert_eq!(read_i64(ty_dict_get_str_slice(d1, base, 2, 3)), 11);

        write_i64(ty_dict_insert_str_slice(d1, base, 0, 1), 22);
        assert_eq!((*d1).len, 1);
        let heap_a1_b = str_new(b"a");
        assert_ne!(heap_a1_b as *const u8, static_a);
        assert_eq!(read_i64(ty_dict_find(d1, heap_a1_b as usize as i64)), 22);
    }

    // Direction 2: insert via single-char slice (static "a"), then look up and update via heap "a".
    let d2 = ty_dict_new(KEY_STR as i64, 8, 8, 1);
    let heap_a2 = str_new(b"a");
    assert_ne!(heap_a2 as *const u8, static_a);

    // SAFETY: `d2` is a `str`-keyed `dict<str, int>` and all strings are valid.
    unsafe {
        write_i64(ty_dict_insert_str_slice(d2, base, 0, 1), 33);
        let found = ty_dict_find(d2, heap_a2 as usize as i64);
        assert!(!found.is_null());
        assert_eq!(read_i64(found), 33);

        write_i64(ty_dict_insert(d2, heap_a2 as usize as i64), 44);
        assert_eq!((*d2).len, 1);
        assert_eq!(read_i64(ty_dict_find_str_slice(d2, base, 2, 3)), 44);
        assert_eq!(read_i64(ty_dict_pop_str_slice(d2, base, 0, 1)), 44);
        assert!(ty_dict_find(d2, heap_a2 as usize as i64).is_null());
    }
}

#[test]
fn same_start_different_stop_or_base_does_not_alias_cache() {
    let d = ty_dict_new(KEY_STR as i64, 8, 8, 1);
    let s1 = str_new(b"abcdef");
    let s2 = str_new(b"abXXXX");

    // SAFETY: `d` is a `str`-keyed `dict<str, int>` and all strings are valid.
    unsafe {
        write_i64(ty_dict_insert_str_slice(d, s1, 0, 2), 10);
        write_i64(ty_dict_insert_str_slice(d, s1, 0, 4), 20);
        write_i64(ty_dict_insert_str_slice(d, s2, 0, 4), 30);
        write_i64(ty_dict_insert_str_slice(d, s1, 0, 6), 40);

        // Consecutive lookups all share `start == 0` (hits `find_str_slice_maybe_cached`).
        assert_eq!(read_i64(ty_dict_find_str_slice(d, s1, 0, 2)), 10);
        assert_eq!(read_i64(ty_dict_find_str_slice(d, s1, 0, 4)), 20);
        assert_eq!(read_i64(ty_dict_find_str_slice(d, s2, 0, 4)), 30);
        assert_eq!(read_i64(ty_dict_find_str_slice(d, s1, 0, 6)), 40);
        // Missing key sharing `start == 0`.
        assert!(ty_dict_find_str_slice(d, s1, 0, 3).is_null());
        assert_eq!(read_i64(ty_dict_find_str_slice(d, s1, 0, 2)), 10);
    }
}

#[test]
fn slice_bytes_equality_across_short_medium_and_long_lengths() {
    let d = ty_dict_new(KEY_STR as i64, 8, 8, 1);
    let base = str_new(b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ");

    // SAFETY: `d` is a `str`-keyed `dict<str, int>` and `base` is valid.
    unsafe {
        for len in 0i64..=35 {
            assert!(ty_dict_find_str_slice(d, base, 0, len).is_null());
            write_i64(ty_dict_insert_str_slice(d, base, 0, len), len + 100);
        }
        assert_eq!((*d).len, 36);
        for len in 0i64..=35 {
            let slot = ty_dict_find_str_slice(d, base, 0, len);
            assert!(!slot.is_null(), "missing slice length {len}");
            assert_eq!(read_i64(slot), len + 100);
        }
        // Negative/out-of-bounds clamped ASCII slices hit slow fallback cleanly.
        assert!(ty_dict_find_str_slice(d, base, -10, 9999).is_null());
        write_i64(ty_dict_insert_str_slice(d, base, -10, 9999), 777);
        assert_eq!(read_i64(ty_dict_find_str_slice(d, base, -10, 9999)), 777);
        assert_eq!(
            read_i64(ty_dict_find(d, str_new(b"QRSTUVWXYZ") as usize as i64)),
            777
        );
    }
}
