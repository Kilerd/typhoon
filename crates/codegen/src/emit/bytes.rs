//! LLVM IR lowering for `bytes`, `ord` / `chr`, and `float` bit conversion
//! (RFC-0009 §4.1–§4.11).

use typhoon_sema::hir;
use typhoon_sema::types::TypeId;

use super::{Emitter, Tbaa};

/// Canonical quiet NaN bit pattern returned by `to_bits()` (RFC-0009 §4.7 #3).
const CANONICAL_NAN_BITS: &str = "9221120237041090560";

impl<'p> Emitter<'p> {
    /// Lowers a `bytes`, `ord`, `chr`, or `float` bit-conversion expression.
    pub(super) fn bytes_expr(
        &mut self,
        func: &'p hir::Function,
        expr: &hir::BytesExpr,
        ty: TypeId,
    ) -> String {
        match expr {
            hir::BytesExpr::Literal(data) => self.bytes_literal(data),
            hir::BytesExpr::Get { bytes, index } => self.bytes_get(func, bytes, index),
            hir::BytesExpr::Len(bytes) => {
                let bytes = self.expr(func, bytes);
                self.list_len(&bytes)
            }
            hir::BytesExpr::Slice { bytes, start, stop } => {
                self.bytes_slice(func, bytes, start, stop)
            }
            hir::BytesExpr::Concat { lhs, rhs } => self.bytes_concat(func, lhs, rhs),
            hir::BytesExpr::Eq { op, lhs, rhs } => self.bytes_eq(func, *op, lhs, rhs),
            hir::BytesExpr::Method { op, recv, args } => {
                self.bytes_method(func, *op, recv, args, ty)
            }
            hir::BytesExpr::Ord(s) => {
                let s = self.expr(func, s);
                self.decls
                    .insert("declare i64 @ty_ord(ptr nocapture readonly) nounwind");
                let out = self.fresh();
                self.emit(&format!("{out} = call i64 @ty_ord(ptr {s})"));
                out
            }
            hir::BytesExpr::Chr(n) => {
                let n = self.expr(func, n);
                self.decls.insert("declare ptr @ty_chr(i64) nounwind");
                let out = self.fresh();
                self.emit(&format!("{out} = call ptr @ty_chr(i64 {n})"));
                out
            }
            hir::BytesExpr::FloatToBits(x) => self.float_to_bits(func, x),
            hir::BytesExpr::FloatFromBits(n) => self.float_from_bits(func, n),
        }
    }

    /// Evaluates a bytes literal (or `bytes()` when empty): each evaluation
    /// returns a fresh `bytes` object (RFC-0009 §4.2 #4, §4.11 #2).
    fn bytes_literal(&mut self, data: &[u8]) -> String {
        if data.is_empty() {
            self.decls
                .insert("declare noalias ptr @ty_list_new(i64, i8, i64) nounwind");
            let out = self.fresh();
            self.emit(&format!(
                "{out} = call ptr @ty_list_new(i64 1, i8 1, i64 0)"
            ));
            return out;
        }
        let (global, len) = self.raw_bytes_slice(data);
        self.decls
            .insert("declare noalias ptr @ty_bytes_from(ptr nocapture readonly, i64) nounwind");
        let out = self.fresh();
        self.emit(&format!(
            "{out} = call ptr @ty_bytes_from(ptr {global}, i64 {len})"
        ));
        out
    }

    /// Checks `0 <= value < 256` with one unsigned comparison, panicking
    /// otherwise (RFC-0009 §4.1 #2).
    fn check_byte_range(&mut self, value: &str) {
        let bad = self.binop("icmp uge", "i64", value, "256");
        self.panic_if(&bad, "byte must be in range(0, 256)");
    }

    /// `b[i]`: inline bounds check, `load i8`, `zext i8 to i64` (RFC-0009 §4.10 #3).
    fn bytes_get(
        &mut self,
        func: &'p hir::Function,
        bytes: &hir::Expr,
        index: &hir::Expr,
    ) -> String {
        let bytes = self.expr(func, bytes);
        let index = self.expr(func, index);
        let len = self.list_len(&bytes);
        let resolved = self.checked_index_with_msg(&index, &len, "bytes index out of range");
        let data = self.list_data(&bytes);
        self.load_byte_at(&data, &resolved)
    }

