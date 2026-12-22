//! Key shapes: the layout a descriptor stands for, the raw reads and
//! writes of key members, and how a key is hashed, compared and printed;
//! see [keys](super#keys).

use std::io::Write;

use crate::str_bytes;

// ---------------------------------------------------------------------------
// Key descriptors
// ---------------------------------------------------------------------------

/// Descriptor kind of an `int` member: 8 bytes, 8-aligned.
pub const KEY_INT: u64 = 1;
/// Descriptor kind of a `float` member (sorting only; a `float` is not a
/// valid dict key): 8 bytes, 8-aligned.
pub const KEY_FLOAT: u64 = 2;
/// Descriptor kind of a `bool` member: one byte.
pub const KEY_BOOL: u64 = 3;
/// Descriptor kind of a `str` member: one pointer.
pub const KEY_STR: u64 = 4;
/// Descriptor kind of a class key: one pointer to an instance whose
/// `__hash__` and `__eq__` only the generated code can call (DESIGN §3.11).
/// The runtime never hashes or compares such a key itself; see
/// [class keys](super#class-keys).
pub const KEY_CLASS: u64 = 5;
/// Descriptor kind of a Tier 1 derived unit union/enum key: 4 bytes (`i32`
/// tag), 4-aligned, pointer-free (RFC-0008 §4.6 #3).
pub const KEY_I32: u64 = 6;
/// Descriptor kind of a custom value key (Tier 2 inline union or Tier 1 with
/// hand-written `Eq`/`Hash`): nibble 0 is `7`, bits `4..=11` hold `size: u8`,
/// bits `12..=15` hold `align: u4` (`1`, `4`, or `8`), and bit `16` holds
/// `has_pointers` (RFC-0008 §4.6 #3).
pub const KEY_VALUE: u64 = 7;

/// The most members a descriptor can describe: 16 nibbles in a `u64`.
pub const MAX_KEY_FIELDS: usize = 16;
// `TyDict::key_size` is one byte; a key is at most 16 members of 8 bytes.
const _: () = assert!(MAX_KEY_FIELDS * 8 <= u8::MAX as usize);

/// Size of a pointer on the target the runtime is compiled for.
pub(super) const PTR_SIZE: usize = size_of::<*const u8>();

/// The memory layout a key descriptor stands for: the kind and offset of
/// every member, and the size and alignment of the whole.
///
/// ```
/// # use typhoon_runtime::dict::{KeyShape, KEY_BOOL, KEY_INT, KEY_STR};
/// // tuple<bool, int, str>: bool at 0, int at 8, the pointer at 16.
/// let shape = KeyShape::of(KEY_BOOL | KEY_INT << 4 | KEY_STR << 8);
/// assert_eq!(shape.offsets(), &[0, 8, 16][..shape.len()]);
/// assert!(shape.has_pointers);
/// ```
#[derive(Debug, Clone, Copy)]
pub struct KeyShape {
    kinds: [u8; MAX_KEY_FIELDS],
    offsets: [u8; MAX_KEY_FIELDS],
    count: usize,
    /// Size in bytes, rounded up to `align`: the size of one list element.
    pub size: usize,
    /// Alignment of the widest member.
    pub align: usize,
    /// Whether any member is a pointer the collector must trace.
    pub has_pointers: bool,
}

/// Size (and alignment) of one descriptor kind.
fn kind_size(kind: u8) -> usize {
    match u64::from(kind) {
        KEY_INT | KEY_FLOAT => 8,
        KEY_BOOL => 1,
        KEY_I32 => 4,
        _ => PTR_SIZE,
    }
}

