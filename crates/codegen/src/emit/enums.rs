//! Enum values (RFC-0008 §4.7): the LLVM types of the three layout tiers sema
//! froze, construction, and reads of the tag and of a payload field.
//!
//! ```text
//! Tier 1  i32                      the tag; every variant is a unit
//! Tier 2  %E.<n> = type { i32, slots... }
//!                                  by value: the tag, then the slots of the
//!                                  enum's InlineLayout; a variant's unused
//!                                  slots are zero
//! Tier 3  ptr -> %E.<n>.<v> = type { i32, field storage types... }
//!                                  one allocation per value, sized to its
//!                                  variant; a unit variant is the read-only
//!                                  singleton @E.<n>.<v>
//! ```
//!
//! A Tier 2 field is spread over the slots leaf by leaf, in the order of
//! `TypeTable::leaves`: a tuple member by member, a tagged `T | None` or a
//! `Result` its `i8` tag first, a nested Tier 2 enum its tag and its slots.

use std::fmt::Write;

use typhoon_sema::hir;
use typhoon_sema::types::{EnumId, EnumLayout, SlotClass, Type, TypeId};

use super::{Emitter, Tbaa};

/// How a value is split into the leaves a Tier 2 slot holds.
enum Leaves {
    /// No leaf: a unit value.
    None,
    /// The value is one leaf.
    One,
    /// A first-class aggregate of these members (each in its storage type).
    Members(Vec<TypeId>),
    /// A Tier 2 enum: its `i32` tag, then one leaf per slot.
    Inline(EnumId, Vec<SlotClass>),
}

impl<'p> Emitter<'p> {
    // -- types and layout --------------------------------------------------

    /// The `%E.<n>` and `%E.<n>.<v>` type definitions, and the singleton of
    /// every unit variant of a Tier 3 enum.
    pub(super) fn emit_enum_type_defs(&mut self) {
        let types = self.types;
        for (index, info) in types.enums().iter().enumerate() {
            let id = EnumId(index as u32);
            match &info.layout {
                EnumLayout::Unit => {}
                EnumLayout::Inline(inline) => {
                    let mut members = vec!["i32"];
                    members.extend(inline.slots.iter().map(|s| slot_ty(*s)));
                    let _ = writeln!(
                        self.type_defs,
                        "{} = type {{ {} }}",
                        enum_type_name(id),
                        members.join(", ")
                    );
                }
                EnumLayout::Heap => {
                    for (v, variant) in info.variants.iter().enumerate() {
                        let name = variant_type_name(id, v as u32);
                        let mut members = vec!["i32".to_string()];
                        let fields = variant.shape.field_types();
                        members.extend(fields.iter().map(|f| self.store_ty(*f)));
                        let _ =
                            writeln!(self.type_defs, "{name} = type {{ {} }}", members.join(", "));
                        if fields.is_empty() {
                            let _ = writeln!(
                                self.globals,
                                "{} = private unnamed_addr constant {name} {{ i32 {v} }}, align 8",
                                singleton_name(id, v as u32)
                            );
                        }
                    }
                }
            }
        }
    }

    /// The LLVM type a value of the enum `id` is held in.
    pub(super) fn enum_llvm_ty(&self, id: EnumId) -> String {
        match &self.types.enum_info(id).layout {
            EnumLayout::Unit => "i32".to_string(),
            EnumLayout::Inline(_) => enum_type_name(id),
            EnumLayout::Heap => "ptr".to_string(),
        }
    }

    /// The alignment of a value of the enum `id`.
    pub(super) fn enum_align(&self, id: EnumId) -> u32 {
        match &self.types.enum_info(id).layout {
            EnumLayout::Unit => 4,
            EnumLayout::Inline(inline) => inline
                .slots
                .iter()
                .map(|s| slot_size(*s) as u32)
                .fold(4, u32::max),
            EnumLayout::Heap => 8,
        }
    }

