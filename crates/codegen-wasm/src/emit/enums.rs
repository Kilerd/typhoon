//! Enum values (RFC-0008 §4.7) on wasm: construction, reads of the tag and
//! of a payload field, and their memory form.
//!
//! ```text
//! Tier 1  i32                      the tag; every variant is a unit
//! Tier 2  i32 tag, then one value per slot of the enum's InlineLayout
//!                                  scalarised like a tuple; a variant's
//!                                  unused slots are zero. In memory the tag
//!                                  at offset 0, then the slots
//!                                  (crate::layout::inline_offsets)
//! Tier 3  i32 address of { i32 tag, fields... }
//!                                  one allocation per value, sized to its
//!                                  variant; a unit variant is a singleton
//!                                  that `_start` materialises like a
//!                                  literal
//! ```
//!
//! A Tier 2 field is spread over the slots leaf by leaf: its scalarised
//! values, in order, are exactly the leaves sema assigned slots to
//! (`TypeTable::leaves`).

use typhoon_sema::hir;
use typhoon_sema::types::{EnumId, EnumLayout, SlotClass, Type, TypeId};
use wasm_encoder::{Instruction, ValType};

use super::Emitter;
use super::data::mem;
use crate::layout::inline_offsets;

impl<'p> Emitter<'p> {
    /// The payload field types of variant `variant` of the enum `id`.
    fn variant_fields(&self, id: EnumId, variant: u32) -> Vec<TypeId> {
        self.types
            .enum_info(id)
            .variants
            .get(variant as usize)
            .map(|v| v.shape.field_types())
            .unwrap_or_default()
    }

    /// The wasm values of a value of the enum `id`.
    pub(crate) fn flatten_enum(&self, id: EnumId, out: &mut Vec<ValType>) {
        out.push(ValType::I32);
        if let EnumLayout::Inline(inline) = &self.types.enum_info(id).layout {
            out.extend(inline.slots.iter().map(|s| slot_val_type(*s)));
        }
    }

    /// `E.V`, `E.V(args)`: the tag (Tier 1), the tag and the slots (Tier 2),
    /// or a singleton or a fresh object (Tier 3), the arguments evaluated in
    /// written order.
    pub(crate) fn enum_new(
        &mut self,
        func: &'p hir::Function,
        id: EnumId,
        variant: u32,
        args: &[hir::Expr],
        eval_order: &[u32],
    ) {
        let values = self.eval_in_order(func, args, eval_order);
        let fields = self.variant_fields(id, variant);
        let types = self.types;
        match &types.enum_info(id).layout {
            EnumLayout::Unit => self.ins(Instruction::I32Const(variant as i32)),
            EnumLayout::Inline(inline) => {
                // The local holding each slot's leaf, if this variant uses it.
                let mut filled: Vec<Option<u32>> = vec![None; inline.slots.len()];
                let positions = inline.fields.get(variant as usize);
                for (index, spilled) in values.iter().enumerate() {
                    let slots = positions.and_then(|p| p.get(index)).map_or(&[][..], |s| s);
                    for (local, slot) in spilled.iter().zip(slots) {
                        if let Some(fill) = filled.get_mut(*slot as usize) {
                            *fill = Some(*local);
                        }
                    }
                }
                self.ins(Instruction::I32Const(variant as i32));
                for (class, fill) in inline.slots.iter().zip(filled) {
                    self.ins(match fill {
                        Some(local) => Instruction::LocalGet(local),
                        None => zero(*class),
                    });
                }
            }
            EnumLayout::Heap if fields.is_empty() => {
                let (global, _) = self.raw_bytes_slice(&(variant as i32).to_le_bytes());
                self.ins(Instruction::GlobalGet(global));
            }
            EnumLayout::Heap => {
                let (offsets, size) = self.layout.variant_offsets(&fields);
                let atomic = fields.iter().all(|f| types.is_pointer_free(*f));
                let obj = self.alloc_object(size, atomic);
                self.ins(Instruction::LocalGet(obj));
                self.ins(Instruction::I32Const(variant as i32));
                self.ins(Instruction::I32Store(mem(0, 4)));
                for ((ty, offset), value) in fields.iter().zip(offsets).zip(&values) {
                    self.store_value(obj, *ty, offset, value);
                }
                self.ins(Instruction::LocalGet(obj));
            }
        }
    }

