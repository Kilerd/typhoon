use super::*;
use crate::str_new;

unsafe fn list_of_i64(values: &[i64]) -> *mut TyList {
    let list = ty_list_new(8, 1, values.len() as i64);
    unsafe {
        for (i, v) in values.iter().enumerate() {
            std::ptr::write_unaligned((*list).data.add(i * 8) as *mut i64, *v);
        }
        (*list).len = values.len() as i64;
    }
    list
}

unsafe fn read_i64s(list: *const TyList) -> Vec<i64> {
    unsafe {
        (0..(*list).len as usize)
            .map(|i| std::ptr::read_unaligned((*list).data.add(i * 8) as *const i64))
            .collect()
    }
}

#[test]
fn ints_sort_ascending_into_a_copy() {
    unsafe {
        let list = list_of_i64(&[3, -1, 2, 2, 0]);
        let sorted = ty_list_sorted(list, KEY_INT as i64);
        assert_eq!(read_i64s(sorted), [-1, 0, 2, 2, 3]);
        assert_eq!(read_i64s(list), [3, -1, 2, 2, 0]);
        let empty = ty_list_sorted(list_of_i64(&[]), KEY_INT as i64);
        assert_eq!((*empty).len, 0);
    }
}

#[test]
fn floats_put_nan_last_and_keep_equal_zeros_stable() {
    let mut values = [f64::NAN, 1.0, -0.0, 0.0, -2.5];
    values.sort_by(|a, b| float_order(*a, *b));
    assert_eq!(values[0], -2.5);
    assert!(values[1].is_sign_negative() && values[1] == 0.0);
    assert!(values[2].is_sign_positive() && values[2] == 0.0);
    assert!(values[4].is_nan());
}

#[test]
fn tuples_compare_member_by_member() {
    unsafe {
        // tuple<int, str>: 16 bytes on a 64-bit target.
        let desc = (KEY_INT | KEY_STR << 4) as i64;
        let size = KeyShape::of(desc as u64).size;
        let rows: [(i64, &str); 4] = [(-2, "b"), (-3, "z"), (-2, "a"), (0, "")];
        let list = ty_list_new(size as i64, 0, 4);
        for (i, (n, s)) in rows.iter().enumerate() {
            let at = (*list).data.add(i * size);
            std::ptr::write_unaligned(at as *mut i64, *n);
            std::ptr::write_unaligned(at.add(8) as *mut *const u8, str_new(s.as_bytes()));
        }
        (*list).len = 4;
        let sorted = ty_list_sorted(list, desc);
        let got: Vec<(i64, Vec<u8>)> = (0..4)
            .map(|i| {
                let at = (*sorted).data.add(i * size);
                (
                    std::ptr::read_unaligned(at as *const i64),
                    str_bytes(std::ptr::read_unaligned(at.add(8) as *const *const u8)).to_vec(),
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                (-3, b"z".to_vec()),
                (-2, b"a".to_vec()),
                (-2, b"b".to_vec()),
                (0, b"".to_vec())
            ]
        );
    }
}
