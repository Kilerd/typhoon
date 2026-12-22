//! Method calls, calls of user functions, and the builtin functions of
//! DESIGN §4.6.

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use super::{is_builtin, is_effect_free, is_scalar};
use crate::check::{Checker, a_type};
use crate::hir;
use crate::traits::Builtin;
use crate::types::{Nominal, StructId, Type, TypeId};

/// The result of matching the arguments of a call against a signature.
struct CallArgs {
    args: Vec<hir::Expr>,
    eval_order: Vec<u32>,
}

impl Checker<'_> {
    // -- methods ------------------------------------------------------------

    /// `recv.name(args)`: a struct method, or one of the builtin `list` / `str`
    /// methods of DESIGN §4.6.
    fn check_method_call(
        &mut self,
        base: &ast::Expr,
        name: &ast::Ident,
        args: &[ast::Arg],
        span: Span,
    ) -> hir::Expr {
        let recv = self.check_expr(base);
        // `(3).__lt__(4)` is `3 < 4` (DESIGN §3.11).
        if let Some(builtin) = crate::traits::Builtin::from_method(name.as_str())
            && !matches!(
                self.types.get(recv.ty),
                Type::Struct(_) | Type::Enum(_) | Type::Error
            )
        {
            return self.builtin_dunder_call(builtin, recv, name, args, span);
        }
        match self.types.get(recv.ty) {
            Type::Error => {
                for arg in args {
                    self.check_expr(&arg.value);
                }
                self.error_expr(span)
            }
            Type::Struct(class) => self.struct_method_call(class, recv, name, args, span),
            Type::Enum(id) => {
                let base_name = match &base.kind {
                    ast::ExprKind::Name(n) => Some(n.as_str()),
                    _ => None,
                };
                self.enum_method_call(id, recv, base_name, name, args, span)
            }
            Type::List(elem) => self.check_list_method(recv, elem, name, args, span),
            Type::Str => self.check_str_method(recv, name, args, span),
            Type::Bytes => self.check_bytes_method(recv, name, args, span),
            Type::Float => self.check_float_method(recv, name, args, span),
            Type::Dict(..) => self.check_dict_method(recv, name, args, span),
            Type::Set(_) => self.check_set_method(recv, name, args, span),
            Type::Result(..) => self.check_result_method(recv, name, args, span),
            Type::Opaque(kind) => self.check_opaque_method(recv, kind, name, args, span),
            Type::Optional(_) => {
                for arg in args {
                    self.check_expr(&arg.value);
                }
                self.require_narrowed(recv.span, recv.ty);
                self.error_expr(span)
            }
            _ => {
                for arg in args {
                    self.check_expr(&arg.value);
                }
                let found = self.types.name(recv.ty);
                self.error(
                    Diagnostic::error(format!("`{found}` has no method `{}`", name.as_str()))
                        .with_label(name.span, format!("`{found}` has no methods"))
                        .with_help(
                            "only `list`, `str`, `bytes`, `float`, and struct instances have methods, \
                             plus `dict` and `set`",
                        ),
                );
                self.error_expr(span)
            }
        }
    }

    /// `recv.name(args)` on an instance of the struct `class`.
    fn struct_method_call(
        &mut self,
        class: StructId,
        recv: hir::Expr,
        name: &ast::Ident,
        args: &[ast::Arg],
        span: Span,
    ) -> hir::Expr {
        match self
            .methods
            .get(&(Nominal::Struct(class), name.name.clone()))
            .copied()
            // The methods of a generic class are instantiated on first call.
            .or_else(|| self.instantiate_method(Nominal::Struct(class), name))
        {
            // A bounded type parameter only promises its traits' parameter
            // types, not their names (DESIGN §3.11).
            Some(_) if self.is_opaque(class) && args.iter().any(|a| a.name.is_some()) => {
                self.keyword_through_bound(class, name, args);
                self.error_expr(span)
            }
            Some(func) if !self.sigs[func.index()].has_receiver => {
                self.assoc_on_instance(Nominal::Struct(class), name, args, span)
            }
            Some(func) => self.check_user_call(func, name.span, args, span, Some(recv)),
            // It exists but could not be instantiated; that was reported.
            None if self.is_generic_method(Nominal::Struct(class), name.as_str()) => {
                for arg in args {
                    self.check_expr(&arg.value);
                }
                self.error_expr(span)
            }
            None => {
                for arg in args {
                    self.check_expr(&arg.value);
                }
                let class_name = self.types.class(class).name.clone();
                let mut diag =
                    Diagnostic::error(format!("`{class_name}` has no method `{}`", name.as_str()))
                        .with_label(name.span, "unknown method");
                if self.types.field_index(class, name.as_str()).is_some() {
                    diag = diag.with_help(format!("`{}` is a field; drop the `()`", name.as_str()));
                }
                if self.is_opaque(class) {
                    diag = diag
                        .with_help(format!(
                            "a bounded `{class_name}` has exactly the methods of its bounds; \
                             add a trait bound that declares `{}`",
                            name.as_str()
                        ))
                        .with_note("see DESIGN.md section 3.11");
                }
                self.error(diag);
                self.error_expr(span)
            }
        }
    }

    // -- calls ------------------------------------------------------------

    /// A call without type arguments of something that is not generic; every
    /// call with `<...>` goes through `check_generic_call` (DESIGN §3.9).
    pub(super) fn check_call(
        &mut self,
        callee: &ast::Expr,
        args: &[ast::Arg],
        span: Span,
    ) -> hir::Expr {
        let name = match &callee.kind {
            ast::ExprKind::Name(name) => name,
            ast::ExprKind::Attribute { base, attr } => {
                if let Some(call) = self.try_check_extern_call(base, attr, args, span) {
                    return call;
                }
                if let Some(kind) = self.parse_target(base, attr) {
                    return self.check_parse(kind, args, span);
                }
                if self.is_float_from_bits(base, attr) {
                    return self.check_float_from_bits(args, span);
                }
                return self.check_method_call(base, attr, args, span);
            }
            ast::ExprKind::Error => return self.error_expr(span),
            _ => {
                for arg in args {
                    self.check_expr(&arg.value);
                }
                self.error(
                    Diagnostic::error("this expression is not callable")
                        .with_label(callee.span, "not a function"),
                );
                return self.error_expr(span);
            }
        };

        if let Some(local) = self.fn_state.scope.get(name.as_str()) {
            let ty = self
                .types
                .name(self.fn_state.locals[local.index()].ty)
                .to_string();
            for arg in args {
                self.check_expr(&arg.value);
            }
            self.error(
                Diagnostic::error(format!("cannot call a value of type `{ty}`"))
                    .with_label(callee.span, format!("`{}` is a variable", name.as_str())),
            );
            return self.error_expr(span);
        }
        if let Some(class) = self.classes.get(&self.key_of(name)).map(|c| c.id) {
            return self.check_construct(class, callee.span, args, span);
        }
        if let Some(func) = self.fn_index.get(&self.key_of(name)).copied() {
            return self.check_user_call(func, callee.span, args, span, None);
        }
        if let Some(err) = self.check_const_call(name, callee.span, args, span) {
            return err;
        }
        if self.poisoned.contains(&self.key_of(name)) {
            for arg in args {
                self.check_expr(&arg.value);
            }
            return self.error_expr(span);
        }
        if let Some(item) = crate::stdlib::lookup_key(&self.key_of(name)) {
            return self.check_std_item_call(item, callee.span, args, span);
        }
        if is_builtin(name.as_str()) {
            return self.check_builtin_call(name, args, span);
        }
        for arg in args {
            self.check_expr(&arg.value);
        }
        if let Some(err) = self.called_not_a_function(name, callee.span, span) {
            return err;
        }
        self.error(
            Diagnostic::error(format!(
                "cannot find function `{}` in this scope",
                name.as_str()
            ))
            .with_label(callee.span, "not found in this scope"),
        );
        self.error_expr(span)
    }

    /// The error for an extern block, an enum or `Result` called like a
    /// function, once the arguments are checked; `None` for any other name.
    fn called_not_a_function(
        &mut self,
        name: &ast::Ident,
        callee_span: Span,
        span: Span,
    ) -> Option<hir::Expr> {
        if let Some(err) = self.extern_block_as_value(name) {
            return Some(err);
        }
        if let Some(id) = self.enum_by_key(&self.key_of(name)) {
            return Some(self.enum_called(id, callee_span, span));
        }
        (name.as_str() == "Result").then(|| self.result_as_value(callee_span))
    }

    /// A call to a user function, or — when `receiver` is `Some` — to a method,
    /// whose `self` parameter is filled in from the receiver and evaluated
    /// first (DESIGN §3.8).
    pub(crate) fn check_user_call(
        &mut self,
        func: hir::FuncId,
        callee_span: Span,
        args: &[ast::Arg],
        span: Span,
        receiver: Option<hir::Expr>,
    ) -> hir::Expr {
        self.check_member(func, callee_span);
        let sig = &self.sigs[func.index()];
        let (sig_name, ret) = (sig.name.clone(), sig.ret);
        let mut params: Vec<(String, TypeId, Span, Option<crate::check::ConstValue>)> = sig
            .params
            .iter()
            .map(|p| (p.name.clone(), p.ty, p.span, p.default.clone()))
            .collect();
        if receiver.is_some() && !params.is_empty() {
            params.remove(0);
        }

        let Some(matched) = self.match_args(&sig_name, callee_span, &params, args, span) else {
            return self.error_expr(span);
        };
        let (args, eval_order) = match receiver {
            Some(recv) => {
                let mut all = vec![recv];
                all.extend(matched.args);
                let mut order = vec![0u32];
                order.extend(matched.eval_order.iter().map(|i| i + 1));
                (all, order)
            }
            None => (matched.args, matched.eval_order),
        };
        hir::Expr {
            kind: hir::ExprKind::Call {
                func,
                args,
                eval_order,
            },
            ty: ret,
            span,
        }
    }

    /// Matches call arguments to parameters by position and name, filling in
    /// defaults (DESIGN §3.2).
    fn match_args(
        &mut self,
        fn_name: &str,
        callee_span: Span,
        params: &[(String, TypeId, Span, Option<crate::check::ConstValue>)],
        args: &[ast::Arg],
        span: Span,
    ) -> Option<CallArgs> {
        let mut slots: Vec<Option<hir::Expr>> = (0..params.len()).map(|_| None).collect();
        let mut eval_order: Vec<u32> = Vec::with_capacity(args.len());
        let mut ok = true;
        let mut next_positional = 0usize;

        for arg in args {
            let idx = match &arg.name {
                None => {
                    if next_positional >= params.len() {
                        self.error(
                            Diagnostic::error(format!(
                                "`{fn_name}` takes {} argument{} but {} {} supplied",
                                params.len(),
                                if params.len() == 1 { "" } else { "s" },
                                args.len(),
                                if args.len() == 1 { "was" } else { "were" }
                            ))
                            .with_label(arg.span, "unexpected argument")
                            .with_secondary(callee_span, format!("`{fn_name}` declared here")),
                        );
                        self.check_expr(&arg.value);
                        ok = false;
                        continue;
                    }
                    let idx = next_positional;
                    next_positional += 1;
                    idx
                }
                Some(name) => {
                    let Some(idx) = params.iter().position(|p| p.0 == name.as_str()) else {
                        self.error(
                            Diagnostic::error(format!(
                                "`{fn_name}` has no parameter named `{}`",
                                name.as_str()
                            ))
                            .with_label(name.span, "unknown keyword argument")
                            .with_secondary(callee_span, format!("`{fn_name}` declared here")),
                        );
                        self.check_expr(&arg.value);
                        ok = false;
                        continue;
                    };
                    if slots[idx].is_some() {
                        self.error(
                            Diagnostic::error(format!(
                                "argument `{}` specified twice",
                                name.as_str()
                            ))
                            .with_label(name.span, "already supplied"),
                        );
                        self.check_expr(&arg.value);
                        ok = false;
                        continue;
                    }
                    idx
                }
            };
            let want = params[idx].1;
            let value = self.check_expr_hint(&arg.value, Some(want));
            if !self.assignable(want, value.ty) {
                self.mismatch(value.span, want, value.ty);
                ok = false;
                continue;
            }
            slots[idx] = Some(self.coerce(value, want));
            eval_order.push(idx as u32);
        }

        ok = self.fill_default_args(fn_name, callee_span, params, &mut slots, span, ok);
        if !ok {
            return None;
        }
        Some(CallArgs {
            args: slots
                .into_iter()
                .map(|s| s.expect("filled above"))
                .collect(),
            eval_order,
        })
    }

    /// Fills every slot no argument was matched to with its parameter's default,
    /// then reports the parameters without one, unless an argument error was
    /// already reported (`ok` is false). Returns whether the call is still `ok`.
    fn fill_default_args(
        &mut self,
        fn_name: &str,
        callee_span: Span,
        params: &[(String, TypeId, Span, Option<crate::check::ConstValue>)],
        slots: &mut [Option<hir::Expr>],
        span: Span,
        mut ok: bool,
    ) -> bool {
        let mut missing = Vec::new();
        for (idx, slot) in slots.iter_mut().enumerate() {
            if slot.is_some() {
                continue;
            }
            match params[idx].3.clone() {
                Some(default) => {
                    let expr = default.to_expr(params[idx].2);
                    *slot = Some(self.coerce(expr, params[idx].1));
                }
                None => missing.push(params[idx].0.clone()),
            }
        }
        if !missing.is_empty() && ok {
            let list = missing
                .iter()
                .map(|m| format!("`{m}`"))
                .collect::<Vec<_>>()
                .join(", ");
            self.error(
                Diagnostic::error(format!(
                    "missing argument{} {list} in the call to `{fn_name}`",
                    if missing.len() == 1 { "" } else { "s" }
                ))
                .with_label(span, "call is missing arguments")
                .with_secondary(callee_span, format!("`{fn_name}` declared here")),
            );
            ok = false;
        }
        ok
    }

    // -- builtins ---------------------------------------------------------

    fn check_builtin_call(
        &mut self,
        name: &ast::Ident,
        args: &[ast::Arg],
        span: Span,
    ) -> hir::Expr {
        let builtin = name.as_str();
        if let Some(kw) = args.iter().find(|a| a.name.is_some()) {
            for arg in args {
                self.check_expr(&arg.value);
            }
            self.error(
                Diagnostic::error(format!(
                    "the builtin `{builtin}` does not take keyword arguments"
                ))
                .with_label(kw.span, "unexpected keyword argument"),
            );
            return self.error_expr(span);
        }
        match builtin {
            "print" | "eprint" => self.check_print(builtin == "eprint", args, span),
            "float" | "int" | "abs" => self.check_numeric_builtin(builtin, args, span),
            "min" | "max" => self.check_min_max_builtin(builtin, args, span),
            "repr" | "hash" => {
                let Some(value) = self.one_arg(builtin, args, span) else {
                    return self.error_expr(span);
                };
                if builtin == "repr" {
                    self.check_repr_builtin(value, span)
                } else {
                    self.check_hash_builtin(value, span)
                }
            }
            "range" => {
                for arg in args {
                    self.check_expr(&arg.value);
                }
                self.error(
                    Diagnostic::error("`range` can only be used as the iterable of a `for` loop")
                        .with_label(span, "not a value")
                        .with_note(
                            "`range` compiles to a counting loop and never builds an object, \
                             see DESIGN.md section 3.5",
                        ),
                );
                self.error_expr(span)
            }
            "len" => self.check_len_builtin(args, span),
            "str" => self.check_str_builtin(builtin, args, span),
            "sorted" => self.check_sorted(args, span),
            "panic" => self.panic_as_value(args, span),
            "bytes" | "ord" | "chr" => self.check_bytes_builtin(builtin, args, span),
            "set" | "dict" => self.check_empty_ctor(builtin, args, None, span),
            other => {
                for arg in args {
                    self.check_expr(&arg.value);
                }
                let what = format!("the builtin `{other}`");
                self.unsupported(span, &what, "M3");
                self.error_expr(span)
            }
        }
    }

    /// `float(x)`, `int(x)` and `abs(x)` of an `int` or a `float`.
    fn check_numeric_builtin(&mut self, builtin: &str, args: &[ast::Arg], span: Span) -> hir::Expr {
        let Some(value) = self.one_arg(builtin, args, span) else {
            return self.error_expr(span);
        };
        if value.ty == TypeId::ERROR {
            return self.error_expr(span);
        }
        let (kind, ty) = match (builtin, value.ty) {
            ("float", TypeId::INT) => (hir::ExprKind::IntToFloat(Box::new(value)), TypeId::FLOAT),
            // Explicit `float(x)` on a `float` lowers to `FloatFence`
            // (a no-op barrier now that contraction is off, DESIGN §4.3).
            ("float", TypeId::FLOAT) => (hir::ExprKind::FloatFence(Box::new(value)), TypeId::FLOAT),
            ("int", TypeId::FLOAT) => (hir::ExprKind::FloatToInt(Box::new(value)), TypeId::INT),
            ("int", TypeId::INT) => (value.kind, TypeId::INT),
            ("abs", TypeId::INT) => (hir::ExprKind::IntAbs(Box::new(value)), TypeId::INT),
            ("abs", TypeId::FLOAT) => (hir::ExprKind::FloatAbs(Box::new(value)), TypeId::FLOAT),
            _ => {
                let found = self.types.name(value.ty);
                self.error(
                    Diagnostic::error(format!(
                        "`{builtin}` cannot be applied to a value of type `{found}`"
                    ))
                    .with_label(value.span, format!("this is {}", a_type(&found)))
                    .with_help("`float`, `int` and `abs` take an `int` or a `float`"),
                );
                return self.error_expr(span);
            }
        };
        hir::Expr { kind, ty, span }
    }

    /// `min(a, b)` and `max(a, b)` of two values of the same `Ord` type.
    fn check_min_max_builtin(&mut self, builtin: &str, args: &[ast::Arg], span: Span) -> hir::Expr {
        if args.len() != 2 {
            for arg in args {
                self.check_expr(&arg.value);
            }
            self.error(
                Diagnostic::error(format!(
                    "`{builtin}` takes 2 arguments but {} were supplied",
                    args.len()
                ))
                .with_label(span, "wrong number of arguments")
                .with_note("`min` and `max` over a container arrive in M2"),
            );
            return self.error_expr(span);
        }
        let lhs = self.check_expr(&args[0].value);
        let rhs = self.check_expr(&args[1].value);
        if lhs.ty == TypeId::ERROR || rhs.ty == TypeId::ERROR {
            return self.error_expr(span);
        }
        if lhs.ty != rhs.ty {
            self.mismatch(rhs.span, lhs.ty, rhs.ty);
            return self.error_expr(span);
        }
        let op = if builtin == "min" {
            hir::MinMax::Min
        } else {
            hir::MinMax::Max
        };
        let kind = match lhs.ty {
            TypeId::INT => hir::ExprKind::IntMinMax {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            },
            TypeId::FLOAT => hir::ExprKind::FloatMinMax {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            },
            other => {
                // DESIGN §3.11: any other `Ord` type, through `__lt__`.
                if let Some(call) = self.ordered_min_max(builtin == "max", lhs, rhs, span) {
                    return call;
                }
                if self.derive_failed_in(other, &[Builtin::Ord, Builtin::Eq]) {
                    return self.error_expr(span);
                }
                let found = self.types.name(other);
                let help = match self.types.get(other) {
                    Type::Enum(id)
                        if self.types.enum_info(id).kind == crate::types::EnumKind::Pure =>
                    {
                        "an `enum` needs `__lt__` (`@derive(Ord)` or `impl Ord`)"
                    }
                    Type::Enum(_) => "a `union` needs `__lt__` and `__eq__` (`@derive(Eq, Ord)`)",
                    _ => "a struct needs `__lt__` and `__eq__` (`@derive(Eq, Ord)`)",
                };
                self.error(
                    Diagnostic::error(format!(
                        "`{builtin}` cannot be applied to values of type `{found}`"
                    ))
                    .with_label(span, "expected an `Ord` type such as `int` or `float`")
                    .with_help(help),
                );
                return self.error_expr(span);
            }
        };
        let ty = if lhs_ty_is_float(&kind) {
            TypeId::FLOAT
        } else {
            TypeId::INT
        };
        hir::Expr { kind, ty, span }
    }

    fn check_len_builtin(&mut self, args: &[ast::Arg], span: Span) -> hir::Expr {
        let Some(value) = self.one_arg("len", args, span) else {
            return self.error_expr(span);
        };
        if value.ty == TypeId::ERROR {
            return self.error_expr(span);
        }
        match self.types.get(value.ty) {
            Type::Str => hir::Expr {
                kind: hir::ExprKind::StrLen(Box::new(value)),
                ty: TypeId::INT,
                span,
            },
            Type::Bytes => self.bytes_len_expr(value, span),
            Type::List(_) => hir::Expr {
                kind: hir::ExprKind::ListLen(Box::new(value)),
                ty: TypeId::INT,
                span,
            },
            Type::Dict(..) | Type::Set(_) => hir::Expr {
                kind: hir::ExprKind::HashLen(Box::new(value)),
                ty: TypeId::INT,
                span,
            },
            Type::Tuple(members) => {
                let arity = self.types.tuple_members(members).len();
                tuple_len(value, arity, span)
            }
            Type::Optional(_) => {
                self.require_narrowed(value.span, value.ty);
                self.error_expr(span)
            }
            _ => {
                let found = self.types.name(value.ty);
                self.error(
                    Diagnostic::error(format!("`len` is not defined for `{found}`"))
                        .with_label(value.span, format!("this is {}", a_type(&found)))
                        .with_help(
                            "`len` takes a `str`, `bytes`, a `list<T>`, a `tuple<...>`, \
                             a `dict<K, V>` or a `set<T>`",
                        ),
                );
                self.error_expr(span)
            }
        }
    }

    /// `str(x)` of any value `print` can render.
    fn check_str_builtin(&mut self, builtin: &str, args: &[ast::Arg], span: Span) -> hir::Expr {
        let Some(value) = self.one_arg(builtin, args, span) else {
            return self.error_expr(span);
        };
        if value.ty == TypeId::ERROR {
            return self.error_expr(span);
        }
        match value.ty {
            // `str(s)` on a `str` is the identity.
            TypeId::STR => value,
            TypeId::INT | TypeId::FLOAT | TypeId::BOOL => hir::Expr {
                kind: hir::ExprKind::StrFrom(Box::new(value)),
                ty: TypeId::STR,
                span,
            },
            // `str(x)` of a `T | None` is `"None"` or `str` of the value.
            ty if self.types.as_optional(ty).is_some_and(is_scalar) => hir::Expr {
                kind: hir::ExprKind::StrFrom(Box::new(value)),
                ty: TypeId::STR,
                span,
            },
            // A class instance through its `__repr__` (DESIGN §3.11).
            ty if self.types.class_of(ty).is_some() && self.ensure_repr(ty, span) => hir::Expr {
                kind: hir::ExprKind::StrFrom(Box::new(value)),
                ty: TypeId::STR,
                span,
            },
            // A container is its `repr`, what `print` writes for it
            // (DESIGN §3.11, §4.6): `str([1, "a"])` is `[1, "a"]`.
            ty if self.ensure_repr(ty, span) => self.repr_value(value, span),
            ty if self.derive_failed_in(ty, &[Builtin::Repr]) => self.error_expr(span),
            _ => {
                let found = self.types.name(value.ty);
                self.error(
                    Diagnostic::error(format!("`str` is not defined for `{found}`"))
                        .with_label(value.span, format!("this is {}", a_type(&found)))
                        .with_help("`str` takes any value `print` can render")
                        .with_note(
                            "a struct needs `__repr__` (derive or implement `Repr`), \
                             also inside a container, see DESIGN.md section 3.11",
                        ),
                );
                self.error_expr(span)
            }
        }
    }

    pub(crate) fn one_arg(
        &mut self,
        builtin: &str,
        args: &[ast::Arg],
        span: Span,
    ) -> Option<hir::Expr> {
        let arg = self.one_arg_ast(builtin, args, span)?;
        Some(self.check_expr(arg))
    }
}

fn lhs_ty_is_float(kind: &hir::ExprKind) -> bool {
    matches!(kind, hir::ExprKind::FloatMinMax { .. })
}

/// `len(t)` of a tuple: its arity, which is part of its type, so the call
/// folds to a constant. The argument still runs, once, unless it and every
/// member of a tuple literal are effect-free, so a call or a `?` inside it
/// behaves as written.
fn tuple_len(value: hir::Expr, arity: usize, span: Span) -> hir::Expr {
    let len = hir::Expr {
        kind: hir::ExprKind::Int(arity as i64),
        ty: TypeId::INT,
        span,
    };
    let effect_free = match &value.kind {
        hir::ExprKind::TupleNew(items) => items.iter().all(is_effect_free),
        _ => is_effect_free(&value),
    };
    if effect_free {
        return len;
    }
    hir::Expr {
        kind: hir::ExprKind::Seq {
            stmts: hir::Block {
                stmts: vec![hir::Stmt::Expr(value)],
            },
            value: Box::new(len),
        },
        ty: TypeId::INT,
        span,
    }
}
