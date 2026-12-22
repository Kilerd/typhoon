//! `Result<T, E>` (RFC-0004 §4.7): a first-class aggregate
//! `{ i8 tag, S(T), S(E) }` with the unit payloads omitted, tag `0` for `Ok`
//! and `1` for `Err`, the inactive payload zero-filled; `?`, the methods,
//! `int.parse` / `float.parse`, `panic(msg)` and the entry glue of a `main`
//! returning `Result<None, E>`.

use std::fmt::Write;

use typhoon_sema::hir::{self, Variant};
use typhoon_sema::types::{Type, TypeId};

use super::Emitter;

impl<'p> Emitter<'p> {
    // -- layout -------------------------------------------------------------

    /// The aggregate index of the `variant` payload of the `Result` type
    /// `ty`, or `None` when that payload is unit and has no field.
    fn result_field(&self, ty: TypeId, variant: Variant) -> Option<u32> {
        let (ok, err) = self.types.as_result(ty)?;
        match variant {
            Variant::Ok => (ok != TypeId::UNIT).then_some(1),
            Variant::Err => (err != TypeId::UNIT).then_some(if ok == TypeId::UNIT { 1 } else { 2 }),
        }
    }

    /// The type of the `variant` payload of the `Result` type `ty`.
    fn result_payload_ty(&self, ty: TypeId, variant: Variant) -> TypeId {
        match (self.types.as_result(ty), variant) {
            (Some((ok, _)), Variant::Ok) => ok,
            (Some((_, err)), Variant::Err) => err,
            (None, _) => TypeId::UNIT,
        }
    }

    /// The LLVM struct of `Result<ok, err>`.
    pub(super) fn result_llvm_ty(&self, ok: TypeId, err: TypeId) -> String {
        let mut members = vec!["i8".to_string()];
        members.extend(
            [ok, err]
                .into_iter()
                .filter(|p| *p != TypeId::UNIT)
                .map(|p| self.store_ty(p)),
        );
        format!("{{ {} }}", members.join(", "))
    }

    /// The members of the struct of `Result<ok, err>`, for its size; the
    /// `i8` tag is laid out like a `bool`.
    pub(super) fn result_members(ok: TypeId, err: TypeId) -> Vec<TypeId> {
        let mut members = vec![TypeId::BOOL];
        members.extend([ok, err].into_iter().filter(|p| *p != TypeId::UNIT));
        members
    }

    // -- values -------------------------------------------------------------

    /// `Ok(payload)` / `Err(payload)` of the `Result` type `ty`, the other
    /// payload zero-filled.
    fn result_new(&mut self, ty: TypeId, variant: Variant, payload: &str) -> String {
        let llvm = self.llvm_ty(ty);
        let mut acc = "zeroinitializer".to_string();
        if variant == Variant::Err {
            let tagged = self.fresh();
            self.emit(&format!("{tagged} = insertvalue {llvm} {acc}, i8 1, 0"));
            acc = tagged;
        }
        if let Some(index) = self.result_field(ty, variant) {
            let payload_ty = self.result_payload_ty(ty, variant);
            let value = self.widen(payload_ty, payload);
            let out = self.fresh();
            self.emit(&format!(
                "{out} = insertvalue {llvm} {acc}, {} {value}, {index}",
                self.store_ty(payload_ty)
            ));
            acc = out;
        }
        acc
    }

    /// Whether the `Result` `value` of type `ty` holds `variant`, as an `i1`.
    fn result_is(&mut self, ty: TypeId, value: &str, variant: Variant) -> String {
        let llvm = self.llvm_ty(ty);
        let tag = self.fresh();
        self.emit(&format!("{tag} = extractvalue {llvm} {value}, 0"));
        let want = if variant == Variant::Ok { "0" } else { "1" };
        self.binop("icmp eq", "i8", &tag, want)
    }

    /// The `variant` payload of the `Result` `value`; empty for a unit one.
    fn result_payload(&mut self, ty: TypeId, value: &str, variant: Variant) -> String {
        let Some(index) = self.result_field(ty, variant) else {
            return String::new();
        };
        let llvm = self.llvm_ty(ty);
        let raw = self.fresh();
        self.emit(&format!("{raw} = extractvalue {llvm} {value}, {index}"));
        if self.types.get(self.result_payload_ty(ty, variant)) == Type::Bool {
            let out = self.fresh();
            self.emit(&format!("{out} = trunc i8 {raw} to i1"));
            return out;
        }
        raw
    }

