//! Lowering of the M3 containers: `dict<K, V>`, `set<T>`, `sorted(...)` and
//! `str` slicing (DESIGN §4.1, §4.6).
//!
//! The wasm twin of `crates/codegen/src/emit/dict.rs`, making the same runtime
//! calls in the same order. A dict or a set is the `i32` address of the
//! runtime's table header; `len` is read inline and everything else is a
//! `ty_dict_*` call that returns the address of a value slot.
//!
//! The key word is an `i64`: an `int` as is, a `bool` or reference address
//! (`str`, `struct`, Tier 3 `union`) zero-extended, and a tuple, `KEY_I32`, or
//! `KEY_VALUE` key as the address of [`Rt::KeyBuf`] after its bytes have been
//! stored there immediately before the single runtime call that reads it.
//!
//! Probed keys (`struct`, Tier 3 `KEY_CLASS`, and Tier 2 / hand-written Tier 1
//! `KEY_VALUE`, DESIGN §3.11, RFC-0008 §4.6 #3) call `__hash__` and the
//! synthesized probe function in wasm locals without touching [`Rt::KeyBuf`];
//! `KEY_VALUE` writes [`Rt::KeyBuf`] only on an insert miss immediately before
//! `ty_dict_probe_insert`. Derived Tier 1 (`KEY_I32`) hashes and compares in
//! the runtime with zero callbacks and reports missing keys inline via
//! `ty_dict_key_missing`.

use typhoon_sema::hir;
use typhoon_sema::types::{EnumLayout, Nominal, TargetLayout, Type, TypeId};
use wasm_encoder::{BlockType, Instruction, MemArg, ValType};

use super::Emitter;
use crate::rt::Rt;

impl<'p> Emitter<'p> {
    // -- keys and slots --------------------------------------------------------

    /// The runtime descriptor of the key type `ty`.
    fn desc_of(&self, ty: TypeId) -> i64 {
        self.types
            .table_key_desc(ty, TargetLayout::WASM32)
            .expect("sema only lets hashable types through") as i64
    }

    /// The nominal type of a key whose table operations go through its
    /// `__hash__` and probe function (structs, Tier 3 `KEY_CLASS`, Tier 2 and
    /// hand-written Tier 1 `KEY_VALUE`). Derived Tier 1 (`KEY_I32`) hashes and
    /// compares in the runtime without callbacks.
    fn probe_key(&self, ty: TypeId) -> Option<Nominal> {
        match self.types.get(ty) {
            Type::Struct(class) => Some(Nominal::Struct(class)),
            Type::Enum(id) if !self.types.enum_info(id).is_derived_unit() => {
                Some(Nominal::Enum(id))
            }
            _ => None,
        }
    }

    /// Pushes the `i64` key word of the spilled key `value` of type `ty`.
    fn push_key_word(&mut self, ty: TypeId, value: &[u32]) {
        match self.types.get(ty) {
            Type::Int => self.ins(Instruction::LocalGet(value[0])),
            Type::Bool | Type::Str | Type::Struct(_) => {
                self.ins(Instruction::LocalGet(value[0]));
                self.ins(Instruction::I64ExtendI32U);
            }
            Type::Enum(id) if self.types.enum_info(id).layout == EnumLayout::Heap => {
                self.ins(Instruction::LocalGet(value[0]));
                self.ins(Instruction::I64ExtendI32U);
            }
            // A one-member tuple has its member's layout and key descriptor,
            // so the runtime treats it as that scalar: pass the member itself.
            Type::Tuple(id) if self.types.tuple_members(id).len() == 1 => {
                let member = self.types.tuple_members(id)[0];
                self.push_key_word(member, value);
            }
            _ => {
                self.call_rt(Rt::KeyBuf);
                let buf = self.scratch(ValType::I32);
                self.ins(Instruction::LocalSet(buf));
                self.store_value(buf, ty, 0, value);
                self.ins(Instruction::LocalGet(buf));
                self.ins(Instruction::I64ExtendI32U);
            }
        }
    }

