use crate::dict::{KEY_STR, ty_dict_find, ty_dict_insert, ty_dict_new};
use crate::dict_slice::{
    ty_dict_find_str_slice, ty_dict_get_str_slice, ty_dict_insert_str_slice, ty_dict_pop_str_slice,
    ty_dict_remove_str_slice,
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
fn slice_and_owned_str_keys_share_hash_and_equality() {
    let d = ty_dict_new(KEY_STR as i64, 8, 8, 1);
    let base = str_new("xx台风yy".as_bytes());
    let owned = str_new("台风".as_bytes());

    // SAFETY: `d` is a `str`-keyed `dict<str, int>` and all strings are valid.
    unsafe {
        // Insert via owned string, look up via slice.
        let slot = ty_dict_insert(d, owned as usize as i64);
        write_i64(slot, 42);
        let found = ty_dict_find_str_slice(d, base, 2, 4);
        assert!(!found.is_null());
        assert_eq!(read_i64(found), 42);
        assert_eq!(read_i64(ty_dict_get_str_slice(d, base, 2, 4)), 42);

        // Update via slice (hitting slice cache), read back via owned string.
        let upd = ty_dict_insert_str_slice(d, base, 2, 4);
        write_i64(upd, 99);
        let by_owned = ty_dict_find(d, owned as usize as i64);
        assert!(!by_owned.is_null());
        assert_eq!(read_i64(by_owned), 99);
        assert_eq!((*d).len, 1);
    }
}

#[test]
fn slice_insert_then_owned_lookup_and_cache_isolation() {
    let d = ty_dict_new(KEY_STR as i64, 8, 8, 1);
    let base = str_new(b"abcdef");

    // SAFETY: `d` is a `str`-keyed `dict<str, int>` and all strings are valid.
    unsafe {
        // Base string `base` itself is a separate key from `base[1:4]`.
        write_i64(ty_dict_insert(d, base as usize as i64), 1);

        // Miss -> insert via slice (exercises cached-miss promotion).
        assert!(ty_dict_find_str_slice(d, base, 1, 4).is_null());
        write_i64(ty_dict_insert_str_slice(d, base, 1, 4), 2);
        assert_eq!((*d).len, 2);

        // Base string lookup must not confuse cached slice with whole base string.
        assert_eq!(read_i64(ty_dict_find(d, base as usize as i64)), 1);
        assert_eq!(read_i64(ty_dict_find_str_slice(d, base, 1, 4)), 2);

        // Owned "bcd" must find the entry inserted by slice.
        let bcd = str_new(b"bcd");
        assert_eq!(read_i64(ty_dict_find(d, bcd as usize as i64)), 2);

        // Negative, clamped, empty, and single-ASCII slices.
        write_i64(ty_dict_insert_str_slice(d, base, -2, i64::MAX), 3);
        assert_eq!(read_i64(ty_dict_find(d, str_new(b"ef") as usize as i64)), 3);
        write_i64(ty_dict_insert_str_slice(d, base, 4, 2), 4);
        assert_eq!(read_i64(ty_dict_find(d, str_new(b"") as usize as i64)), 4);
        write_i64(ty_dict_insert_str_slice(d, base, 0, 1), 5);
        assert_eq!(read_i64(ty_dict_find(d, str_new(b"a") as usize as i64)), 5);

        // Remove via slice clears cache (including `word` and `slice_key`) and removes key.
        let removed = ty_dict_remove_str_slice(d, base, 1, 4);
        assert!(!removed.is_null());
        assert_eq!(read_i64(removed), 2);
        assert_eq!((*d).cache.word, 0);
        assert_eq!((*d).cache.slice_key, 0);
        assert!(ty_dict_find_str_slice(d, base, 1, 4).is_null());
        assert!(ty_dict_find(d, bcd as usize as i64).is_null());

        // Strict pop via slice returns the entry's value and clears cache pointers.
        let popped = ty_dict_pop_str_slice(d, base, -2, i64::MAX);
        assert_eq!(read_i64(popped), 3);
        assert_eq!((*d).cache.word, 0);
        assert_eq!((*d).cache.slice_key, 0);
        assert!(ty_dict_find_str_slice(d, base, -2, i64::MAX).is_null());
    }
}

#[test]
fn cached_slice_miss_invalidated_by_owned_insert_before_slice_insert() {
    let d = ty_dict_new(KEY_STR as i64, 8, 8, 1);
    let base = str_new(b"abcdef");
    let seed = str_new(b"seed");
    let owned_bcd = str_new(b"bcd");

    // SAFETY: `d` is a `str`-keyed `dict<str, int>` and all strings are valid.
    unsafe {
        // Seed table so `index` is non-null and slice lookup caches a miss slot.
        write_i64(ty_dict_insert(d, seed as usize as i64), 1);

        // 1. Slice lookup misses and caches `(CACHE_SLICE, entry = -1, pos)`.
        assert!(ty_dict_find_str_slice(d, base, 1, 4).is_null());

        // 2. Owned insert puts "bcd" into that slot, replacing the cache.
        write_i64(ty_dict_insert(d, owned_bcd as usize as i64), 10);
        assert_eq!((*d).len, 2);

        // 3. Slice insert for "bcd" must find and update the existing entry
        //    rather than reusing the stale miss slot and duplicating the key.
        write_i64(ty_dict_insert_str_slice(d, base, 1, 4), 20);
        assert_eq!((*d).len, 2);
        assert_eq!(read_i64(ty_dict_find(d, owned_bcd as usize as i64)), 20);
        assert_eq!(read_i64(ty_dict_find_str_slice(d, base, 1, 4)), 20);
    }
}

#[test]
fn nonascii_slice_miss_insert_relookup_forward_and_backward() {
    let d = ty_dict_new(KEY_STR as i64, 8, 8, 1);
    let base = str_new("a台风🌀b台风🌀c".as_bytes());
    let expected = [
        "a台风",
        "台风🌀",
        "风🌀b",
        "🌀b台",
        "b台风",
        "台风🌀",
        "风🌀c",
    ];

    // SAFETY: `d` is a `str`-keyed `dict<str, int>` and all strings are valid.
    unsafe {
        // Forward sequential miss -> insert -> re-lookup (exercises cached
        // `slice_key` reuse across `find` -> `insert` without re-slicing).
        for (i, &want) in expected.iter().enumerate() {
            let start = i as i64;
            let stop = start + 3;
            let prev = ty_dict_find_str_slice(d, base, start, stop);
            let next_val = if prev.is_null() {
                1
            } else {
                read_i64(prev) + 1
            };
            write_i64(ty_dict_insert_str_slice(d, base, start, stop), next_val);
            let check = ty_dict_find(d, str_new(want.as_bytes()) as usize as i64);
            assert!(!check.is_null(), "missing owned key {want:?}");
            assert_eq!(read_i64(check), next_val);
        }
        assert_eq!((*d).len, 6);

        // Empty slice miss followed by backward slices must still resolve
        // accurately.
        assert!(ty_dict_find_str_slice(d, base, 5, 2).is_null());
        for (i, &want) in expected.iter().enumerate().rev() {
            let start = i as i64;
            let stop = start + 3;
            let found = ty_dict_find_str_slice(d, base, start, stop);
            assert!(!found.is_null(), "missing slice key {want:?}");
            let expected_count = if want == "台风🌀" { 2 } else { 1 };
            assert_eq!(read_i64(found), expected_count);
        }
    }
}

#[test]
fn slice_insert_grows_table_across_many_keys() {
    let d = ty_dict_new(KEY_STR as i64, 8, 8, 1);
    let mut seq = String::new();
    for i in 0..200 {
        seq.push_str(&format!("{i:04}"));
    }
    let base = str_new(seq.as_bytes());

    // SAFETY: `d` is a `str`-keyed `dict<str, int>` and `base` is valid.
    unsafe {
        for i in 0..200i64 {
            let start = i * 4;
            let stop = start + 4;
            let prev = ty_dict_find_str_slice(d, base, start, stop);
            assert!(prev.is_null());
            write_i64(ty_dict_insert_str_slice(d, base, start, stop), i + 10);
        }
        assert_eq!((*d).len, 200);
        for i in 0..200i64 {
            let start = i * 4;
            let stop = start + 4;
            let found = ty_dict_find_str_slice(d, base, start, stop);
            assert!(!found.is_null());
            assert_eq!(read_i64(found), i + 10);
        }
    }
}

#[test]
fn consecutive_single_ascii_slices_reuse_owned_key_cache() {
    let d = ty_dict_new(KEY_STR as i64, 8, 8, 1);
    let base = str_new(b"aab");
    let seed = str_new(b"z");

    // SAFETY: `d` is a `str`-keyed `dict<str, int>` and all strings are valid.
    unsafe {
        // Seed table so `index` is non-null and consecutive misses exercise rebinding.
        write_i64(ty_dict_insert(d, seed as usize as i64), 1);

        // Consecutive misses on identical single-ASCII slices ("a" at 0..1 then 1..2).
        assert!(ty_dict_find_str_slice(d, base, 0, 1).is_null());
        assert!(ty_dict_find_str_slice(d, base, 1, 2).is_null());
        assert_eq!((*d).cache.slice_start, 1);
        assert_eq!((*d).cache.slice_stop, 2);
        write_i64(ty_dict_insert_str_slice(d, base, 1, 2), 10);
        assert_eq!((*d).len, 2);

        // Consecutive hits on identical single-ASCII slices rebind coordinates and update in place.
        assert_eq!(read_i64(ty_dict_find_str_slice(d, base, 0, 1)), 10);
        assert_eq!(read_i64(ty_dict_find_str_slice(d, base, 1, 2)), 10);
        write_i64(ty_dict_insert_str_slice(d, base, 1, 2), 20);
        assert_eq!((*d).len, 2);
        assert_eq!(read_i64(ty_dict_find_str_slice(d, base, 0, 1)), 20);

        // Owned static-ASCII lookup followed by slice lookup reuses `CACHE_WORD` entry.
        let static_a = crate::ascii_str_value(b'a');
        assert_eq!(read_i64(ty_dict_find(d, static_a as usize as i64)), 20);
        assert_eq!(read_i64(ty_dict_find_str_slice(d, base, 0, 1)), 20);
        assert_eq!((*d).cache.slice_start, 0);
        assert_eq!((*d).cache.slice_stop, 1);
    }
}
