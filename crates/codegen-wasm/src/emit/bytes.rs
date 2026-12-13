//! WebAssembly lowering for `bytes`, `ord` / `chr`, and `float` bit conversion
//! (RFC-0009 §4.1–§4.11).

use typhoon_sema::hir;
use typhoon_sema::types::TypeId;
use wasm_encoder::{BlockType, Instruction, MemArg, ValType};

use super::Emitter;
use crate::layout::{LIST_CAP_OFFSET, LIST_DATA_OFFSET, LIST_LEN_OFFSET, STR_HEADER};
use crate::rt::Rt;

/// Canonical quiet NaN bit pattern returned by `to_bits()` (RFC-0009 §4.7 #3).
const CANONICAL_NAN_BITS: i64 = 0x7FF8_0000_0000_0000_u64 as i64;

fn mem(offset: u32, size: u32) -> MemArg {
    MemArg {
        offset: u64::from(offset),
        align: size.trailing_zeros(),
        memory_index: 0,
    }
}

impl<'p> Emitter<'p> {
    /// Lowers a `bytes`, `ord`, `chr`, or `float` bit-conversion expression.
    pub(crate) fn bytes_expr(&mut self, func: &'p hir::Function, expr: &hir::BytesExpr) {
        match expr {
            hir::BytesExpr::Literal(data) => self.bytes_literal(data),
            hir::BytesExpr::Get { bytes, index } => self.bytes_get(func, bytes, index),
            hir::BytesExpr::Len(bytes) => {
                self.expr(func, bytes);
                self.list_len_on_stack();
            }
            hir::BytesExpr::Slice { bytes, start, stop } => {
                self.expr(func, bytes);
                self.expr(func, start);
                self.expr(func, stop);
                self.call_rt(Rt::BytesSlice);
            }
            hir::BytesExpr::Concat { lhs, rhs } => {
                self.expr(func, lhs);
                self.expr(func, rhs);
                self.call_rt(Rt::BytesConcat);
            }
            hir::BytesExpr::Eq { op, lhs, rhs } => {
                self.expr(func, lhs);
                self.expr(func, rhs);
                self.call_rt(Rt::BytesEq);
                if *op == hir::CmpOp::Ne {
                    self.ins(Instruction::I32Eqz);
                }
            }
            hir::BytesExpr::Method { op, recv, args } => {
                self.bytes_method(func, *op, recv, args);
            }
            hir::BytesExpr::Ord(s) => {
                self.expr(func, s);
                self.call_rt(Rt::Ord);
            }
            hir::BytesExpr::Chr(n) => {
                self.expr(func, n);
                self.call_rt(Rt::Chr);
            }
            hir::BytesExpr::FloatToBits(x) => self.float_to_bits(func, x),
            hir::BytesExpr::FloatFromBits(n) => {
                self.expr(func, n);
                self.ins(Instruction::F64ReinterpretI64);
            }
        }
    }

    /// Evaluates a bytes literal (or `bytes()` when empty): each evaluation
    /// returns a fresh `bytes` object (RFC-0009 §4.2 #4, §4.11 #2).
    fn bytes_literal(&mut self, data: &[u8]) {
        if data.is_empty() {
            self.ins(Instruction::I64Const(1));
            self.ins(Instruction::I32Const(1));
            self.ins(Instruction::I64Const(0));
            self.call_rt(Rt::ListNew);
            return;
        }
        let (global, len) = self.raw_bytes_slice(data);
        self.ins(Instruction::GlobalGet(global));
        self.ins(Instruction::I64Const(i64::from(len)));
        self.call_rt(Rt::BytesFrom);
    }

    /// Checks `0 <= value < 256` with one unsigned comparison, panicking
    /// otherwise (RFC-0009 §4.1 #2).
    fn check_byte_range(&mut self, value: u32) {
        self.ins(Instruction::LocalGet(value));
        self.ins(Instruction::I64Const(256));
        self.ins(Instruction::I64GeU);
        self.panic_if("byte must be in range(0, 256)");
    }

    /// Pushes the unsigned byte at `data[index]` extended to `i64`
    /// (`i32.load8_u` + `i64.extend_i32_u`, RFC-0009 §4.10 #3).
    pub(crate) fn load_byte_at(&mut self, data: u32, index: u32) {
        self.ins(Instruction::LocalGet(data));
        self.ins(Instruction::LocalGet(index));
        self.ins(Instruction::I32WrapI64);
        self.ins(Instruction::I32Add);
        self.ins(Instruction::I32Load8U(mem(0, 1)));
        self.ins(Instruction::I64ExtendI32U);
    }

