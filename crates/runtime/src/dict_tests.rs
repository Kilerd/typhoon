use super::key_shape::PTR_SIZE;
use super::*;
use crate::{str_new, ty_str_from_int};

fn str_key(text: &str) -> i64 {
    str_new(text.as_bytes()) as usize as i64
}

unsafe fn read_i64(p: *const u8) -> i64 {
    unsafe { std::ptr::read_unaligned(p as *const i64) }
}

unsafe fn write_i64(p: *mut u8, v: i64) {
    unsafe { std::ptr::write_unaligned(p as *mut i64, v) }
}

#[test]
fn shapes_follow_the_c_layout() {
    let s = KeyShape::of(KEY_STR);
    assert_eq!((s.size, s.align, s.len()), (PTR_SIZE, PTR_SIZE, 1));
    let s = KeyShape::of(KEY_INT | KEY_BOOL << 4);
    assert_eq!(s.offsets(), &[0, 8]);
    assert_eq!(s.size, 16);
    assert!(!s.has_pointers);
    let s = KeyShape::of(KEY_BOOL | KEY_BOOL << 4 | KEY_BOOL << 8);
    assert_eq!(s.size, 3);
    assert!(KeyShape::of(0).is_empty());
}

#[test]
fn int_keys_insert_find_and_keep_their_order() {
    unsafe {
        let d = ty_dict_new(KEY_INT as i64, 8, 8, 1);
        for k in [5i64, -1, 1 << 40, 0, 7] {
            write_i64(ty_dict_insert(d, k), k * 10);
        }
        assert_eq!((*d).len, 5);
        assert_eq!(read_i64(ty_dict_get(d, 1 << 40)), (1 << 40) * 10);
        assert!(ty_dict_find(d, 3).is_null());
        // Overwriting keeps the position.
        write_i64(ty_dict_insert(d, -1), 99);
        let keys = ty_dict_keys(d);
        let got: Vec<i64> = (0..(*keys).len as usize)
            .map(|i| read_i64((*keys).data.add(i * 8)))
            .collect();
        assert_eq!(got, [5, -1, 1 << 40, 0, 7]);
        let values = ty_dict_values(d);
        assert_eq!(read_i64((*values).data.add(8)), 99);
    }
}

#[test]
fn many_keys_survive_growth_and_deletion() {
    unsafe {
        let d = ty_dict_new(KEY_INT as i64, 8, 8, 1);
        for k in 0..10_000i64 {
            write_i64(ty_dict_insert(d, k * 7919), k);
        }
        for k in (0..10_000i64).step_by(2) {
            assert_eq!(read_i64(ty_dict_pop(d, k * 7919)), k);
        }
        assert_eq!((*d).len, 5_000);
        for k in 0..10_000i64 {
            let found = ty_dict_find(d, k * 7919);
            assert_eq!(found.is_null(), k % 2 == 0, "key {k}");
        }
        // Re-inserting deleted keys appends them after the survivors.
        for k in (0..10_000i64).step_by(2) {
            write_i64(ty_dict_insert(d, k * 7919), -k);
        }
        let keys = ty_dict_keys(d);
        assert_eq!((*keys).len, 10_000);
        assert_eq!(read_i64((*keys).data), 7919);
        assert_eq!(read_i64((*keys).data.add(5_000 * 8)), 0);
    }
}

#[test]
fn str_keys_compare_by_contents() {
    unsafe {
        let d = ty_dict_new(KEY_STR as i64, 8, 8, 1);
        write_i64(ty_dict_insert(d, str_key("typhoon")), 1);
        let other = str_key("typhoon");
        let slot = ty_dict_insert(d, other);
        write_i64(slot, read_i64(slot) + 1);
        assert_eq!((*d).len, 1);
        assert_eq!(read_i64(ty_dict_get(d, str_key("typhoon"))), 2);
        assert!(ty_dict_find(d, str_key("typhoo")).is_null());
        assert!(ty_dict_find(d, str_key("")).is_null());
        for i in 0..1000 {
            ty_dict_insert(d, ty_str_from_int(i) as usize as i64);
        }
        assert_eq!((*d).len, 1001);
        assert!(!ty_dict_find(d, str_key("999")).is_null());
    }
}

#[test]
fn the_cache_answers_a_miss_then_inserts_at_the_remembered_slot() {
    unsafe {
        let d = ty_dict_new(KEY_STR as i64, 8, 8, 1);
        for i in 0..100 {
            let k = ty_str_from_int(i) as usize as i64;
            assert!(ty_dict_find(d, k).is_null());
            write_i64(ty_dict_insert(d, k), i);
            assert_eq!(read_i64(ty_dict_get(d, k)), i);
        }
        for i in 0..100 {
            let k = ty_str_from_int(i) as usize as i64;
            assert_eq!(read_i64(ty_dict_get(d, k)), i);
        }
    }
}