impl KeyShape {
    /// Decodes a descriptor.
    pub fn of(desc: u64) -> KeyShape {
        if desc & 0xF == KEY_VALUE {
            let size = ((desc >> 4) & 0xFF) as usize;
            let align = ((desc >> 12) & 0xF) as usize;
            let has_pointers = ((desc >> 16) & 1) != 0;
            if !matches!(align, 1 | 4 | 8)
                || size == 0
                || size > MAX_KEY_FIELDS * 8
                || !size.is_multiple_of(align)
                || (desc >> 17) != 0
            {
                let msg = b"invalid dict value key descriptor";
                // SAFETY: `msg` is a static byte slice that outlives `ty_panic`.
                unsafe { crate::ty_panic(msg.as_ptr(), msg.len()) };
            }
            let mut shape = KeyShape {
                kinds: [0; MAX_KEY_FIELDS],
                offsets: [0; MAX_KEY_FIELDS],
                count: 1,
                size,
                align,
                has_pointers,
            };
            shape.kinds[0] = KEY_VALUE as u8;
            return shape;
        }
        let mut shape = KeyShape {
            kinds: [0; MAX_KEY_FIELDS],
            offsets: [0; MAX_KEY_FIELDS],
            count: 0,
            size: 0,
            align: 1,
            has_pointers: false,
        };
        let mut rest = desc;
        let mut offset = 0usize;
        while rest != 0 && shape.count < MAX_KEY_FIELDS {
            let kind = (rest & 0xF) as u8;
            rest >>= 4;
            // Every kind is aligned to its own size.
            let size = kind_size(kind);
            offset = offset.next_multiple_of(size);
            shape.kinds[shape.count] = kind;
            shape.offsets[shape.count] = offset as u8;
            shape.count += 1;
            offset += size;
            shape.align = shape.align.max(size);
            shape.has_pointers |= matches!(u64::from(kind), KEY_STR | KEY_CLASS);
        }
        shape.size = offset.next_multiple_of(shape.align);
        shape
    }

    /// The number of members.
    pub fn len(&self) -> usize {
        self.count
    }

    /// Whether the descriptor was empty.
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// The byte offset of every member.
    pub fn offsets(&self) -> &[u8] {
        &self.offsets[..self.count]
    }

    /// The kind (`KEY_*`) of member `i`.
    pub fn kind(&self, i: usize) -> u64 {
        u64::from(self.kinds[i])
    }

    /// The members as `(kind, offset)` pairs.
    pub(super) fn fields(&self) -> impl Iterator<Item = (u64, usize)> + '_ {
        self.kinds[..self.count]
            .iter()
            .zip(&self.offsets[..self.count])
            .map(|(k, o)| (u64::from(*k), usize::from(*o)))
    }
}

// ---------------------------------------------------------------------------
// Raw memory access
// ---------------------------------------------------------------------------

/// # Safety
///
/// `p` must be valid for reading 4 initialised bytes, at any alignment.
pub(super) unsafe fn read_u32(p: *const u8) -> u32 {
    // SAFETY: guaranteed by the caller; `read_unaligned` needs no alignment.
    unsafe { std::ptr::read_unaligned(p as *const u32) }
}

/// # Safety
///
/// `p` must be valid for reading 8 initialised bytes, at any alignment.
pub(super) unsafe fn read_u64(p: *const u8) -> u64 {
    // SAFETY: guaranteed by the caller; `read_unaligned` needs no alignment.
    unsafe { std::ptr::read_unaligned(p as *const u64) }
}

/// # Safety
///
/// `p` must be valid for writing 8 bytes, at any alignment.
pub(super) unsafe fn write_u64(p: *mut u8, value: u64) {
    // SAFETY: guaranteed by the caller; `write_unaligned` needs no alignment.
    unsafe { std::ptr::write_unaligned(p as *mut u64, value) }
}

/// # Safety
///
/// `p` must be valid for reading [`PTR_SIZE`] initialised bytes, at any
/// alignment. The pointer read is returned, not followed.
pub(super) unsafe fn read_ptr(p: *const u8) -> *const u8 {
    // SAFETY: guaranteed by the caller; `read_unaligned` needs no alignment.
    unsafe { std::ptr::read_unaligned(p as *const *const u8) }
}

