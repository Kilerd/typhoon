//! C foreign function interface (RFC-0007 §4.2–§4.4, §4.6, §4.10).
//!
//! Collects `extern` blocks, checks `@link(...)` input forms, enforces
//! boundary types and reserved C symbol names, checks program-wide C symbol
//! signature consistency, lowers C calls to [`hir::ExprKind::ExternCall`],
//! and records native-only uses for the WebAssembly backend.

use std::collections::{HashMap, HashSet};

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use crate::check::Checker;
use crate::hir;
use crate::types::{Type, TypeId};

/// Permitted boundary types description, for diagnostics (RFC-0007 §4.3 #1).
const PERMITTED_TYPES_NOTE: &str = concat!(
    "permitted C boundary types are `int`, `float`, `bool`, `c_int`, ",
    "`c_str`, `c_str | None`, `c_ptr`, and `c_ptr | None`",
);

/// The LLVM-level ABI category of a boundary type, used to verify that
/// multiple declarations of the same C symbol agree (§4.6 #5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExternAbi {
    /// 64-bit integer (`i64`).
    I64,
    /// 64-bit IEEE-754 float (`double`).
    F64,
    /// C `_Bool` (`zeroext i1`).
    Bool,
    /// 32-bit C `int` (`i32`).
    I32,
    /// Opaque C pointer (`ptr`), shared by `c_str`, `c_ptr`, and their `| None` forms.
    Ptr,
}

/// A boundary type written in an `extern` function signature (RFC-0007 §4.3 #1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExternType {
    /// `int` (`i64` <-> `int64_t`).
    Int,
    /// `float` (`double` <-> `double`).
    Float,
    /// `bool` (`zeroext i1` <-> `_Bool`).
    Bool,
    /// `c_int` (`i32` <-> C `int`, range-checked on entry, sign-extended on return).
    CInt,
    /// `c_str` (`ptr` <-> non-NULL NUL-terminated `const char *`).
    CStr,
    /// `c_str | None` (`ptr` <-> nullable NUL-terminated `const char *`).
    CStrOpt,
    /// `c_ptr` (`ptr` <-> non-NULL opaque C pointer).
    CPtr,
    /// `c_ptr | None` (`ptr` <-> nullable opaque C pointer).
    CPtrOpt,
}

impl ExternType {
    /// The LLVM ABI category this boundary type lowers to (§4.6 #5).
    pub fn abi(self) -> ExternAbi {
        match self {
            ExternType::Int => ExternAbi::I64,
            ExternType::Float => ExternAbi::F64,
            ExternType::Bool => ExternAbi::Bool,
            ExternType::CInt => ExternAbi::I32,
            ExternType::CStr | ExternType::CStrOpt | ExternType::CPtr | ExternType::CPtrOpt => {
                ExternAbi::Ptr
            }
        }
    }
}

/// Return type of an `extern` function (RFC-0007 §4.3 #1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExternRet {
    /// No `->`: C `void`, Typhoon `None`.
    Void,
    /// A value boundary type.
    Value(ExternType),
}

impl ExternRet {
    /// The LLVM ABI return category, or `None` for `void`.
    pub fn abi(self) -> Option<ExternAbi> {
        match self {
            ExternRet::Void => None,
            ExternRet::Value(ty) => Some(ty.abi()),
        }
    }
}

/// Classification of one `@link("...")` input string (RFC-0007 §4.4 #1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LinkKind {
    /// A C source file (`*.c`).
    CSource,
    /// A static archive (`*.a`).
    Archive,
    /// A relocatable object file (`*.o`).
    Object,
    /// A system library name matching `[A-Za-z][A-Za-z0-9_]*`.
    SystemLib,
}

/// One `@link("...")` attribute collected from an `extern` block in module
/// order then source order (RFC-0007 §4.4 #3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkInput {
    /// What kind of input the string names.
    pub kind: LinkKind,
    /// The string literal written inside `@link("...")`.
    pub raw: String,
    /// Span of the `@link("...")` attribute (carries the declaring `FileId`).
    pub span: Span,
}

