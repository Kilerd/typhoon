//! `list<T>` values (DESIGN §4.1): the [`TyList`] header, whose layout both
//! backends hard-code, and the entry points that allocate, grow, insert into
//! and concatenate lists.

use crate::{STR_CHAR_LEN_OFFSET, STR_HEADER, out_of_memory, ty_alloc, ty_alloc_atomic};

// ---------------------------------------------------------------------------
// Lists
// ---------------------------------------------------------------------------

/// The header of a `list<T>` value (DESIGN §4.1: a growable, contiguous,
/// mutable reference type).
///
/// The compiler passes a pointer to this 24-byte header around and reads
/// `len` / `data` inline for indexing; the header itself is allocated with
/// [`ty_alloc`], because `data` is a pointer the collector must be able to
/// see. The element buffer holds `cap * elem_size` bytes and is allocated with
/// [`ty_alloc_atomic`] whenever the element type contains no pointers.
///
/// `elem_size` and the atomicity are not stored: the compiler knows the
/// element type statically and passes both to every runtime entry point that
/// needs them.
#[repr(C)]
pub struct TyList {
    /// The number of elements currently stored in `data`.
    pub len: i64,
    /// The number of elements `data` has room for.
    pub cap: i64,
    /// The element buffer, or null while `cap` is zero.
    pub data: *mut u8,
}

/// Byte offset of a list's `len` field.
pub const LIST_LEN_OFFSET: usize = std::mem::offset_of!(TyList, len);
/// Byte offset of a list's `cap` field.
pub const LIST_CAP_OFFSET: usize = std::mem::offset_of!(TyList, cap);
/// Byte offset of a list's `data` field.
pub const LIST_DATA_OFFSET: usize = std::mem::offset_of!(TyList, data);

// Both backends hard-code these offsets, so they are pinned here rather than
// merely documented; the wasm build in CI checks the wasm32 column of the
// table below the same way this checks the native one.
//
// | field      | native (ptr 8) | wasm32 (ptr 4) |
// |------------|----------------|----------------|
// | `len`      | 0              | 0              |
// | `cap`      | 8              | 8              |
// | `data`     | 16             | 16             |
// | `size_of`  | 24             | 24 (20 rounded up to align 8) |
//
// The two layouts agree because `i64` is 8-byte aligned on both targets, so
// the narrower pointer only shows up as trailing padding. Keeping them equal
// is what lets one runtime serve both backends unchanged.
const _: () = {
    assert!(LIST_LEN_OFFSET == 0);
    assert!(LIST_CAP_OFFSET == 8);
    assert!(LIST_DATA_OFFSET == 16);
    assert!(size_of::<TyList>() == 24);
    assert!(align_of::<TyList>() == 8);
    assert!(STR_HEADER == 16);
    assert!(STR_CHAR_LEN_OFFSET == 8);
};

/// Allocates a `cap * elem_size` byte element buffer, scanned unless `atomic`.
fn list_alloc_data(cap: i64, elem_size: i64, atomic: u8) -> *mut u8 {
    let Ok(cap) = usize::try_from(cap.max(0)) else {
        out_of_memory()
    };
    let Ok(elem_size) = usize::try_from(elem_size.max(0)) else {
        out_of_memory()
    };
    let Some(size) = cap.checked_mul(elem_size) else {
        out_of_memory()
    };
    if atomic != 0 {
        ty_alloc_atomic(size)
    } else {
        ty_alloc(size)
    }
}

/// A fresh empty `list<T>` with room for `cap` elements.
///
/// `cap == 0` allocates no element buffer at all and leaves `data` null, which
/// is what an empty list literal lowers to.
#[unsafe(no_mangle)]
pub extern "C" fn ty_list_new(elem_size: i64, atomic: u8, cap: i64) -> *mut TyList {
    let cap = cap.max(0);
    let data = if cap == 0 {
        std::ptr::null_mut()
    } else {
        list_alloc_data(cap, elem_size, atomic)
    };
    let list = ty_alloc(size_of::<TyList>()) as *mut TyList;
    // SAFETY: `ty_alloc` returned a non-null, 8-aligned block of `size_of::<TyList>()` bytes.
    unsafe { std::ptr::write(list, TyList { len: 0, cap, data }) };
    list
}