    /// The number of bytes a value of the enum `id` occupies in memory.
    pub(super) fn enum_size(&self, id: EnumId) -> u64 {
        match &self.types.enum_info(id).layout {
            EnumLayout::Unit => 4,
            EnumLayout::Inline(inline) => {
                let mut size = 4u64;
                let mut align = 4u64;
                for slot in &inline.slots {
                    let n = slot_size(*slot);
                    align = align.max(n);
                    size = size.div_ceil(n) * n + n;
                }
                size.div_ceil(align) * align
            }
            EnumLayout::Heap => 8,
        }
    }

    /// The payload field types of variant `variant` of the enum `id`.
    fn variant_fields(&self, id: EnumId, variant: u32) -> Vec<TypeId> {
        self.types
            .enum_info(id)
            .variants
            .get(variant as usize)
            .map(|v| v.shape.field_types())
            .unwrap_or_default()
    }

    // -- values --------------------------------------------------------------

    /// `E.V`, `E.V(args)`: the tag (Tier 1), an aggregate (Tier 2), or a
    /// singleton or a fresh object (Tier 3), the arguments evaluated in
    /// written order.
    pub(super) fn enum_new(
        &mut self,
        func: &'p hir::Function,
        id: EnumId,
        variant: u32,
        args: &[hir::Expr],
        eval_order: &[u32],
    ) -> String {
        let values = self.eval_in_order(func, args, eval_order);
        let fields = self.variant_fields(id, variant);
        let types = self.types;
        match &types.enum_info(id).layout {
            EnumLayout::Unit => variant.to_string(),
            EnumLayout::Inline(inline) => {
                let llvm = enum_type_name(id);
                let mut acc = self.fresh();
                self.emit(&format!(
                    "{acc} = insertvalue {llvm} zeroinitializer, i32 {variant}, 0"
                ));
                let positions = inline.fields.get(variant as usize);
                for (index, (ty, value)) in fields.iter().zip(&values).enumerate() {
                    let value = self.widen(*ty, value);
                    let mut leaves = Vec::new();
                    self.push_leaf_values(*ty, &value, &mut leaves);
                    let slots = positions.and_then(|p| p.get(index)).map_or(&[][..], |s| s);
                    for (leaf, slot) in leaves.iter().zip(slots) {
                        let Some(class) = inline.slots.get(*slot as usize) else {
                            continue;
                        };
                        let out = self.fresh();
                        self.emit(&format!(
                            "{out} = insertvalue {llvm} {acc}, {} {leaf}, {}",
                            slot_ty(*class),
                            slot + 1
                        ));
                        acc = out;
                    }
                }
                acc
            }
            EnumLayout::Heap if fields.is_empty() => singleton_name(id, variant),
            EnumLayout::Heap => {
                let size = self.variant_size(&fields);
                let atomic = fields.iter().all(|f| types.is_pointer_free(*f));
                let obj = self.alloc_object(size, atomic);
                let tbaa = self.tbaa(Tbaa::ClassField);
                self.emit(&format!("store i32 {variant}, ptr {obj}, align 4{tbaa}"));
                for (index, (ty, value)) in fields.iter().zip(&values).enumerate() {
                    let slot = self.variant_slot(&obj, id, variant, index as u32);
                    self.store_slot(&slot, *ty, value, Tbaa::ClassField);
                }
                obj
            }
        }
    }

    /// The tag of the enum value `value`, as an `int`.
    pub(super) fn enum_tag(&mut self, func: &'p hir::Function, value: &hir::Expr) -> String {
        let ty = value.ty;
        let operand = self.expr(func, value);
        let Type::Enum(id) = self.types.get(ty) else {
            return "0".to_string();
        };
        let tag = match &self.types.enum_info(id).layout {
            EnumLayout::Unit => operand,
            EnumLayout::Inline(_) => {
                let out = self.fresh();
                self.emit(&format!(
                    "{out} = extractvalue {} {operand}, 0",
                    enum_type_name(id)
                ));
                out
            }
            EnumLayout::Heap => {
                let tbaa = self.tbaa(Tbaa::ClassField);
                let out = self.fresh();
                self.emit(&format!("{out} = load i32, ptr {operand}, align 4{tbaa}"));
                out
            }
        };
        let out = self.fresh();
        self.emit(&format!("{out} = zext i32 {tag} to i64"));
        out
    }

