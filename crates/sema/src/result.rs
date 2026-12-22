//! The `Result<T, E>` rules of RFC-0004 that go beyond the type table: the
//! reserved name `Result`, construction with `Ok` / `Err` against an
//! expected type, the `is Ok` / `is Err` variant tests and the `?` operator.
//!
//! Narrowing lives in `narrow.rs`, the built-in methods, `int.parse` and
//! `panic` in `result_api.rs`, and the must-use rule in `must_use.rs`.

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use crate::check::{Checker, a_type};
use crate::hir;
use crate::types::{Type, TypeId};

impl Checker<'_> {
    /// Reports a declaration named `Result`, which is reserved for the
    /// builtin type (RFC-0004 §4.2 #1). Returns whether it did.
    pub(crate) fn reserved_name(&mut self, name: &str, span: Span) -> bool {
        if name != "Result" {
            return false;
        }
        self.error(
            Diagnostic::error("the name `Result` is reserved for the builtin type")
                .with_label(span, "pick another name"),
        );
        true
    }

    /// Reports every item-level declaration named `Result`: a struct, an
    /// enum, a trait, a function or method, a constant, a type parameter or
    /// a parameter. Locals are reported where they are declared.
    pub(crate) fn check_reserved_names(&mut self, module: &ast::Module) {
        for item in &module.items {
            match item {
                ast::Item::Fn(decl) => self.reserved_in_fn(decl),
                // Enums obey the built-in name restrictions too (RFC-0008 §4.2 #1).
                ast::Item::Struct(ast::StructDecl { name, generics, .. })
                | ast::Item::Enum(ast::EnumDecl { name, generics, .. }) => {
                    self.reserved_name(name.as_str(), name.span);
                    self.check_reserved_bytes_type(name.as_str(), name.span);
                    self.reserved_in_generics(generics);
                }
                ast::Item::Impl(decl) => {
                    self.reserved_in_generics(&decl.generics);
                    for method in &decl.methods {
                        self.reserved_in_fn(method);
                    }
                }
                ast::Item::Trait(decl) => {
                    self.reserved_name(decl.name.as_str(), decl.name.span);
                    self.check_reserved_bytes_type(decl.name.as_str(), decl.name.span);
                    for method in &decl.methods {
                        self.reserved_in_fn(&method.decl);
                    }
                }
                ast::Item::Const(decl) => {
                    self.reserved_name(decl.name.as_str(), decl.name.span);
                }
                ast::Item::Extern(decl) => {
                    self.reserved_name(decl.name.as_str(), decl.name.span);
                }
            }
        }
    }

    fn reserved_in_fn(&mut self, decl: &ast::FnDecl) {
        self.reserved_name(decl.name.as_str(), decl.name.span);
        self.reserved_in_generics(&decl.generics);
        for param in &decl.params {
            self.reserved_name(param.name.as_str(), param.name.span);
        }
    }

    fn reserved_in_generics(&mut self, params: &[ast::GenericParam]) {
        for param in params {
            self.reserved_name(param.name.as_str(), param.name.span);
        }
    }

    /// Reports `Result` used as a value.
    pub(crate) fn result_as_value(&mut self, span: Span) -> hir::Expr {
        self.error(
            Diagnostic::error("`Result` is a type, not a value")
                .with_label(span, "a type cannot be used as a value")
                .with_help("construct one with `Ok(...)` or `Err(...)`"),
        );
        self.error_expr(span)
    }

    /// `Result<T, E>` as a written type.
    pub(crate) fn resolve_result(&mut self, args: &[TypeId], span: Span) -> TypeId {
        if args.len() != 2 {
            self.error(
                Diagnostic::error(
                    "`Result` takes exactly two type arguments, e.g. `Result<int, str>`",
                )
                .with_label(span, "wrong number of type arguments")
                .with_help("use `None` for a side without a value, e.g. `Result<None, str>`"),
            );
            return TypeId::ERROR;
        }
        if args.contains(&TypeId::ERROR) {
            return TypeId::ERROR;
        }
        self.types.result_of(args[0], args[1])
    }

    /// The return type of `fn main()`: nothing, or exactly
    /// `Result<None, E>` with `E: Repr` (RFC-0004 §4.4 #6).
    pub(crate) fn check_main_return(&mut self, ret: TypeId, span: Span) {
        if ret == TypeId::UNIT || ret == TypeId::ERROR {
            return;
        }
        let Some((TypeId::UNIT, err)) = self.types.as_result(ret) else {
            self.error(
                Diagnostic::error("`main` must return nothing or `Result<None, E>`")
                    .with_label(span, "unexpected return type")
                    .with_help(
                        "the process exit code is not the value of `main`; return \
                         `Result<None, E>` to exit with code 1 on an `Err`",
                    ),
            );
            return;
        };
        if err == TypeId::UNIT || err == TypeId::ERROR || self.ensure_repr(err, span) {
            return;
        }
        let name = self.types.name(err);
        self.error(
            Diagnostic::error(format!(
                "`main` returning `Result<None, {name}>` needs `{name}` to implement `Repr`"
            ))
            .with_label(span, "an `Err` from `main` prints `error: <repr>`")
            .with_help("add `@derive(Repr)` to the error type"),
        );
    }

    // -- construction -------------------------------------------------------

    /// `Ok(value)` / `Err(value)`, checked against `expected` (RFC-0004
    /// §4.2 #2). An expected `Result<T, E> | None` targets the inner
    /// `Result`; the caller widens.
    pub(crate) fn check_result_ctor(
        &mut self,
        variant: ast::Variant,
        value: &ast::Expr,
        expected: Option<TypeId>,
        span: Span,
    ) -> hir::Expr {
        let target = expected.map(|ty| self.types.as_optional(ty).unwrap_or(ty));
        match target {
            Some(ty) if self.types.as_result(ty).is_some() => {
                self.build_result_ctor(variant, value, ty, span)
            }
            Some(TypeId::ERROR) => {
                self.check_expr(value);
                self.error_expr(span)
            }
            Some(ty) => {
                self.check_expr(value);
                let want = self.types.name(ty);
                self.error(
                    Diagnostic::error(format!(
                        "mismatched types: expected `{want}`, found `{variant}(...)`"
                    ))
                    .with_label(span, format!("`{variant}(...)` builds a `Result`")),
                );
                self.error_expr(span)
            }
            None => {
                let payload = self.check_expr(value);
                if payload.ty != TypeId::ERROR {
                    self.cannot_infer_ctor(variant, span);
                }
                self.error_expr(span)
            }
        }
    }

    /// `Ok(value)` / `Err(value)` of the `Result` type `result`.
    pub(crate) fn build_result_ctor(
        &mut self,
        variant: ast::Variant,
        value: &ast::Expr,
        result: TypeId,
        span: Span,
    ) -> hir::Expr {
        let payload_ty = self.payload_ty(result, variant);
        let payload = self.check_expr_hint(value, Some(payload_ty));
        self.finish_result_ctor(variant, payload, result, span)
    }

    /// Wraps an already-checked payload into `Ok(...)` / `Err(...)` of type
    /// `result`, reporting a payload of the wrong type.
    pub(crate) fn finish_result_ctor(
        &mut self,
        variant: ast::Variant,
        payload: hir::Expr,
        result: TypeId,
        span: Span,
    ) -> hir::Expr {
        let want = self.payload_ty(result, variant);
        if payload.ty == TypeId::ERROR {
            return self.error_expr(span);
        }
        if !self.assignable(want, payload.ty) {
            self.mismatch(payload.span, want, payload.ty);
            return self.error_expr(span);
        }
        let payload = self.coerce(payload, want);
        hir::Expr {
            kind: hir::ExprKind::ResultCtor {
                variant,
                value: Box::new(payload),
            },
            ty: result,
            span,
        }
    }

    /// Reports an `Ok(...)` / `Err(...)` whose other payload type nothing
    /// determines.
    pub(crate) fn cannot_infer_ctor(&mut self, variant: ast::Variant, span: Span) {
        let (side, example) = match variant {
            ast::Variant::Ok => ("error", "Ok(1)"),
            ast::Variant::Err => ("success", "Err(\"bad\")"),
        };
        self.error(
            Diagnostic::error(format!("cannot infer the {side} type of `{variant}(...)`"))
                .with_label(span, "no expected `Result` type here")
                .with_help(format!(
                    "annotate it, e.g. `let r: Result<int, str> = {example}`"
                )),
        );
    }

    /// An `Ok(...)` / `Err(...)` argument for a parameter declared
    /// `Result<T, E>` whose type arguments are not inferred yet (RFC-0004
    /// §4.2 #2): the payload infers its own side, and the other side must
    /// come from another argument. `None` when `arg` is not a constructor
    /// of a written `Result`.
    pub(crate) fn deferred_result_ctor(
        &mut self,
        declared: &ast::TypeExpr,
        arg: &ast::Expr,
        generics: &[&str],
        bindings: &mut [Option<TypeId>],
        origin: &mut [Option<Span>],
    ) -> Option<hir::Expr> {
        let ast::ExprKind::ResultCtor { variant, value } = &arg.kind else {
            return None;
        };
        let side = result_side(declared, *variant)?;
        let side_hint = self.subst(side, generics, bindings);
        let payload = self.check_expr_hint(value, side_hint);
        if side_hint.is_none() {
            self.unify_from(side, &payload, generics, bindings, origin);
        }
        Some(match self.subst(declared, generics, bindings) {
            Some(result) => self.finish_result_ctor(*variant, payload, result, arg.span),
            None => {
                if payload.ty != TypeId::ERROR {
                    self.cannot_infer_ctor(*variant, arg.span);
                }
                self.error_expr(arg.span)
            }
        })
    }

    /// `Ok(1) == r` and `Either.Left(1) == x`: an inferred constructor on the
    /// left takes its type from the right operand, which is therefore checked
    /// first. `None` unless the left operand alone needs a hint.
    pub(crate) fn ctor_first_operands(
        &mut self,
        left: &ast::Expr,
        right: &ast::Expr,
    ) -> Option<(hir::Expr, hir::Expr)> {
        let needs = |e: &ast::Expr| is_ctor(e) || self.enum_ctor_needs_hint(e);
        if !needs(left) || needs(right) {
            return None;
        }
        let rhs = self.check_expr(right);
        let lhs = self.check_expr_hint(left, Some(rhs.ty));
        Some((lhs, rhs))
    }

    /// The `variant` payload type of the `Result` type `result`.
    pub(crate) fn payload_ty(&self, result: TypeId, variant: ast::Variant) -> TypeId {
        match (self.types.as_result(result), variant) {
            (Some((ok, _)), ast::Variant::Ok) => ok,
            (Some((_, err)), ast::Variant::Err) => err,
            (None, _) => TypeId::ERROR,
        }
    }

    // -- variant tests ------------------------------------------------------

    /// `value is [not] Ok` / `value is [not] Err` (RFC-0004 §4.3 #2): the
    /// operand, after un-narrowing, must be exactly a `Result<T, E>`.
    pub(crate) fn check_is_variant(
        &mut self,
        value: &ast::Expr,
        variant: ast::Variant,
        negated: bool,
        span: Span,
    ) -> hir::Expr {
        let checked = self.check_expr(value);
        if checked.ty == TypeId::ERROR {
            return self.error_expr(span);
        }
        let narrowed = self.narrowed_local(&checked);
        let tested = self.unnarrowed(checked);
        if self.types.as_result(tested.ty).is_none() {
            let found = self.types.name(tested.ty);
            let op = if negated { "is not" } else { "is" };
            let mut diag = Diagnostic::error(format!(
                "`{op} {variant}` applies to `Result<T, E>`, found `{found}`"
            ))
            .with_label(tested.span, format!("this is {}", a_type(&found)));
            if let Some(id) = narrowed {
                diag = diag.with_help(self.inner_layer_help(id));
            } else if self
                .types
                .as_optional(tested.ty)
                .is_some_and(|inner| self.types.as_result(inner).is_some())
            {
                diag = diag.with_help(
                    "test it with `is None` first, then bind the `Result` to a new local \
                     (`let inner = x`) and test that local",
                );
            }
            self.error(diag);
            return self.error_expr(span);
        }
        hir::Expr {
            kind: hir::ExprKind::IsVariant {
                value: Box::new(tested),
                variant,
                negated,
            },
            ty: TypeId::BOOL,
            span,
        }
    }

    /// Rejects `r is Ok(1)`, which is an `is` comparison and never a
    /// variant test or a payload comparison (RFC-0004 §4.1 #4). `None` when
    /// neither operand is a constructor.
    pub(crate) fn reject_is_ctor(
        &mut self,
        left: &ast::Expr,
        right: &ast::Expr,
        op_span: Span,
        span: Span,
    ) -> Option<hir::Expr> {
        if let Some(rejected) = self.reject_is_variant(left, right, op_span, span) {
            return Some(rejected);
        }
        let variant = [left, right].iter().find_map(|e| match &e.kind {
            ast::ExprKind::ResultCtor { variant, .. } => Some(*variant),
            _ => None,
        })?;
        for operand in [left, right] {
            if !is_ctor(operand) {
                self.check_expr(operand);
            }
        }
        self.error(
            Diagnostic::error(format!("`is` cannot compare a value with `{variant}(...)`"))
                .with_label(op_span, "`is` compares struct and `bytes` references")
                .with_help(format!(
                    "compare payloads with `r == {variant}(...)`, or test the variant with \
                     `r is {variant}`"
                )),
        );
        Some(self.error_expr(span))
    }

    // -- `?` ----------------------------------------------------------------

    /// `operand?` (RFC-0004 §4.4): the `Ok` payload of a `Result` in a
    /// function returning a `Result` with the same error type, or the payload
    /// of a `T | None` in a function returning `U | None`. `expected` is the
    /// type expected of the whole expression.
    pub(crate) fn check_propagate(
        &mut self,
        operand: &ast::Expr,
        expected: Option<TypeId>,
        span: Span,
    ) -> hir::Expr {
        let ret = self.fn_state.ret_ty;
        let hint = match (self.types.get(ret), expected) {
            (Type::Result(_, err), Some(ok)) if ok != TypeId::ERROR => {
                Some(self.types.result_of(ok, err))
            }
            (Type::Optional(_), Some(inner)) if inner != TypeId::ERROR && inner != TypeId::UNIT => {
                Some(self.types.optional_of(inner))
            }
            _ => None,
        };
        let value = self.check_expr_hint(operand, hint);
        if value.ty == TypeId::ERROR || ret == TypeId::ERROR {
            return self.error_expr(span);
        }
        let (kind, payload) = match self.types.get(value.ty) {
            Type::Result(ok, err) => {
                if !self.propagates_result(err, value.span, span) {
                    return self.error_expr(span);
                }
                (hir::PropagateKind::Result, ok)
            }
            Type::Optional(inner) => {
                if !self.propagates_none(value.span, span) {
                    return self.error_expr(span);
                }
                (hir::PropagateKind::Optional, inner)
            }
            _ => {
                let found = self.types.name(value.ty);
                self.error(
                    Diagnostic::error(format!(
                        "`?` applies to `Result<T, E>` or `T | None`, found `{found}`"
                    ))
                    .with_label(value.span, format!("this is {}", a_type(&found))),
                );
                return self.error_expr(span);
            }
        };
        hir::Expr {
            kind: hir::ExprKind::Propagate {
                value: Box::new(value),
                kind,
            },
            ty: payload,
            span,
        }
    }

    /// Whether the enclosing function can return the `Err` of a `Result`
    /// whose error type is `err`, reporting why not.
    fn propagates_result(&mut self, err: TypeId, operand: Span, span: Span) -> bool {
        let ret = self.fn_state.ret_ty;
        if let Some((_, ret_err)) = self.types.as_result(ret) {
            if ret_err == err {
                return true;
            }
            let (from, into) = (self.types.name(err), self.types.name(ret_err));
            let diag = Diagnostic::error(format!(
                "`?` cannot convert the error type `{from}` into `{into}`"
            ))
            .with_label(operand, format!("this `Result` may hold {}", a_type(&from)))
            .with_help(format!(
                "convert explicitly: `if r is Err {{ return Err({into}(...)); }}`"
            ));
            let diag = self.with_ret_label(diag);
            self.error(diag);
            return false;
        }
        if self.main_returns_nothing(span) {
            return false;
        }
        let mut diag =
            Diagnostic::error("`?` on a `Result` requires a function returning `Result`")
                .with_label(span, "this `?` would return an `Err`");
        diag = self.with_ret_label(diag);
        if self.types.as_optional(ret).is_some() {
            diag = diag.with_help("convert explicitly: `if r is Err { return None; }`");
        }
        self.error(diag);
        false
    }

    /// Whether the enclosing function can return `None`, reporting why not.
    fn propagates_none(&mut self, operand: Span, span: Span) -> bool {
        let ret = self.fn_state.ret_ty;
        if self.types.as_optional(ret).is_some() {
            return true;
        }
        if self.main_returns_nothing(span) {
            return false;
        }
        let mut diag =
            Diagnostic::error("`?` on a `T | None` requires a function returning `U | None`")
                .with_label(operand, "this may be `None`");
        diag = self.with_ret_label(diag);
        if self.types.as_result(ret).is_some() {
            diag = diag.with_help("convert explicitly: `if x is None { return Err(...); }`");
        }
        self.error(diag);
        false
    }

    /// Reports `?` in a `main` that returns nothing. Returns whether it did.
    fn main_returns_nothing(&mut self, span: Span) -> bool {
        if !self.fn_state.is_main || self.fn_state.ret_ty != TypeId::UNIT {
            return false;
        }
        self.error(
            Diagnostic::error("`?` cannot be used in a `main` that returns nothing")
                .with_label(span, "this `?` would return from `main`")
                .with_help(
                    "declare `fn main() -> Result<None, E>`, or handle the error with \
                     `is Err`, `unwrap_or`, or `expect`",
                ),
        );
        true
    }

    /// Adds a secondary label on the declared return type of the enclosing
    /// function, when it has one.
    fn with_ret_label(&self, diag: Diagnostic) -> Diagnostic {
        let name = self.types.name(self.fn_state.ret_ty);
        match self.fn_state.ret_span {
            Some(at) => diag.with_secondary(at, format!("the function returns `{name}`")),
            None => diag.with_note(format!("`{}` returns nothing", self.fn_state.fn_name)),
        }
    }

    /// The help for a `return` of a payload where a `Result` is expected:
    /// `wrap it: return Ok(5);` (RFC-0004 §4.2 #3).
    pub(crate) fn wrap_help(
        &self,
        expected: TypeId,
        found: TypeId,
        value: &ast::Expr,
    ) -> Option<String> {
        let (ok, err) = self.types.as_result(expected)?;
        let variant = if found == ok {
            "Ok"
        } else if found == err {
            "Err"
        } else {
            return None;
        };
        Some(format!("wrap it: `return {variant}({});`", snippet(value)))
    }
}

