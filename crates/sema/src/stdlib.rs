//! Built-in virtual standard library table (RFC-0006 §4.1, §4.7).
//!
//! Standard modules (`std.env`, `std.io`, `std.fs`) are virtual: the loader
//! classifies every import starting with `std` without touching the file
//! system, and `sema` resolves them against the static table below.

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use crate::check::Checker;
use crate::hir;
use crate::types::{OpaqueKind, TypeId, TypeTable};

/// Which compilation targets support a standard library item (RFC-0006 §4.1 #6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Targets {
    /// Supported on both the native and WebAssembly backends.
    Both,
    /// Supported only on the native backend.
    // RFC-0006 §4.1 #6 keeps the field for RFC-0007's first native-only item.
    #[expect(dead_code, reason = "no item in RFC-0006 is native-only")]
    NativeOnly,
}

/// A built-in standard library function lowered via [`crate::hir::ExprKind::StdCall`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StdFn {
    /// `std.env.args() -> list<str>`.
    EnvArgs,
    /// `std.io.read_stdin() -> Result<str, std.io.IoError>`.
    IoReadStdin,
    /// `std.io.read_line() -> Result<str | None, std.io.IoError>`.
    IoReadLine,
    /// `std.fs.read_text(path: str) -> Result<str, std.io.IoError>`.
    FsReadText,
    /// `std.fs.read_bytes(path: str) -> Result<bytes, std.io.IoError>` (RFC-0009 §4.9).
    FsReadBytes,
    /// `std.io.IoError.message(self) -> str`.
    IoErrorMessage,
}

impl StdFn {
    /// The module path that owns this function (or its receiver type).
    pub(crate) fn module(self) -> &'static str {
        match self {
            StdFn::EnvArgs => "std.env",
            StdFn::IoReadStdin | StdFn::IoReadLine | StdFn::IoErrorMessage => "std.io",
            StdFn::FsReadText | StdFn::FsReadBytes => "std.fs",
        }
    }

    /// The bare function or method name.
    pub(crate) fn name(self) -> &'static str {
        match self {
            StdFn::EnvArgs => "args",
            StdFn::IoReadStdin => "read_stdin",
            StdFn::IoReadLine => "read_line",
            StdFn::FsReadText => "read_text",
            StdFn::FsReadBytes => "read_bytes",
            StdFn::IoErrorMessage => "message",
        }
    }

    /// The qualified display name used in HIR dumps and diagnostics.
    pub(crate) fn qualified_name(self) -> &'static str {
        match self {
            StdFn::EnvArgs => "std.env.args",
            StdFn::IoReadStdin => "std.io.read_stdin",
            StdFn::IoReadLine => "std.io.read_line",
            StdFn::FsReadText => "std.fs.read_text",
            StdFn::FsReadBytes => "std.fs.read_bytes",
            StdFn::IoErrorMessage => "std.io.IoError.message",
        }
    }

    /// The parameter and return types of `self` in `types`.
    pub(crate) fn signature(self, types: &mut TypeTable) -> (Vec<TypeId>, TypeId) {
        match self {
            StdFn::EnvArgs => (Vec::new(), types.list_of(TypeId::STR)),
            StdFn::IoReadStdin => {
                let err = types.opaque_ty(OpaqueKind::IoError);
                (Vec::new(), types.result_of(TypeId::STR, err))
            }
            StdFn::IoReadLine => {
                let opt = types.optional_of(TypeId::STR);
                let err = types.opaque_ty(OpaqueKind::IoError);
                (Vec::new(), types.result_of(opt, err))
            }
            StdFn::FsReadText => {
                let err = types.opaque_ty(OpaqueKind::IoError);
                (vec![TypeId::STR], types.result_of(TypeId::STR, err))
            }
            StdFn::FsReadBytes => {
                let err = types.opaque_ty(OpaqueKind::IoError);
                (vec![TypeId::STR], types.result_of(TypeId::BYTES, err))
            }
            StdFn::IoErrorMessage => {
                let err = types.opaque_ty(OpaqueKind::IoError);
                (vec![err], TypeId::STR)
            }
        }
    }
}

/// What a standard library module item is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StdItemKind {
    /// A free function in the module.
    Fn(StdFn),
    /// A built-in opaque type declared in the module.
    Type(OpaqueKind),
}

/// One row of the built-in standard library table (RFC-0006 §4.1 #2, §4.7 #2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StdItem {
    /// Dotted module path, e.g. `"std.io"`.
    pub(crate) module: &'static str,
    /// Item name within the module, e.g. `"read_line"`.
    pub(crate) name: &'static str,
    /// Whether this item is a function or an opaque type.
    pub(crate) kind: StdItemKind,
    /// Which compilation targets support this item.
    pub(crate) targets: Targets,
}

/// Every built-in standard library module, in alphabetical order.
pub(crate) const STD_MODULES: &[&str] = &["std.env", "std.fs", "std.io"];