    /// Lowers the `Result` expressions of [`hir::ExprKind`].
    pub(super) fn result_expr(&mut self, func: &'p hir::Function, expr: &hir::Expr) -> String {
        match &expr.kind {
            hir::ExprKind::ResultCtor { variant, value } => {
                let payload = self.expr(func, value);
                self.result_new(expr.ty, *variant, &payload)
            }
            hir::ExprKind::IsVariant {
                value,
                variant,
                negated,
            } => {
                let ty = value.ty;
                let value = self.expr(func, value);
                let holds = self.result_is(ty, &value, *variant);
                if *negated {
                    return self.binop("xor", "i1", &holds, "true");
                }
                holds
            }
            hir::ExprKind::ResultPayload { value, variant } => {
                let ty = value.ty;
                let value = self.expr(func, value);
                self.result_payload(ty, &value, *variant)
            }
            hir::ExprKind::Propagate { value, kind } => self.propagate(func, value, *kind),
            hir::ExprKind::ResultUnwrap {
                value,
                expected,
                message,
            } => self.result_unwrap(func, value, *expected, message.as_deref()),
            hir::ExprKind::ResultUnwrapOr { value, default } => {
                let ty = value.ty;
                let value = self.expr(func, value);
                let default = self.expr(func, default);
                if expr.ty == TypeId::UNIT {
                    return String::new();
                }
                let is_ok = self.result_is(ty, &value, Variant::Ok);
                let payload = self.result_payload(ty, &value, Variant::Ok);
                let out = self.fresh();
                self.emit(&format!(
                    "{out} = select i1 {is_ok}, {llvm} {payload}, {llvm} {default}",
                    llvm = self.llvm_ty(expr.ty)
                ));
                out
            }
            hir::ExprKind::ParseNumber { kind, text } => {
                self.parse_number(func, *kind, text, expr.ty)
            }
            _ => String::new(),
        }
    }

    /// `value?`: the payload, or a return of the `Err` (re-tagged as the
    /// function's own `Result`) or of `None`, through the function's one
    /// return path.
    fn propagate(
        &mut self,
        func: &'p hir::Function,
        value: &hir::Expr,
        kind: hir::PropagateKind,
    ) -> String {
        let ty = value.ty;
        let operand = self.expr(func, value);
        let fail = self.fresh_label("prop.err");
        let pass = self.fresh_label("prop.ok");
        match kind {
            hir::PropagateKind::Result => {
                let failed = self.result_is(ty, &operand, Variant::Err);
                self.cond_br(&failed, &fail, &pass);
                self.start_block(&fail);
                let error = self.result_payload(ty, &operand, Variant::Err);
                let returned = self.result_new(func.ret, Variant::Err, &error);
                self.emit_return(func.ret, Some(&returned));
                self.start_block(&pass);
                self.result_payload(ty, &operand, Variant::Ok)
            }
            hir::PropagateKind::Optional => {
                let present = self.optional_present(ty, &operand);
                self.cond_br(&present, &pass, &fail);
                self.start_block(&fail);
                let none = if self.types.is_tagged_optional(func.ret) {
                    "zeroinitializer"
                } else {
                    "null"
                };
                self.emit_return(func.ret, Some(none));
                self.start_block(&pass);
                self.optional_payload(ty, &operand)
            }
        }
    }

    /// `ret` of the current function; every `return` and every `?` exits
    /// through here.
    pub(super) fn emit_return(&mut self, ret: TypeId, value: Option<&str>) {
        match value {
            Some(value) => {
                let ty = self.llvm_ty(ret);
                self.emit(&format!("ret {ty} {value}"));
            }
            None => self.emit("ret void"),
        }
        self.terminated = true;
    }

    /// `r.unwrap()`, `r.expect(msg)`, `r.unwrap_err()`: the `expected`
    /// payload, or a panic naming the other one.
    fn result_unwrap(
        &mut self,
        func: &'p hir::Function,
        value: &hir::Expr,
        expected: Variant,
        message: Option<&hir::Expr>,
    ) -> String {
        let ty = value.ty;
        let operand = self.expr(func, value);
        let message = message.map(|m| self.expr(func, m));
        let holds = self.result_is(ty, &operand, expected);
        let fail = self.fresh_label("unwrap.fail");
        let pass = self.fresh_label("unwrap.ok");
        self.cond_br(&holds, &pass, &fail);
        self.start_block(&fail);
        self.capture_begin();
        match &message {
            Some(message) => {
                self.print_value(TypeId::STR, message, false);
                self.print_raw(": ");
            }
            None if expected == Variant::Ok => self.print_raw("called unwrap() on an Err value: "),
            None => self.print_raw("called unwrap_err() on an Ok value: "),
        }
        let other = other_variant(expected);
        self.print_payload(ty, &operand, other);
        let text = self.capture_end();
        self.panic_with(&text);
        self.start_block(&pass);
        self.result_payload(ty, &operand, expected)
    }

