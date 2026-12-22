//! `Result<T, E>` (RFC-0004 §4.7), the wasm twin of
//! `crates/codegen/src/emit/result.rs`: the values `i32` tag, `flat(T)`,
//! `flat(E)` with tag `0` for `Ok` and `1` for `Err` and the inactive side
//! zero-filled; `?`, the methods, `int.parse` / `float.parse`, `panic(msg)`
//! and the `_start` tail of a `main` returning `Result<None, E>`.

use typhoon_sema::hir::{self, Variant};
use typhoon_sema::types::TypeId;
use wasm_encoder::{BlockType, Instruction, MemArg, ValType};

use super::{Emitter, PARSE_CELL, USER_CALL_BASE};
use crate::rt::Rt;

/// The size of the `.parse` scratch cell: one `i64` or `f64`.
const PARSE_CELL_SIZE: i32 = 8;

/// The naturally aligned access to the `.parse` scratch cell.
const CELL: MemArg = MemArg {
    offset: 0,
    align: 3,
    memory_index: 0,
};

/// Offset 0 (`kind: i64`) of `TyIoError` (RFC-0013 §4.9 #1).
const IO_ERROR_KIND: MemArg = MemArg {
    offset: 0,
    align: 3,
    memory_index: 0,
};

/// The 32-bit pointer access to the scratch cell (for fallible stdlib calls).
const CELL_PTR: MemArg = MemArg {
    offset: 0,
    align: 2,
    memory_index: 0,
};

impl<'p> Emitter<'p> {
    // -- values ---------------------------------------------------------------

    /// The payload types `(T, E)` of the `Result` type `ty`.
    fn result_sides(&self, ty: TypeId) -> (TypeId, TypeId) {
        self.types
            .as_result(ty)
            .unwrap_or((TypeId::UNIT, TypeId::UNIT))
    }

    /// The type of the `variant` payload of the `Result` type `ty`.
    fn result_payload_ty(&self, ty: TypeId, variant: Variant) -> TypeId {
        let (ok, err) = self.result_sides(ty);
        match variant {
            Variant::Ok => ok,
            Variant::Err => err,
        }
    }

    /// The locals of the `variant` payload of the spilled `Result` `value`.
    fn result_part(&self, ty: TypeId, value: &[u32], variant: Variant) -> Vec<u32> {
        let ok_width = self.flat(self.result_sides(ty).0).len();
        match variant {
            Variant::Ok => value[1..1 + ok_width].to_vec(),
            Variant::Err => value[1 + ok_width..].to_vec(),
        }
    }

    /// Pushes the zero of every wasm value of `ty`: a cleared tag and a
    /// zeroed payload, or a null pointer.
    pub(crate) fn push_zero(&mut self, ty: TypeId) {
        for vt in self.flat(ty) {
            self.ins(match vt {
                ValType::I64 => Instruction::I64Const(0),
                ValType::F64 => Instruction::F64Const(0.0.into()),
                _ => Instruction::I32Const(0),
            });
        }
    }

    /// Pushes whether the spilled `Result` `value` holds `variant`.
    fn result_is(&mut self, value: &[u32], variant: Variant) {
        self.ins(Instruction::LocalGet(value[0]));
        if variant == Variant::Ok {
            self.ins(Instruction::I32Eqz);
        }
    }