/// # Safety
///
/// `p` must be valid for writing [`PTR_SIZE`] bytes, at any alignment.
pub(super) unsafe fn write_ptr(p: *mut u8, value: *const u8) {
    // SAFETY: guaranteed by the caller; `write_unaligned` needs no alignment.
    unsafe { std::ptr::write_unaligned(p as *mut *const u8, value) }
}

/// The address a key word or a `str` key word stands for.
pub(super) fn word_ptr(word: u64) -> *const u8 {
    word as usize as *const u8
}

// ---------------------------------------------------------------------------
// Hashing
// ---------------------------------------------------------------------------

const P0: u64 = 0xa076_1d64_78bd_642f;
const P1: u64 = 0xe703_7ed1_a0b4_28db;
const P2: u64 = 0x8ebc_6af0_9c88_c6e3;
const P3: u64 = 0x5899_65cc_7537_4cc3;

/// The 128-bit product of `a` and `b`, folded to 64 bits (wyhash's `mum`).
#[inline(always)]
fn mum(a: u64, b: u64) -> u64 {
    let r = u128::from(a).wrapping_mul(u128::from(b));
    (r as u64) ^ ((r >> 64) as u64)
}

#[inline(always)]
fn r8(p: &[u8], at: usize) -> u64 {
    debug_assert!(at + 8 <= p.len());
    // SAFETY: `at + 8 <= p.len()`, so the read stays inside `p`. Only debug
    // builds check it: the one caller, `hash_bytes`, keeps every offset in
    // bounds (see there). `read_unaligned` needs no alignment.
    unsafe { std::ptr::read_unaligned(p.as_ptr().add(at) as *const u64) }.to_le()
}

#[inline(always)]
fn r4(p: &[u8], at: usize) -> u64 {
    debug_assert!(at + 4 <= p.len());
    // SAFETY: as in `r8`, with `at + 4 <= p.len()` for a 4-byte read.
    u64::from(unsafe { std::ptr::read_unaligned(p.as_ptr().add(at) as *const u32) }.to_le())
}

/// Hashes a byte string, wyhash-style (two multiplies up to 16 bytes, one per further 16).
///
/// ```
/// # use typhoon_runtime::dict::hash_bytes;
/// assert_eq!(hash_bytes(b"GGTATT"), hash_bytes(b"GGTATT"));
/// assert_ne!(hash_bytes(b"GGTATT"), hash_bytes(b"GGTATA"));
/// ```
#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
pub fn hash_bytes(p: &[u8]) -> u64 {
    let len = p.len();
    let mut seed = P0;
    // Every `r4` / `r8` read below stays inside `p`, as their unchecked reads
    // need. With 4 to 16 bytes, `quarter` is 0, 4 or 8 (for 4..=7, 8..=15 and
    // 16 bytes), never more than `len - 4`, so `quarter + 4 <= len` and
    // `len - 4 - quarter` does not underflow. Past 16, the loop reads
    // `at..at + 16` only while more than 16 bytes remain; the tail, the last 16.
    let (a, b) = if len <= 16 {
        if len >= 4 {
            let quarter = (len >> 3) << 2;
            (
                (r4(p, 0) << 32) | r4(p, quarter),
                (r4(p, len - 4) << 32) | r4(p, len - 4 - quarter),
            )
        } else if len > 0 {
            (
                (u64::from(p[0]) << 16) | (u64::from(p[len >> 1]) << 8) | u64::from(p[len - 1]),
                0,
            )
        } else {
            (0, 0)
        }
    } else {
        let mut at = 0;
        while len - at > 16 {
            seed = mum(r8(p, at) ^ P1, r8(p, at + 8) ^ seed);
            at += 16;
        }
        (r8(p, len - 16), r8(p, len - 8))
    };
    mum(P1 ^ len as u64, mum(a ^ P1, b ^ seed))
}

/// Hashes an `int` (or a `bool` widened to one).
pub fn hash_int(value: u64) -> u64 {
    mum(value ^ P0, P1)
}

