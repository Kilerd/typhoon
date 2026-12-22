//! Lowering of the M3 containers: `dict<K, V>`, `set<T>`, `sorted(...)` and
//! `str` slicing (DESIGN §4.1, §4.6).
//!
//! A dict or a set is a pointer to the runtime's `TyDict` header
//! (`crates/runtime/src/dict.rs`). Only `len` — the first field — is read
//! inline; every other operation is one runtime call that hashes the key and
//! hands back a pointer to the value slot, which is then loaded or stored
//! here with the value's ordinary memory layout. A set is the same table with
//! zero-byte values.
//!
//! A key crosses the C ABI as one `i64` **key word**: an `int` is itself, a
//! `bool` is zero-extended, a `str` / `struct` / Tier 3 `union` is its
//! address, and a tuple, `KEY_I32`, or `KEY_VALUE` key is the address of an
//! entry-block stack slot holding it. The key type is described to the runtime
//! by [`typhoon_sema::types::TypeTable::table_key_desc`].
//!
//! Probed keys (`struct`, Tier 3 `KEY_CLASS`, and Tier 2 / hand-written Tier 1
//! `KEY_VALUE`, DESIGN §3.11, RFC-0008 §4.6 #3) call `__hash__`, then the
//! synthesized probe function ([`hir::Protocols::key_probe`]), then one
//! `ty_dict_probe_*` call; derived Tier 1 (`KEY_I32`) hashes and compares in
//! the runtime with zero callbacks and reports missing keys inline via
//! `ty_dict_key_missing`.

use std::fmt::Write;

use typhoon_sema::hir;
use typhoon_sema::types::{EnumLayout, Nominal, TargetLayout, Type, TypeId};

use super::dict_slice::TableOp;
use super::{Emitter, Tbaa};

impl<'p> Emitter<'p> {
    // -- keys and slots --------------------------------------------------------