    /// Lowers the `Result` expressions of [`hir::ExprKind`].
    pub(crate) fn result_expr(&mut self, func: &'p hir::Function, expr: &hir::Expr) {
        match &expr.kind {
            hir::ExprKind::ResultCtor { variant, value } => {
                let (ok, err) = self.result_sides(expr.ty);
                match variant {
                    Variant::Ok => {
                        self.ins(Instruction::I32Const(0));
                        self.expr(func, value);
                        self.push_zero(err);
                    }
                    Variant::Err => {
                        self.ins(Instruction::I32Const(1));
                        self.push_zero(ok);
                        self.expr(func, value);
                    }
                }
            }
            hir::ExprKind::IsVariant {
                value,
                variant,
                negated,
            } => {
                let spilled = self.spill_expr(func, value);
                self.result_is(&spilled, *variant);
                if *negated {
                    self.ins(Instruction::I32Eqz);
                }
            }
            hir::ExprKind::ResultPayload { value, variant } => {
                let spilled = self.spill_expr(func, value);
                let part = self.result_part(value.ty, &spilled, *variant);
                self.push_locals(&part);
            }
            hir::ExprKind::Propagate { value, kind } => self.propagate(func, value, *kind),
            hir::ExprKind::ResultUnwrap {
                value,
                expected,
                message,
            } => self.result_unwrap(func, value, *expected, message.as_deref()),
            // Both sides are evaluated (the default eagerly, like every
            // argument), then each wasm value is chosen by the tag.
            hir::ExprKind::ResultUnwrapOr { value, default } => {
                let spilled = self.spill_expr(func, value);
                let fallback = self.spill_expr(func, default);
                let payload = self.result_part(value.ty, &spilled, Variant::Ok);
                for (ok, other) in payload.iter().zip(&fallback) {
                    self.ins(Instruction::LocalGet(*ok));
                    self.ins(Instruction::LocalGet(*other));
                    self.result_is(&spilled, Variant::Ok);
                    self.ins(Instruction::Select);
                }
            }
            hir::ExprKind::ParseNumber { kind, text } => self.parse_number(func, *kind, text),
            _ => {}
        }
    }

    /// `value?`: the payload, or a `return` of the `Err` (re-tagged as the
    /// function's own `Result`) or of `None`. `return` is stack-polymorphic,
    /// so whatever an enclosing expression left on the operand stack is
    /// discarded with it.
    fn propagate(&mut self, func: &'p hir::Function, value: &hir::Expr, kind: hir::PropagateKind) {
        let ty = value.ty;
        let spilled = self.spill_expr(func, value);
        match kind {
            hir::PropagateKind::Result => {
                self.result_is(&spilled, Variant::Err);
                self.open_if(BlockType::Empty);
                self.ins(Instruction::I32Const(1));
                self.push_zero(self.result_sides(func.ret).0);
                let error = self.result_part(ty, &spilled, Variant::Err);
                self.push_locals(&error);
                self.ins(Instruction::Return);
                self.end();
                let payload = self.result_part(ty, &spilled, Variant::Ok);
                self.push_locals(&payload);
            }
            hir::PropagateKind::Optional => {
                self.optional_present(ty, &spilled);
                self.ins(Instruction::I32Eqz);
                self.open_if(BlockType::Empty);
                self.push_zero(func.ret);
                self.ins(Instruction::Return);
                self.end();
                let payload = usize::from(self.types.is_tagged_optional(ty));
                self.push_locals(&spilled[payload..]);
            }
        }
    }

    /// `r.unwrap()`, `r.expect(msg)`, `r.unwrap_err()`: the `expected`
    /// payload, or a panic naming the other one.
    fn result_unwrap(
        &mut self,
        func: &'p hir::Function,
        value: &hir::Expr,
        expected: Variant,
        message: Option<&hir::Expr>,
    ) {
        let ty = value.ty;
        let spilled = self.spill_expr(func, value);
        let message = message.map(|m| self.spill_expr(func, m));
        self.result_is(&spilled, expected);
        self.ins(Instruction::I32Eqz);
        self.open_if(BlockType::Empty);
        self.call_rt(Rt::ReprBegin);
        match &message {
            Some(message) => {
                self.print_value(TypeId::STR, message, false);
                self.print_raw(": ");
            }
            None if expected == Variant::Ok => self.print_raw("called unwrap() on an Err value: "),
            None => self.print_raw("called unwrap_err() on an Ok value: "),
        }
        self.print_payload(ty, &spilled, other_variant(expected));
        self.call_rt(Rt::ReprEnd);
        self.panic_with_str();
        self.end();
        let payload = self.result_part(ty, &spilled, expected);
        self.push_locals(&payload);
    }