    /// Stores the low byte of `value: i64` at `data[index]`
    /// (`i32.wrap_i64` + `i32.store8`, RFC-0009 §4.10 #3).
    fn store_byte_at(&mut self, data: u32, index: u32, value: u32) {
        self.ins(Instruction::LocalGet(data));
        self.ins(Instruction::LocalGet(index));
        self.ins(Instruction::I32WrapI64);
        self.ins(Instruction::I32Add);
        self.ins(Instruction::LocalGet(value));
        self.ins(Instruction::I32WrapI64);
        self.ins(Instruction::I32Store8(mem(0, 1)));
    }

    /// `b[i]`: inline bounds check, `i32.load8_u`, `i64.extend_i32_u`.
    fn bytes_get(&mut self, func: &'p hir::Function, bytes: &hir::Expr, index: &hir::Expr) {
        let bytes = self.spill_expr(func, bytes)[0];
        let index = self.spill_expr(func, index)[0];
        let len = self.scratch(ValType::I64);
        self.list_len(bytes);
        self.ins(Instruction::LocalSet(len));
        let resolved = self.checked_index(index, len, "bytes index out of range");
        let data = self.list_data(bytes);
        self.load_byte_at(data, resolved);
    }

    /// `b[i] = v`: evaluates left to right, checks index first then byte range,
    /// then stores one byte (RFC-0009 §4.3 #2, §4.10 #3).
    pub(crate) fn emit_set_byte(
        &mut self,
        func: &'p hir::Function,
        bytes: &hir::Expr,
        index: &hir::Expr,
        value: &hir::Expr,
    ) {
        let bytes = self.spill_expr(func, bytes)[0];
        let index = self.spill_expr(func, index)[0];
        let value = self.spill_expr(func, value)[0];
        let len = self.scratch(ValType::I64);
        self.list_len(bytes);
        self.ins(Instruction::LocalSet(len));
        let resolved = self.checked_index(index, len, "bytes index out of range");
        self.check_byte_range(value);
        let data = self.list_data(bytes);
        self.store_byte_at(data, resolved, value);
    }

    /// `b.append(v)`: checks byte range, grows via `ty_list_grow` only when
    /// full, then stores inline (RFC-0009 §4.4 #3).
    fn bytes_append(&mut self, func: &'p hir::Function, recv: &hir::Expr, value: &hir::Expr) {
        let recv = self.spill_expr(func, recv)[0];
        let value = self.spill_expr(func, value)[0];
        self.check_byte_range(value);

        let len = self.scratch(ValType::I64);
        self.list_len(recv);
        self.ins(Instruction::LocalSet(len));
        let next = self.scratch(ValType::I64);
        self.ins(Instruction::LocalGet(len));
        self.ins(Instruction::I64Const(1));
        self.ins(Instruction::I64Add);
        self.ins(Instruction::LocalSet(next));

        self.ins(Instruction::LocalGet(len));
        self.ins(Instruction::LocalGet(recv));
        self.ins(Instruction::I64Load(mem(LIST_CAP_OFFSET, 8)));
        self.ins(Instruction::I64GeS);
        self.open_if(BlockType::Empty);
        self.ins(Instruction::LocalGet(recv));
        self.ins(Instruction::I64Const(1));
        self.ins(Instruction::I32Const(1));
        self.ins(Instruction::LocalGet(next));
        self.call_rt(Rt::ListGrow);
        self.end();

        let data = self.list_data(recv);
        self.store_byte_at(data, len, value);
        self.set_list_len(recv, next);
    }

    /// Pushes `(data_ptr: i32, byte_len: i64)` for a `bytes` or `str` argument
    /// (RFC-0009 §4.4 #3, §4.10 #4; RFC-0010 §4.12 #3).
    pub(crate) fn push_bytes_arg_parts(&mut self, ty: TypeId, value: u32) {
        if ty == TypeId::STR {
            self.ins(Instruction::LocalGet(value));
            self.ins(Instruction::I32Const(STR_HEADER as i32));
            self.ins(Instruction::I32Add);
            self.ins(Instruction::LocalGet(value));
            self.str_byte_len();
        } else {
            self.ins(Instruction::LocalGet(value));
            self.ins(Instruction::I32Load(mem(LIST_DATA_OFFSET, 4)));
            self.ins(Instruction::LocalGet(value));
            self.ins(Instruction::I64Load(mem(LIST_LEN_OFFSET, 8)));
        }
    }

