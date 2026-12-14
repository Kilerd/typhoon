//! Built-in `bytes` API, `ord` / `chr`, and `float` bit conversion (RFC-0009).

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use crate::check::{Checker, a_type};
use crate::hir;
use crate::types::{Type, TypeId};

/// The built-in methods of `bytes` (RFC-0009 §4.4 #1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BytesMethod {
    /// `b.append(v: int)`
    Append,
    /// `b.extend(x: bytes | str)`
    Extend,
    /// `b.clear()`
    Clear,
    /// `b.find(x: bytes | str) -> int`
    Find,
    /// `b.startswith(x: bytes | str) -> bool`
    StartsWith,
    /// `b.endswith(x: bytes | str) -> bool`
    EndsWith,
    /// `b.decode() -> Result<str, str>`
    Decode,
    /// `b.decode_lossy() -> str`
    DecodeLossy,
}

impl BytesMethod {
    /// The method name as written in source.
    pub fn as_str(self) -> &'static str {
        match self {
            BytesMethod::Append => "append",
            BytesMethod::Extend => "extend",
            BytesMethod::Clear => "clear",
            BytesMethod::Find => "find",
            BytesMethod::StartsWith => "startswith",
            BytesMethod::EndsWith => "endswith",
            BytesMethod::Decode => "decode",
            BytesMethod::DecodeLossy => "decode_lossy",
        }
    }
}

