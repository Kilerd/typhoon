//! Replies of the `typhoon_*` primitives, which hand text back as a `c_str`
//! (native only).

/// Copies `parts`, one after the other, into a fresh GC-allocated
/// NUL-terminated `c_str`, which `ty_ffi_c_to_str` decodes on the Typhoon side.
///
/// It would end early at an interior NUL, so callers refuse a payload that has
/// one before they come here.
pub(crate) fn alloc_c_str(parts: &[&[u8]]) -> *const u8 {
    let len: usize = parts.iter().map(|part| part.len()).sum();
    let out = crate::ty_alloc_atomic(len + 1);
    let mut at = 0;
    for part in parts {
        // SAFETY: `ty_alloc_atomic` returns `len + 1` writable bytes, `at` plus
        // the length of `part` is at most `len`, and `part` does not overlap
        // the fresh allocation.
        unsafe { std::ptr::copy_nonoverlapping(part.as_ptr(), out.add(at), part.len()) };
        at += part.len();
    }
    // SAFETY: `at` is `len`, the last of the `len + 1` bytes.
    unsafe { *out.add(at) = 0 };
    out
}
