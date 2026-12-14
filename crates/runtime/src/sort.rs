//! `sorted(xs)` (DESIGN §4.6): a sorted copy of a list.
//!
//! The element type is described by the same descriptor a dict key is (see
//! [`crate::dict::KeyShape`]), extended with `float`: a scalar, or a flat tuple
//! compared member by member, left to right — so `sorted(pairs)` over
//! `(-count, name)` tuples orders by count, then by name, exactly as Python
//! does. The sort is stable.
//!
//! `str` compares byte-wise, which for UTF-8 is code point order (Python's).
//! `float` uses `<`, with NaN placed after every number: Python's own result
//! with a NaN in the list depends on where it sits, and a comparator that is
//! not a total order is not something to hand to a sort.

use std::cmp::Ordering;

use crate::dict::{KEY_BOOL, KEY_FLOAT, KEY_INT, KEY_STR, KeyShape};
use crate::{TyList, str_bytes, ty_list_new};

/// Python's order on two floats, made total by putting NaN last.
pub fn float_order(a: f64, b: f64) -> Ordering {
    match a.partial_cmp(&b) {
        Some(order) => order,
        None => a.is_nan().cmp(&b.is_nan()),
    }
}

/// Member-wise comparison of two values laid out as `shape` describes.
///
/// # Safety
///
/// Both pointers must be valid for reading the `shape.size` bytes of such a
/// value, with every member initialised and every `str` member pointing at a
/// well-formed string. `shape` must come from a descriptor of `KEY_INT`,
/// `KEY_FLOAT`, `KEY_BOOL` and `KEY_STR` members only: any other kind is laid
/// out as a pointer but read as 8 bytes, past the member on a 32-bit target.
unsafe fn compare(shape: &KeyShape, a: *const u8, b: *const u8) -> Ordering {
    for (i, offset) in shape.offsets().iter().enumerate() {
        let offset = usize::from(*offset);
        let kind = shape.kind(i);
        // SAFETY: `offset` is member `i`'s offset, below `shape.size`, so `x`
        // and `y` address that member inside both values (caller). Each arm
        // reads it at its own width without alignment requirements (a `bool`
        // as a `u8`, so any byte is valid), and `str` members are well-formed
        // strings.
        let order = unsafe {
            let (x, y) = (a.add(offset), b.add(offset));
            match kind {
                KEY_BOOL => (*x).cmp(&*y),
                KEY_STR => {
                    let (x, y) = (
                        std::ptr::read_unaligned(x as *const *const u8),
                        std::ptr::read_unaligned(y as *const *const u8),
                    );
                    str_bytes(x).cmp(str_bytes(y))
                }
                KEY_FLOAT => float_order(
                    std::ptr::read_unaligned(x as *const f64),
                    std::ptr::read_unaligned(y as *const f64),
                ),
                _ => std::ptr::read_unaligned(x as *const i64)
                    .cmp(&std::ptr::read_unaligned(y as *const i64)),
            }
        };
        if order != Ordering::Equal {
            return order;
        }
    }
    Ordering::Equal
}

/// `sorted(xs)`: a fresh list holding `xs`'s elements in ascending order.
///
/// `desc` describes the element type (a scalar or a flat tuple of `int`,
/// `float`, `bool` and `str`); its size is the list's element size.
///
/// # Safety
///
/// `list` must point at a well-formed [`TyList`] whose elements are laid out
/// as `desc` describes: `len <= cap`, and `data` holds `len` initialised
/// elements of `KeyShape::of(desc).size` bytes whose `str` members point at
/// well-formed strings. `desc` must describe a scalar or a flat tuple of
/// `int`, `float`, `bool` and `str`, the kinds `compare` reads.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_list_sorted(list: *const TyList, desc: i64) -> *mut TyList {
    let shape = KeyShape::of(desc as u64);
    let size = shape.size;
    // SAFETY: `list` is well-formed (caller), so with `n > 0` `src` holds `n`
    // initialised elements of `size` bytes. `out` is a fresh list with room
    // for `n` elements of the same size, a different block from `src`, so
    // every `i * size` offset below `n * size` is in bounds on both sides
    // and no copy overlaps. A `KEY_INT` element is 8 bytes and a `KEY_STR`
    // element one pointer (`size`), read and written unaligned. The `str`
    // pointers in the `Vec` sit in Rust's heap, which the collector does not
    // scan, but no collection can run while the `Vec` lives: nothing after
    // `ty_list_new` allocates from the collector, and during that allocation
    // `list` is still live in this frame, since its `data` is read afterwards.
    unsafe {
        let n = (*list).len.max(0) as usize;
        let out = ty_list_new(size as i64, u8::from(!shape.has_pointers), n as i64);
        if n == 0 {
            return out;
        }
        let src = (*list).data as *const u8;
        let dst = (*out).data;
        match desc as u64 {
            // The common cases sort the values themselves, not an index.
            KEY_INT => {
                let mut values: Vec<i64> = (0..n)
                    .map(|i| std::ptr::read_unaligned(src.add(i * 8) as *const i64))
                    .collect();
                values.sort_unstable();
                for (i, v) in values.iter().enumerate() {
                    std::ptr::write_unaligned(dst.add(i * 8) as *mut i64, *v);
                }
            }
            KEY_STR => {
                let mut values: Vec<*const u8> = (0..n)
                    .map(|i| std::ptr::read_unaligned(src.add(i * size) as *const *const u8))
                    .collect();
                values.sort_by(|a, b| str_bytes(*a).cmp(str_bytes(*b)));
                for (i, v) in values.iter().enumerate() {
                    std::ptr::write_unaligned(dst.add(i * size) as *mut *const u8, *v);
                }
            }
            _ => {
                let mut order: Vec<usize> = (0..n).collect();
                order.sort_by(|a, b| compare(&shape, src.add(a * size), src.add(b * size)));
                for (i, from) in order.iter().enumerate() {
                    std::ptr::copy_nonoverlapping(src.add(from * size), dst.add(i * size), size);
                }
            }
        }
        (*out).len = n as i64;
        out
    }
}

#[cfg(test)]
#[path = "sort_tests.rs"]
mod tests;
