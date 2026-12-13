//! Native LLVM IR lowering for C FFI calls (RFC-0007 §4.2 #9, §4.3, §4.8 #3, §4.12).

use typhoon_sema::hir::{self, ExternAbi, ExternRet, ExternType};

use super::Emitter;

/// Formats an [`ExternAbi`] as its LLVM IR parameter type (attribute after type).
fn abi_param_type(abi: ExternAbi) -> &'static str {
    match abi {
        ExternAbi::I64 => "i64",
        ExternAbi::F64 => "double",
        ExternAbi::Bool => "i1 zeroext",
        ExternAbi::I32 => "i32",
        ExternAbi::Ptr => "ptr",
    }
}

/// Formats an [`ExternAbi`] as its LLVM IR return type (attribute before type).
fn abi_ret_type(abi: ExternAbi) -> &'static str {
    match abi {
        ExternAbi::I64 => "i64",
        ExternAbi::F64 => "double",
        ExternAbi::Bool => "zeroext i1",
        ExternAbi::I32 => "i32",
        ExternAbi::Ptr => "ptr",
    }
}

impl<'a> Emitter<'a> {
    /// Dispatches an `ExprKind::ExternCall` to [`Self::extern_call`].
    pub(super) fn extern_call_expr(&mut self, func: &'a hir::Function, expr: &hir::Expr) -> String {
        let hir::ExprKind::ExternCall {
            symbol,
            display,
            params,
            ret,
            args,
        } = &expr.kind
        else {
            unreachable!("extern_call_expr called on non-ExternCall");
        };
        self.extern_call(func, symbol, display, params, *ret, args)
    }

    /// Emits a call to a C function following RFC-0007 §4.2 #9 and §4.12 #1:
    /// 1. evaluate arguments left to right;
    /// 2. convert arguments left to right (`c_int` range check, `c_str` copies);
    /// 3. flush Typhoon's stdout buffer (`ty_rt_flush_stdout`);
    /// 4. call the C function;
    /// 5. convert the result (`sext`, NULL check, `c_str` copy);
    /// 6. keep every `c_str` argument copy alive until after step 5.
    pub(super) fn extern_call(
        &mut self,
        func: &'a hir::Function,
        symbol: &str,
        display: &str,
        params: &[ExternType],
        ret: ExternRet,
        args: &[hir::Expr],
    ) -> String {
        // Step 1: evaluate arguments left to right.
        let evaluated: Vec<String> = args.iter().map(|a| self.expr(func, a)).collect();

        // Step 2: convert arguments left to right.
        let mut call_args = Vec::with_capacity(params.len());
        let mut keep_alives = Vec::new();
        for (idx, (&param_ty, val)) in params.iter().zip(evaluated).enumerate() {
            let (ty_str, converted) =
                self.convert_extern_arg(param_ty, val, idx + 1, display, &mut keep_alives);
            call_args.push(format!("{ty_str} {converted}"));
        }

        // Step 3: flush Typhoon's stdout buffer before entering C.
        self.decls
            .insert("declare void @ty_rt_flush_stdout() nounwind");
        self.emit("call void @ty_rt_flush_stdout()");

        // Step 4: declare and call the C function.
        let param_abis: Vec<&'static str> =
            params.iter().map(|p| abi_param_type(p.abi())).collect();
        let ret_abi = match ret.abi() {
            Some(abi) => abi_ret_type(abi),
            None => "void",
        };
        let decl = format!(
            "declare {ret_abi} @{symbol}({}) nounwind",
            param_abis.join(", ")
        );
        self.extern_decls.insert(decl);

        let raw_result = if ret == ExternRet::Void {
            self.emit(&format!(
                "call void @{symbol}({}) nounwind",
                call_args.join(", ")
            ));
            String::new()
        } else {
            let out = self.fresh();
            self.emit(&format!(
                "{out} = call {ret_abi} @{symbol}({}) nounwind",
                call_args.join(", ")
            ));
            out
        };

        // Step 5: convert result.
        let result = self.convert_extern_result(ret, raw_result, display);

        // Step 6: keep argument copies reachable until result conversion finishes.
        if !keep_alives.is_empty() {
            self.decls
                .insert("declare void @ty_ffi_keep_alive(ptr) nounwind");
            for copy in keep_alives {
                self.emit(&format!("call void @ty_ffi_keep_alive(ptr {copy})"));
            }
        }

        result
    }