#[test]
fn tuple_keys_go_through_the_descriptor() {
    unsafe {
        let desc = (KEY_STR | KEY_INT << 4) as i64;
        let d = ty_dict_new(desc, 1, 1, 1);
        let mut buf = [0u8; 16];
        for (name, n) in [("a", 1i64), ("b", 2), ("a", 2)] {
            write_ptr(buf.as_mut_ptr(), str_new(name.as_bytes()));
            write_i64(buf.as_mut_ptr().add(8), n);
            *ty_dict_insert(d, buf.as_ptr() as usize as i64) = 1;
        }
        assert_eq!((*d).len, 3);
        write_ptr(buf.as_mut_ptr(), str_new(b"a"));
        write_i64(buf.as_mut_ptr().add(8), 2);
        assert!(!ty_dict_find(d, buf.as_ptr() as usize as i64).is_null());
        write_i64(buf.as_mut_ptr().add(8), 3);
        assert!(ty_dict_find(d, buf.as_ptr() as usize as i64).is_null());
        // items(): { str, int } then the bool value at 16, 24 bytes each.
        let items = ty_dict_items(d);
        assert_eq!((*items).len, 3);
    }
}

#[test]
fn sets_have_no_value_bytes() {
    unsafe {
        let d = ty_dict_new(KEY_BOOL as i64, 0, 1, 1);
        ty_dict_insert(d, 1);
        ty_dict_insert(d, 0);
        ty_dict_insert(d, 1);
        assert_eq!((*d).len, 2);
        assert!(!ty_dict_remove(d, 0).is_null());
        assert!(ty_dict_remove(d, 0).is_null());
        assert_eq!((*d).len, 1);
        assert_eq!((*d).entry_size, 16);
    }
}

/// A stand-in for a class instance: an `int` behind a pointer, with a
/// deliberately weak `__hash__` (three buckets) and value equality.
fn instance(value: i64) -> i64 {
    Box::leak(Box::new(value)) as *mut i64 as usize as i64
}

fn weak_hash(key: i64) -> i64 {
    unsafe { *(key as usize as *const i64) % 3 }
}

/// The loop the checker writes per key class: probe, confirm with
/// `__eq__`, continue.
unsafe fn find_pos(d: *mut TyDict, key: i64) -> i64 {
    unsafe {
        let h = weak_hash(key);
        let mut pos = ty_dict_probe(d, h, -1);
        while pos >= 0 {
            let stored = ty_dict_probe_key(d, pos) as usize as *const i64;
            if *stored == *(key as usize as *const i64) {
                return pos;
            }
            pos = ty_dict_probe(d, h, pos);
        }
        -1
    }
}

unsafe fn class_insert(d: *mut TyDict, key: i64) -> *mut u8 {
    unsafe {
        let pos = find_pos(d, key);
        ty_dict_probe_insert(d, key, weak_hash(key), pos)
    }
}

#[test]
fn class_keys_are_confirmed_by_the_caller() {
    unsafe {
        let d = ty_dict_new(KEY_CLASS as i64, 8, 8, 1);
        assert_eq!(find_pos(d, instance(1)), -1);
        assert!(ty_dict_probe_slot(d, 0, -1).is_null());
        // Colliding hashes, growth from 8 slots to 2048.
        for v in 0..1000i64 {
            write_i64(class_insert(d, instance(v)), v * 10);
        }
        assert_eq!((*d).len, 1000);
        // A different instance with the same value finds the entry.
        for v in [0i64, 1, 2, 500, 999] {
            let key = instance(v);
            let pos = find_pos(d, key);
            assert!(pos >= 0, "{v}");
            assert_eq!(read_i64(ty_dict_probe_slot(d, weak_hash(key), pos)), v * 10);
        }
        assert_eq!(find_pos(d, instance(1000)), -1);
        // Overwriting keeps the length and the first instance.
        write_i64(class_insert(d, instance(7)), -7);
        assert_eq!((*d).len, 1000);
        // Remove every even value, then re-insert: they move to the end.
        for v in (0..1000i64).step_by(2) {
            let key = instance(v);
            let pos = find_pos(d, key);
            assert_eq!(
                read_i64(ty_dict_probe_remove(d, weak_hash(key), pos)),
                v * 10
            );
            let again = find_pos(d, key);
            assert!(ty_dict_probe_remove(d, weak_hash(key), again).is_null());
        }
        assert_eq!((*d).len, 500);
        for v in (0..1000i64).step_by(2) {
            write_i64(class_insert(d, instance(v)), v);
        }
        let keys = ty_dict_keys(d);
        assert_eq!((*keys).len, 1000);
        let first = read_ptr((*keys).data) as *const i64;
        let middle = read_ptr((*keys).data.add(500 * PTR_SIZE)) as *const i64;
        assert_eq!((*first, *middle), (1, 0));
        assert!(KeyShape::of(KEY_CLASS).has_pointers);
    }
}

