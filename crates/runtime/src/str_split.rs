//! `s.split(sep)` (DESIGN §4.6): the parts of a `str` as a fresh `list<str>`.
//!
//! # Keeping `s` alive
//!
//! Splitting allocates (the list, then one string per part), and any of
//! those allocations may run a collection. Only this function's own frame can
//! tell the collector that `s` is still needed: the caller may have passed a
//! temporary that nothing else holds (`read_line().split(",")`), and the part
//! boundaries sit in a `Vec` on Rust's heap, which Boehm does not scan. So the
//! boundaries are byte ranges rather than borrowed subslices, and each part is
//! cut from `src`, the payload of `s`, at the moment it is copied.
//!
//! That use of `src` after `ty_list_new` and after every `str_new` but the
//! last is a data dependency, so the compiler has to keep `src` (or `s`) in a
//! callee-saved register or a stack slot across each of those calls. On native
//! targets we also place an empty `asm!` barrier on the base pointer `s` after
//! the loop (`GC_reachable_here` pattern), forcing the compiler to preserve `s`
//! in a callee-saved register or stack slot (both scanned conservatively by
//! Boehm) so keeping `s` alive does not depend on interior-pointer recognition.
//! A barrier such as `std::hint::black_box(s)` would only be a best effort,
//! which is all its documentation promises.
//!
//! The wasm build has no collector (DESIGN §6.2.1): its memory is never
//! reclaimed, so the question does not arise there.

use std::ops::Range;

use crate::{TyList, str_bytes, str_find_bytes, str_new, ty_list_new, ty_panic};

/// Compiler barrier that keeps `ptr` live across all preceding allocations on
/// native targets (Boehm GC's `GC_reachable_here` pattern).
///
/// Omitting `nomem` / `readonly` prevents earlier payload reads from being
/// reordered past this point, and passing `ptr` as an `in(reg)` operand forces
/// the compiler to preserve the base pointer in a callee-saved register or
/// stack slot (both scanned by Boehm) until the split loop finishes.
#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
fn gc_reachable_here(ptr: *const u8) {
    // SAFETY: The template is an assembler comment only, so it emits no
    // instructions, does not touch the stack or processor flags, and never
    // dereferences `ptr`.
    unsafe {
        core::arch::asm!("/* {0} */", in(reg) ptr, options(nostack, preserves_flags));
    }
}

/// The byte ranges of the parts of `s.split(sep)`, or `None` when `sep` is
/// empty (which Python rejects).
///
/// The result always holds at least one part: `"".split(",") == [""]`, and
/// every run between two separators becomes a part of its own, so
/// `"a,,b".split(",") == ["a", "", "b"]`. Every range lies within `s`.
pub(crate) fn split_ranges(s: &[u8], sep: &[u8]) -> Option<Vec<Range<usize>>> {
    if sep.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut rest = s;
    while let Some(at) = str_find_bytes(rest, sep) {
        parts.push(start..start + at);
        start += at + sep.len();
        rest = &rest[at + sep.len()..];
    }
    parts.push(start..s.len());
    Some(parts)
}

/// `s.split(sep)` as a `list<str>` (DESIGN §4.6).
///
/// Panics with `empty separator` when `sep` is empty. Nothing else has to
/// hold `s`: the function keeps it reachable until its last part is copied,
/// as the module documentation explains.
///
/// # Safety
///
/// Both arguments must point at well-formed string headers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_str_split(s: *const u8, sep: *const u8) -> *mut TyList {
    // SAFETY: Both arguments are well-formed strings (caller), and `msg` is a static literal.
    // On native targets `gc_reachable_here(s)` keeps the base pointer `s` live in a
    // callee-saved register or stack slot across `ty_list_new` and every `str_new`, so Boehm
    // does not reclaim `s`'s block even without interior-pointer recognition; on wasm memory
    // is never reclaimed. Every range came from splitting `src`, so it lies within it. The
    // new list has room for `parts.len()` pointers, each written once before `len` is set.
    unsafe {
        let src = str_bytes(s);
        let Some(parts) = split_ranges(src, str_bytes(sep)) else {
            let msg = b"empty separator";
            ty_panic(msg.as_ptr(), msg.len())
        };
        // A `list<str>` stores pointers, so its buffer has to be scanned.
        let list = ty_list_new(size_of::<*mut u8>() as i64, 0, parts.len() as i64);
        let data = (*list).data as *mut *mut u8;
        for (i, part) in parts.iter().enumerate() {
            std::ptr::write(data.add(i), str_new(src.get_unchecked(part.clone())));
        }
        #[cfg(not(target_arch = "wasm32"))]
        gc_reachable_here(s);
        (*list).len = parts.len() as i64;
        list
    }
}

#[cfg(test)]
#[path = "str_split_tests.rs"]
mod tests;