    /// Calls `ty_panic` with the bytes of the `str` on top of the stack.
    fn panic_with_str(&mut self) {
        let text = self.scratch(ValType::I32);
        self.ins(Instruction::LocalSet(text));
        self.str_parts(text);
        self.call_rt(Rt::Panic);
        self.ins(Instruction::Unreachable);
    }

    /// `panic(msg)`: the runtime flushes stdout, writes `panic: <msg>` and
    /// exits with code 101.
    pub(crate) fn emit_panic_stmt(&mut self, func: &'p hir::Function, message: &hir::Expr) {
        self.expr(func, message);
        self.panic_with_str();
    }

    /// `std.process.exit(code)`: checks range, flushes stdout, and exits
    /// (RFC-0010 §4.3, §4.12 #5).
    pub(crate) fn emit_process_exit_stmt(&mut self, func: &'p hir::Function, code: &hir::Expr) {
        self.expr(func, code);
        self.call_rt(Rt::ProcessExit);
        self.ins(Instruction::Unreachable);
    }

    // -- printing and equality ------------------------------------------------

    /// Writes the `variant` payload of a spilled `Result` as it appears
    /// inside a container: a unit payload is `None`.
    fn print_payload(&mut self, ty: TypeId, value: &[u32], variant: Variant) {
        let payload_ty = self.result_payload_ty(ty, variant);
        if payload_ty == TypeId::UNIT {
            self.print_raw("None");
            return;
        }
        let payload = self.result_part(ty, value, variant);
        self.print_value(payload_ty, &payload, true);
    }

    /// `Ok(<payload>)` / `Err(<payload>)`, the payload in container form.
    pub(crate) fn print_result(&mut self, ty: TypeId, value: &[u32]) {
        self.result_is(value, Variant::Ok);
        self.open_if(BlockType::Empty);
        self.print_raw("Ok(");
        self.print_payload(ty, value, Variant::Ok);
        self.print_raw(")");
        self.else_();
        self.print_raw("Err(");
        self.print_payload(ty, value, Variant::Err);
        self.print_raw(")");
        self.end();
    }

    /// `a == b` on two spilled `Result`s: the same tag, then equal active
    /// payloads. The inactive payloads are never compared.
    pub(crate) fn results_equal(&mut self, ty: TypeId, lhs: &[u32], rhs: &[u32]) {
        self.ins(Instruction::LocalGet(lhs[0]));
        self.ins(Instruction::LocalGet(rhs[0]));
        self.ins(Instruction::I32Eq);
        self.open_if(BlockType::Result(ValType::I32));
        self.result_is(lhs, Variant::Ok);
        self.open_if(BlockType::Result(ValType::I32));
        self.payloads_equal(ty, lhs, rhs, Variant::Ok);
        self.else_();
        self.payloads_equal(ty, lhs, rhs, Variant::Err);
        self.end();
        self.else_();
        self.ins(Instruction::I32Const(0));
        self.end();
    }

    /// Pushes whether the `variant` payloads of two spilled `Result`s are
    /// equal; two unit payloads always are.
    fn payloads_equal(&mut self, ty: TypeId, lhs: &[u32], rhs: &[u32], variant: Variant) {
        let payload_ty = self.result_payload_ty(ty, variant);
        if payload_ty == TypeId::UNIT {
            self.ins(Instruction::I32Const(1));
            return;
        }
        let a = self.result_part(ty, lhs, variant);
        let b = self.result_part(ty, rhs, variant);
        self.values_equal(payload_ty, &a, &b);
    }

    // -- `int.parse` / `float.parse` ------------------------------------------