    /// Writes the `variant` payload of a `Result` as it appears inside a
    /// container: a unit payload is `None`.
    fn print_payload(&mut self, ty: TypeId, value: &str, variant: Variant) {
        let payload_ty = self.result_payload_ty(ty, variant);
        if payload_ty == TypeId::UNIT {
            self.print_raw("None");
            return;
        }
        let payload = self.result_payload(ty, value, variant);
        self.print_value(payload_ty, &payload, true);
    }

    /// `Ok(<payload>)` / `Err(<payload>)`, the payload in container form.
    pub(super) fn print_result(&mut self, ty: TypeId, value: &str) {
        let is_ok = self.result_is(ty, value, Variant::Ok);
        let ok = self.fresh_label("print.ok");
        let err = self.fresh_label("print.err");
        let end = self.fresh_label("print.end");
        self.cond_br(&is_ok, &ok, &err);
        for (label, variant) in [(ok, Variant::Ok), (err, Variant::Err)] {
            self.start_block(&label);
            self.print_raw(if variant == Variant::Ok {
                "Ok("
            } else {
                "Err("
            });
            self.print_payload(ty, value, variant);
            self.print_raw(")");
            self.br(&end);
        }
        self.start_block(&end);
    }

    /// `a == b` on two `Result`s: the same tag, then equal active payloads.
    /// The inactive payloads are never compared: they are zero-filled.
    pub(super) fn results_equal(&mut self, ty: TypeId, lhs: &str, rhs: &str) -> String {
        let result = self.scratch("i1", 1);
        self.emit(&format!("store i1 false, ptr {result}, align 1"));
        let llvm = self.llvm_ty(ty);
        let a = self.fresh();
        let b = self.fresh();
        self.emit(&format!("{a} = extractvalue {llvm} {lhs}, 0"));
        self.emit(&format!("{b} = extractvalue {llvm} {rhs}, 0"));
        let same = self.binop("icmp eq", "i8", &a, &b);
        let compare = self.fresh_label("res.eq");
        let end = self.fresh_label("res.end");
        self.cond_br(&same, &compare, &end);
        self.start_block(&compare);
        let is_ok = self.binop("icmp eq", "i8", &a, "0");
        let ok = self.fresh_label("res.ok");
        let err = self.fresh_label("res.err");
        self.cond_br(&is_ok, &ok, &err);
        for (label, variant) in [(ok, Variant::Ok), (err, Variant::Err)] {
            self.start_block(&label);
            let payload_ty = self.result_payload_ty(ty, variant);
            let eq = if payload_ty == TypeId::UNIT {
                "true".to_string()
            } else {
                let x = self.result_payload(ty, lhs, variant);
                let y = self.result_payload(ty, rhs, variant);
                self.values_equal(payload_ty, &x, &y)
            };
            self.emit(&format!("store i1 {eq}, ptr {result}, align 1"));
            self.br(&end);
        }
        self.start_block(&end);
        let out = self.fresh();
        self.emit(&format!("{out} = load i1, ptr {result}, align 1"));
        out
    }

    /// `int.parse(s)` / `float.parse(s)`: the runtime writes the number
    /// into an entry-block slot and returns null, or returns a static error
    /// `str` and leaves the slot at its zero (RFC-0004 §4.6 #3).
    fn parse_number(
        &mut self,
        func: &'p hir::Function,
        kind: hir::NumberKind,
        text: &hir::Expr,
        ty: TypeId,
    ) -> String {
        let text = self.expr(func, text);
        let (number, zero, entry) = match kind {
            hir::NumberKind::Int => ("i64", "0", "ty_int_parse"),
            hir::NumberKind::Float => ("double", "0.0", "ty_float_parse"),
        };
        self.decls.insert(match kind {
            hir::NumberKind::Int => "declare ptr @ty_int_parse(ptr, ptr) nounwind",
            hir::NumberKind::Float => "declare ptr @ty_float_parse(ptr, ptr) nounwind",
        });
        let slot = self.scratch(number, 8);
        self.emit(&format!("store {number} {zero}, ptr {slot}, align 8"));
        let error = self.fresh();
        self.emit(&format!(
            "{error} = call ptr @{entry}(ptr {text}, ptr {slot})"
        ));
        self.fallible_result(ty, number, &slot, error)
    }