/// What kind of construct a [`NativeOnlyUse`] represents
/// (RFC-0007 §4.10 #1, RFC-0010 §4.5 #6, RFC-0012 §4.6 #2, RFC-0013 §4.8 #1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeOnlyKind {
    /// A call to a C function declared in an `extern` block.
    ExternCall,
    /// An import or call of a native-only virtual `std` module or item.
    StdVirtual,
    /// An import or call of a native-only source `std` module or item (RFC-0012 §4.6 #2).
    StdSource,
}

/// Syntactic form of a [`NativeOnlyUse`], selecting its primary diagnostic
/// label (RFC-0012 §4.6 #4, RFC-0013 §4.8 #2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeOnlyForm {
    /// A module import (`import std.<mod>`).
    ModuleImport,
    /// An item import (`import std.<mod>.<Item>`).
    ItemImport,
    /// A call expression (`extern` function or native-only `std` function).
    Call,
}

/// One native-only use collected during name resolution (RFC-0007 §4.10 #1,
/// RFC-0010 §4.5 #6, RFC-0012 §4.6 #2, RFC-0013 §4.8 #1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeOnlyUse {
    /// Display name reported in diagnostics, e.g. `"libc.strlen"` or `"std.signal"`.
    pub display: String,
    /// Canonical source of the use: the `extern` block name for `ExternCall`,
    /// or the canonical standard library module path (e.g. `"std.signal"`,
    /// unaffected by `as` aliases) for `StdVirtual`.
    pub source: String,
    /// Source span of the import or call expression.
    pub span: Span,
    /// Span of the entry module's `import` through which the declaring module
    /// was reached, or `None` when the use is in the entry module.
    pub entry_import: Option<Span>,
    /// Whether this use comes from an `extern` block or a virtual `std` module.
    pub kind: NativeOnlyKind,
    /// Whether this use is a module import, an item import, or a call.
    pub form: NativeOnlyForm,
}

/// Payload of [`hir::ExprKind::ExternCall`] (RFC-0007 §4.2, §4.12).
#[derive(Debug, Clone)]
pub struct ExternCall {
    /// The C symbol name, used verbatim in LLVM IR.
    pub symbol: String,
    /// The display name qualified by its block (e.g. `"libc.strlen"`),
    /// used in boundary panic messages.
    pub display: String,
    /// Boundary types of the parameters, parallel to `args`.
    pub params: Vec<ExternType>,
    /// Boundary return type.
    pub ret: ExternRet,
    /// Positional arguments in source order.
    pub args: Vec<hir::Expr>,
}

/// Recorded C ABI signature for program-wide symbol consistency checks (§4.6 #5).
#[derive(Debug, Clone)]
struct ExternSymbolSig {
    params: Vec<ExternAbi>,
    ret: Option<ExternAbi>,
    span: Span,
}

/// One checked C function signature inside an `extern` block.
#[derive(Debug, Clone)]
pub(crate) struct ExternFnSig {
    pub(crate) symbol: String,
    pub(crate) display: String,
    pub(crate) params: Vec<(ExternType, TypeId)>,
    pub(crate) ret: ExternRet,
    pub(crate) ret_ty: TypeId,
    pub(crate) span: Span,
}

/// One checked `extern` block.
#[derive(Debug, Clone)]
pub(crate) struct ExternBlockEntry {
    pub(crate) name: String,
    pub(crate) name_span: Span,
    pub(crate) fns: HashMap<String, ExternFnSig>,
    pub(crate) first_fn: Option<String>,
}

/// Program-wide FFI state kept on [`Checker`].
#[derive(Default)]
pub(crate) struct Ffi {
    /// Extern blocks by item key (`"libc"`, `"posix.libc"`).
    pub(crate) blocks: HashMap<String, ExternBlockEntry>,
    /// Program-wide C symbols by C name, for §4.6 #5 ABI consistency checks.
    symbols: HashMap<String, ExternSymbolSig>,
    /// Validated `@link` inputs, in module order then source order.
    pub(crate) links: Vec<LinkInput>,
    /// Native-only uses collected in module order then source order.
    pub(crate) native_only_uses: Vec<NativeOnlyUse>,
    /// Deduplication set for native-only uses per source span.
    seen_uses: HashSet<Span>,
}