    /// Whether the program calls `.parse` or any fallible standard library
    /// function, and so needs the scratch cell `_start` allocates
    /// (RFC-0006 §4.8 #2).
    pub(crate) fn uses_parse(&self) -> bool {
        [
            Rt::IntParse,
            Rt::FloatParse,
            Rt::IoReadStdin,
            Rt::IoReadStdinBytes,
            Rt::IoReadLine,
            Rt::FsReadText,
            Rt::FsReadBytes,
            Rt::FsListDir,
            Rt::BytesDecode,
        ]
        .iter()
        .any(|rt| self.used_rt.contains(rt))
    }

    /// Allocates the 8-byte `.parse` scratch cell into its global.
    pub(crate) fn alloc_parse_cell(&mut self) {
        self.ins(Instruction::I32Const(PARSE_CELL_SIZE));
        self.call_rt(Rt::AllocAtomic);
        self.ins(Instruction::GlobalSet(PARSE_CELL));
    }

    /// `int.parse(s)` / `float.parse(s)`: the runtime writes the number into
    /// the scratch cell and returns 0, or returns a static error `str` and
    /// leaves the cell at the zero stored first (RFC-0004 §4.6 #3).
    fn parse_number(&mut self, func: &'p hir::Function, kind: hir::NumberKind, text: &hir::Expr) {
        let (rt, zero, load) = match kind {
            hir::NumberKind::Int => (
                Rt::IntParse,
                Instruction::I64Store(CELL),
                Instruction::I64Load(CELL),
            ),
            hir::NumberKind::Float => (
                Rt::FloatParse,
                Instruction::F64Store(CELL),
                Instruction::F64Load(CELL),
            ),
        };
        let string = self.spill_expr(func, text);
        self.ins(Instruction::GlobalGet(PARSE_CELL));
        self.ins(match kind {
            hir::NumberKind::Int => Instruction::I64Const(0),
            hir::NumberKind::Float => Instruction::F64Const(0.0.into()),
        });
        self.ins(zero);
        self.push_locals(&string);
        self.fallible_call(rt, load);
    }

    /// Calls the fallible runtime function `rt` with the scratch cell as its
    /// last argument, then pushes the `Result` (RFC-0004 §4.6 #3, RFC-0006
    /// §4.8 #2): the tag, the payload read from the cell with `load`, and the
    /// error pointer the call returned.
    fn fallible_call(&mut self, rt: Rt, load: Instruction<'static>) {
        self.ins(Instruction::GlobalGet(PARSE_CELL));
        self.call_rt(rt);
        let error = self.scratch(ValType::I32);
        self.ins(Instruction::LocalSet(error));
        self.ins(Instruction::LocalGet(error));
        self.ins(Instruction::I32Const(0));
        self.ins(Instruction::I32Ne);
        self.ins(Instruction::GlobalGet(PARSE_CELL));
        self.ins(load);
        self.ins(Instruction::LocalGet(error));
    }

    /// Calls a fallible runtime function `rt(arg, out_ptr) -> err_ptr` whose
    /// `Ok` payload is a pointer written to `*out_ptr`.
    pub(crate) fn fallible_ptr_call(&mut self, rt: Rt, operand: u32) {
        self.ins(Instruction::GlobalGet(PARSE_CELL));
        self.ins(Instruction::I32Const(0));
        self.ins(Instruction::I32Store(CELL_PTR));
        self.ins(Instruction::LocalGet(operand));
        self.fallible_call(rt, Instruction::I32Load(CELL_PTR));
    }