    /// `rt(table, key word)`, leaving the returned slot address in a fresh
    /// local.
    fn table_call(&mut self, rt: Rt, table: u32, key_ty: TypeId, key: &[u32]) -> u32 {
        if let Some(nominal) = self.probe_key(key_ty) {
            return self.class_table_call(rt, nominal, table, key_ty, key);
        }
        if let Type::Enum(id) = self.types.get(key_ty) {
            let raw_rt = match rt {
                Rt::DictGet => Rt::DictFind,
                Rt::DictPop => Rt::DictRemove,
                other => other,
            };
            self.ins(Instruction::LocalGet(table));
            self.push_key_word(key_ty, key);
            self.call_rt(raw_rt);
            let slot = self.scratch(ValType::I32);
            self.ins(Instruction::LocalSet(slot));
            if matches!(rt, Rt::DictGet | Rt::DictPop) {
                self.missing_class_key(slot, Nominal::Enum(id), key);
            }
            return slot;
        }
        self.ins(Instruction::LocalGet(table));
        self.push_key_word(key_ty, key);
        self.call_rt(rt);
        let slot = self.scratch(ValType::I32);
        self.ins(Instruction::LocalSet(slot));
        slot
    }

    /// [`Emitter::table_call`] for a probed key: `__hash__`, the probe
    /// function, then the `ty_dict_probe_*` call standing for `rt`, with the
    /// `key not found` panic inline.
    ///
    /// For `KEY_VALUE` keys, `ty_key_buf()` is never touched during `__hash__`
    /// or probing (RFC-0008 §4.6 #3): it is written only in the insert-miss
    /// branch immediately before `ty_dict_probe_insert`.
    fn class_table_call(
        &mut self,
        rt: Rt,
        nominal: Nominal,
        table: u32,
        key_ty: TypeId,
        key: &[u32],
    ) -> u32 {
        let (h, pos) = self.class_probe(nominal, table, key);
        if rt == Rt::DictInsert && !self.types.is_reference(key_ty) {
            return self.value_probe_insert(table, key_ty, key, h, pos);
        }
        self.ins(Instruction::LocalGet(table));
        let probe = match rt {
            Rt::DictInsert => {
                self.push_key_word(key_ty, key);
                Rt::DictProbeInsert
            }
            Rt::DictRemove | Rt::DictPop => Rt::DictProbeRemove,
            _ => Rt::DictProbeSlot,
        };
        self.ins(Instruction::LocalGet(h));
        self.ins(Instruction::LocalGet(pos));
        self.call_rt(probe);
        let slot = self.scratch(ValType::I32);
        self.ins(Instruction::LocalSet(slot));
        if matches!(rt, Rt::DictGet | Rt::DictPop) {
            self.missing_class_key(slot, nominal, key);
        }
        slot
    }

    /// Reentrancy-safe `KEY_VALUE` insertion after `__hash__` and probing have
    /// finished: reuses an existing slot if found, and otherwise writes `key`
    /// into `ty_key_buf()` immediately before `ty_dict_probe_insert`.
    fn value_probe_insert(
        &mut self,
        table: u32,
        key_ty: TypeId,
        key: &[u32],
        h: u32,
        pos: u32,
    ) -> u32 {
        let slot = self.scratch(ValType::I32);
        self.ins(Instruction::I32Const(0));
        self.ins(Instruction::LocalSet(slot));
        self.ins(Instruction::LocalGet(pos));
        self.ins(Instruction::I64Const(0));
        self.ins(Instruction::I64GeS);
        self.open_if(BlockType::Empty);
        self.ins(Instruction::LocalGet(table));
        self.ins(Instruction::LocalGet(h));
        self.ins(Instruction::LocalGet(pos));
        self.call_rt(Rt::DictProbeSlot);
        self.ins(Instruction::LocalSet(slot));
        self.end();
        self.ins(Instruction::LocalGet(slot));
        self.ins(Instruction::I32Eqz);
        self.open_if(BlockType::Empty);
        self.ins(Instruction::LocalGet(table));
        self.push_key_word(key_ty, key);
        self.ins(Instruction::LocalGet(h));
        self.ins(Instruction::I64Const(-1));
        self.call_rt(Rt::DictProbeInsert);
        self.ins(Instruction::LocalSet(slot));
        self.end();
        slot
    }