impl Ffi {
    /// Where the extern block `key` was declared, if it exists.
    pub(crate) fn block_span(&self, key: &str) -> Option<Span> {
        self.blocks.get(key).map(|b| b.name_span)
    }

    /// Whether a native-only use at `span` has already been recorded.
    pub(crate) fn has_seen_use(&self, span: Span) -> bool {
        self.seen_uses.contains(&span)
    }

    /// Records a native-only use once per source span (§4.10 #1).
    pub(crate) fn record_native_only(&mut self, use_info: NativeOnlyUse) {
        if self.seen_uses.insert(use_info.span) {
            self.native_only_uses.push(use_info);
        }
    }
}

/// Classifies a `@link("...")` string without touching the file system
/// (RFC-0007 §4.4 #1).
pub(crate) fn classify_link(raw: &str, span: Span) -> Result<LinkKind, Box<Diagnostic>> {
    if raw.is_empty() {
        return Err(Box::new(
            Diagnostic::error("`@link` path cannot be empty").with_label(
                span,
                "expected a C source, archive, object, or system library",
            ),
        ));
    }
    if let Some(lib) = raw.strip_prefix("-l")
        && !lib.contains('/')
        && !lib.contains('\\')
        && !lib.contains('.')
    {
        let name = if lib.is_empty() { "m" } else { lib };
        return Err(Box::new(
            Diagnostic::error(format!("write the library name alone: `@link(\"{name}\")`"))
                .with_label(span, "do not include `-l`"),
        ));
    }
    if raw.starts_with('-') {
        return Err(Box::new(
            Diagnostic::error(format!("`@link` input `{raw}` cannot start with `-`"))
                .with_label(span, "linker and compiler flags are not allowed in `@link`")
                .with_help("pass a relative path such as `./name.c`, or a plain library name"),
        ));
    }
    if raw.ends_with(".c") {
        return Ok(LinkKind::CSource);
    }
    if raw.ends_with(".a") {
        return Ok(LinkKind::Archive);
    }
    if raw.ends_with(".o") {
        return Ok(LinkKind::Object);
    }
    if raw.ends_with(".so")
        || raw.ends_with(".dylib")
        || raw.ends_with(".tbd")
        || raw.ends_with(".dll")
        || raw.contains(".so.")
    {
        return Err(Box::new(
            Diagnostic::error("a dynamic library cannot be linked into a Typhoon binary")
                .with_label(span, "dynamic libraries are not accepted")
                .with_help("link the static archive, such as `libfoo.a`, instead"),
        ));
    }
    if raw.ends_with(".cc")
        || raw.ends_with(".cpp")
        || raw.ends_with(".cxx")
        || raw.ends_with(".m")
        || raw.ends_with(".mm")
    {
        return Err(Box::new(
            Diagnostic::error("only C sources (`.c`) can be compiled")
                .with_label(span, "unsupported source file suffix"),
        ));
    }
    if let Some(lib) = raw.strip_prefix("lib")
        && !lib.is_empty()
        && !raw.contains('/')
        && !raw.contains('\\')
        && !raw.contains('.')
        && is_system_lib_name(lib)
    {
        return Err(Box::new(
            Diagnostic::error(format!("write the library name alone: `@link(\"{lib}\")`"))
                .with_label(span, "do not include the `lib` prefix"),
        ));
    }
    if is_system_lib_name(raw) {
        return Ok(LinkKind::SystemLib);
    }
    Err(Box::new(
        Diagnostic::error(format!("invalid `@link` input `{raw}`")).with_label(
            span,
            "expected a `.c`, `.a`, or `.o` file, or a system library name",
        ),
    ))
}