#[test]
fn stale_class_key_positions_are_rejected() {
    unsafe {
        let d = ty_dict_new(KEY_CLASS as i64, 0, 1, 1);
        let a = instance(4);
        ty_dict_probe_insert(d, a, weak_hash(a), -1);
        let pos = find_pos(d, a);
        assert!(pos >= 0);
        // The wrong hash, a position past the index, an empty slot.
        assert!(ty_dict_probe_slot(d, 2, pos).is_null());
        assert!(ty_dict_probe_slot(d, weak_hash(a), 1 << 40).is_null());
        assert!(ty_dict_probe_remove(d, weak_hash(a), (pos + 1) & 7).is_null());
        assert_eq!((*d).len, 1);
        // A stale hit position inserts afresh instead of trusting it.
        assert!(!ty_dict_probe_remove(d, weak_hash(a), pos).is_null());
        ty_dict_probe_insert(d, a, weak_hash(a), pos);
        assert_eq!((*d).len, 1);
        assert!(find_pos(d, a) >= 0);
    }
}

#[test]
fn the_hash_spreads_short_keys() {
    let mut seen = std::collections::HashSet::new();
    for a in b"ACGT" {
        for b in b"ACGT" {
            for c in b"ACGT" {
                seen.insert(hash_bytes(&[*a, *b, *c]) & 0xFF);
            }
        }
    }
    // 64 keys into 256 buckets: a weak hash collapses them.
    assert!(seen.len() > 40, "{}", seen.len());
    assert_ne!(hash_bytes(b""), hash_bytes(b"\0"));
    assert_ne!(hash_bytes(&[0; 17]), hash_bytes(&[0; 18]));
    assert_ne!(hash_int(1), hash_int(2));
}

#[test]
fn key_i32_hashes_compares_and_collects_4_bytes() {
    let shape = KeyShape::of(KEY_I32);
    assert_eq!((shape.size, shape.align, shape.len()), (4, 4, 1));
    assert!(!shape.has_pointers);

    // Pack two distinct 4-byte tags into adjacent words so an 8-byte read would
    // observe the second word and spuriously mismatch.
    let mut buf_a = [0u32, 0xDEAD_BEEFu32];
    let mut buf_b = [0u32, 0x1234_5678u32];
    unsafe {
        let d = ty_dict_new(KEY_I32 as i64, 8, 8, 1);
        for tag in [2u32, 0, 5, 1] {
            buf_a[0] = tag;
            write_i64(
                ty_dict_insert(d, buf_a.as_ptr() as usize as i64),
                i64::from(tag) * 10,
            );
        }
        assert_eq!((*d).len, 4);
        assert_ne!((*d).flags & FLAG_ENTRIES_ATOMIC, 0);

        for tag in [2u32, 0, 5, 1] {
            buf_b[0] = tag;
            let slot = ty_dict_find(d, buf_b.as_ptr() as usize as i64);
            assert!(!slot.is_null());
            assert_eq!(read_i64(slot), i64::from(tag) * 10);
        }
        buf_b[0] = 9;
        assert!(ty_dict_find(d, buf_b.as_ptr() as usize as i64).is_null());

        let keys = ty_dict_keys(d);
        assert_eq!((*keys).len, 4);
        let tags: Vec<u32> = (0..4)
            .map(|i| std::ptr::read_unaligned((*keys).data.add(i * 4) as *const u32))
            .collect();
        assert_eq!(tags, vec![2, 0, 5, 1]);

        let items = ty_dict_items(d);
        assert_eq!((*items).len, 4);
        // `{ i32, i64 }` pair: tag at 0, value at 8, pair size 16.
        for (i, want) in [2u32, 0, 5, 1].into_iter().enumerate() {
            let pair = (*items).data.add(i * 16);
            assert_eq!(std::ptr::read_unaligned(pair as *const u32), want);
            assert_eq!(read_i64(pair.add(8)), i64::from(want) * 10);
        }
    }
}