    /// The `Result` of a fallible runtime call (RFC-0004 §4.6 #3, RFC-0006
    /// §4.8 #2): `Err` with the `error` pointer when it is not null, and
    /// otherwise `Ok` with the `payload`-typed value the runtime wrote to
    /// `slot`, which still holds the zero stored before the call on an `Err`.
    pub(super) fn fallible_result(
        &mut self,
        ty: TypeId,
        payload: &str,
        slot: &str,
        error: String,
    ) -> String {
        let failed = self.binop("icmp ne", "ptr", &error, "null");
        let value = self.fresh();
        self.emit(&format!("{value} = load {payload}, ptr {slot}, align 8"));
        let llvm = self.llvm_ty(ty);
        let tag = self.fresh();
        self.emit(&format!("{tag} = zext i1 {failed} to i8"));
        let mut acc = "poison".to_string();
        for (index, (ty, operand)) in [("i8", tag), (payload, value), ("ptr", error)]
            .into_iter()
            .enumerate()
        {
            let out = self.fresh();
            self.emit(&format!(
                "{out} = insertvalue {llvm} {acc}, {ty} {operand}, {index}"
            ));
            acc = out;
        }
        acc
    }

    /// A call to a standard library function (RFC-0006 §4.8, RFC-0010 §4.12 #3).
    pub(super) fn std_call(
        &mut self,
        func: &'p hir::Function,
        std_fn: hir::StdFn,
        args: &[hir::Expr],
        ty: TypeId,
    ) -> String {
        match plan_std_call(std_fn) {
            StdCallPlan::IoWrite { stderr } => self.std_io_write(func, &args[0], stderr),
            StdCallPlan::IoErrorKindEq(expected) => {
                self.std_io_error_kind_eq(func, &args[0], expected)
            }
            StdCallPlan::Void { decl, symbol } => self.std_void_call(func, args, decl, symbol),
            StdCallPlan::FallibleUnit { decl, symbol } => {
                self.std_fallible_unit_call(func, args, ty, decl, symbol)
            }
            StdCallPlan::Bool { decl, symbol } => {
                self.decls.insert(decl);
                let raw = self.fresh();
                self.emit(&format!("{raw} = call i8 @{symbol}()"));
                self.binop("icmp ne", "i8", &raw, "0")
            }
            StdCallPlan::FsWrite => self.std_fs_write(func, &args[0], &args[1], ty),
            StdCallPlan::FsKind(cmp) => self.std_fs_kind(func, &args[0], cmp),
            StdCallPlan::TimeSecs(clock) => self.std_time_secs(clock),
            StdCallPlan::TimeNs(clock) => self.std_time_ns(clock),
            StdCallPlan::Net(net_fn) => self.emit_net_call(func, net_fn, args, ty),
            StdCallPlan::Process(proc_fn) => self.emit_process_call(func, proc_fn, args, ty),
            // Invariant: sema lowers `std.process.exit` exclusively to
            // `hir::Stmt::ProcessExit` (`sema/src/stdlib.rs`), never to
            // `hir::ExprKind::StdCall`; return empty without panicking.
            StdCallPlan::NoValue => String::new(),
            StdCallPlan::Ptr {
                decl,
                symbol,
                fallible,
                uses_env_args,
            } => {
                if uses_env_args {
                    self.uses_env_args = true;
                }
                let ret = if fallible {
                    PtrCallReturn::Fallible(ty)
                } else {
                    PtrCallReturn::Direct
                };
                self.std_ptr_call(func, args, PtrCallSpec { decl, symbol, ret })
            }
        }
    }

    fn std_fs_write(
        &mut self,
        func: &'p hir::Function,
        path_arg: &hir::Expr,
        data_arg: &hir::Expr,
        ty: TypeId,
    ) -> String {
        let path = self.expr(func, path_arg);
        let data = self.expr(func, data_arg);
        let (ptr, len) = self.bytes_arg_parts(data_arg.ty, &data);
        self.decls
            .insert("declare ptr @ty_fs_write(ptr, ptr nocapture readonly, i64) nounwind");
        let error = self.fresh();
        self.emit(&format!(
            "{error} = call ptr @ty_fs_write(ptr {path}, ptr {ptr}, i64 {len})"
        ));
        self.fallible_unit_result(ty, error)
    }