    /// A call to a standard library function (RFC-0006 §4.8, RFC-0010 §4.12 #3,
    /// RFC-0013 §4.8 #2, §4.9 #1).
    pub(crate) fn std_call(
        &mut self,
        func: &'p hir::Function,
        std_fn: hir::StdFn,
        args: &[hir::Expr],
        ty: TypeId,
    ) {
        match std_fn {
            hir::StdFn::IoWrite | hir::StdFn::IoWriteErr => {
                let arg = &args[0];
                let slot = self.spill_expr(func, arg)[0];
                self.push_bytes_arg_parts(arg.ty, slot);
                self.call_rt(if std_fn == hir::StdFn::IoWrite {
                    Rt::IoWrite
                } else {
                    Rt::IoWriteErr
                });
            }
            hir::StdFn::IoFlush => self.call_rt(Rt::FlushStdout),
            hir::StdFn::TimeTime => {
                self.ins(Instruction::I32Const(0));
                self.call_rt(Rt::TimeSecs);
            }
            hir::StdFn::TimeMonotonic => {
                self.ins(Instruction::I32Const(1));
                self.call_rt(Rt::TimeSecs);
            }
            hir::StdFn::TimeTimeNs => {
                self.ins(Instruction::I32Const(0));
                self.call_rt(Rt::TimeNs);
            }
            hir::StdFn::TimeMonotonicNs => {
                self.ins(Instruction::I32Const(1));
                self.call_rt(Rt::TimeNs);
            }
            // Invariant: sema lowers `std.process.exit` exclusively to
            // `hir::Stmt::ProcessExit` (`sema/src/stdlib.rs`), never to
            // `hir::ExprKind::StdCall`; no-op without panicking.
            hir::StdFn::ProcessExit => {}
            hir::StdFn::EnvArgs => self.std_ptr_call(func, args, Rt::EnvArgs, false),
            hir::StdFn::EnvGet => self.std_ptr_call(func, args, Rt::EnvGet, false),
            hir::StdFn::IoReadStdin => self.std_ptr_call(func, args, Rt::IoReadStdin, true),
            hir::StdFn::IoReadStdinBytes => {
                self.std_ptr_call(func, args, Rt::IoReadStdinBytes, true);
            }
            hir::StdFn::IoReadLine => self.std_ptr_call(func, args, Rt::IoReadLine, true),
            hir::StdFn::FsReadText => self.std_ptr_call(func, args, Rt::FsReadText, true),
            hir::StdFn::FsReadBytes => self.std_ptr_call(func, args, Rt::FsReadBytes, true),
            hir::StdFn::FsWriteText | hir::StdFn::FsWriteBytes => {
                self.std_fs_write(func, &args[0], &args[1]);
            }
            hir::StdFn::FsListDir => self.std_ptr_call(func, args, Rt::FsListDir, true),
            hir::StdFn::FsExists | hir::StdFn::FsIsFile | hir::StdFn::FsIsDir => {
                self.std_fs_kind(func, &args[0], std_fn);
            }
            hir::StdFn::SignalCatchShutdown
            | hir::StdFn::SignalShutdownRequested
            | hir::StdFn::Net(_)
            | hir::StdFn::Process(_)
            | hir::StdFn::FsCreateDirAll
            | hir::StdFn::FsRemoveFile
            | hir::StdFn::FsRemoveDirAll
            | hir::StdFn::FsMakeTempDir
            | hir::StdFn::FsCanonicalize
            | hir::StdFn::EnvCurrentExe => {
                self.record_native_only_std_error(std_fn, ty);
            }
            hir::StdFn::IoErrorMessage => self.std_ptr_call(func, args, Rt::IoErrorMessage, false),
            hir::StdFn::IoErrorWouldBlock => self.std_io_error_kind_eq(func, &args[0], 7),
            hir::StdFn::IoErrorNotFound => self.std_io_error_kind_eq(func, &args[0], 1),
        }
    }

    fn std_io_error_kind_eq(&mut self, func: &'p hir::Function, err_arg: &hir::Expr, kind: i64) {
        self.expr(func, err_arg);
        self.ins(Instruction::I64Load(IO_ERROR_KIND));
        self.ins(Instruction::I64Const(kind));
        self.ins(Instruction::I64Eq);
    }