    /// Calls a `(recv, data_ptr, byte_len)` runtime helper for `extend`,
    /// `find`, `startswith`, or `endswith`.
    fn bytes_arg_call(
        &mut self,
        func: &'p hir::Function,
        recv: &hir::Expr,
        arg: &hir::Expr,
        rt: Rt,
    ) {
        let recv = self.spill_expr(func, recv)[0];
        let arg_ty = arg.ty;
        let arg = self.spill_expr(func, arg)[0];
        self.ins(Instruction::LocalGet(recv));
        self.push_bytes_arg_parts(arg_ty, arg);
        self.call_rt(rt);
    }

    /// Lowers a `bytes` method call (RFC-0009 §4.4 #1, §4.11 #2).
    fn bytes_method(
        &mut self,
        func: &'p hir::Function,
        op: hir::BytesMethod,
        recv: &hir::Expr,
        args: &[hir::Expr],
    ) {
        match op {
            hir::BytesMethod::Append => self.bytes_append(func, recv, &args[0]),
            hir::BytesMethod::Clear => self.list_clear(func, recv),
            hir::BytesMethod::Extend => self.bytes_arg_call(func, recv, &args[0], Rt::BytesExtend),
            hir::BytesMethod::Find => self.bytes_arg_call(func, recv, &args[0], Rt::BytesFind),
            hir::BytesMethod::StartsWith => {
                self.bytes_arg_call(func, recv, &args[0], Rt::BytesStartsWith);
            }
            hir::BytesMethod::EndsWith => {
                self.bytes_arg_call(func, recv, &args[0], Rt::BytesEndsWith);
            }
            hir::BytesMethod::Decode => {
                let recv = self.spill_expr(func, recv)[0];
                self.fallible_ptr_call(Rt::BytesDecode, recv);
            }
            hir::BytesMethod::DecodeLossy => {
                self.expr(func, recv);
                self.call_rt(Rt::BytesDecodeLossy);
            }
        }
    }

    /// `s.encode() -> bytes`: calls `ty_bytes_from(s + 16, byte_len)`.
    pub(crate) fn str_encode(&mut self, func: &'p hir::Function, recv: &hir::Expr) {
        let recv = self.spill_expr(func, recv)[0];
        self.push_bytes_arg_parts(TypeId::STR, recv);
        self.call_rt(Rt::BytesFrom);
    }

    /// `s.byte_len() -> int`: inline load of `byte_len` from the `str` header.
    pub(crate) fn str_byte_len_method(&mut self, func: &'p hir::Function, recv: &hir::Expr) {
        self.expr(func, recv);
        self.str_byte_len();
    }

    /// Advances one iteration of `for v in b` in `emit_for_each`.
    pub(crate) fn for_each_byte_step(&mut self, iterable: u32, var: hir::LocalId, cursor: u32) {
        let data = self.list_data(iterable);
        self.load_byte_at(data, cursor);
        self.store_local(var);
        self.ins(Instruction::LocalGet(cursor));
        self.ins(Instruction::I64Const(1));
        self.ins(Instruction::I64Add);
        self.ins(Instruction::LocalSet(cursor));
    }

    /// `a == b` for two `bytes` locals.
    pub(crate) fn bytes_values_equal(&mut self, lhs: u32, rhs: u32) {
        self.ins(Instruction::LocalGet(lhs));
        self.ins(Instruction::LocalGet(rhs));
        self.call_rt(Rt::BytesEq);
    }

    /// Prints a `bytes` local as `b"..."`.
    pub(crate) fn print_bytes_value(&mut self, value: u32) {
        self.ins(Instruction::LocalGet(value));
        self.call_rt(Rt::PrintBytes);
    }

    /// `x.to_bits() -> int`: `i64.reinterpret_f64` with `f64.ne` + `select`
    /// normalizing every NaN to `0x7FF8000000000000` (RFC-0009 §4.7 #3–#4).
    fn float_to_bits(&mut self, func: &'p hir::Function, x: &hir::Expr) {
        let v = self.spill_expr(func, x)[0];
        self.ins(Instruction::I64Const(CANONICAL_NAN_BITS));
        self.ins(Instruction::LocalGet(v));
        self.ins(Instruction::I64ReinterpretF64);
        self.ins(Instruction::LocalGet(v));
        self.ins(Instruction::LocalGet(v));
        self.ins(Instruction::F64Ne);
        self.ins(Instruction::Select);
    }
}