/// Makes sure `list` can hold `needed` elements, growing geometrically.
///
/// The new capacity is `max(4, cap * 2, needed)`, so pushing one element at a
/// time stays amortised O(1). Does nothing when the capacity already suffices.
///
/// # Safety
///
/// `list` must point at a well-formed [`TyList`] whose elements are
/// `elem_size` bytes wide.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_list_grow(list: *mut TyList, elem_size: i64, atomic: u8, needed: i64) {
    // SAFETY: `list` is well-formed (caller), so `old` holds `len <= cap` elements and stays
    // reachable through `list`; the new `data` is another block with room for `new_cap > cap`.
    unsafe {
        let cap = (*list).cap;
        if cap >= needed {
            return;
        }
        let new_cap = needed.max(4).max(cap.saturating_mul(2));
        let data = list_alloc_data(new_cap, elem_size, atomic);
        let len = (*list).len.max(0) as usize;
        let old = (*list).data;
        if !old.is_null() && len > 0 {
            std::ptr::copy_nonoverlapping(old, data, len * elem_size.max(0) as usize);
        }
        (*list).data = data;
        (*list).cap = new_cap;
    }
}

/// Opens a slot for `list.insert(index, value)` and returns a pointer to it.
///
/// Index handling is Python's: a negative index counts from the end and then
/// clamps to `0`, an index past the end appends. The tail moves right by one
/// element and `len` grows; the slot itself is left uninitialised, and the
/// caller must store an element there before anything else looks at the list.
///
/// # Safety
///
/// `list` must point at a well-formed [`TyList`] whose elements are
/// `elem_size` bytes wide.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_list_insert_slot(
    list: *mut TyList,
    index: i64,
    elem_size: i64,
    atomic: u8,
) -> *mut u8 {
    // SAFETY: `list` is well-formed (caller) and grown to `cap > len`; with `0 <= index <= len`
    // the moved tail and the returned slot lie inside `data`.
    unsafe {
        let len = (*list).len.max(0);
        let mut index = index;
        if index < 0 {
            index = (index + len).max(0);
        }
        if index > len {
            index = len;
        }
        ty_list_grow(list, elem_size, atomic, len + 1);
        let elem_size = elem_size.max(0) as usize;
        let data = (*list).data;
        let at = index as usize * elem_size;
        let tail = (len - index) as usize * elem_size;
        if tail > 0 {
            std::ptr::copy(data.add(at), data.add(at + elem_size), tail);
        }
        (*list).len = len + 1;
        data.add(at)
    }
}

/// `a + b`: a fresh list holding `a`'s elements followed by `b`'s.
///
/// # Safety
///
/// Both arguments must point at well-formed [`TyList`]s whose elements are
/// `elem_size` bytes wide.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_list_concat(
    a: *const TyList,
    b: *const TyList,
    elem_size: i64,
    atomic: u8,
) -> *mut TyList {
    // SAFETY: `a` and `b` are well-formed (caller), holding `a_len` and `b_len` elements; the
    // new list, a different block, has room for both back to back.
    unsafe {
        let (a_len, b_len) = ((*a).len.max(0), (*b).len.max(0));
        let list = ty_list_new(elem_size, atomic, a_len + b_len);
        let size = elem_size.max(0) as usize;
        let data = (*list).data;
        if a_len > 0 {
            std::ptr::copy_nonoverlapping((*a).data, data, a_len as usize * size);
        }
        if b_len > 0 {
            std::ptr::copy_nonoverlapping(
                (*b).data,
                data.add(a_len as usize * size),
                b_len as usize * size,
            );
        }
        (*list).len = a_len + b_len;
        list
    }
}