/// Every item declared by the built-in standard library modules.
pub(crate) const STD_ITEMS: &[StdItem] = &[
    StdItem {
        module: "std.env",
        name: "args",
        kind: StdItemKind::Fn(StdFn::EnvArgs),
        targets: Targets::Both,
    },
    StdItem {
        module: "std.io",
        name: "read_stdin",
        kind: StdItemKind::Fn(StdFn::IoReadStdin),
        targets: Targets::Both,
    },
    StdItem {
        module: "std.io",
        name: "read_line",
        kind: StdItemKind::Fn(StdFn::IoReadLine),
        targets: Targets::Both,
    },
    StdItem {
        module: "std.io",
        name: "IoError",
        kind: StdItemKind::Type(OpaqueKind::IoError),
        targets: Targets::Both,
    },
    StdItem {
        module: "std.fs",
        name: "read_text",
        kind: StdItemKind::Fn(StdFn::FsReadText),
        targets: Targets::Both,
    },
    StdItem {
        module: "std.fs",
        name: "read_bytes",
        kind: StdItemKind::Fn(StdFn::FsReadBytes),
        targets: Targets::Both,
    },
];

/// Whether `path` names a built-in standard library module.
pub(crate) fn has_module(path: &str) -> bool {
    STD_MODULES.contains(&path)
}

/// Every item declared by the standard module `module`.
pub(crate) fn module_items(module: &str) -> impl Iterator<Item = &'static StdItem> {
    STD_ITEMS.iter().filter(move |item| item.module == module)
}

/// Looks up the item `name` in the standard module `module`.
pub(crate) fn lookup_item(module: &str, name: &str) -> Option<&'static StdItem> {
    STD_ITEMS
        .iter()
        .find(|item| item.module == module && item.name == name)
}

/// Looks up a program-wide key such as `"std.fs.read_text"`.
pub(crate) fn lookup_key(key: &str) -> Option<&'static StdItem> {
    let (module, name) = key.rsplit_once('.')?;
    lookup_item(module, name)
}

/// Looks up a standard library function by its program-wide key.
pub(crate) fn lookup_fn(key: &str) -> Option<StdFn> {
    match lookup_key(key)?.kind {
        StdItemKind::Fn(func) => Some(func),
        StdItemKind::Type(_) => None,
    }
}

/// Looks up a standard library opaque type by its program-wide key.
pub(crate) fn lookup_type(key: &str) -> Option<OpaqueKind> {
    match lookup_key(key)?.kind {
        StdItemKind::Type(kind) => Some(kind),
        StdItemKind::Fn(_) => None,
    }
}

/// Finds an item named `name` in any standard module other than `exclude_module`,
/// for the "did you mean" help diagnostic (RFC-0006 §4.1 #4).
pub(crate) fn find_item_elsewhere(name: &str, exclude_module: &str) -> Option<&'static StdItem> {
    STD_ITEMS
        .iter()
        .find(|item| item.name == name && item.module != exclude_module)
}

impl Checker<'_> {
    /// Checks a call of the standard library item `item`: a function call, or
    /// an attempt to construct an opaque type.
    pub(crate) fn check_std_item_call(
        &mut self,
        item: &StdItem,
        callee_span: Span,
        args: &[ast::Arg],
        span: Span,
    ) -> hir::Expr {
        match item.kind {
            StdItemKind::Fn(func) => self.check_std_call(func, args, span),
            StdItemKind::Type(kind) => self.reject_opaque_ctor(kind, callee_span, args, span),
        }
    }

    /// Checks a call to a built-in standard library function (RFC-0006 §4.7 #5–#6).
    fn check_std_call(&mut self, func: StdFn, args: &[ast::Arg], span: Span) -> hir::Expr {
        let (param_tys, ret_ty) = func.signature(&mut self.types);
        let Some(checked) = self.builtin_args(func.module(), func.name(), args, &param_tys, span)
        else {
            return self.error_expr(span);
        };
        hir::Expr {
            kind: hir::ExprKind::StdCall {
                func,
                args: checked,
            },
            ty: ret_ty,
            span,
        }
    }

    /// Reports a constructor call on an opaque built-in type such as `io.IoError(...)`
    /// (RFC-0006 §4.5 #2).
    fn reject_opaque_ctor(
        &mut self,
        kind: OpaqueKind,
        callee_span: Span,
        args: &[ast::Arg],
        span: Span,
    ) -> hir::Expr {
        for arg in args {
            self.check_expr(&arg.value);
        }
        self.error(
            Diagnostic::error(format!(
                "the type `{}` has no constructor",
                kind.qualified_name()
            ))
            .with_label(callee_span, "cannot be constructed"),
        );
        self.error_expr(span)
    }

    /// Checks a method call on an opaque built-in type (RFC-0006 §4.5 #2, §4.7 #5).
    pub(crate) fn check_opaque_method(
        &mut self,
        recv: hir::Expr,
        kind: OpaqueKind,
        name: &ast::Ident,
        args: &[ast::Arg],
        span: Span,
    ) -> hir::Expr {
        match (kind, name.as_str()) {
            (OpaqueKind::IoError, "message") => {
                let Some(_) = self.builtin_args(kind.qualified_name(), "message", args, &[], span)
                else {
                    return self.error_expr(span);
                };
                hir::Expr {
                    kind: hir::ExprKind::StdCall {
                        func: StdFn::IoErrorMessage,
                        args: vec![recv],
                    },
                    ty: TypeId::STR,
                    span,
                }
            }
            _ => {
                for arg in args {
                    self.check_expr(&arg.value);
                }
                self.error(
                    Diagnostic::error(format!(
                        "`{}` has no method `{}`",
                        kind.qualified_name(),
                        name.as_str()
                    ))
                    .with_label(name.span, "unknown method"),
                );
                self.error_expr(span)
            }
        }
    }
}

#[cfg(test)]
#[path = "stdlib_tests.rs"]
mod tests;