    /// Packs a `Result<None, IoError>` returned directly as null (`Ok`) or an
    /// error pointer (`Err`) without an `out` slot (RFC-0010 §4.12 #3,
    /// RFC-0013 §4.9 #2).
    pub(super) fn fallible_unit_result(&mut self, ty: TypeId, error: String) -> String {
        let failed = self.binop("icmp ne", "ptr", &error, "null");
        let tag = self.fresh();
        self.emit(&format!("{tag} = zext i1 {failed} to i8"));
        let llvm = self.llvm_ty(ty);
        let r0 = self.fresh();
        self.emit(&format!("{r0} = insertvalue {llvm} poison, i8 {tag}, 0"));
        let r1 = self.fresh();
        self.emit(&format!("{r1} = insertvalue {llvm} {r0}, ptr {error}, 1"));
        r1
    }

    /// Inline `IoError.would_block()` / `IoError.not_found()`: loads
    /// `TyIoError.kind` at offset 0 and compares with `expected`
    /// (RFC-0013 §4.9 #1, RFC-0017 §4.7 #4).
    fn std_io_error_kind_eq(
        &mut self,
        func: &'p hir::Function,
        err_arg: &hir::Expr,
        expected: i64,
    ) -> String {
        let err = self.expr(func, err_arg);
        let kind = self.fresh();
        self.emit(&format!("{kind} = load i64, ptr {err}, align 8"));
        self.binop("icmp eq", "i64", &kind, &expected.to_string())
    }

    pub(super) fn std_void_call(
        &mut self,
        func: &'p hir::Function,
        args: &[hir::Expr],
        decl: &'static str,
        symbol: &str,
    ) -> String {
        self.decls.insert(decl);
        let operands: Vec<String> = args
            .iter()
            .map(|arg| format!("ptr {}", self.expr(func, arg)))
            .collect();
        self.emit(&format!("call void @{symbol}({})", operands.join(", ")));
        String::new()
    }

    pub(super) fn std_fallible_unit_call(
        &mut self,
        func: &'p hir::Function,
        args: &[hir::Expr],
        ty: TypeId,
        decl: &'static str,
        symbol: &str,
    ) -> String {
        self.decls.insert(decl);
        let operands: Vec<String> = args
            .iter()
            .map(|arg| format!("ptr {}", self.expr(func, arg)))
            .collect();
        let error = self.fresh();
        self.emit(&format!(
            "{error} = call ptr @{symbol}({})",
            operands.join(", ")
        ));
        self.fallible_unit_result(ty, error)
    }

    fn std_fs_kind(
        &mut self,
        func: &'p hir::Function,
        path_arg: &hir::Expr,
        cmp: FsKindCmp,
    ) -> String {
        let path = self.expr(func, path_arg);
        self.decls.insert("declare i32 @ty_fs_kind(ptr) nounwind");
        let kind = self.fresh();
        self.emit(&format!("{kind} = call i32 @ty_fs_kind(ptr {path})"));
        match cmp {
            FsKindCmp::Exists => self.binop("icmp ne", "i32", &kind, "0"),
            FsKindCmp::IsFile => self.binop("icmp eq", "i32", &kind, "1"),
            FsKindCmp::IsDir => self.binop("icmp eq", "i32", &kind, "2"),
        }
    }

    fn std_io_write(&mut self, func: &'p hir::Function, arg: &hir::Expr, stderr: bool) -> String {
        let value = self.expr(func, arg);
        let (data, len) = self.bytes_arg_parts(arg.ty, &value);
        let (decl, symbol) = if stderr {
            (
                "declare void @ty_io_write_err(ptr nocapture readonly, i64) nounwind",
                "ty_io_write_err",
            )
        } else {
            (
                "declare void @ty_io_write(ptr nocapture readonly, i64) nounwind",
                "ty_io_write",
            )
        };
        self.decls.insert(decl);
        self.emit(&format!("call void @{symbol}(ptr {data}, i64 {len})"));
        String::new()
    }

    fn std_time_secs(&mut self, clock: i32) -> String {
        self.decls
            .insert("declare double @ty_time_secs(i32) nounwind");
        let out = self.fresh();
        self.emit(&format!("{out} = call double @ty_time_secs(i32 {clock})"));
        out
    }

    fn std_time_ns(&mut self, clock: i32) -> String {
        self.decls.insert("declare i64 @ty_time_ns(i32) nounwind");
        let out = self.fresh();
        self.emit(&format!("{out} = call i64 @ty_time_ns(i32 {clock})"));
        out
    }