/// Whether `s` matches `[A-Za-z][A-Za-z0-9_]*`.
fn is_system_lib_name(s: &str) -> bool {
    let mut bytes = s.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    first.is_ascii_alphabetic() && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

impl Checker<'_> {
    /// Registers an `extern` block, validates its `@link` attributes and
    /// function signatures (RFC-0007 §4.2–§4.4, §4.6, RFC-0012 §4.3 #2).
    pub(crate) fn collect_extern(&mut self, decl: &ast::ExternDecl) {
        self.display_from(decl.name.span);
        let key = self.decl_key(&decl.name);
        if self.modules.get(self.module_of(decl.span)).is_std {
            let label_span =
                if decl.links.is_empty() && !decl.is_pub && decl.span.end >= decl.span.start + 6 {
                    Span::new(decl.span.file, decl.span.start, decl.span.start + 6)
                } else {
                    decl.name.span
                };
            self.error(
                Diagnostic::error("`extern` blocks are not allowed in standard library modules")
                    .with_label(
                        label_span,
                        "standard library modules call runtime primitives through virtual `std` modules",
                    ),
            );
            self.poisoned.insert(key);
            return;
        }
        if self.duplicate_name(&key, decl.name.span) {
            self.poisoned.insert(key);
            return;
        }
        for link in &decl.links {
            match classify_link(&link.value, link.span) {
                Ok(kind) => self.ffi.links.push(LinkInput {
                    kind,
                    raw: link.value.clone(),
                    span: link.span,
                }),
                Err(diag) => self.error(*diag),
            }
        }

        let block_name = decl.name.name.clone();
        let mut fns = HashMap::new();
        let mut first_fn = None;
        for func in &decl.fns {
            if first_fn.is_none() {
                first_fn = Some(func.name.name.clone());
            }
            self.check_extern_fn_decl(func, &block_name, &mut fns);
        }

        self.ffi.blocks.insert(
            key,
            ExternBlockEntry {
                name: block_name,
                name_span: decl.name.span,
                fns,
                first_fn,
            },
        );
    }

    /// Validates one `fn` signature inside an `extern` block.
    fn check_extern_fn_decl(
        &mut self,
        func: &ast::ExternFn,
        block_name: &str,
        fns: &mut HashMap<String, ExternFnSig>,
    ) {
        let fn_name = func.name.as_str();
        self.check_reserved_c_name(fn_name, func.name.span);

        if let Some(prev) = fns.get(fn_name) {
            let prev_span = prev.span;
            self.error(
                Diagnostic::error(format!(
                    "C function `{fn_name}` is declared twice in extern block `{block_name}`"
                ))
                .with_label(func.name.span, "duplicate C function declaration")
                .with_secondary(prev_span, "first declared here"),
            );
            return;
        }

        let (params, mut ok) = self.check_extern_fn_params(&func.params);
        let (ret, ret_ty) = match &func.ret {
            None => (ExternRet::Void, TypeId::UNIT),
            Some(ty) => match self.resolve_extern_type(ty) {
                Some((ety, ty_id)) => (ExternRet::Value(ety), ty_id),
                None => {
                    ok = false;
                    (ExternRet::Void, TypeId::ERROR)
                }
            },
        };

        if ok {
            self.record_extern_symbol_abi(fn_name, &params, ret, func.span);
        }

        fns.insert(
            fn_name.to_string(),
            ExternFnSig {
                symbol: fn_name.to_string(),
                display: format!("{block_name}.{fn_name}"),
                params,
                ret,
                ret_ty,
                span: func.span,
            },
        );
    }

    /// Validates parameter names and boundary types of one `extern` function.
    fn check_extern_fn_params(
        &mut self,
        raw_params: &[(ast::Ident, ast::TypeExpr)],
    ) -> (Vec<(ExternType, TypeId)>, bool) {
        let mut seen_params: Vec<&str> = Vec::new();
        let mut params = Vec::with_capacity(raw_params.len());
        let mut ok = true;
        for (pname, pty) in raw_params {
            if seen_params.contains(&pname.as_str()) {
                self.error(
                    Diagnostic::error(format!(
                        "the parameter `{}` is declared twice",
                        pname.as_str()
                    ))
                    .with_label(pname.span, "duplicate parameter"),
                );
            }
            seen_params.push(pname.as_str());
            match self.resolve_extern_type(pty) {
                Some(pair) => params.push(pair),
                None => ok = false,
            }
        }
        (params, ok)
    }

    /// Checks and records the program-wide C ABI signature for `fn_name` (§4.6 #5).
    fn record_extern_symbol_abi(
        &mut self,
        fn_name: &str,
        params: &[(ExternType, TypeId)],
        ret: ExternRet,
        span: Span,
    ) {
        let abi_params: Vec<ExternAbi> = params.iter().map(|(e, _)| e.abi()).collect();
        let abi_ret = ret.abi();
        if let Some(prev) = self.ffi.symbols.get(fn_name).cloned() {
            if prev.params != abi_params || prev.ret != abi_ret {
                self.error(
                    Diagnostic::error(format!(
                        "C function `{fn_name}` is declared with two different signatures"
                    ))
                    .with_label(span, "incompatible signature here")
                    .with_secondary(prev.span, "first declared here"),
                );
            }
        } else {
            self.ffi.symbols.insert(
                fn_name.to_string(),
                ExternSymbolSig {
                    params: abi_params,
                    ret: abi_ret,
                    span,
                },
            );
        }
    }

    /// Rejects reserved C symbol names (RFC-0007 §4.6 #3; RFC-0012 §4.3 #2
    /// forbids `extern` blocks in source `std` modules altogether in v1, so
    /// `ty_*` remains reserved everywhere and a user entry file named `std.ty`
    /// never bypasses this check).
    fn check_reserved_c_name(&mut self, name: &str, span: Span) {
        let msg = if name == "main" {
            Some(
                concat!(
                    "the C name `main` is reserved: ",
                    "the program entry point is generated by the compiler",
                )
                .to_string(),
            )
        } else if name.starts_with("ty_") {
            Some(format!(
                "the C name `{name}` is reserved for the Typhoon runtime"
            ))
        } else if name.starts_with("GC_") {
            Some(format!(
                "the C name `{name}` is reserved for the garbage collector"
            ))
        } else if name.starts_with("__")
            || (name.starts_with('_') && name.as_bytes().get(1).is_some_and(u8::is_ascii_uppercase))
        {
            Some(format!("the C name `{name}` is reserved by C"))
        } else {
            None
        };
        if let Some(msg) = msg {
            self.error(Diagnostic::error(msg).with_label(span, "reserved C symbol name"));
        }
    }

    /// Resolves a type written inside an `extern` signature to `(ExternType, TypeId)`
    /// (RFC-0007 §4.3 #1).
    fn resolve_extern_type(&mut self, ty: &ast::TypeExpr) -> Option<(ExternType, TypeId)> {
        match &ty.kind {
            ast::TypeExprKind::Error => None,
            ast::TypeExprKind::None => {
                self.error(
                    Diagnostic::error("type `None` cannot be passed to or returned from C")
                        .with_label(ty.span, "not a C boundary type")
                        .with_note(PERMITTED_TYPES_NOTE)
                        .with_help("omit `->` for a C function returning `void`"),
                );
                None
            }
            ast::TypeExprKind::Named { name, args } => {
                let text = name.last().as_str();
                if matches!(text, "c_int" | "c_str" | "c_ptr") && !args.is_empty() {
                    self.error(
                        Diagnostic::error(format!("`{text}` takes no type arguments"))
                            .with_label(ty.span, "wrong number of type arguments"),
                    );
                    return None;
                }
                match text {
                    "int" if args.is_empty() => Some((ExternType::Int, TypeId::INT)),
                    "float" if args.is_empty() => Some((ExternType::Float, TypeId::FLOAT)),
                    "bool" if args.is_empty() => Some((ExternType::Bool, TypeId::BOOL)),
                    "c_int" => Some((ExternType::CInt, TypeId::INT)),
                    "c_str" => Some((ExternType::CStr, TypeId::STR)),
                    "c_ptr" => {
                        let ptr = self.types.c_ptr();
                        Some((ExternType::CPtr, ptr))
                    }
                    "str" if args.is_empty() => {
                        self.error(
                            Diagnostic::error("type `str` cannot be passed to or returned from C")
                                .with_label(ty.span, "not a C boundary type")
                                .with_note(PERMITTED_TYPES_NOTE)
                                .with_help(concat!(
                                    "write `c_str`: the string is copied and ",
                                    "NUL-terminated for the call",
                                )),
                        );
                        None
                    }
                    _ => {
                        let resolved = self.resolve_type(ty);
                        if resolved != TypeId::ERROR {
                            self.reject_non_boundary_type(resolved, ty.span);
                        }
                        None
                    }
                }
            }
            ast::TypeExprKind::Union(members) => self.resolve_extern_union(members, ty.span),
        }
    }

    /// Resolves `c_str | None` and `c_ptr | None` in an `extern` signature.
    fn resolve_extern_union(
        &mut self,
        members: &[ast::TypeExpr],
        span: Span,
    ) -> Option<(ExternType, TypeId)> {
        let mut has_none = false;
        let mut non_none: Vec<&ast::TypeExpr> = Vec::new();
        for member in members {
            if matches!(member.kind, ast::TypeExprKind::None) {
                has_none = true;
            } else {
                non_none.push(member);
            }
        }
        if has_none
            && non_none.len() == 1
            && let ast::TypeExprKind::Named { name, args } = &non_none[0].kind
            && args.is_empty()
        {
            match name.last().as_str() {
                "c_str" => {
                    let ty = self.types.optional_of(TypeId::STR);
                    return Some((ExternType::CStrOpt, ty));
                }
                "c_ptr" => {
                    let ptr = self.types.c_ptr();
                    let ty = self.types.optional_of(ptr);
                    return Some((ExternType::CPtrOpt, ty));
                }
                "c_int" => {
                    self.error(
                        Diagnostic::error(
                            "type `c_int | None` cannot be passed to or returned from C",
                        )
                        .with_label(span, "not a C boundary type")
                        .with_note(PERMITTED_TYPES_NOTE),
                    );
                    return None;
                }
                _ => {}
            }
        }
        let resolved = self.resolve_type(&ast::TypeExpr::new(
            ast::TypeExprKind::Union(members.to_vec()),
            span,
        ));
        if resolved != TypeId::ERROR {
            self.reject_non_boundary_type(resolved, span);
        }
        None
    }

    /// Reports a resolved Typhoon type that is not permitted at the C boundary.
    fn reject_non_boundary_type(&mut self, ty: TypeId, span: Span) {
        let name = self.types.name(ty);
        let mut diag = Diagnostic::error(format!(
            "type `{name}` cannot be passed to or returned from C"
        ))
        .with_label(span, "not a C boundary type");
        if matches!(
            self.types.get(ty),
            Type::Struct(_)
                | Type::Tuple(_)
                | Type::Result(..)
                | Type::List(_)
                | Type::Dict(..)
                | Type::Set(_)
        ) {
            diag = diag.with_note("the layout of Typhoon values is not part of the C ABI");
        }
        diag = diag.with_note(PERMITTED_TYPES_NOTE);
        if ty == TypeId::STR {
            diag = diag
                .with_help("write `c_str`: the string is copied and NUL-terminated for the call");
        }
        self.error(diag);
    }

    /// Reports `c_int` or `c_str` written outside an `extern` signature (§4.3 #2).
    pub(crate) fn reject_signature_only_type(&mut self, name: &str, span: Span) -> TypeId {
        let replacement = if name == "c_int" { "int" } else { "str" };
        self.error(
            Diagnostic::error(format!(
                "`{name}` can only be used in an `extern` function signature"
            ))
            .with_label(span, "only valid in an `extern` signature")
            .with_help(format!("use `{replacement}`")),
        );
        TypeId::ERROR
    }

    /// Checks a call `B.f(args)` when `base` names an `extern` block.
    /// Returns `None` if `base` does not name an `extern` block.
    pub(crate) fn try_check_extern_call(
        &mut self,
        base: &ast::Expr,
        attr: &ast::Ident,
        args: &[ast::Arg],
        span: Span,
    ) -> Option<hir::Expr> {
        let ast::ExprKind::Name(block_ident) = &base.kind else {
            return None;
        };
        if self.fn_state.scope.contains(block_ident.as_str()) {
            return None;
        }
        let key = self.key_of(block_ident);
        let block = self.ffi.blocks.get(&key)?.clone();
        Some(self.check_extern_call(&block, attr, args, span))
    }

    /// Checks a call to function `attr` of extern block `block` (§4.2 #3).
    fn check_extern_call(
        &mut self,
        block: &ExternBlockEntry,
        attr: &ast::Ident,
        args: &[ast::Arg],
        span: Span,
    ) -> hir::Expr {
        let Some(sig) = block.fns.get(attr.as_str()).cloned() else {
            return self.fail_extern_call(
                args,
                span,
                Diagnostic::error(format!(
                    "extern block `{}` has no function `{}`",
                    block.name,
                    attr.as_str()
                ))
                .with_label(attr.span, "unknown C function")
                .with_secondary(
                    block.name_span,
                    format!("extern block `{}` declared here", block.name),
                ),
            );
        };

        if let Some(kw) = args.iter().find(|a| a.name.is_some()) {
            return self.fail_extern_call(
                args,
                span,
                Diagnostic::error("C functions take positional arguments only")
                    .with_label(kw.span, "keyword argument not allowed in a C call"),
            );
        }

        if args.len() != sig.params.len() {
            return self.fail_extern_call(
                args,
                span,
                Diagnostic::error(format!(
                    "`{}` takes {} argument{} but {} {} supplied",
                    sig.display,
                    sig.params.len(),
                    if sig.params.len() == 1 { "" } else { "s" },
                    args.len(),
                    if args.len() == 1 { "was" } else { "were" }
                ))
                .with_label(span, "wrong number of arguments")
                .with_secondary(sig.span, format!("`{}` declared here", sig.display)),
            );
        }

        let Some(checked) = self.check_extern_call_args(args, &sig.params) else {
            return self.error_expr(span);
        };

        // Ensure every emitted `ExternCall` is recorded as native-only by
        // construction (deduplicated by span against the Qualify pass).
        self.record_extern_call_use(&sig.display, &block.name, span);

        hir::Expr {
            kind: hir::ExprKind::ExternCall(ExternCall {
                symbol: sig.symbol,
                display: sig.display,
                params: sig.params.iter().map(|(e, _)| *e).collect(),
                ret: sig.ret,
                args: checked,
            }),
            ty: sig.ret_ty,
            span,
        }
    }

    /// Records a checked `extern` function call as a native-only use.
    fn record_extern_call_use(&mut self, display: &str, block_name: &str, span: Span) {
        let module = self.module_of(span);
        let entry_import = self.modules.entry_import_of(module);
        self.record_native_only(
            module,
            NativeOnlyUse {
                display: display.to_string(),
                source: block_name.to_string(),
                span,
                entry_import,
                kind: NativeOnlyKind::ExternCall,
                form: NativeOnlyForm::Call,
            },
        );
    }

    /// Checks `args` for secondary diagnostics, emits `diag`, and returns an error expr.
    fn fail_extern_call(&mut self, args: &[ast::Arg], span: Span, diag: Diagnostic) -> hir::Expr {
        for arg in args {
            self.check_expr(&arg.value);
        }
        self.error(diag);
        self.error_expr(span)
    }

    /// Type-checks and coerces positional arguments of an `extern` call.
    fn check_extern_call_args(
        &mut self,
        args: &[ast::Arg],
        params: &[(ExternType, TypeId)],
    ) -> Option<Vec<hir::Expr>> {
        let mut checked = Vec::with_capacity(args.len());
        let mut ok = true;
        for (arg, &(_, want)) in args.iter().zip(params) {
            let value = self.check_expr_hint(&arg.value, Some(want));
            if !self.assignable(want, value.ty) {
                self.mismatch(value.span, want, value.ty);
                ok = false;
                continue;
            }
            checked.push(self.coerce(value, want));
        }
        ok.then_some(checked)
    }

    /// Reports a bare `extern` block used as a value (§4.2 #4).
    pub(crate) fn extern_block_as_value(&mut self, name: &ast::Ident) -> Option<hir::Expr> {
        let key = self.key_of(name);
        let block = self.ffi.blocks.get(&key)?.clone();
        let example = match &block.first_fn {
            Some(f) => format!("{}.{f}(...)", block.name),
            None => format!("{}.name(...)", block.name),
        };
        self.error(
            Diagnostic::error(format!("extern block `{}` is not a value", block.name))
                .with_label(name.span, "an extern block cannot be used as a value")
                .with_help(format!("call one of its functions, as in `{example}`")),
        );
        Some(self.error_expr(name.span))
    }

    /// Reports `B.f` (not called) when `B` is an `extern` block (§4.2 #4).
    pub(crate) fn extern_fn_as_value(
        &mut self,
        base: &ast::Expr,
        attr: &ast::Ident,
        span: Span,
    ) -> Option<hir::Expr> {
        let ast::ExprKind::Name(block_ident) = &base.kind else {
            return None;
        };
        if self.fn_state.scope.contains(block_ident.as_str()) {
            return None;
        }
        let key = self.key_of(block_ident);
        let block = self.ffi.blocks.get(&key)?.clone();
        if let Some(sig) = block.fns.get(attr.as_str()) {
            self.error(
                Diagnostic::error(format!("C function `{}` must be called", sig.display))
                    .with_label(span, "C functions cannot be used as values")
                    .with_help(format!("call it: `{}(...)`", sig.display)),
            );
        } else {
            self.error(
                Diagnostic::error(format!(
                    "extern block `{}` has no function `{}`",
                    block.name,
                    attr.as_str()
                ))
                .with_label(attr.span, "unknown C function")
                .with_secondary(
                    block.name_span,
                    format!("extern block `{}` declared here", block.name),
                ),
            );
        }
        Some(self.error_expr(span))
    }

    /// Reports a call to a C function with explicit type arguments (`B.f<T>(...)`).
    pub(crate) fn try_reject_extern_type_args(
        &mut self,
        callee: &ast::Expr,
        type_args: &[ast::TypeExpr],
        args: &[ast::Arg],
        span: Span,
    ) -> Option<hir::Expr> {
        let ast::ExprKind::Attribute { base, attr } = &callee.kind else {
            return None;
        };
        let ast::ExprKind::Name(block_ident) = &base.kind else {
            return None;
        };
        if self.fn_state.scope.contains(block_ident.as_str()) {
            return None;
        }
        let key = self.key_of(block_ident);
        let block = self.ffi.blocks.get(&key)?.clone();
        let arg_span = type_args
            .first()
            .zip(type_args.last())
            .map_or(callee.span, |(a, b)| a.span.merge(b.span));
        for arg in args {
            self.check_expr(&arg.value);
        }
        self.error(
            Diagnostic::error(format!(
                "C function `{}.{}` cannot take type arguments",
                block.name,
                attr.as_str()
            ))
            .with_label(arg_span, "C functions are not generic"),
        );
        Some(self.error_expr(span))
    }

    /// Whether `expr` is a call to a C function (used by `consts.rs`, §4.2 #7).
    pub(crate) fn is_extern_call_expr(&self, expr: &ast::Expr) -> bool {
        let ast::ExprKind::Call { callee, .. } = &expr.kind else {
            return false;
        };
        let ast::ExprKind::Attribute { base, .. } = &callee.kind else {
            return false;
        };
        let ast::ExprKind::Name(block_ident) = &base.kind else {
            return false;
        };
        self.ffi.blocks.contains_key(&self.key_of(block_ident))
    }
}