    /// Loads one byte at `data[index]` and zero-extends it to `i64`.
    pub(super) fn load_byte_at(&mut self, data: &str, index: &str) -> String {
        let slot = self.fresh();
        self.emit(&format!(
            "{slot} = getelementptr inbounds i8, ptr {data}, i64 {index}"
        ));
        let raw = self.fresh();
        let tbaa = self.tbaa(Tbaa::ListData);
        self.emit(&format!("{raw} = load i8, ptr {slot}, align 1{tbaa}"));
        let out = self.fresh();
        self.emit(&format!("{out} = zext i8 {raw} to i64"));
        out
    }

    /// Truncates `value: i64` to `i8` and stores it at `data[index]`.
    fn store_byte_at(&mut self, data: &str, index: &str, value: &str) {
        let slot = self.fresh();
        self.emit(&format!(
            "{slot} = getelementptr inbounds i8, ptr {data}, i64 {index}"
        ));
        let byte = self.fresh();
        self.emit(&format!("{byte} = trunc i64 {value} to i8"));
        let tbaa = self.tbaa(Tbaa::ListData);
        self.emit(&format!("store i8 {byte}, ptr {slot}, align 1{tbaa}"));
    }

    /// `b[i] = v`: evaluates left to right, checks index first then byte range,
    /// then stores `i8` (RFC-0009 §4.3 #2, §4.10 #3).
    pub(super) fn emit_set_byte(
        &mut self,
        func: &'p hir::Function,
        bytes: &hir::Expr,
        index: &hir::Expr,
        value: &hir::Expr,
    ) {
        let bytes = self.expr(func, bytes);
        let index = self.expr(func, index);
        let value = self.expr(func, value);
        let len = self.list_len(&bytes);
        let resolved = self.checked_index_with_msg(&index, &len, "bytes index out of range");
        self.check_byte_range(&value);
        let data = self.list_data(&bytes);
        self.store_byte_at(&data, &resolved, &value);
    }

    /// `b.append(v)`: checks byte range, grows via `ty_list_grow` only when
    /// full, then stores inline (RFC-0009 §4.4 #3).
    fn bytes_append(&mut self, func: &'p hir::Function, recv: &hir::Expr, value: &hir::Expr) {
        let recv = self.expr(func, recv);
        let value = self.expr(func, value);
        self.check_byte_range(&value);

        let len = self.list_len(&recv);
        let cap_field = self.fresh();
        let cap = self.fresh();
        let list_ty = self.list_type();
        self.emit(&format!(
            "{cap_field} = getelementptr inbounds {list_ty}, ptr {recv}, i32 0, i32 1"
        ));
        let tbaa = self.tbaa(Tbaa::ListHeader);
        self.emit(&format!("{cap} = load i64, ptr {cap_field}, align 8{tbaa}"));
        let next = self.binop("add", "i64", &len, "1");
        let full = self.binop("icmp sge", "i64", &len, &cap);

        let grow = self.fresh_label("bappend.grow");
        let store = self.fresh_label("bappend.store");
        self.cond_br(&full, &grow, &store);
        self.start_block(&grow);
        self.decls
            .insert("declare void @ty_list_grow(ptr, i64, i8, i64) nounwind");
        self.emit(&format!(
            "call void @ty_list_grow(ptr {recv}, i64 1, i8 1, i64 {next})"
        ));
        self.br(&store);

        self.start_block(&store);
        let data = self.list_data(&recv);
        self.store_byte_at(&data, &len, &value);
        self.set_list_len(&recv, &next);
    }

    /// Extracts `(data_ptr, byte_len)` for a `bytes` or `str` argument
    /// (RFC-0009 §4.4 #3, §4.10 #4; RFC-0010 §4.12 #3).
    pub(super) fn bytes_arg_parts(&mut self, ty: TypeId, value: &str) -> (String, String) {
        if ty == TypeId::STR {
            self.str_parts(value)
        } else {
            let data = self.list_data(value);
            let len = self.list_len(value);
            (data, len)
        }
    }