impl Checker<'_> {
    /// Whether `ty` is `bytes` or `bytes | None` (RFC-0009 §4.1 #6).
    pub(crate) fn is_bytes_or_opt(&self, ty: TypeId) -> bool {
        ty == TypeId::BYTES || self.types.as_optional(ty) == Some(TypeId::BYTES)
    }

    /// Conversion help for a type mismatch between `str` and `bytes`
    /// (RFC-0009 §4.5 #6).
    pub(crate) fn bytes_str_mismatch_help(
        &self,
        expected: TypeId,
        found: TypeId,
    ) -> Option<&'static str> {
        match (self.types.get(expected), self.types.get(found)) {
            (Type::Bytes, Type::Str) => Some("convert with `s.encode()`"),
            (Type::Str, Type::Bytes) => Some(
                "decode it with `b.decode()`, which returns a `Result`, or with `b.decode_lossy()`",
            ),
            _ => None,
        }
    }

    /// `bytes()` constructor (RFC-0009 §4.1 #3): takes no arguments.
    pub(crate) fn check_bytes_ctor(&mut self, args: &[ast::Arg], span: Span) -> hir::Expr {
        if !args.is_empty() {
            for arg in args {
                self.check_expr(&arg.value);
            }
            self.error(
                Diagnostic::error("bytes() takes no arguments")
                    .with_label(span, "expected no arguments")
                    .with_help(
                        "build bytes with a `b\"...\"` literal, `s.encode()`, or `append` and `extend`",
                    ),
            );
            return self.error_expr(span);
        }
        hir::Expr {
            kind: hir::ExprKind::Bytes(Box::new(hir::BytesExpr::Literal(Vec::new()))),
            ty: TypeId::BYTES,
            span,
        }
    }

    /// `b[i]` on a `bytes` value (RFC-0009 §4.3 #1).
    pub(crate) fn check_bytes_index(
        &mut self,
        value: hir::Expr,
        index: &ast::Expr,
        span: Span,
    ) -> hir::Expr {
        let idx = self.check_expr(index);
        if idx.ty != TypeId::ERROR && idx.ty != TypeId::INT {
            let found = self.types.name(idx.ty);
            self.error(
                Diagnostic::error(format!("a bytes index must be an `int`, found `{found}`"))
                    .with_label(idx.span, format!("this is {}", a_type(&found))),
            );
            return self.error_expr(span);
        }
        hir::Expr {
            kind: hir::ExprKind::Bytes(Box::new(hir::BytesExpr::Get {
                bytes: Box::new(value),
                index: Box::new(idx),
            })),
            ty: TypeId::INT,
            span,
        }
    }

    /// Shared check and lowering for `b[i] = v` in both plain and unpacking
    /// assignments (RFC-0009 §4.3 #2–#3).
    pub(crate) fn finish_bytes_index_assign(
        &mut self,
        bytes: hir::Expr,
        index: &ast::Expr,
        value: hir::Expr,
    ) -> Option<hir::Stmt> {
        let index = self.check_expr(index);
        let index = self.expect_ty(index, TypeId::INT);
        if !self.assignable(TypeId::INT, value.ty) {
            self.mismatch(value.span, TypeId::INT, value.ty);
            return None;
        }
        let value = self.coerce(value, TypeId::INT);
        Some(hir::Stmt::SetByte {
            bytes,
            index,
            value,
        })
    }

    /// Built-in methods on `bytes` (RFC-0009 §4.4 #1).
    pub(crate) fn check_bytes_method(
        &mut self,
        recv: hir::Expr,
        name: &ast::Ident,
        args: &[ast::Arg],
        span: Span,
    ) -> hir::Expr {
        let method = name.as_str();
        let (op, ret) = match method {
            "append" => (BytesMethod::Append, TypeId::UNIT),
            "extend" => (BytesMethod::Extend, TypeId::UNIT),
            "clear" => (BytesMethod::Clear, TypeId::UNIT),
            "find" => (BytesMethod::Find, TypeId::INT),
            "startswith" => (BytesMethod::StartsWith, TypeId::BOOL),
            "endswith" => (BytesMethod::EndsWith, TypeId::BOOL),
            "decode" => (
                BytesMethod::Decode,
                self.types.result_of(TypeId::STR, TypeId::STR),
            ),
            "decode_lossy" => (BytesMethod::DecodeLossy, TypeId::STR),
            other => {
                for arg in args {
                    self.check_expr(&arg.value);
                }
                self.error(
                    Diagnostic::error(format!("`bytes` has no method `{other}`"))
                        .with_label(name.span, "unknown method")
                        .with_help(
                            "`bytes` has `append`, `extend`, `clear`, `find`, \
                             `startswith`, `endswith`, `decode` and `decode_lossy`",
                        ),
                );
                return self.error_expr(span);
            }
        };

        let checked = match op {
            BytesMethod::Extend
            | BytesMethod::Find
            | BytesMethod::StartsWith
            | BytesMethod::EndsWith => {
                let Some(arg) = self.check_bytes_or_str_arg("bytes", method, args, span) else {
                    return self.error_expr(span);
                };
                vec![arg]
            }
            BytesMethod::Append => {
                let Some(checked) = self.builtin_args("bytes", method, args, &[TypeId::INT], span)
                else {
                    return self.error_expr(span);
                };
                checked
            }
            BytesMethod::Clear | BytesMethod::Decode | BytesMethod::DecodeLossy => {
                let Some(checked) = self.builtin_args("bytes", method, args, &[], span) else {
                    return self.error_expr(span);
                };
                checked
            }
        };

        hir::Expr {
            kind: hir::ExprKind::Bytes(Box::new(hir::BytesExpr::Method {
                op,
                recv: Box::new(recv),
                args: checked,
            })),
            ty: ret,
            span,
        }
    }

    /// Validates that `args` has no keyword arguments and exactly `expected_len`
    /// positional arguments, checking every argument expression on error so
    /// secondary diagnostics still surface.
    fn check_positional_arity(
        &mut self,
        receiver: &str,
        method: &str,
        args: &[ast::Arg],
        expected_len: usize,
        span: Span,
    ) -> bool {
        if let Some(kw) = args.iter().find(|a| a.name.is_some()) {
            for arg in args {
                self.check_expr(&arg.value);
            }
            self.error(
                Diagnostic::error(format!(
                    "`{receiver}.{method}` does not take keyword arguments"
                ))
                .with_label(kw.span, "unexpected keyword argument"),
            );
            return false;
        }
        if args.len() != expected_len {
            for arg in args {
                self.check_expr(&arg.value);
            }
            self.error(
                Diagnostic::error(format!(
                    "`{receiver}.{method}` takes {expected_len} argument{} but {} {} supplied",
                    if expected_len == 1 { "" } else { "s" },
                    args.len(),
                    if args.len() == 1 { "was" } else { "were" }
                ))
                .with_label(span, "wrong number of arguments"),
            );
            return false;
        }
        true
    }

    /// Checks a slice of positional arguments against `wanted`, appending each
    /// coerced expression into `into` and returning whether all matched.
    fn check_typed_args(
        &mut self,
        args: &[ast::Arg],
        wanted: &[TypeId],
        into: &mut Vec<hir::Expr>,
    ) -> bool {
        let mut ok = true;
        for (arg, want) in args.iter().zip(wanted) {
            let value = self.check_expr_hint(&arg.value, Some(*want));
            if !self.assignable(*want, value.ty) {
                self.mismatch(value.span, *want, value.ty);
                ok = false;
                continue;
            }
            into.push(self.coerce(value, *want));
        }
        ok
    }

    /// Checks the fixed argument list of a builtin method, returning the
    /// checked arguments when the arity and types match.
    pub(crate) fn builtin_args(
        &mut self,
        receiver: &str,
        method: &str,
        args: &[ast::Arg],
        wanted: &[TypeId],
        span: Span,
    ) -> Option<Vec<hir::Expr>> {
        if !self.check_positional_arity(receiver, method, args, wanted.len(), span) {
            return None;
        }
        let mut checked = Vec::with_capacity(args.len());
        self.check_typed_args(args, wanted, &mut checked)
            .then_some(checked)
    }

    /// Checks a single `bytes | str` positional parameter (RFC-0009 §4.4 #1,
    /// RFC-0010 §4.1 #2).
    pub(crate) fn check_bytes_or_str_arg(
        &mut self,
        receiver: &str,
        method: &str,
        args: &[ast::Arg],
        span: Span,
    ) -> Option<hir::Expr> {
        self.check_bytes_or_str_plus_args(receiver, method, args, &[], span)?
            .into_iter()
            .next()
    }

    /// Checks a `bytes | str` leading positional argument followed by fixed
    /// typed positional arguments (RFC-0009 §4.4 #1, RFC-0013 §4.4 #3).
    pub(crate) fn check_bytes_or_str_plus_args(
        &mut self,
        receiver: &str,
        method: &str,
        args: &[ast::Arg],
        tail_wanted: &[TypeId],
        span: Span,
    ) -> Option<Vec<hir::Expr>> {
        let expected_len = 1 + tail_wanted.len();
        if !self.check_positional_arity(receiver, method, args, expected_len, span) {
            return None;
        }
        let mut checked = Vec::with_capacity(expected_len);
        let mut ok = true;
        let first = self.check_expr(&args[0].value);
        if first.ty == TypeId::ERROR || first.ty == TypeId::BYTES || first.ty == TypeId::STR {
            checked.push(first);
        } else {
            let found = self.types.name(first.ty);
            self.error(
                Diagnostic::error(format!("expected `bytes` or `str`, found `{found}`"))
                    .with_label(
                        first.span,
                        format!("expected `bytes` or `str`, found `{found}`"),
                    ),
            );
            ok = false;
        }
        let tail_ok = self.check_typed_args(&args[1..], tail_wanted, &mut checked);
        (ok && tail_ok).then_some(checked)
    }

    /// `ord(s: str) -> int` (RFC-0009 §4.6 #1).
    ///
    /// A literal argument written directly in the source is evaluated here,
    /// before constant folding; any other argument is checked at run time.
    pub(crate) fn check_ord(&mut self, args: &[ast::Arg], span: Span) -> hir::Expr {
        if args.len() != 1 {
            for arg in args {
                self.check_expr(&arg.value);
            }
            self.error(
                Diagnostic::error(format!(
                    "`ord` takes 1 argument but {} were supplied",
                    args.len()
                ))
                .with_label(span, "wrong number of arguments"),
            );
            return self.error_expr(span);
        }
        if let ast::ExprKind::Str(text) = &args[0].value.kind {
            let mut chars = text.chars();
            if let (Some(ch), None) = (chars.next(), chars.next()) {
                return hir::Expr {
                    kind: hir::ExprKind::Int(ch as i64),
                    ty: TypeId::INT,
                    span,
                };
            }
            let count = text.chars().count();
            self.error(
                Diagnostic::error(format!(
                    "ord() expected a character, but string of length {count} found"
                ))
                .with_label(
                    args[0].value.span,
                    format!("string has length {count}, expected 1"),
                ),
            );
            return self.error_expr(span);
        }
        let value = self.check_expr(&args[0].value);
        if value.ty == TypeId::ERROR {
            return self.error_expr(span);
        }
        if value.ty != TypeId::STR {
            self.mismatch(value.span, TypeId::STR, value.ty);
            return self.error_expr(span);
        }
        hir::Expr {
            kind: hir::ExprKind::Bytes(Box::new(hir::BytesExpr::Ord(Box::new(value)))),
            ty: TypeId::INT,
            span,
        }
    }

    /// `chr(n: int) -> str` (RFC-0009 §4.6 #2).
    pub(crate) fn check_chr(&mut self, args: &[ast::Arg], span: Span) -> hir::Expr {
        if args.len() != 1 {
            for arg in args {
                self.check_expr(&arg.value);
            }
            self.error(
                Diagnostic::error(format!(
                    "`chr` takes 1 argument but {} were supplied",
                    args.len()
                ))
                .with_label(span, "wrong number of arguments"),
            );
            return self.error_expr(span);
        }
        let value = self.check_expr(&args[0].value);
        if value.ty == TypeId::ERROR {
            return self.error_expr(span);
        }
        if value.ty != TypeId::INT {
            self.mismatch(value.span, TypeId::INT, value.ty);
            return self.error_expr(span);
        }
        hir::Expr {
            kind: hir::ExprKind::Bytes(Box::new(hir::BytesExpr::Chr(Box::new(value)))),
            ty: TypeId::STR,
            span,
        }
    }

    /// `x.to_bits() -> int` on `float` (RFC-0009 §4.7 #1).
    pub(crate) fn check_float_method(
        &mut self,
        recv: hir::Expr,
        name: &ast::Ident,
        args: &[ast::Arg],
        span: Span,
    ) -> hir::Expr {
        if name.as_str() == "to_bits" {
            if self
                .builtin_args("float", "to_bits", args, &[], span)
                .is_none()
            {
                return self.error_expr(span);
            }
            return hir::Expr {
                kind: hir::ExprKind::Bytes(Box::new(hir::BytesExpr::FloatToBits(Box::new(recv)))),
                ty: TypeId::INT,
                span,
            };
        }
        for arg in args {
            self.check_expr(&arg.value);
        }
        self.error(
            Diagnostic::error(format!("`float` has no method `{}`", name.as_str()))
                .with_label(name.span, "unknown method")
                .with_help("`float` has `to_bits`"),
        );
        self.error_expr(span)
    }

    /// Whether `base.attr` is `float.from_bits` and no local named `float` is
    /// in scope (RFC-0009 §4.7 #2).
    pub(crate) fn is_float_from_bits(&self, base: &ast::Expr, attr: &ast::Ident) -> bool {
        let ast::ExprKind::Name(name) = &base.kind else {
            return false;
        };
        name.as_str() == "float"
            && attr.as_str() == "from_bits"
            && self.fn_state.scope.get("float").is_none()
    }

    /// `float.from_bits(n: int) -> float` (RFC-0009 §4.7 #2).
    pub(crate) fn check_float_from_bits(&mut self, args: &[ast::Arg], span: Span) -> hir::Expr {
        let Some(mut checked) = self.builtin_args("float", "from_bits", args, &[TypeId::INT], span)
        else {
            return self.error_expr(span);
        };
        let Some(bits) = checked.pop() else {
            return self.error_expr(span);
        };
        hir::Expr {
            kind: hir::ExprKind::Bytes(Box::new(hir::BytesExpr::FloatFromBits(Box::new(bits)))),
            ty: TypeId::FLOAT,
            span,
        }
    }

    /// Reports calling a constant such as `ord(...)` when `const ord: int = 1`
    /// is in scope (RFC-0009 §4.6 #4, §4.14 #2).
    pub(crate) fn check_const_call(
        &mut self,
        name: &ast::Ident,
        callee_span: Span,
        args: &[ast::Arg],
        span: Span,
    ) -> Option<hir::Expr> {
        let key = self.key_of(name);
        let entry = self.consts.get(&key)?;
        let ty = self.types.name(entry.value.ty());
        for arg in args {
            self.check_expr(&arg.value);
        }
        self.error(
            Diagnostic::error(format!("cannot call a value of type `{ty}`"))
                .with_label(callee_span, format!("`{}` is a constant", name.as_str())),
        );
        Some(self.error_expr(span))
    }

    /// Reports a `struct` or `trait` declared with the reserved name `bytes`
    /// (RFC-0009 §4.14 #2).
    pub(crate) fn check_reserved_bytes_type(&mut self, name: &str, span: Span) -> bool {
        if name != "bytes" {
            return false;
        }
        self.error(
            Diagnostic::error("the name `bytes` is reserved for the builtin type")
                .with_label(span, "pick another name"),
        );
        true
    }

    /// Lowers a `bytes` literal `b"..."`.
    pub(crate) fn bytes_lit(&self, data: &[u8], span: Span) -> hir::Expr {
        hir::Expr {
            kind: hir::ExprKind::Bytes(Box::new(hir::BytesExpr::Literal(data.to_vec()))),
            ty: TypeId::BYTES,
            span,
        }
    }

    /// Lowers `len(b)` on `bytes`.
    pub(crate) fn bytes_len_expr(&self, value: hir::Expr, span: Span) -> hir::Expr {
        hir::Expr {
            kind: hir::ExprKind::Bytes(Box::new(hir::BytesExpr::Len(Box::new(value)))),
            ty: TypeId::INT,
            span,
        }
    }

    /// Lowers `a + c` on `bytes`.
    pub(crate) fn bytes_concat_expr(
        &self,
        lhs: hir::Expr,
        rhs: hir::Expr,
        span: Span,
    ) -> hir::Expr {
        hir::Expr {
            kind: hir::ExprKind::Bytes(Box::new(hir::BytesExpr::Concat {
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            })),
            ty: TypeId::BYTES,
            span,
        }
    }

    /// Lowers `a == c` / `a != c` on `bytes`.
    pub(crate) fn bytes_eq_kind(op: hir::CmpOp, lhs: hir::Expr, rhs: hir::Expr) -> hir::ExprKind {
        hir::ExprKind::Bytes(Box::new(hir::BytesExpr::Eq {
            op,
            lhs: Box::new(lhs),
            rhs: Box::new(rhs),
        }))
    }

    /// Dispatches RFC-0009 builtins (`bytes`, `ord`, `chr`).
    pub(crate) fn check_bytes_builtin(
        &mut self,
        builtin: &str,
        args: &[ast::Arg],
        span: Span,
    ) -> hir::Expr {
        match builtin {
            "bytes" => self.check_bytes_ctor(args, span),
            "ord" => self.check_ord(args, span),
            _ => self.check_chr(args, span),
        }
    }

    /// Constructs a `RefEq` (`is` / `is not`) expression.
    pub(crate) fn ref_eq(
        &self,
        lhs: hir::Expr,
        rhs: hir::Expr,
        negated: bool,
        span: Span,
    ) -> hir::Expr {
        hir::Expr {
            kind: hir::ExprKind::RefEq {
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
                negated,
            },
            ty: TypeId::BOOL,
            span,
        }
    }

    /// Reports a binary or comparison operand type mismatch, attaching
    /// `float(x)` or `encode()`/`decode()` help when applicable.
    pub(crate) fn report_operand_mismatch(
        &mut self,
        lhs: &hir::Expr,
        rhs: &hir::Expr,
        numeric_note: bool,
        span: Span,
    ) -> hir::Expr {
        let (l, r) = (self.types.name(lhs.ty), self.types.name(rhs.ty));
        let mut diag = Diagnostic::error(format!("mismatched types: expected `{l}`, found `{r}`"))
            .with_label(rhs.span, format!("expected `{l}`, found `{r}`"))
            .with_secondary(lhs.span, format!("this is {}", a_type(&l)));
        if (lhs.ty == TypeId::FLOAT && rhs.ty == TypeId::INT)
            || (lhs.ty == TypeId::INT && rhs.ty == TypeId::FLOAT)
        {
            diag = diag.with_help("use `float(x)` to convert an `int` to a `float`");
            if numeric_note {
                diag = diag.with_note(
                    "there are no implicit numeric conversions, see DESIGN.md section 4.3",
                );
            }
        } else if let Some(help) = self.bytes_str_mismatch_help(lhs.ty, rhs.ty) {
            diag = diag.with_help(help);
        }
        self.error(diag);
        self.error_expr(span)
    }
}