    /// The runtime descriptor of the key type `ty`.
    fn desc_of(&self, ty: TypeId) -> u64 {
        self.types
            .table_key_desc(ty, TargetLayout::PTR64)
            .expect("sema only lets hashable types through")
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

    /// Turns a key value into the `i64` key word the runtime takes.
    fn key_word(&mut self, ty: TypeId, value: &str) -> String {
        match self.types.get(ty) {
            Type::Int => value.to_string(),
            Type::Bool => {
                let out = self.fresh();
                self.emit(&format!("{out} = zext i1 {value} to i64"));
                out
            }
            Type::Str | Type::Struct(_) => {
                let out = self.fresh();
                self.emit(&format!("{out} = ptrtoint ptr {value} to i64"));
                out
            }
            Type::Enum(id) if self.types.enum_info(id).layout == EnumLayout::Heap => {
                let out = self.fresh();
                self.emit(&format!("{out} = ptrtoint ptr {value} to i64"));
                out
            }
            // A one-member tuple has its member's layout and key descriptor,
            // so the runtime treats it as that scalar: pass the member itself.
            Type::Tuple(id) if self.types.tuple_members(id).len() == 1 => {
                let member = self.types.tuple_members(id)[0];
                let llvm = self.llvm_ty(ty);
                let out = self.fresh();
                self.emit(&format!("{out} = extractvalue {llvm} {value}, 0"));
                if matches!(self.types.get(member), Type::Bool) {
                    // Inside an aggregate a bool is its `i8` memory form.
                    let word = self.fresh();
                    self.emit(&format!("{word} = zext i8 {out} to i64"));
                    return word;
                }
                self.key_word(member, &out)
            }
            _ => {
                // A tuple key is passed by address: a stack slot laid out like
                // the tuple in memory, which is what the runtime reads.
                let llvm = self.llvm_ty(ty);
                let slot = self.scratch(&llvm, self.align_of(ty));
                self.emit(&format!(
                    "store {llvm} {value}, ptr {slot}, align {}",
                    self.align_of(ty)
                ));
                let out = self.fresh();
                self.emit(&format!("{out} = ptrtoint ptr {slot} to i64"));
                out
            }
        }
    }

    /// `call ptr @<op>(ptr table, i64 word)`, declaring it.
    fn table_call(&mut self, op: TableOp, table: &str, word: &str) -> String {
        self.decls.insert(op.decl());
        let sym = op.symbol();
        let out = self.fresh();
        self.emit(&format!("{out} = call ptr @{sym}(ptr {table}, i64 {word})"));
        out
    }

    /// The value slot of `key` for the table operation `op` (one of the
    /// `ty_dict_*` lookups of [`Emitter::table_call`]): a plain runtime call
    /// on the key word, or for a class key the `__hash__` / probe / slot
    /// sequence, with the `key not found` panic emitted inline.
    pub(super) fn key_slot(
        &mut self,
        op: TableOp,
        table: &str,
        key_ty: TypeId,
        key: &str,
    ) -> String {
        if let Some(nominal) = self.probe_key(key_ty) {
            let (h, pos) = self.class_probe(nominal, table, key_ty, key);
            let slot = self.fresh();
            match op {
                TableOp::Insert => {
                    let word = self.key_word(key_ty, key);
                    self.decls
                        .insert("declare ptr @ty_dict_probe_insert(ptr, i64, i64, i64) nounwind");
                    self.emit(&format!(
                        "{slot} = call ptr @ty_dict_probe_insert(ptr {table}, i64 {word}, i64 {h}, i64 {pos})"
                    ));
                }
                TableOp::Remove | TableOp::Pop => {
                    self.decls
                        .insert("declare ptr @ty_dict_probe_remove(ptr, i64, i64) nounwind");
                    self.emit(&format!(
                        "{slot} = call ptr @ty_dict_probe_remove(ptr {table}, i64 {h}, i64 {pos})"
                    ));
                }
                TableOp::Find | TableOp::Get => {
                    self.decls
                        .insert("declare ptr @ty_dict_probe_slot(ptr, i64, i64) nounwind");
                    self.emit(&format!(
                        "{slot} = call ptr @ty_dict_probe_slot(ptr {table}, i64 {h}, i64 {pos})"
                    ));
                }
            }
            if matches!(op, TableOp::Get | TableOp::Pop) {
                self.missing_class_key(&slot, nominal, key_ty, key);
            }
            return slot;
        }
        let word = self.key_word(key_ty, key);
        if let Type::Enum(id) = self.types.get(key_ty) {
            let raw_op = match op {
                TableOp::Get => TableOp::Find,
                TableOp::Pop => TableOp::Remove,
                other => other,
            };
            let slot = self.table_call(raw_op, table, &word);
            if matches!(op, TableOp::Get | TableOp::Pop) {
                self.missing_class_key(&slot, Nominal::Enum(id), key_ty, key);
            }
            return slot;
        }
        self.table_call(op, table, &word)
    }

    /// `(hash, position)` of a probed key: its `__hash__`, then the probe
    /// function, whose position is -1 when the key is absent.
    fn class_probe(
        &mut self,
        nominal: Nominal,
        table: &str,
        key_ty: TypeId,
        key: &str,
    ) -> (String, String) {
        let protocols = &self.program.protocols;
        let (Some(hash_fn), Some(probe_fn)) =
            (protocols.hash_of(nominal), protocols.probe_of(nominal))
        else {
            panic!("sema registers the probe of every probed key type");
        };
        let probe = self.program.function(probe_fn);
        let table_ty = probe.locals[probe.params[0].index()].ty;
        let h = self.call_protocol(hash_fn, &[(key_ty, key)]);
        let pos = self.call_protocol(
            probe_fn,
            &[(table_ty, table), (key_ty, key), (TypeId::INT, &h)],
        );
        (h, pos)
    }

    /// Panics with `key not found: <repr>` when `slot` is null: the key's
    /// `__repr__`, or `<Name object>` for a nominal without one.
    fn missing_class_key(&mut self, slot: &str, nominal: Nominal, key_ty: TypeId, key: &str) {
        let missing = self.binop("icmp eq", "ptr", slot, "null");
        let fail = self.fresh_label("key.missing");
        let found = self.fresh_label("key.found");
        self.cond_br(&missing, &fail, &found);
        self.start_block(&fail);
        let text = match self.program.protocols.repr_of(nominal) {
            Some(repr) => self.call_protocol(repr, &[(key_ty, key)]),
            None => {
                let name = format!("<{} object>", self.types.nominal_bare_name(nominal));
                self.string_literal(&name)
            }
        };
        self.decls
            .insert("declare void @ty_dict_key_missing(ptr) noreturn nounwind");
        self.emit(&format!("call void @ty_dict_key_missing(ptr {text})"));
        self.emit("unreachable");
        self.terminated = true;
        self.start_block(&found);
    }

    /// `ty_dict_probe(table, hash, after)`: one step of a class-key lookup,
    /// inside a probe function.
    pub(super) fn table_probe(
        &mut self,
        func: &'p hir::Function,
        table: &hir::Expr,
        hash: &hir::Expr,
        after: &hir::Expr,
    ) -> String {
        let t = self.expr(func, table);
        let h = self.expr(func, hash);
        let a = self.expr(func, after);
        self.decls
            .insert("declare i64 @ty_dict_probe(ptr, i64, i64) nounwind");
        let out = self.fresh();
        self.emit(&format!(
            "{out} = call i64 @ty_dict_probe(ptr {t}, i64 {h}, i64 {a})"
        ));
        out
    }

    /// `ty_dict_probe_key(table, pos)` for reference keys, or
    /// `ty_dict_probe_key_ptr(table, pos)` + load for `KEY_VALUE` value keys.
    pub(super) fn table_key(
        &mut self,
        func: &'p hir::Function,
        table: &hir::Expr,
        pos: &hir::Expr,
        key_ty: TypeId,
    ) -> String {
        let t = self.expr(func, table);
        let p = self.expr(func, pos);
        if self.types.is_reference(key_ty) {
            self.decls
                .insert("declare ptr @ty_dict_probe_key(ptr, i64) nounwind");
            let out = self.fresh();
            self.emit(&format!(
                "{out} = call ptr @ty_dict_probe_key(ptr {t}, i64 {p})"
            ));
            return out;
        }
        self.decls
            .insert("declare ptr @ty_dict_probe_key_ptr(ptr, i64) nounwind");
        let ptr = self.fresh();
        self.emit(&format!(
            "{ptr} = call ptr @ty_dict_probe_key_ptr(ptr {t}, i64 {p})"
        ));
        self.load_value_slot(&ptr, key_ty)
    }

    /// Loads a value of type `ty` from a dict value slot. The access is left
    /// untagged: the slot lives in the runtime's entry array, which no other
    /// TBAA class describes.
    fn load_value_slot(&mut self, slot: &str, ty: TypeId) -> String {
        let store_ty = self.store_ty(ty);
        let align = self.store_align_of(ty);
        let raw = self.fresh();
        self.emit(&format!(
            "{raw} = load {store_ty}, ptr {slot}, align {align}"
        ));
        if self.types.get(ty) == Type::Bool {
            let out = self.fresh();
            self.emit(&format!("{out} = trunc i8 {raw} to i1"));
            return out;
        }
        raw
    }

    /// Stores a value of type `ty` into a dict value slot.
    fn store_value_slot(&mut self, slot: &str, ty: TypeId, value: &str) {
        let store_ty = self.store_ty(ty);
        let align = self.store_align_of(ty);
        let value = self.widen(ty, value);
        self.emit(&format!(
            "store {store_ty} {value}, ptr {slot}, align {align}"
        ));
    }

    // -- construction ----------------------------------------------------------

    /// `ty_dict_new(desc, val_size, val_align, val_atomic)`.
    fn table_alloc(&mut self, key: TypeId, value: Option<TypeId>) -> String {
        self.decls
            .insert("declare noalias ptr @ty_dict_new(i64, i64, i64, i8) nounwind");
        let desc = self.desc_of(key);
        let (size, align, atomic) = match value {
            Some(value) => (
                self.size_of(value),
                self.store_align_of(value),
                self.atomic_flag(value),
            ),
            None => (0, 1, 1),
        };
        let out = self.fresh();
        self.emit(&format!(
            "{out} = call ptr @ty_dict_new(i64 {desc}, i64 {size}, i64 {align}, i8 {atomic})"
        ));
        out
    }

    /// A dict literal: one allocation, then every entry inserted in order.
    pub(super) fn dict_new(
        &mut self,
        func: &'p hir::Function,
        key: TypeId,
        value: TypeId,
        entries: &[(hir::Expr, hir::Expr)],
    ) -> String {
        let table = self.table_alloc(key, Some(value));
        for (k, v) in entries {
            let k_value = self.expr(func, k);
            let v_value = self.expr(func, v);
            let slot = self.key_slot(TableOp::Insert, &table, key, &k_value);
            self.store_value_slot(&slot, value, &v_value);
        }
        table
    }

    /// A set literal or `set()`.
    pub(super) fn set_new(
        &mut self,
        func: &'p hir::Function,
        elem: TypeId,
        items: &[hir::Expr],
    ) -> String {
        let table = self.table_alloc(elem, None);
        for item in items {
            let value = self.expr(func, item);
            self.key_slot(TableOp::Insert, &table, elem, &value);
        }
        table
    }

    // -- access ------------------------------------------------------------------

    /// `d[k]`: panics in the runtime when the key is absent.
    pub(super) fn dict_get(
        &mut self,
        func: &'p hir::Function,
        dict: &hir::Expr,
        key: &hir::Expr,
        value_ty: TypeId,
    ) -> String {
        let table = self.expr(func, dict);
        let k = self.eval_dict_key(func, key);
        let slot = self.emit_key_slot(TableOp::Get, &table, key.ty, &k);
        self.load_value_slot(&slot, value_ty)
    }

    /// `d.get(k, default)` and `d.pop(k, default)`: the value slot when the
    /// runtime finds one, the default otherwise.
    fn slot_or_default(&mut self, slot: &str, value_ty: TypeId, default: &str) -> String {
        let llvm = self.llvm_ty(value_ty);
        let align = self.align_of(value_ty);
        let result = self.scratch(&llvm, align);
        let found = self.binop("icmp ne", "ptr", slot, "null");
        let hit = self.fresh_label("get.hit");
        let miss = self.fresh_label("get.miss");
        let end = self.fresh_label("get.end");
        self.cond_br(&found, &hit, &miss);

        self.start_block(&hit);
        let loaded = self.load_value_slot(slot, value_ty);
        self.emit(&format!(
            "store {llvm} {loaded}, ptr {result}, align {align}"
        ));
        self.br(&end);

        self.start_block(&miss);
        self.emit(&format!(
            "store {llvm} {default}, ptr {result}, align {align}"
        ));
        self.br(&end);

        self.start_block(&end);
        let out = self.fresh();
        self.emit(&format!("{out} = load {llvm}, ptr {result}, align {align}"));
        out
    }

    /// `d.get(k, default)`; the default is evaluated either way, as in Python.
    pub(super) fn dict_get_or(
        &mut self,
        func: &'p hir::Function,
        dict: &hir::Expr,
        key: &hir::Expr,
        default: &hir::Expr,
        value_ty: TypeId,
    ) -> String {
        let table = self.expr(func, dict);
        let k = self.eval_dict_key(func, key);
        let fallback = self.expr(func, default);
        let slot = self.emit_key_slot(TableOp::Find, &table, key.ty, &k);
        self.slot_or_default(&slot, value_ty, &fallback)
    }

    /// `d.pop(k)` / `d.pop(k, default)`. The popped entry's value stays
    /// readable until the next insertion, and it is read right away.
    pub(super) fn dict_pop(
        &mut self,
        func: &'p hir::Function,
        dict: &hir::Expr,
        key: &hir::Expr,
        default: Option<&hir::Expr>,
        value_ty: TypeId,
    ) -> String {
        let table = self.expr(func, dict);
        let k = self.eval_dict_key(func, key);
        let fallback = default.map(|d| self.expr(func, d));
        match fallback {
            Some(fallback) => {
                let slot = self.emit_key_slot(TableOp::Remove, &table, key.ty, &k);
                self.slot_or_default(&slot, value_ty, &fallback)
            }
            None => {
                let slot = self.emit_key_slot(TableOp::Pop, &table, key.ty, &k);
                self.load_value_slot(&slot, value_ty)
            }
        }
    }

    /// `d[k] = v`: the runtime finds or inserts the key, then the value is
    /// stored into the slot it returns.
    pub(super) fn emit_dict_set(
        &mut self,
        func: &'p hir::Function,
        dict: &hir::Expr,
        key: &hir::Expr,
        value: &hir::Expr,
    ) {
        let table = self.expr(func, dict);
        let k = self.eval_dict_key(func, key);
        let v = self.expr(func, value);
        let slot = self.emit_key_slot(TableOp::Insert, &table, key.ty, &k);
        self.store_value_slot(&slot, value.ty, &v);
    }

    /// `k in d` / `x in s`, and their `not in` forms.
    pub(super) fn hash_contains(
        &mut self,
        func: &'p hir::Function,
        table: &hir::Expr,
        key: &hir::Expr,
        negated: bool,
    ) -> String {
        let t = self.expr(func, table);
        if let Some(slice) = self.eval_str_slice_key(func, key) {
            let slot = self.str_slice_slot(TableOp::Find, &t, &slice);
            let pred = if negated { "icmp eq" } else { "icmp ne" };
            return self.binop(pred, "ptr", &slot, "null");
        }
        let k = self.expr(func, key);
        if let Some(nominal) = self.probe_key(key.ty) {
            let (_, pos) = self.class_probe(nominal, &t, key.ty, &k);
            let pred = if negated { "icmp slt" } else { "icmp sge" };
            return self.binop(pred, "i64", &pos, "0");
        }
        let word = self.key_word(key.ty, &k);
        let slot = self.table_call(TableOp::Find, &t, &word);
        let pred = if negated { "icmp eq" } else { "icmp ne" };
        self.binop(pred, "ptr", &slot, "null")
    }

    /// `s.add(x)`, `s.remove(x)` and `s.discard(x)`.
    pub(super) fn set_update(
        &mut self,
        func: &'p hir::Function,
        set: &hir::Expr,
        value: &hir::Expr,
        op: TableOp,
    ) {
        let t = self.expr(func, set);
        let v = self.eval_dict_key(func, value);
        self.emit_key_slot(op, &t, value.ty, &v);
    }

    /// `len(d)`, read from the header like a list's length.
    pub(super) fn hash_len(&mut self, table: &str) -> String {
        let out = self.fresh();
        self.emit(&format!("{out} = load i64, ptr {table}, align 8"));
        out
    }

    /// `keys()`, `values()` or `items()`: a fresh list from the runtime.
    pub(super) fn table_list(&mut self, table: &str, name: &'static str) -> String {
        self.decls.insert(match name {
            "ty_dict_keys" => "declare ptr @ty_dict_keys(ptr) nounwind",
            "ty_dict_values" => "declare ptr @ty_dict_values(ptr) nounwind",
            _ => "declare ptr @ty_dict_items(ptr) nounwind",
        });
        let out = self.fresh();
        self.emit(&format!("{out} = call ptr @{name}(ptr {table})"));
        out
    }

    // -- builtins ------------------------------------------------------------------

    /// `sorted(xs)`: the runtime sorts a copy, guided by the element
    /// descriptor.
    pub(super) fn sorted(&mut self, func: &'p hir::Function, list: &hir::Expr) -> String {
        let elem = self.types.as_list(list.ty).expect("`sorted` takes a list");
        let value = self.expr(func, list);
        let desc = self
            .types
            .key_desc(elem)
            .expect("sema sorts other element types itself");
        self.decls
            .insert("declare ptr @ty_list_sorted(ptr, i64) nounwind");
        let out = self.fresh();
        self.emit(&format!(
            "{out} = call ptr @ty_list_sorted(ptr {value}, i64 {desc})"
        ));
        out
    }

    /// `s[a:b]`.
    pub(super) fn str_slice(
        &mut self,
        func: &'p hir::Function,
        string: &hir::Expr,
        start: &hir::Expr,
        stop: &hir::Expr,
    ) -> String {
        let s = self.expr(func, string);
        let a = self.expr(func, start);
        let b = self.expr(func, stop);
        self.decls
            .insert("declare ptr @ty_str_slice(ptr readonly, i64, i64) nounwind");
        let out = self.fresh();
        self.emit(&format!(
            "{out} = call ptr @ty_str_slice(ptr {s}, i64 {a}, i64 {b})"
        ));
        out
    }

    // -- printing --------------------------------------------------------------------

    /// `{"a": 1, "b": 2}` (and `{}`): the keys and the values are fetched as
    /// two lists and written pairwise.
    pub(super) fn print_dict(&mut self, key: TypeId, value: TypeId, dict: &str) {
        let keys = self.table_list(dict, "ty_dict_keys");
        let values = self.table_list(dict, "ty_dict_values");
        self.print_raw("{");
        self.print_elements(&keys, key, Some((&values, value)));
        self.print_raw("}");
    }

    /// `{1, 2}`, and `set()` for the empty set — Python's spelling, since `{}`
    /// is an empty dict.
    pub(super) fn print_set(&mut self, elem: TypeId, set: &str) {
        let keys = self.table_list(set, "ty_dict_keys");
        let len = self.list_len(&keys);
        let empty = self.binop("icmp eq", "i64", &len, "0");
        let empty_label = self.fresh_label("set.empty");
        let full_label = self.fresh_label("set.full");
        let end = self.fresh_label("set.end");
        self.cond_br(&empty, &empty_label, &full_label);

        self.start_block(&empty_label);
        self.print_raw("set()");
        self.br(&end);

        self.start_block(&full_label);
        self.print_raw("{");
        self.print_elements(&keys, elem, None);
        self.print_raw("}");
        self.br(&end);

        self.start_block(&end);
    }

    /// Writes the elements of `list` separated by `, ` — or, with `values`,
    /// `key: value` pairs taken from two parallel lists.
    fn print_elements(&mut self, list: &str, elem: TypeId, values: Option<(&str, TypeId)>) {
        let len = self.list_len(list);
        self.lbl += 1;
        let cursor = format!("%repr.iv.{}", self.lbl);
        let _ = writeln!(self.allocas, "  {cursor} = alloca i64, align 8");
        self.emit(&format!("store i64 0, ptr {cursor}, align 8"));

        let head = self.fresh_label("repr.cond");
        let body = self.fresh_label("repr.body");
        let sep = self.fresh_label("repr.sep");
        let item = self.fresh_label("repr.item");
        let end = self.fresh_label("repr.end");

        self.br(&head);
        self.start_block(&head);
        let index = self.fresh();
        self.emit(&format!("{index} = load i64, ptr {cursor}, align 8"));
        let more = self.binop("icmp slt", "i64", &index, &len);
        self.cond_br(&more, &body, &end);

        self.start_block(&body);
        let first = self.binop("icmp eq", "i64", &index, "0");
        self.cond_br(&first, &item, &sep);
        self.start_block(&sep);
        self.print_raw(", ");
        self.br(&item);

        self.start_block(&item);
        let data = self.list_data(list);
        let slot = self.elem_slot(&data, elem, &index);
        let key = self.load_slot(&slot, elem, Tbaa::ListData);
        let pair = values.map(|(values, value_ty)| {
            let data = self.list_data(values);
            let slot = self.elem_slot(&data, value_ty, &index);
            (self.load_slot(&slot, value_ty, Tbaa::ListData), value_ty)
        });
        let step = self.binop("add", "i64", &index, "1");
        self.emit(&format!("store i64 {step}, ptr {cursor}, align 8"));
        self.print_value(elem, &key, true);
        if let Some((value, value_ty)) = pair {
            self.print_raw(": ");
            self.print_value(value_ty, &value, true);
        }
        self.br(&head);

        self.start_block(&end);
    }
}