/// Hashes a tuple key laid out at `p`, member by member.
///
/// # Safety
///
/// `p` must be valid for reading the `shape.size` bytes of a value laid out
/// as `shape` describes, members initialised and `str` members well-formed.
/// `shape` must use `KEY_*` kinds only: any other is laid out as a pointer
/// but read as 8 bytes, past the member on a 32-bit target.
pub(super) unsafe fn hash_fields(shape: &KeyShape, p: *const u8) -> u64 {
    let mut h = P2;
    for (kind, offset) in shape.fields() {
        // SAFETY: `offset < shape.size`, so `field` stays inside the value.
        let field = unsafe { p.add(offset) };
        let fh = match kind {
            // SAFETY: a `bool` member is one byte, read as a `u8` (any value).
            KEY_BOOL => hash_int(u64::from(unsafe { *field })),
            // SAFETY: a `KEY_I32` member is 4 bytes, read as a `u32`.
            KEY_I32 => hash_int(u64::from(unsafe { read_u32(field) })),
            // SAFETY: a `str` member is one pointer to a well-formed string.
            KEY_STR => hash_bytes(unsafe { str_bytes(read_ptr(field)) }),
            // Never reached through a table (the generated code hashes class
            // keys), but identity keeps it well defined.
            // SAFETY: a class member is one pointer, read but not followed.
            KEY_CLASS => hash_int(unsafe { read_ptr(field) } as usize as u64),
            // Never reached through a table (generated code hashes `KEY_VALUE`).
            KEY_VALUE => {
                debug_assert!(false, "KEY_VALUE keys must use ty_dict_probe*");
                0
            }
            // SAFETY: the kinds left are `KEY_INT` and `KEY_FLOAT`, 8 bytes.
            _ => hash_int(unsafe { read_u64(field) }),
        };
        h = mum(h ^ fh, P3);
    }
    h
}

/// Member-wise equality of two values laid out as `shape` describes.
///
/// # Safety
///
/// As for [`hash_fields`], for both values.
pub(super) unsafe fn fields_equal(shape: &KeyShape, a: *const u8, b: *const u8) -> bool {
    // SAFETY: as in `hash_fields`, for the same member of both values; class
    // members are compared as addresses, never followed.
    shape.fields().all(|(kind, offset)| unsafe {
        let (x, y) = (a.add(offset), b.add(offset));
        match kind {
            KEY_BOOL => *x == *y,
            KEY_I32 => read_u32(x) == read_u32(y),
            KEY_STR => str_bytes(read_ptr(x)) == str_bytes(read_ptr(y)),
            KEY_CLASS => read_ptr(x) == read_ptr(y),
            KEY_VALUE => {
                debug_assert!(false, "KEY_VALUE keys must use ty_dict_probe*");
                false
            }
            _ => read_u64(x) == read_u64(y),
        }
    })
}

/// Writes the repr of one member, for a `key not found` panic.
///
/// # Safety
///
/// `p` must point at an initialised member of kind `kind`, as for
/// [`hash_fields`]. A `KEY_CLASS` member is not read.
pub(super) unsafe fn write_field(w: &mut Vec<u8>, kind: u64, p: *const u8) {
    // SAFETY: each arm reads the member at its kind's width (a `bool` as a
    // `u8`), which the caller guarantees; the class arm does not touch `p`.
    unsafe {
        let _ = match kind {
            KEY_BOOL => w.write_all(if *p != 0 { b"True" } else { b"False" }),
            KEY_I32 => crate::write_int(w, i64::from(read_u32(p))),
            KEY_STR => crate::write_str_repr(w, str_bytes(read_ptr(p))),
            KEY_FLOAT => crate::write_float(w, f64::from_bits(read_u64(p))),
            KEY_CLASS | KEY_VALUE => w.write_all(b"<object>"),
            _ => crate::write_int(w, read_u64(p) as i64),
        };
    }
}