    pub(super) fn std_ptr_call(
        &mut self,
        func: &'p hir::Function,
        args: &[hir::Expr],
        spec: PtrCallSpec<'_>,
    ) -> String {
        self.decls.insert(spec.decl);
        let mut operands: Vec<String> = args
            .iter()
            .map(|arg| format!("ptr {}", self.expr(func, arg)))
            .collect();
        let fallible = match spec.ret {
            PtrCallReturn::Fallible(ty) => {
                let slot = self.scratch("ptr", 8);
                self.emit(&format!("store ptr null, ptr {slot}, align 8"));
                operands.push(format!("ptr {slot}"));
                Some((ty, slot))
            }
            PtrCallReturn::Direct => None,
        };
        let result = self.fresh();
        self.emit(&format!(
            "{result} = call ptr @{}({})",
            spec.symbol,
            operands.join(", ")
        ));
        match fallible {
            Some((ty, slot)) => self.fallible_result(ty, "ptr", &slot, result),
            None => result,
        }
    }

    /// `std.process.exit(code)`: checks range, flushes stdout, and exits
    /// (RFC-0010 §4.3, §4.12 #5).
    pub(super) fn emit_process_exit_stmt(&mut self, func: &'p hir::Function, code: &hir::Expr) {
        let value = self.expr(func, code);
        self.decls
            .insert("declare void @ty_process_exit(i64) noreturn nounwind");
        self.emit(&format!("call void @ty_process_exit(i64 {value})"));
        self.emit("unreachable");
        self.terminated = true;
    }

    /// `panic(msg)`: the runtime flushes stdout, writes `panic: <msg>` and
    /// exits with code 101.
    pub(super) fn emit_panic_stmt(&mut self, func: &'p hir::Function, message: &hir::Expr) {
        let text = self.expr(func, message);
        self.panic_with(&text);
    }

    /// Calls `ty_panic` with the bytes of the `str` `text`; the block ends.
    fn panic_with(&mut self, text: &str) {
        let (bytes, len) = self.str_parts(text);
        self.decls
            .insert("declare void @ty_panic(ptr, i64) noreturn nounwind");
        self.emit(&format!("call void @ty_panic(ptr {bytes}, i64 {len})"));
        self.emit("unreachable");
        self.terminated = true;
    }

    /// The C `main` of a program whose `main` returns `Result<None, E>`: an
    /// `Ok` exits with code 0, an `Err` hands `repr(e)` to `ty_main_error`,
    /// which writes `error: <repr>` to stderr and exits with code 1.
    pub(super) fn emit_result_entry_point(&mut self, ret: TypeId) {
        let user_main = self.program.function(self.program.main).symbol.clone();
        self.allocas.clear();
        self.body.clear();
        self.tmp = 0;
        self.lbl = 0;
        self.terminated = false;
        self.decls.insert("declare void @ty_rt_init()");
        self.decls
            .insert("declare void @ty_rt_exit(i32) noreturn nounwind");
        self.decls
            .insert("declare void @ty_main_error(ptr, i64) noreturn nounwind");
        self.emit("call void @ty_rt_init()");
        let sig = if self.uses_env_args {
            self.decls
                .insert("declare void @ty_rt_set_args(i32, ptr) nounwind");
            self.emit("call void @ty_rt_set_args(i32 %argc, ptr %argv)");
            "define i32 @main(i32 %argc, ptr %argv) nounwind"
        } else {
            "define i32 @main() nounwind"
        };
        let value = self.fresh();
        self.emit(&format!(
            "{value} = call {} @{user_main}()",
            self.llvm_ty(ret)
        ));
        let failed = self.result_is(ret, &value, Variant::Err);
        let fail = self.fresh_label("main.err");
        let pass = self.fresh_label("main.ok");
        self.cond_br(&failed, &fail, &pass);
        self.start_block(&pass);
        self.emit("call void @ty_rt_exit(i32 0)");
        self.emit("unreachable");
        self.terminated = true;
        self.start_block(&fail);
        self.capture_begin();
        self.print_payload(ret, &value, Variant::Err);
        let text = self.capture_end();
        let (bytes, len) = self.str_parts(&text);
        self.emit(&format!("call void @ty_main_error(ptr {bytes}, i64 {len})"));
        self.emit("unreachable");
        let _ = write!(
            self.functions,
            "\n; the process entry point\n\
             {sig} {{\n\
             entry:\n{}{}}}\n",
            self.allocas, self.body
        );
    }
}

