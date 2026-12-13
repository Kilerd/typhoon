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
            kind: hir::ExprKind::Bytes(Vec::new()),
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
            kind: hir::ExprKind::BytesGet {
                bytes: Box::new(value),
                index: Box::new(idx),
            },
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
        let (op, ret, bytes_or_str) = match method {
            "append" => (BytesMethod::Append, TypeId::UNIT, false),
            "extend" => (BytesMethod::Extend, TypeId::UNIT, true),
            "clear" => (BytesMethod::Clear, TypeId::UNIT, false),
            "find" => (BytesMethod::Find, TypeId::INT, true),
            "startswith" => (BytesMethod::StartsWith, TypeId::BOOL, true),
            "endswith" => (BytesMethod::EndsWith, TypeId::BOOL, true),
            "decode" => {
                let res = self.types.result_of(TypeId::STR, TypeId::STR);
                (BytesMethod::Decode, res, false)
            }
            "decode_lossy" => (BytesMethod::DecodeLossy, TypeId::STR, false),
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

        let checked = if bytes_or_str {
            let Some(arg) = self.check_bytes_or_str_arg(method, args, span) else {
                return self.error_expr(span);
            };
            vec![arg]
        } else {
            let wanted: &[TypeId] = match op {
                BytesMethod::Append => &[TypeId::INT],
                BytesMethod::Clear | BytesMethod::Decode | BytesMethod::DecodeLossy => &[],
                _ => unreachable!("handled above"),
            };
            let Some(checked) = self.builtin_args("bytes", method, args, wanted, span) else {
                return self.error_expr(span);
            };
            checked
        };

        hir::Expr {
            kind: hir::ExprKind::BytesMethod {
                op,
                recv: Box::new(recv),
                args: checked,
            },
            ty: ret,
            span,
        }
    }

    /// Checks the single `bytes | str` positional parameter of `extend`,
    /// `find`, `startswith`, and `endswith` (RFC-0009 §4.4 #1).
    fn check_bytes_or_str_arg(
        &mut self,
        method: &str,
        args: &[ast::Arg],
        span: Span,
    ) -> Option<hir::Expr> {
        if let Some(kw) = args.iter().find(|a| a.name.is_some()) {
            for arg in args {
                self.check_expr(&arg.value);
            }
            self.error(
                Diagnostic::error(format!("`bytes.{method}` does not take keyword arguments"))
                    .with_label(kw.span, "unexpected keyword argument"),
            );
            return None;
        }
        if args.len() != 1 {
            for arg in args {
                self.check_expr(&arg.value);
            }
            self.error(
                Diagnostic::error(format!(
                    "`bytes.{method}` takes 1 argument but {} {} supplied",
                    args.len(),
                    if args.len() == 1 { "was" } else { "were" }
                ))
                .with_label(span, "wrong number of arguments"),
            );
            return None;
        }
        let value = self.check_expr(&args[0].value);
        if value.ty == TypeId::ERROR || value.ty == TypeId::BYTES || value.ty == TypeId::STR {
            return Some(value);
        }
        let found = self.types.name(value.ty);
        self.error(
            Diagnostic::error(format!("expected `bytes` or `str`, found `{found}`")).with_label(
                value.span,
                format!("expected `bytes` or `str`, found `{found}`"),
            ),
        );
        None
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
            kind: hir::ExprKind::Ord(Box::new(value)),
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
            kind: hir::ExprKind::Chr(Box::new(value)),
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
                kind: hir::ExprKind::FloatToBits(Box::new(recv)),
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
            kind: hir::ExprKind::FloatFromBits(Box::new(bits)),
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
}