    /// `(hash, position)` locals of a probed key: its `__hash__`, then the
    /// probe function, whose position is -1 when the key is absent.
    fn class_probe(&mut self, nominal: Nominal, table: u32, key: &[u32]) -> (u32, u32) {
        let protocols = &self.program.protocols;
        let (Some(hash_fn), Some(probe_fn)) =
            (protocols.hash_of(nominal), protocols.probe_of(nominal))
        else {
            panic!("sema registers the probe of every probed key type");
        };
        self.push_locals(key);
        self.call_protocol(hash_fn);
        let h = self.scratch(ValType::I64);
        self.ins(Instruction::LocalSet(h));
        self.ins(Instruction::LocalGet(table));
        self.push_locals(key);
        self.ins(Instruction::LocalGet(h));
        self.call_protocol(probe_fn);
        let pos = self.scratch(ValType::I64);
        self.ins(Instruction::LocalSet(pos));
        (h, pos)
    }

    /// Panics with `key not found: <repr>` when `slot` is 0: the key's
    /// `__repr__`, or `<Name object>` for a nominal without one.
    fn missing_class_key(&mut self, slot: u32, nominal: Nominal, key: &[u32]) {
        self.ins(Instruction::LocalGet(slot));
        self.ins(Instruction::I32Eqz);
        self.open_if(BlockType::Empty);
        match self.program.protocols.repr_of(nominal) {
            Some(repr) => {
                self.push_locals(key);
                self.call_protocol(repr);
            }
            None => {
                let name = format!("<{} object>", self.types.nominal_bare_name(nominal));
                self.push_string(&name);
            }
        }
        self.call_rt(Rt::DictKeyMissing);
        self.ins(Instruction::Unreachable);
        self.end();
    }

    // -- construction ----------------------------------------------------------

    /// `ty_dict_new(desc, val_size, val_align, val_atomic)`, into a fresh local.
    fn table_alloc(&mut self, key: TypeId, value: Option<TypeId>) -> u32 {
        let (size, align, atomic) = match value {
            Some(value) => (
                self.layout.size_of(value),
                self.layout.align_of(value),
                self.atomic_flag(value),
            ),
            None => (0, 1, 1),
        };
        self.ins(Instruction::I64Const(self.desc_of(key)));
        self.ins(Instruction::I64Const(i64::from(size)));
        self.ins(Instruction::I64Const(i64::from(align)));
        self.ins(Instruction::I32Const(atomic));
        self.call_rt(Rt::DictNew);
        let table = self.scratch(ValType::I32);
        self.ins(Instruction::LocalSet(table));
        table
    }

    /// A dict literal: one allocation, then every entry inserted in order.
    pub(crate) fn dict_new(
        &mut self,
        func: &'p hir::Function,
        key: TypeId,
        value: TypeId,
        entries: &[(hir::Expr, hir::Expr)],
    ) {
        let table = self.table_alloc(key, Some(value));
        for (k, v) in entries {
            let k_value = self.spill_expr(func, k);
            let v_value = self.spill_expr(func, v);
            let slot = self.table_call(Rt::DictInsert, table, key, &k_value);
            self.store_value(slot, value, 0, &v_value);
        }
        self.ins(Instruction::LocalGet(table));
    }

    /// A set literal or `set()`.
    pub(crate) fn set_new(&mut self, func: &'p hir::Function, elem: TypeId, items: &[hir::Expr]) {
        let table = self.table_alloc(elem, None);
        for item in items {
            let value = self.spill_expr(func, item);
            self.table_call(Rt::DictInsert, table, elem, &value);
        }
        self.ins(Instruction::LocalGet(table));
    }

    // -- access ------------------------------------------------------------------

    /// `d[k]`: panics in the runtime when the key is absent.
    pub(crate) fn dict_get(
        &mut self,
        func: &'p hir::Function,
        dict: &hir::Expr,
        key: &hir::Expr,
        value_ty: TypeId,
    ) {
        let table = self.spill_expr(func, dict)[0];
        let k = self.spill_expr(func, key);
        let slot = self.table_call(Rt::DictGet, table, key.ty, &k);
        self.load_value(slot, value_ty, 0);
    }