/// Return-handling convention for [`Emitter::std_ptr_call`].
pub(super) enum PtrCallReturn {
    /// Returns the pointer directly without an out-parameter slot.
    Direct,
    /// Appends a trailing `out` scratch slot and packs `Result<ptr, IoError>`.
    Fallible(TypeId),
}

/// Target declaration, symbol, and return convention for [`Emitter::std_ptr_call`].
pub(super) struct PtrCallSpec<'a> {
    pub(super) decl: &'static str,
    pub(super) symbol: &'a str,
    pub(super) ret: PtrCallReturn,
}

impl<'a> PtrCallSpec<'a> {
    /// Spec for a fallible call packing `Result<ptr, IoError>` of type `ty`.
    pub(super) fn fallible(decl: &'static str, symbol: &'a str, ty: TypeId) -> Self {
        Self {
            decl,
            symbol,
            ret: PtrCallReturn::Fallible(ty),
        }
    }
}

/// Inline comparison applied to `ty_fs_kind`'s return code (RFC-0010 §4.12 #3).
enum FsKindCmp {
    Exists,
    IsFile,
    IsDir,
}

/// Lowering plan for a standard library function call (RFC-0006 §4.8,
/// RFC-0010 §4.12 #3, RFC-0013 §4.9 #2).
enum StdCallPlan {
    IoWrite {
        stderr: bool,
    },
    IoErrorKindEq(i64),
    Void {
        decl: &'static str,
        symbol: &'static str,
    },
    FallibleUnit {
        decl: &'static str,
        symbol: &'static str,
    },
    Bool {
        decl: &'static str,
        symbol: &'static str,
    },
    FsWrite,
    FsKind(FsKindCmp),
    TimeSecs(i32),
    TimeNs(i32),
    Net(hir::NetFn),
    Process(hir::ProcessFn),
    /// Unreachable in `ExprKind::StdCall`: sema lowers `std.process.exit`
    /// exclusively to `hir::Stmt::ProcessExit`.
    NoValue,
    Ptr {
        decl: &'static str,
        symbol: &'static str,
        fallible: bool,
        uses_env_args: bool,
    },
}

const DECL_ENV_ARGS: &str = "declare ptr @ty_env_args() nounwind";
const DECL_ENV_GET: &str = "declare ptr @ty_env_get(ptr nocapture readonly) nounwind";
const DECL_ENV_CURRENT_EXE: &str = "declare ptr @ty_env_current_exe(ptr) nounwind";
const DECL_IO_READ_STDIN: &str = "declare ptr @ty_io_read_stdin(ptr) nounwind";
const DECL_IO_READ_STDIN_BYTES: &str = "declare ptr @ty_io_read_stdin_bytes(ptr) nounwind";
const DECL_IO_READ_LINE: &str = "declare ptr @ty_io_read_line(ptr) nounwind";
const DECL_FS_READ_TEXT: &str = "declare ptr @ty_fs_read_text(ptr, ptr) nounwind";
const DECL_FS_READ_BYTES: &str = "declare ptr @ty_fs_read_bytes(ptr, ptr) nounwind";
const DECL_FS_LIST_DIR: &str = "declare ptr @ty_fs_list_dir(ptr, ptr) nounwind";
const DECL_FS_CREATE_DIR_ALL: &str = "declare ptr @ty_fs_create_dir_all(ptr) nounwind";
const DECL_FS_REMOVE_FILE: &str = "declare ptr @ty_fs_remove_file(ptr) nounwind";
const DECL_FS_REMOVE_DIR_ALL: &str = "declare ptr @ty_fs_remove_dir_all(ptr) nounwind";
const DECL_FS_MAKE_TEMP_DIR: &str = "declare ptr @ty_fs_make_temp_dir(ptr, ptr) nounwind";
const DECL_FS_CANONICALIZE: &str = "declare ptr @ty_fs_canonicalize(ptr, ptr) nounwind";
const DECL_IO_ERROR_MESSAGE: &str = "declare ptr @ty_io_error_message(ptr) nounwind";
const DECL_FLUSH_STDOUT: &str = "declare void @ty_rt_flush_stdout() nounwind";
const DECL_SIGNAL_CATCH: &str = "declare void @ty_signal_catch_shutdown() nounwind";
const DECL_SIGNAL_REQUESTED: &str = "declare i8 @ty_signal_shutdown_requested() nounwind";

