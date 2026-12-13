//! The last-probe lookup cache embedded in every [`TyDict`](super::TyDict)
//! header; see [the lookup cache](super#the-lookup-cache).
//!
//! A record is one of three kinds:
//!
//! * `CACHE_NONE`: nothing is cached.
//! * `CACHE_WORD`: the probe of the key word `word` in a table whose `fast`
//!   is not `FAST_GENERIC` (tuple key words alias a reused buffer).
//! * `CACHE_SLICE` (native only): the probe of the `str` slice
//!   `word[slice.start:slice.stop]` in a `FAST_STR` table, matched by the base
//!   `str` pointer and the raw, unclamped bounds; see [`super::slice_keys`].
//!
//! # Invariants
//!
//! When the kind is not `CACHE_NONE`, `entry >= 0` is the live entry at index
//! slot `pos`, and `entry == -1` marks the empty slot ending `hash`'s probe
//! sequence, which is where that key would be inserted. Under `CACHE_SLICE`,
//! `slice.key` is either a materialised `str` equal to the slice (non-ASCII,
//! empty, whole-string, or static single-ASCII) or `0` (a borrowed multi-byte
//! ASCII subslice not yet materialised).
//!
//! Every insertion overwrites the record, and every deletion or rebuild calls
//! [`LookupCache::clear`], which also zeroes `word` and `slice.key`. Because
//! the header is allocated with `ty_alloc` (traced), both pointers keep the
//! strings they name alive while they are cached.

use super::FAST_GENERIC;

pub(super) const CACHE_NONE: u32 = 0;
pub(super) const CACHE_WORD: u32 = 1;
#[cfg(not(target_arch = "wasm32"))]
pub(super) const CACHE_SLICE: u32 = 2;

/// Last-probe cache embedded inside [`TyDict`](super::TyDict).
#[repr(C)]
pub(super) struct LookupCache {
    /// The key word (`CACHE_WORD`) or the base `str` of a slice (`CACHE_SLICE`).
    pub(super) word: u64,
    pub(super) hash: u64,
    pub(super) pos: u64,
    pub(super) entry: i64,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) slice: SliceRecord,
    pub(super) kind: u32,
}

/// The slice half of a `CACHE_SLICE` record.
#[cfg(not(target_arch = "wasm32"))]
#[repr(C)]
pub(super) struct SliceRecord {
    pub(super) start: i64,
    pub(super) stop: i64,
    /// The materialised key `str`, or `0` for a borrowed ASCII subslice.
    pub(super) key: u64,
}

impl LookupCache {
    pub(super) const fn empty() -> Self {
        Self {
            word: 0,
            hash: 0,
            pos: 0,
            entry: -1,
            #[cfg(not(target_arch = "wasm32"))]
            slice: SliceRecord {
                start: 0,
                stop: 0,
                key: 0,
            },
            kind: CACHE_NONE,
        }
    }

    #[inline(always)]
    pub(super) fn clear(&mut self) {
        self.kind = CACHE_NONE;
        self.word = 0;
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.slice.key = 0;
        }
    }

    #[inline(always)]
    pub(super) fn matches_word(&self, word: u64) -> bool {
        self.kind == CACHE_WORD && self.word == word
    }

    #[inline(always)]
    pub(super) fn remember_word(&mut self, fast: u32, word: u64, h: u64, pos: usize, entry: i64) {
        if fast != FAST_GENERIC {
            self.kind = CACHE_WORD;
            self.word = word;
            self.hash = h;
            self.pos = pos as u64;
            self.entry = entry;
            #[cfg(not(target_arch = "wasm32"))]
            {
                self.slice.key = 0;
            }
        }
    }
}