    /// Converts one evaluated argument into its C ABI representation.
    fn convert_extern_arg(
        &mut self,
        param_ty: ExternType,
        val: String,
        pos: usize,
        display: &str,
        keep_alives: &mut Vec<String>,
    ) -> (&'static str, String) {
        match param_ty {
            ExternType::Int => ("i64", val),
            ExternType::Float => ("double", val),
            ExternType::Bool => ("i1 zeroext", val),
            ExternType::CPtr | ExternType::CPtrOpt => ("ptr", val),
            ExternType::CInt => {
                let lo = self.binop("icmp slt", "i64", &val, "-2147483648");
                let hi = self.binop("icmp sgt", "i64", &val, "2147483647");
                let out_of_range = self.binop("or", "i1", &lo, &hi);
                self.panic_if(
                    &out_of_range,
                    &format!("argument {pos} of C function {display} is out of range for c_int"),
                );
                let trunc = self.fresh();
                self.emit(&format!("{trunc} = trunc i64 {val} to i32"));
                ("i32", trunc)
            }
            ExternType::CStr => {
                self.decls
                    .insert("declare ptr @ty_ffi_str_to_c(ptr, ptr, i64) nounwind");
                let (name_g, name_len) = self.raw_bytes(display);
                let copy = self.fresh();
                self.emit(&format!(
                    "{copy} = call ptr @ty_ffi_str_to_c(ptr {val}, ptr {name_g}, i64 {name_len})"
                ));
                keep_alives.push(copy.clone());
                ("ptr", copy)
            }
            ExternType::CStrOpt => {
                self.decls
                    .insert("declare ptr @ty_ffi_str_opt_to_c(ptr, ptr, i64) nounwind");
                let (name_g, name_len) = self.raw_bytes(display);
                let copy = self.fresh();
                let args_ir = format!("ptr {val}, ptr {name_g}, i64 {name_len}");
                self.emit(&format!(
                    "{copy} = call ptr @ty_ffi_str_opt_to_c({args_ir})"
                ));
                keep_alives.push(copy.clone());
                ("ptr", copy)
            }
        }
    }

    /// Converts the raw C return value into its Typhoon representation.
    fn convert_extern_result(&mut self, ret: ExternRet, raw: String, display: &str) -> String {
        match ret {
            ExternRet::Void => String::new(),
            ExternRet::Value(
                ExternType::Int | ExternType::Float | ExternType::Bool | ExternType::CPtrOpt,
            ) => raw,
            ExternRet::Value(ExternType::CInt) => {
                let out = self.fresh();
                self.emit(&format!("{out} = sext i32 {raw} to i64"));
                out
            }
            ExternRet::Value(ExternType::CPtr) => {
                let is_null = self.binop("icmp eq", "ptr", &raw, "null");
                self.panic_if(&is_null, &format!("C function {display} returned NULL"));
                raw
            }
            ExternRet::Value(ExternType::CStr) => {
                self.decls
                    .insert("declare ptr @ty_ffi_c_to_str(ptr, ptr, i64) nounwind");
                let (name_g, name_len) = self.raw_bytes(display);
                let out = self.fresh();
                self.emit(&format!(
                    "{out} = call ptr @ty_ffi_c_to_str(ptr {raw}, ptr {name_g}, i64 {name_len})"
                ));
                out
            }
            ExternRet::Value(ExternType::CStrOpt) => {
                self.decls
                    .insert("declare ptr @ty_ffi_c_to_str_opt(ptr) nounwind");
                let out = self.fresh();
                self.emit(&format!("{out} = call ptr @ty_ffi_c_to_str_opt(ptr {raw})"));
                out
            }
        }
    }
}