    fn std_fs_write(
        &mut self,
        func: &'p hir::Function,
        path_arg: &hir::Expr,
        data_arg: &hir::Expr,
    ) {
        let path = self.spill_expr(func, path_arg)[0];
        let data = self.spill_expr(func, data_arg)[0];
        self.ins(Instruction::LocalGet(path));
        self.push_bytes_arg_parts(data_arg.ty, data);
        self.call_rt(Rt::FsWrite);
        let err = self.scratch(ValType::I32);
        self.ins(Instruction::LocalSet(err));
        self.ins(Instruction::LocalGet(err));
        self.ins(Instruction::I32Const(0));
        self.ins(Instruction::I32Ne);
        self.ins(Instruction::LocalGet(err));
    }

    fn std_fs_kind(&mut self, func: &'p hir::Function, path_arg: &hir::Expr, std_fn: hir::StdFn) {
        self.expr(func, path_arg);
        self.call_rt(Rt::FsKind);
        match std_fn {
            hir::StdFn::FsExists => {
                self.ins(Instruction::I32Const(0));
                self.ins(Instruction::I32Ne);
            }
            hir::StdFn::FsIsFile => {
                self.ins(Instruction::I32Const(1));
                self.ins(Instruction::I32Eq);
            }
            _ => {
                self.ins(Instruction::I32Const(2));
                self.ins(Instruction::I32Eq);
            }
        }
    }

    fn record_native_only_std_error(&mut self, std_fn: hir::StdFn, ty: TypeId) {
        if self.native_only_error.is_none() {
            let display = std_fn
                .qualified_name()
                .strip_prefix("std.")
                .unwrap_or(std_fn.qualified_name());
            let help = crate::native_only_help(
                hir::NativeOnlyKind::StdVirtual,
                std_fn.module(),
                crate::NativeOnlyContext::Cli { entry: "<file>" },
            );
            self.native_only_error = Some(format!(
                "error: `{display}` is only available on the native target\nhelp: {help}",
            ));
        }
        self.push_zero(ty);
    }

    fn std_ptr_call(
        &mut self,
        func: &'p hir::Function,
        args: &[hir::Expr],
        rt: Rt,
        fallible: bool,
    ) {
        if !fallible {
            for arg in args {
                self.expr(func, arg);
            }
            self.call_rt(rt);
            return;
        }
        let operands: Vec<Vec<u32>> = args.iter().map(|arg| self.spill_expr(func, arg)).collect();
        self.ins(Instruction::GlobalGet(PARSE_CELL));
        self.ins(Instruction::I32Const(0));
        self.ins(Instruction::I32Store(CELL_PTR));
        for operand in &operands {
            self.push_locals(operand);
        }
        self.fallible_call(rt, Instruction::I32Load(CELL_PTR));
    }

    // -- entry point ----------------------------------------------------------

    /// The `_start` tail of a program whose `main` returns `Result<None, E>`:
    /// an `Ok` exits with code 0, an `Err` hands `repr(e)` to
    /// `ty_main_error`, which writes `error: <repr>` to stderr and exits with
    /// code 1 through `host_exit`.
    pub(crate) fn emit_result_main(&mut self, ret: TypeId) {
        let main = USER_CALL_BASE + self.program.main.index() as u32;
        self.ins(Instruction::Call(main));
        let value = self.spill(ret);
        self.result_is(&value, Variant::Ok);
        self.open_if(BlockType::Empty);
        self.ins(Instruction::I32Const(0));
        self.call_rt(Rt::Exit);
        self.ins(Instruction::Unreachable);
        self.end();
        self.call_rt(Rt::ReprBegin);
        self.print_payload(ret, &value, Variant::Err);
        self.call_rt(Rt::ReprEnd);
        let text = self.scratch(ValType::I32);
        self.ins(Instruction::LocalSet(text));
        self.str_parts(text);
        self.call_rt(Rt::MainError);
        self.ins(Instruction::Unreachable);
    }
}

/// The variant that is not `variant`.
fn other_variant(variant: Variant) -> Variant {
    match variant {
        Variant::Ok => Variant::Err,
        Variant::Err => Variant::Ok,
    }
}