/// Whether `expr` is an `Ok(...)` / `Err(...)` constructor.
fn is_ctor(expr: &ast::Expr) -> bool {
    matches!(expr.kind, ast::ExprKind::ResultCtor { .. })
}

/// The `variant` side of a written `Result<T, E>`.
fn result_side(te: &ast::TypeExpr, variant: ast::Variant) -> Option<&ast::TypeExpr> {
    let ast::TypeExprKind::Named { name, args } = &te.kind else {
        return None;
    };
    match (name.last().as_str(), args.as_slice(), variant) {
        ("Result", [ok, _], ast::Variant::Ok) => Some(ok),
        ("Result", [_, err], ast::Variant::Err) => Some(err),
        _ => None,
    }
}

/// A short rendering of a simple expression for a help message, `...` for
/// anything longer than a literal or a name.
fn snippet(expr: &ast::Expr) -> String {
    match &expr.kind {
        ast::ExprKind::Int(v) => v.to_string(),
        ast::ExprKind::Float(v) => format!("{v:?}"),
        ast::ExprKind::Str(v) => format!("{v:?}"),
        ast::ExprKind::Bool(true) => "True".to_string(),
        ast::ExprKind::Bool(false) => "False".to_string(),
        ast::ExprKind::Name(name) => name.name.clone(),
        _ => "...".to_string(),
    }
}