/// Maps every [`hir::StdFn`] variant exhaustively to its LLVM lowering plan.
fn plan_std_call(std_fn: hir::StdFn) -> StdCallPlan {
    let ptr = |decl, symbol, fallible| StdCallPlan::Ptr {
        decl,
        symbol,
        fallible,
        uses_env_args: false,
    };
    let void = |decl, symbol| StdCallPlan::Void { decl, symbol };
    let unit = |decl, symbol| StdCallPlan::FallibleUnit { decl, symbol };
    match std_fn {
        hir::StdFn::IoWrite => StdCallPlan::IoWrite { stderr: false },
        hir::StdFn::IoWriteErr => StdCallPlan::IoWrite { stderr: true },
        hir::StdFn::IoFlush => void(DECL_FLUSH_STDOUT, "ty_rt_flush_stdout"),
        hir::StdFn::SignalCatchShutdown => void(DECL_SIGNAL_CATCH, "ty_signal_catch_shutdown"),
        hir::StdFn::SignalShutdownRequested => StdCallPlan::Bool {
            decl: DECL_SIGNAL_REQUESTED,
            symbol: "ty_signal_shutdown_requested",
        },
        hir::StdFn::FsWriteText | hir::StdFn::FsWriteBytes => StdCallPlan::FsWrite,
        hir::StdFn::FsExists => StdCallPlan::FsKind(FsKindCmp::Exists),
        hir::StdFn::FsIsFile => StdCallPlan::FsKind(FsKindCmp::IsFile),
        hir::StdFn::FsIsDir => StdCallPlan::FsKind(FsKindCmp::IsDir),
        hir::StdFn::FsCreateDirAll => unit(DECL_FS_CREATE_DIR_ALL, "ty_fs_create_dir_all"),
        hir::StdFn::FsRemoveFile => unit(DECL_FS_REMOVE_FILE, "ty_fs_remove_file"),
        hir::StdFn::FsRemoveDirAll => unit(DECL_FS_REMOVE_DIR_ALL, "ty_fs_remove_dir_all"),
        hir::StdFn::FsMakeTempDir => ptr(DECL_FS_MAKE_TEMP_DIR, "ty_fs_make_temp_dir", true),
        hir::StdFn::FsCanonicalize => ptr(DECL_FS_CANONICALIZE, "ty_fs_canonicalize", true),
        hir::StdFn::TimeTime => StdCallPlan::TimeSecs(0),
        hir::StdFn::TimeMonotonic => StdCallPlan::TimeSecs(1),
        hir::StdFn::TimeTimeNs => StdCallPlan::TimeNs(0),
        hir::StdFn::TimeMonotonicNs => StdCallPlan::TimeNs(1),
        hir::StdFn::ProcessExit => StdCallPlan::NoValue,
        hir::StdFn::EnvArgs => StdCallPlan::Ptr {
            decl: DECL_ENV_ARGS,
            symbol: "ty_env_args",
            fallible: false,
            uses_env_args: true,
        },
        hir::StdFn::EnvGet => ptr(DECL_ENV_GET, "ty_env_get", false),
        hir::StdFn::EnvCurrentExe => ptr(DECL_ENV_CURRENT_EXE, "ty_env_current_exe", true),
        hir::StdFn::IoReadStdin => ptr(DECL_IO_READ_STDIN, "ty_io_read_stdin", true),
        hir::StdFn::IoReadStdinBytes => {
            ptr(DECL_IO_READ_STDIN_BYTES, "ty_io_read_stdin_bytes", true)
        }
        hir::StdFn::IoReadLine => ptr(DECL_IO_READ_LINE, "ty_io_read_line", true),
        hir::StdFn::FsReadText => ptr(DECL_FS_READ_TEXT, "ty_fs_read_text", true),
        hir::StdFn::FsReadBytes => ptr(DECL_FS_READ_BYTES, "ty_fs_read_bytes", true),
        hir::StdFn::FsListDir => ptr(DECL_FS_LIST_DIR, "ty_fs_list_dir", true),
        hir::StdFn::IoErrorMessage => ptr(DECL_IO_ERROR_MESSAGE, "ty_io_error_message", false),
        hir::StdFn::IoErrorWouldBlock => StdCallPlan::IoErrorKindEq(7),
        hir::StdFn::IoErrorNotFound => StdCallPlan::IoErrorKindEq(1),
        hir::StdFn::Net(net_fn) => StdCallPlan::Net(net_fn),
        hir::StdFn::Process(proc_fn) => StdCallPlan::Process(proc_fn),
    }
}

/// The variant that is not `variant`.
fn other_variant(variant: Variant) -> Variant {
    match variant {
        Variant::Ok => Variant::Err,
        Variant::Err => Variant::Ok,
    }
}