    /// Lowers a `bytes` method call (RFC-0009 §4.4 #1, §4.11 #2).
    fn bytes_method(
        &mut self,
        func: &'p hir::Function,
        op: hir::BytesMethod,
        recv: &hir::Expr,
        args: &[hir::Expr],
        ret_ty: TypeId,
    ) -> String {
        match op {
            hir::BytesMethod::Append => {
                self.bytes_append(func, recv, &args[0]);
                String::new()
            }
            hir::BytesMethod::Clear => {
                self.list_clear(func, recv);
                String::new()
            }
            hir::BytesMethod::Extend => {
                let recv = self.expr(func, recv);
                let arg_ty = args[0].ty;
                let arg = self.expr(func, &args[0]);
                let (src, len) = self.bytes_arg_parts(arg_ty, &arg);
                self.decls.insert(
                    "declare void @ty_bytes_extend(ptr, ptr nocapture readonly, i64) nounwind",
                );
                self.emit(&format!(
                    "call void @ty_bytes_extend(ptr {recv}, ptr {src}, i64 {len})"
                ));
                String::new()
            }
            hir::BytesMethod::Find => {
                let recv = self.expr(func, recv);
                let arg_ty = args[0].ty;
                let arg = self.expr(func, &args[0]);
                let (src, len) = self.bytes_arg_parts(arg_ty, &arg);
                self.decls.insert(
                    "declare i64 @ty_bytes_find(ptr nocapture readonly, ptr nocapture readonly, i64) nounwind willreturn",
                );
                let out = self.fresh();
                self.emit(&format!(
                    "{out} = call i64 @ty_bytes_find(ptr {recv}, ptr {src}, i64 {len})"
                ));
                out
            }
            hir::BytesMethod::StartsWith | hir::BytesMethod::EndsWith => {
                let recv = self.expr(func, recv);
                let arg_ty = args[0].ty;
                let arg = self.expr(func, &args[0]);
                let (src, len) = self.bytes_arg_parts(arg_ty, &arg);
                let (name, decl) = match op {
                    hir::BytesMethod::StartsWith => (
                        "ty_bytes_startswith",
                        "declare i8 @ty_bytes_startswith(ptr nocapture readonly, ptr nocapture readonly, i64) nounwind willreturn",
                    ),
                    _ => (
                        "ty_bytes_endswith",
                        "declare i8 @ty_bytes_endswith(ptr nocapture readonly, ptr nocapture readonly, i64) nounwind willreturn",
                    ),
                };
                self.decls.insert(decl);
                let raw = self.fresh();
                self.emit(&format!(
                    "{raw} = call i8 @{name}(ptr {recv}, ptr {src}, i64 {len})"
                ));
                self.binop("icmp ne", "i8", &raw, "0")
            }
            hir::BytesMethod::Decode => {
                let recv = self.expr(func, recv);
                self.decls
                    .insert("declare ptr @ty_bytes_decode(ptr, ptr) nounwind");
                let slot = self.scratch("ptr", 8);
                self.emit(&format!("store ptr null, ptr {slot}, align 8"));
                let error = self.fresh();
                self.emit(&format!(
                    "{error} = call ptr @ty_bytes_decode(ptr {recv}, ptr {slot})"
                ));
                self.fallible_result(ret_ty, "ptr", &slot, error)
            }
            hir::BytesMethod::DecodeLossy => {
                let recv = self.expr(func, recv);
                self.decls.insert(
                    "declare noalias ptr @ty_bytes_decode_lossy(ptr nocapture readonly) nounwind",
                );
                let out = self.fresh();
                self.emit(&format!(
                    "{out} = call ptr @ty_bytes_decode_lossy(ptr {recv})"
                ));
                out
            }
        }
    }

    /// `b[start:stop]`: fresh copy via `ty_bytes_slice`.
    fn bytes_slice(
        &mut self,
        func: &'p hir::Function,
        bytes: &hir::Expr,
        start: &hir::Expr,
        stop: &hir::Expr,
    ) -> String {
        let bytes = self.expr(func, bytes);
        let start = self.expr(func, start);
        let stop = self.expr(func, stop);
        self.decls.insert(
            "declare noalias ptr @ty_bytes_slice(ptr nocapture readonly, i64, i64) nounwind",
        );
        let out = self.fresh();
        self.emit(&format!(
            "{out} = call ptr @ty_bytes_slice(ptr {bytes}, i64 {start}, i64 {stop})"
        ));
        out
    }