#[test]
fn key_value_unpacks_shape_and_probes_by_ptr() {
    #[repr(C)]
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    struct InlineKey {
        tag: u32,
        payload: i64,
    }
    let desc_atomic = KEY_VALUE | (16u64 << 4) | (8u64 << 12);
    let shape_atomic = KeyShape::of(desc_atomic);
    assert_eq!(
        (shape_atomic.size, shape_atomic.align, shape_atomic.len()),
        (16, 8, 1)
    );
    assert!(!shape_atomic.has_pointers);

    let desc_ptr = KEY_VALUE | (16u64 << 4) | (8u64 << 12) | (1u64 << 16);
    let shape_ptr = KeyShape::of(desc_ptr);
    assert_eq!(
        (shape_ptr.size, shape_ptr.align, shape_ptr.len()),
        (16, 8, 1)
    );
    assert!(shape_ptr.has_pointers);

    unsafe {
        let d_atomic = ty_dict_new(desc_atomic as i64, 8, 8, 1);
        assert_ne!((*d_atomic).flags & FLAG_ENTRIES_ATOMIC, 0);
        let d_ptr = ty_dict_new(desc_ptr as i64, 8, 8, 1);
        assert_eq!((*d_ptr).flags & FLAG_ENTRIES_ATOMIC, 0);

        let find_val = |d: *const TyDict, key: InlineKey, h: i64| -> i64 {
            let mut pos = ty_dict_probe(d, h, -1);
            while pos >= 0 {
                let stored =
                    std::ptr::read_unaligned(ty_dict_probe_key_ptr(d, pos) as *const InlineKey);
                if stored == key {
                    return pos;
                }
                pos = ty_dict_probe(d, h, pos);
            }
            -1
        };

        // Insert keys with colliding hashes into `d_atomic`.
        for i in 0..40i64 {
            let k = InlineKey {
                tag: (i % 3) as u32,
                payload: i * 100,
            };
            let h = i & 3;
            let pos = find_val(d_atomic, k, h);
            assert_eq!(pos, -1);
            let slot = ty_dict_probe_insert(d_atomic, (&raw const k) as usize as i64, h, pos);
            write_i64(slot, i + 1);
        }
        assert_eq!((*d_atomic).len, 40);
        for i in 0..40i64 {
            let k = InlineKey {
                tag: (i % 3) as u32,
                payload: i * 100,
            };
            let h = i & 3;
            let pos = find_val(d_atomic, k, h);
            assert!(pos >= 0);
            assert_eq!(read_i64(ty_dict_probe_slot(d_atomic, h, pos)), i + 1);
        }

        let keys = ty_dict_keys(d_atomic);
        assert_eq!((*keys).len, 40);
        let first = std::ptr::read_unaligned((*keys).data as *const InlineKey);
        assert_eq!(first, InlineKey { tag: 0, payload: 0 });
    }
}

#[test]
fn key_value_ptr_table_collects_keys_and_items_scanned() {
    #[repr(C)]
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    struct PtrInlineKey {
        tag: u32,
        text: *const u8,
    }
    let key_size = size_of::<PtrInlineKey>() as u64;
    let key_align = align_of::<PtrInlineKey>() as u64;
    let desc_ptr = KEY_VALUE | (key_size << 4) | (key_align << 12) | (1u64 << 16);
    let shape = KeyShape::of(desc_ptr);
    assert!(shape.has_pointers);
    assert_eq!(
        (shape.size, shape.align),
        (key_size as usize, key_align as usize)
    );

    unsafe {
        let d = ty_dict_new(desc_ptr as i64, 8, 8, 1);
        assert_eq!((*d).flags & FLAG_ENTRIES_ATOMIC, 0);
        let s0 = str_new(b"alpha");
        let s1 = str_new(b"beta");
        let k0 = PtrInlineKey { tag: 1, text: s0 };
        let k1 = PtrInlineKey { tag: 2, text: s1 };
        write_i64(
            ty_dict_probe_insert(d, (&raw const k0) as usize as i64, 11, -1),
            100,
        );
        write_i64(
            ty_dict_probe_insert(d, (&raw const k1) as usize as i64, 22, -1),
            200,
        );
        let keys = ty_dict_keys(d);
        assert_eq!((*keys).len, 2);
        let got0 = std::ptr::read_unaligned((*keys).data as *const PtrInlineKey);
        let got1 = std::ptr::read_unaligned((*keys).data.add(shape.size) as *const PtrInlineKey);
        assert_eq!((got0, got1), (k0, k1));

        let items = ty_dict_items(d);
        assert_eq!((*items).len, 2);
        let val_off = shape.size.next_multiple_of(8);
        let pair_size = (val_off + 8).next_multiple_of(shape.align.max(8));
        for (i, (want_k, want_v)) in [(k0, 100i64), (k1, 200i64)].into_iter().enumerate() {
            let pair = (*items).data.add(i * pair_size);
            assert_eq!(
                std::ptr::read_unaligned(pair as *const PtrInlineKey),
                want_k
            );
            assert_eq!(read_i64(pair.add(val_off)), want_v);
        }
    }
}