    /// Field `field` of variant `variant` of the enum value `value`, which
    /// the caller knows holds that variant.
    pub(super) fn enum_field(
        &mut self,
        func: &'p hir::Function,
        value: &hir::Expr,
        id: EnumId,
        variant: u32,
        field: u32,
    ) -> String {
        let operand = self.expr(func, value);
        let fields = self.variant_fields(id, variant);
        let Some(&ty) = fields.get(field as usize) else {
            return String::new();
        };
        let types = self.types;
        match &types.enum_info(id).layout {
            EnumLayout::Unit => String::new(),
            EnumLayout::Inline(inline) => {
                let llvm = enum_type_name(id);
                let slots = inline
                    .fields
                    .get(variant as usize)
                    .and_then(|v| v.get(field as usize))
                    .map_or(&[][..], |s| s);
                let mut leaves = Vec::with_capacity(slots.len());
                for slot in slots {
                    let leaf = self.fresh();
                    self.emit(&format!(
                        "{leaf} = extractvalue {llvm} {operand}, {}",
                        slot + 1
                    ));
                    leaves.push(leaf);
                }
                let stored = self.build_from_leaves(ty, &mut leaves.into_iter());
                if self.types.get(ty) == Type::Bool {
                    let out = self.fresh();
                    self.emit(&format!("{out} = trunc i8 {stored} to i1"));
                    return out;
                }
                stored
            }
            EnumLayout::Heap => {
                let slot = self.variant_slot(&operand, id, variant, field);
                self.load_slot(&slot, ty, Tbaa::ClassField)
            }
        }
    }

    /// The address of field `field` of a Tier 3 object of variant `variant`.
    fn variant_slot(&mut self, obj: &str, id: EnumId, variant: u32, field: u32) -> String {
        let out = self.fresh();
        self.emit(&format!(
            "{out} = getelementptr inbounds {}, ptr {obj}, i32 0, i32 {}",
            variant_type_name(id, variant),
            field + 1
        ));
        out
    }

    /// The size of a Tier 3 object holding `fields` after its `i32` tag.
    fn variant_size(&self, fields: &[TypeId]) -> u64 {
        let mut size = 4u64;
        let mut align = 4u64;
        for field in fields {
            let field_align = u64::from(self.store_align_of(*field));
            align = align.max(field_align);
            size = size.div_ceil(field_align) * field_align + self.size_of(*field);
        }
        size.div_ceil(align) * align
    }

    // -- Tier 2 leaves -------------------------------------------------------

    /// How a value of `ty` splits into leaves (see the module comment).
    fn leaves_of(&self, ty: TypeId) -> Leaves {
        match self.types.get(ty) {
            Type::Error | Type::Unit => Leaves::None,
            Type::Int
            | Type::Float
            | Type::Bool
            | Type::Str
            | Type::Bytes
            | Type::List(_)
            | Type::Struct(_)
            | Type::Dict(..)
            | Type::Set(_)
            | Type::Opaque(_)
            | Type::CPtr => Leaves::One,
            Type::Optional(inner) if self.types.is_tagged_optional(ty) => {
                Leaves::Members(vec![TypeId::BOOL, inner])
            }
            Type::Optional(_) => Leaves::One,
            Type::Tuple(id) => Leaves::Members(self.types.tuple_members(id).to_vec()),
            Type::Result(ok, err) => Leaves::Members(Self::result_members(ok, err)),
            Type::Enum(id) => match &self.types.enum_info(id).layout {
                EnumLayout::Unit | EnumLayout::Heap => Leaves::One,
                EnumLayout::Inline(inline) => Leaves::Inline(id, inline.slots.clone()),
            },
        }
    }