    /// Pushes the value in `slot`, or the spilled `default` when the runtime
    /// returned no slot.
    fn slot_or_default(&mut self, slot: u32, value_ty: TypeId, default: &[u32]) {
        let flat = self.flat(value_ty);
        let result: Vec<u32> = flat.iter().map(|vt| self.scratch(*vt)).collect();
        self.ins(Instruction::LocalGet(slot));
        self.ins(Instruction::I32Eqz);
        self.open_if(BlockType::Empty);
        self.push_locals(default);
        for local in result.iter().rev() {
            self.ins(Instruction::LocalSet(*local));
        }
        self.else_();
        self.load_value(slot, value_ty, 0);
        for local in result.iter().rev() {
            self.ins(Instruction::LocalSet(*local));
        }
        self.end();
        self.push_locals(&result);
    }

    /// `d.get(k, default)`; the default is evaluated either way, as in Python.
    pub(crate) fn dict_get_or(
        &mut self,
        func: &'p hir::Function,
        dict: &hir::Expr,
        key: &hir::Expr,
        default: &hir::Expr,
        value_ty: TypeId,
    ) {
        let table = self.spill_expr(func, dict)[0];
        let k = self.spill_expr(func, key);
        let fallback = self.spill_expr(func, default);
        let slot = self.table_call(Rt::DictFind, table, key.ty, &k);
        self.slot_or_default(slot, value_ty, &fallback);
    }

    /// `d.pop(k)` / `d.pop(k, default)`.
    pub(crate) fn dict_pop(
        &mut self,
        func: &'p hir::Function,
        dict: &hir::Expr,
        key: &hir::Expr,
        default: Option<&hir::Expr>,
        value_ty: TypeId,
    ) {
        let table = self.spill_expr(func, dict)[0];
        let k = self.spill_expr(func, key);
        let fallback = default.map(|d| self.spill_expr(func, d));
        match fallback {
            Some(fallback) => {
                let slot = self.table_call(Rt::DictRemove, table, key.ty, &k);
                self.slot_or_default(slot, value_ty, &fallback);
            }
            None => {
                let slot = self.table_call(Rt::DictPop, table, key.ty, &k);
                self.load_value(slot, value_ty, 0);
            }
        }
    }

    /// `d[k] = v`.
    pub(crate) fn emit_dict_set(
        &mut self,
        func: &'p hir::Function,
        dict: &hir::Expr,
        key: &hir::Expr,
        value: &hir::Expr,
    ) {
        let table = self.spill_expr(func, dict)[0];
        let k = self.spill_expr(func, key);
        let v = self.spill_expr(func, value);
        let slot = self.table_call(Rt::DictInsert, table, key.ty, &k);
        self.store_value(slot, value.ty, 0, &v);
    }

    /// `k in d` / `x in s`, and their `not in` forms.
    pub(crate) fn hash_contains(
        &mut self,
        func: &'p hir::Function,
        table: &hir::Expr,
        key: &hir::Expr,
        negated: bool,
    ) {
        let t = self.spill_expr(func, table)[0];
        let k = self.spill_expr(func, key);
        if let Some(nominal) = self.probe_key(key.ty) {
            let (_, pos) = self.class_probe(nominal, t, &k);
            self.ins(Instruction::LocalGet(pos));
            self.ins(Instruction::I64Const(0));
            self.ins(if negated {
                Instruction::I64LtS
            } else {
                Instruction::I64GeS
            });
            return;
        }
        let slot = self.table_call(Rt::DictFind, t, key.ty, &k);
        self.ins(Instruction::LocalGet(slot));
        if negated {
            self.ins(Instruction::I32Eqz);
        } else {
            self.ins(Instruction::I32Const(0));
            self.ins(Instruction::I32Ne);
        }
    }

    /// `s.add(x)`, `s.remove(x)` and `s.discard(x)`.
    pub(crate) fn set_update(
        &mut self,
        func: &'p hir::Function,
        set: &hir::Expr,
        value: &hir::Expr,
        rt: Rt,
    ) {
        let t = self.spill_expr(func, set)[0];
        let v = self.spill_expr(func, value);
        self.table_call(rt, t, value.ty, &v);
    }

    /// Replaces the table on the stack with its length.
    pub(crate) fn hash_len_on_stack(&mut self) {
        self.ins(Instruction::I64Load(MemArg {
            offset: 0,
            align: 3,
            memory_index: 0,
        }));
    }