    /// `a + c`: fresh copy via `ty_bytes_concat`.
    fn bytes_concat(
        &mut self,
        func: &'p hir::Function,
        lhs: &hir::Expr,
        rhs: &hir::Expr,
    ) -> String {
        let lhs = self.expr(func, lhs);
        let rhs = self.expr(func, rhs);
        self.decls.insert(
            "declare noalias ptr @ty_bytes_concat(ptr nocapture readonly, ptr nocapture readonly) nounwind",
        );
        let out = self.fresh();
        self.emit(&format!(
            "{out} = call ptr @ty_bytes_concat(ptr {lhs}, ptr {rhs})"
        ));
        out
    }

    /// `a == c` / `a != c` on `bytes`.
    fn bytes_eq(
        &mut self,
        func: &'p hir::Function,
        op: hir::CmpOp,
        lhs: &hir::Expr,
        rhs: &hir::Expr,
    ) -> String {
        let lhs = self.expr(func, lhs);
        let rhs = self.expr(func, rhs);
        let eq = self.bytes_values_equal(&lhs, &rhs);
        if op == hir::CmpOp::Ne {
            self.binop("xor", "i1", &eq, "true")
        } else {
            eq
        }
    }

    /// `ty_bytes_eq(lhs, rhs) != 0` as an `i1`.
    pub(super) fn bytes_values_equal(&mut self, lhs: &str, rhs: &str) -> String {
        self.decls.insert(
            "declare i8 @ty_bytes_eq(ptr nocapture readonly, ptr nocapture readonly) nounwind willreturn",
        );
        let raw = self.fresh();
        self.emit(&format!(
            "{raw} = call i8 @ty_bytes_eq(ptr {lhs}, ptr {rhs})"
        ));
        self.binop("icmp ne", "i8", &raw, "0")
    }

    /// Advances one iteration of `for v in b` in `emit_for_each`.
    pub(super) fn for_each_byte_step(
        &mut self,
        iterable: &str,
        position: &str,
        slot: &str,
        cursor: &str,
    ) {
        let data = self.list_data(iterable);
        let value = self.load_byte_at(&data, position);
        self.emit(&format!("store i64 {value}, ptr {slot}, align 8"));
        let step = self.binop("add", "i64", position, "1");
        self.emit(&format!("store i64 {step}, ptr {cursor}, align 8"));
    }

    /// `s.encode() -> bytes`: calls `ty_bytes_from(s + 16, byte_len)`.
    pub(super) fn str_encode(&mut self, func: &'p hir::Function, recv: &hir::Expr) -> String {
        let recv = self.expr(func, recv);
        let (src, len) = self.str_parts(&recv);
        self.decls
            .insert("declare noalias ptr @ty_bytes_from(ptr nocapture readonly, i64) nounwind");
        let out = self.fresh();
        self.emit(&format!(
            "{out} = call ptr @ty_bytes_from(ptr {src}, i64 {len})"
        ));
        out
    }

    /// `s.byte_len() -> int`: inline load of `byte_len` from the `str` header.
    pub(super) fn str_byte_len_method(
        &mut self,
        func: &'p hir::Function,
        recv: &hir::Expr,
    ) -> String {
        let recv = self.expr(func, recv);
        self.str_byte_len(&recv)
    }

    /// `x.to_bits() -> int`: `bitcast double to i64` with NaN normalized to
    /// `0x7FF8000000000000` (RFC-0009 §4.7 #3–#4).
    fn float_to_bits(&mut self, func: &'p hir::Function, x: &hir::Expr) -> String {
        let x = self.expr(func, x);
        let bits = self.fresh();
        self.emit(&format!("{bits} = bitcast double {x} to i64"));
        let is_nan = self.binop("fcmp uno", "double", &x, &x);
        let out = self.fresh();
        self.emit(&format!(
            "{out} = select i1 {is_nan}, i64 {CANONICAL_NAN_BITS}, i64 {bits}"
        ));
        out
    }

    /// `float.from_bits(n: int) -> float`: `bitcast i64 to double` (RFC-0009 §4.7 #4).
    fn float_from_bits(&mut self, func: &'p hir::Function, n: &hir::Expr) -> String {
        let n = self.expr(func, n);
        let out = self.fresh();
        self.emit(&format!("{out} = bitcast i64 {n} to double"));
        out
    }
}