    /// Appends the leaves of `value`, a `ty` in its storage type, to `out`.
    fn push_leaf_values(&mut self, ty: TypeId, value: &str, out: &mut Vec<String>) {
        let (llvm, members) = match self.leaves_of(ty) {
            Leaves::None => return,
            Leaves::One => {
                out.push(value.to_string());
                return;
            }
            Leaves::Members(members) => (self.llvm_ty(ty), members),
            Leaves::Inline(id, slots) => {
                for index in 0..=slots.len() {
                    let leaf = self.fresh();
                    self.emit(&format!(
                        "{leaf} = extractvalue {} {value}, {index}",
                        enum_type_name(id)
                    ));
                    out.push(leaf);
                }
                return;
            }
        };
        for (index, member) in members.into_iter().enumerate() {
            let part = self.fresh();
            self.emit(&format!("{part} = extractvalue {llvm} {value}, {index}"));
            self.push_leaf_values(member, &part, out);
        }
    }

    /// Rebuilds a `ty`, in its storage type, from its leaves.
    fn build_from_leaves(
        &mut self,
        ty: TypeId,
        leaves: &mut impl Iterator<Item = String>,
    ) -> String {
        let (llvm, members): (String, Vec<String>) = match self.leaves_of(ty) {
            Leaves::None => return String::new(),
            Leaves::One => return leaves.next().unwrap_or_else(|| "poison".to_string()),
            Leaves::Members(members) => {
                let llvm = self.llvm_ty(ty);
                let mut parts = Vec::with_capacity(members.len());
                for member in members {
                    let part = self.build_from_leaves(member, leaves);
                    parts.push(format!("{} {part}", self.store_ty(member)));
                }
                (llvm, parts)
            }
            Leaves::Inline(id, slots) => {
                let mut parts = vec![format!(
                    "i32 {}",
                    leaves.next().unwrap_or_else(|| "poison".to_string())
                )];
                for slot in slots {
                    let leaf = leaves.next().unwrap_or_else(|| "poison".to_string());
                    parts.push(format!("{} {leaf}", slot_ty(slot)));
                }
                (enum_type_name(id), parts)
            }
        };
        let mut acc = "poison".to_string();
        for (index, part) in members.into_iter().enumerate() {
            let out = self.fresh();
            self.emit(&format!(
                "{out} = insertvalue {llvm} {acc}, {part}, {index}"
            ));
            acc = out;
        }
        acc
    }
}

/// `%E.<n>`, the type of a Tier 2 enum's values.
fn enum_type_name(id: EnumId) -> String {
    format!("%E.{}", id.index())
}

/// `%E.<n>.<v>`, the type of a Tier 3 object of variant `v`.
fn variant_type_name(id: EnumId, variant: u32) -> String {
    format!("%E.{}.{variant}", id.index())
}

/// `@E.<n>.<v>`, the singleton of the Tier 3 unit variant `v`.
fn singleton_name(id: EnumId, variant: u32) -> String {
    format!("@E.{}.{variant}", id.index())
}

/// The LLVM type of a Tier 2 slot.
fn slot_ty(class: SlotClass) -> &'static str {
    match class {
        SlotClass::I8 => "i8",
        SlotClass::I32 => "i32",
        SlotClass::Ptr => "ptr",
        SlotClass::I64 => "i64",
        SlotClass::F64 => "double",
    }
}

/// The size, and alignment, of a Tier 2 slot.
fn slot_size(class: SlotClass) -> u64 {
    match class {
        SlotClass::I8 => 1,
        SlotClass::I32 => 4,
        SlotClass::Ptr | SlotClass::I64 | SlotClass::F64 => 8,
    }
}