    // -- builtins ------------------------------------------------------------------

    /// `sorted(xs)`.
    pub(crate) fn sorted(&mut self, func: &'p hir::Function, list: &hir::Expr) {
        let elem = self.types.as_list(list.ty).expect("`sorted` takes a list");
        self.expr(func, list);
        let desc = self
            .types
            .key_desc(elem)
            .expect("sema sorts other element types itself");
        self.ins(Instruction::I64Const(desc as i64));
        self.call_rt(Rt::ListSorted);
    }

    /// `s[a:b]`.
    pub(crate) fn str_slice(
        &mut self,
        func: &'p hir::Function,
        string: &hir::Expr,
        start: &hir::Expr,
        stop: &hir::Expr,
    ) {
        self.expr(func, string);
        self.expr(func, start);
        self.expr(func, stop);
        self.call_rt(Rt::StrSlice);
    }

    // -- printing --------------------------------------------------------------------

    /// `{"a": 1, "b": 2}` (and `{}`): the keys and the values are fetched as
    /// two lists and written pairwise.
    pub(crate) fn print_dict(&mut self, key: TypeId, value: TypeId, dict: u32) {
        self.ins(Instruction::LocalGet(dict));
        self.call_rt(Rt::DictKeys);
        let keys = self.scratch(ValType::I32);
        self.ins(Instruction::LocalSet(keys));
        self.ins(Instruction::LocalGet(dict));
        self.call_rt(Rt::DictValues);
        let values = self.scratch(ValType::I32);
        self.ins(Instruction::LocalSet(values));
        self.print_raw("{");
        self.print_elements(keys, key, Some((values, value)));
        self.print_raw("}");
    }

    /// `{1, 2}`, and `set()` for the empty set.
    pub(crate) fn print_set(&mut self, elem: TypeId, set: u32) {
        self.ins(Instruction::LocalGet(set));
        self.call_rt(Rt::DictKeys);
        let keys = self.scratch(ValType::I32);
        self.ins(Instruction::LocalSet(keys));
        self.list_len(keys);
        self.ins(Instruction::I64Eqz);
        self.open_if(BlockType::Empty);
        self.print_raw("set()");
        self.else_();
        self.print_raw("{");
        self.print_elements(keys, elem, None);
        self.print_raw("}");
        self.end();
    }

    /// Writes the elements of `list` separated by `, ` — or, with `values`,
    /// `key: value` pairs taken from two parallel lists.
    fn print_elements(&mut self, list: u32, elem: TypeId, values: Option<(u32, TypeId)>) {
        let len = self.scratch(ValType::I64);
        self.list_len(list);
        self.ins(Instruction::LocalSet(len));
        let cursor = self.scratch(ValType::I64);
        self.ins(Instruction::I64Const(0));
        self.ins(Instruction::LocalSet(cursor));

        let done = self.open_block(BlockType::Empty);
        let head = self.open_loop(BlockType::Empty);

        self.ins(Instruction::LocalGet(cursor));
        self.ins(Instruction::LocalGet(len));
        self.ins(Instruction::I64LtS);
        self.ins(Instruction::I32Eqz);
        self.br_if(done);

        self.ins(Instruction::LocalGet(cursor));
        self.ins(Instruction::I64Const(0));
        self.ins(Instruction::I64Ne);
        self.open_if(BlockType::Empty);
        self.print_raw(", ");
        self.end();

        let data = self.list_data(list);
        let slot = self.elem_slot(data, elem, cursor);
        self.load_value(slot, elem, 0);
        let key = self.spill(elem);
        let pair = values.map(|(values, value_ty)| {
            let data = self.list_data(values);
            let slot = self.elem_slot(data, value_ty, cursor);
            self.load_value(slot, value_ty, 0);
            (self.spill(value_ty), value_ty)
        });
        self.ins(Instruction::LocalGet(cursor));
        self.ins(Instruction::I64Const(1));
        self.ins(Instruction::I64Add);
        self.ins(Instruction::LocalSet(cursor));
        self.print_value(elem, &key, true);
        if let Some((value, value_ty)) = pair {
            self.print_raw(": ");
            self.print_value(value_ty, &value, true);
        }
        self.br(head);

        self.end();
        self.end();
    }
}