    /// Pushes the tag of the enum value `value`, as an `int`.
    pub(crate) fn enum_tag(&mut self, func: &'p hir::Function, value: &hir::Expr) {
        let ty = value.ty;
        let Type::Enum(id) = self.types.get(ty) else {
            self.expr(func, value);
            self.drop_value(ty);
            self.ins(Instruction::I64Const(0));
            return;
        };
        match &self.types.enum_info(id).layout {
            EnumLayout::Unit => self.expr(func, value),
            EnumLayout::Inline(_) => {
                let spilled = self.spill_expr(func, value);
                if let Some(&tag) = spilled.first() {
                    self.ins(Instruction::LocalGet(tag));
                }
            }
            EnumLayout::Heap => {
                self.expr(func, value);
                self.ins(Instruction::I32Load(mem(0, 4)));
            }
        }
        self.ins(Instruction::I64ExtendI32U);
    }

    /// Pushes field `field` of variant `variant` of the enum value `value`,
    /// which the caller knows holds that variant.
    pub(crate) fn enum_field(
        &mut self,
        func: &'p hir::Function,
        value: &hir::Expr,
        id: EnumId,
        variant: u32,
        field: u32,
    ) {
        let fields = self.variant_fields(id, variant);
        let spilled = self.spill_expr(func, value);
        let Some(&ty) = fields.get(field as usize) else {
            return;
        };
        let types = self.types;
        match &types.enum_info(id).layout {
            EnumLayout::Unit => {}
            EnumLayout::Inline(inline) => {
                let slots = inline
                    .fields
                    .get(variant as usize)
                    .and_then(|v| v.get(field as usize))
                    .map_or(&[][..], |s| s);
                for slot in slots {
                    if let Some(local) = spilled.get(*slot as usize + 1) {
                        self.ins(Instruction::LocalGet(*local));
                    }
                }
            }
            EnumLayout::Heap => {
                let (offsets, _) = self.layout.variant_offsets(&fields);
                if let (Some(&obj), Some(&offset)) = (spilled.first(), offsets.get(field as usize))
                {
                    self.load_value(obj, ty, offset);
                }
            }
        }
    }

    /// Pushes the value of the enum `id` stored at `address + offset`.
    pub(crate) fn load_enum(&mut self, address: u32, id: EnumId, offset: u32) {
        // The tag (Tiers 1 and 2) or the address (Tier 3).
        self.ins(Instruction::LocalGet(address));
        self.ins(Instruction::I32Load(mem(offset, 4)));
        let types = self.types;
        let EnumLayout::Inline(inline) = &types.enum_info(id).layout else {
            return;
        };
        let (offsets, _) = inline_offsets(inline);
        for (class, slot_offset) in inline.slots.iter().zip(offsets) {
            let at = offset + slot_offset;
            self.ins(Instruction::LocalGet(address));
            self.ins(match class {
                SlotClass::I8 => Instruction::I32Load8U(mem(at, 1)),
                SlotClass::I32 | SlotClass::Ptr => Instruction::I32Load(mem(at, 4)),
                SlotClass::I64 => Instruction::I64Load(mem(at, 8)),
                SlotClass::F64 => Instruction::F64Load(mem(at, 8)),
            });
        }
    }

    /// Stores the spilled `value` of the enum `id` at `address + offset`.
    pub(crate) fn store_enum(&mut self, address: u32, id: EnumId, offset: u32, value: &[u32]) {
        let Some((&head, slots)) = value.split_first() else {
            return;
        };
        self.ins(Instruction::LocalGet(address));
        self.ins(Instruction::LocalGet(head));
        self.ins(Instruction::I32Store(mem(offset, 4)));
        let types = self.types;
        let EnumLayout::Inline(inline) = &types.enum_info(id).layout else {
            return;
        };
        let (offsets, _) = inline_offsets(inline);
        for ((class, slot_offset), local) in inline.slots.iter().zip(offsets).zip(slots) {
            let at = offset + slot_offset;
            self.ins(Instruction::LocalGet(address));
            self.ins(Instruction::LocalGet(*local));
            self.ins(match class {
                SlotClass::I8 => Instruction::I32Store8(mem(at, 1)),
                SlotClass::I32 | SlotClass::Ptr => Instruction::I32Store(mem(at, 4)),
                SlotClass::I64 => Instruction::I64Store(mem(at, 8)),
                SlotClass::F64 => Instruction::F64Store(mem(at, 8)),
            });
        }
    }
}

/// The wasm value of a Tier 2 slot.
fn slot_val_type(class: SlotClass) -> ValType {
    match class {
        SlotClass::I8 | SlotClass::I32 | SlotClass::Ptr => ValType::I32,
        SlotClass::I64 => ValType::I64,
        SlotClass::F64 => ValType::F64,
    }
}

/// The zero of a Tier 2 slot a variant does not use.
fn zero(class: SlotClass) -> Instruction<'static> {
    match class {
        SlotClass::I8 | SlotClass::I32 | SlotClass::Ptr => Instruction::I32Const(0),
        SlotClass::I64 => Instruction::I64Const(0),
        SlotClass::F64 => Instruction::F64Const(0.0.into()),
    }
}
