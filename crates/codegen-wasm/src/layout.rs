//! Memory layout for the wasm target.
//!
//! The rules are the C ones the LLVM backend relies on — every member at the
//! next multiple of its own alignment, the whole rounded up to the widest
//! member's alignment — with one difference: a pointer is **four** bytes wide
//! and four-byte aligned, because wasm32 linear memory is addressed with `i32`
//! (DESIGN §6.2.1).
//!
//! `bool` is one byte in memory and `int` / `float` are eight, exactly as
//! natively, so only pointer-shaped members move. The `str` and `list` headers
//! are laid out so that they do *not* move: both start with two `i64`s, which
//! keeps the pointer that follows at offset 16 on both targets (the runtime
//! pins this with a compile-time assertion next to `TyList`).

use typhoon_sema::types::{StructId, Type, TypeId, TypeTable};

/// Size in bytes of a pointer into wasm linear memory.
pub const PTR_SIZE: u32 = 4;

/// Byte offset of a `list<T>`'s `len` field.
pub const LIST_LEN_OFFSET: u32 = 0;
/// Byte offset of a `list<T>`'s `cap` field.
pub const LIST_CAP_OFFSET: u32 = 8;
/// Byte offset of a `list<T>`'s `data` field, the same on wasm32 as natively
/// because the two `i64` lengths in front of it are eight-byte aligned.
pub const LIST_DATA_OFFSET: u32 = 16;

/// Byte offset of a `str`'s code-point count; its byte length is at 0.
pub const STR_CHAR_LEN_OFFSET: u32 = 8;

/// Size of the `str` header, `{ byte_len: i64, char_len: i64 }`.
pub const STR_HEADER: u32 = 16;

/// Layout queries over one program's type table.
#[derive(Debug, Clone, Copy)]
pub struct Layout<'t> {
    types: &'t TypeTable,
}

impl<'t> Layout<'t> {
    /// Layout queries for `types`.
    pub fn new(types: &'t TypeTable) -> Layout<'t> {
        Layout { types }
    }

    /// The number of bytes a value of `ty` occupies in memory — inside a list,
    /// a tuple or a class instance.
    pub fn size_of(&self, ty: TypeId) -> u32 {
        match self.types.get(ty) {
            // `{ tag: bool, payload: T }`, the C layout of the native backend.
            Type::Optional(inner) if self.types.is_tagged_optional(ty) => {
                self.struct_size(&[TypeId::BOOL, inner])
            }
            Type::Bool => 1,
            Type::Int | Type::Float => 8,
            Type::Str
            | Type::Bytes
            | Type::List(_)
            | Type::Struct(_)
            | Type::Optional(_)
            | Type::Dict(..)
            | Type::Set(_)
            | Type::Opaque(_)
            | Type::CPtr => PTR_SIZE,
            Type::Tuple(id) => {
                let members = self.types.tuple_members(id).to_vec();
                self.struct_size(&members)
            }
            Type::Result(ok, err) => self.struct_size(&result_members(ok, err)),
            Type::Unit | Type::Error => 0,
        }
    }

    /// The alignment of a value of `ty` in memory.
    pub fn align_of(&self, ty: TypeId) -> u32 {
        match self.types.get(ty) {
            Type::Optional(inner) if self.types.is_tagged_optional(ty) => self.align_of(inner),
            Type::Bool => 1,
            Type::Int | Type::Float => 8,
            Type::Str
            | Type::Bytes
            | Type::List(_)
            | Type::Struct(_)
            | Type::Optional(_)
            | Type::Dict(..)
            | Type::Set(_)
            | Type::Opaque(_)
            | Type::CPtr => PTR_SIZE,
            Type::Tuple(id) => self
                .types
                .tuple_members(id)
                .iter()
                .map(|m| self.align_of(*m))
                .max()
                .unwrap_or(1),
            Type::Result(ok, err) => result_members(ok, err)
                .iter()
                .map(|m| self.align_of(*m))
                .max()
                .unwrap_or(1),
            Type::Unit | Type::Error => 1,
        }
    }

    /// The size of a struct holding `members` back to back.
    pub fn struct_size(&self, members: &[TypeId]) -> u32 {
        let mut size: u32 = 0;
        let mut align: u32 = 1;
        for member in members {
            let member_align = self.align_of(*member);
            align = align.max(member_align);
            size = size.div_ceil(member_align) * member_align;
            size += self.size_of(*member);
        }
        size.div_ceil(align) * align
    }

    /// The byte offset of every member of a struct holding `members`.
    pub fn field_offsets(&self, members: &[TypeId]) -> Vec<u32> {
        let mut offsets = Vec::with_capacity(members.len());
        let mut size: u32 = 0;
        for member in members {
            let member_align = self.align_of(*member);
            size = size.div_ceil(member_align) * member_align;
            offsets.push(size);
            size += self.size_of(*member);
        }
        offsets
    }

    /// The byte offset of the payload of a tagged `T | None`, whose tag is the
    /// byte at offset 0.
    pub fn optional_payload_offset(&self, inner: TypeId) -> u32 {
        self.field_offsets(&[TypeId::BOOL, inner])[1]
    }

    /// The member types of a tuple type.
    pub fn tuple_members(&self, ty: TypeId) -> Vec<TypeId> {
        match self.types.get(ty) {
            Type::Tuple(id) => self.types.tuple_members(id).to_vec(),
            _ => Vec::new(),
        }
    }

    /// The members a tuple or a `Result` is stored as, in memory order.
    pub fn aggregate_members(&self, ty: TypeId) -> Vec<TypeId> {
        match self.types.get(ty) {
            Type::Result(ok, err) => result_members(ok, err),
            _ => self.tuple_members(ty),
        }
    }

    /// The field types of a class, in declaration order.
    pub fn class_fields(&self, class: StructId) -> Vec<TypeId> {
        self.types
            .class(class)
            .fields
            .iter()
            .map(|f| f.ty)
            .collect()
    }

    /// The byte offset of every field of a class instance.
    pub fn class_offsets(&self, class: StructId) -> Vec<u32> {
        let fields = self.class_fields(class);
        self.field_offsets(&fields)
    }

    /// The size of a class instance, never zero: `ty_alloc(0)` would hand two
    /// distinct objects the same address, and `a is b` must stay false for
    /// two separately constructed instances.
    pub fn class_size(&self, class: StructId) -> u32 {
        let fields = self.class_fields(class);
        self.struct_size(&fields).max(1)
    }
}

/// The members of a `Result<ok, err>` in memory: the tag, laid out like a
/// `bool`, then each payload that is not unit (RFC-0004 §4.7 #1).
pub fn result_members(ok: TypeId, err: TypeId) -> Vec<TypeId> {
    let mut members = vec![TypeId::BOOL];
    members.extend([ok, err].into_iter().filter(|p| *p != TypeId::UNIT));
    members
}

#[cfg(test)]
mod tests;
