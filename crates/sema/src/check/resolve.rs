//! Resolution of written types: builtins, `T | None`, generic classes and
//! the structs in scope (DESIGN §3.9, §3.10, §4.1).

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use crate::check::Checker;
use crate::types::TypeId;

impl Checker<'_> {
    /// Resolves a written type to a [`TypeId`], reporting unknown and
    /// not-yet-supported types.
    pub(crate) fn resolve_type(&mut self, ty: &ast::TypeExpr) -> TypeId {
        match &ty.kind {
            ast::TypeExprKind::Error => TypeId::ERROR,
            ast::TypeExprKind::None => TypeId::UNIT,
            ast::TypeExprKind::Union(members) => self.resolve_union(members, ty.span),
            ast::TypeExprKind::Named { name, args } => {
                let args: Vec<TypeId> = args.iter().map(|a| self.resolve_type(a)).collect();
                if name.segments.len() == 2
                    && self
                        .fn_state
                        .reflect
                        .bindings
                        .contains(name.segments[0].as_str())
                {
                    return self.resolve_descriptor_type(name, &args, ty.span);
                }
                self.resolve_named(name.last(), &args, ty.span)
            }
        }
    }

    /// `T | None`, the optional type formed with `|` (DESIGN §3.8, §3.10; RFC-0018 §4.2 #4).
    fn resolve_union(&mut self, members: &[ast::TypeExpr], span: Span) -> TypeId {
        let resolved: Vec<TypeId> = members.iter().map(|m| self.resolve_type(m)).collect();
        if resolved.contains(&TypeId::ERROR) {
            return TypeId::ERROR;
        }
        let mut nones = 0;
        let mut others: Vec<TypeId> = Vec::new();
        for ty in resolved {
            // `T | None | None` and `(T | None) | None` are both `T | None`.
            let ty = match self.types.as_optional(ty) {
                Some(inner) => {
                    nones += 1;
                    inner
                }
                None => ty,
            };
            if ty == TypeId::UNIT {
                nones += 1;
            } else if !others.contains(&ty) {
                others.push(ty);
            }
        }
        if nones >= 1 && others.len() == 1 {
            return self.types.optional_of(others[0]);
        }
        let written: Vec<String> = others.iter().map(|t| self.types.name(*t)).collect();
        let (message, label) = if others.is_empty() {
            (
                "`None | None` is not a type".to_string(),
                "an optional type needs a member besides `None`",
            )
        } else {
            (
                format!("`{}` is not a valid optional type", written.join(" | ")),
                "only `T | None` is allowed with `|`",
            )
        };
        self.error(
            Diagnostic::error(message)
                .with_label(span, label)
                .with_help(
                    "use `T | None` for an optional value, \
                     or declare a `union` for other sum types",
                )
                .with_note("`|` only forms optional types `T | None`; see DESIGN.md section 3.10"),
        );
        TypeId::ERROR
    }

    fn resolve_named(&mut self, name: &ast::Ident, args: &[TypeId], span: Span) -> TypeId {
        let text = name.as_str();
        let arity_error = |checker: &mut Self, wanted: &str| {
            checker.error(
                Diagnostic::error(format!("`{text}` takes {wanted}"))
                    .with_label(span, "wrong number of type arguments"),
            );
        };
        match text {
            "list" => {
                if args.len() != 1 {
                    arity_error(self, "exactly one type argument, e.g. `list<int>`");
                    return TypeId::ERROR;
                }
                if args[0] == TypeId::ERROR {
                    return TypeId::ERROR;
                }
                if args[0] == TypeId::UNIT {
                    self.error(
                        Diagnostic::error("`list<None>` has no values")
                            .with_label(span, "`None` is not a value type"),
                    );
                    return TypeId::ERROR;
                }
                self.types.list_of(args[0])
            }
            "tuple" => {
                if args.is_empty() {
                    arity_error(self, "at least one type argument, e.g. `tuple<int, str>`");
                    return TypeId::ERROR;
                }
                if args.contains(&TypeId::ERROR) {
                    return TypeId::ERROR;
                }
                if args.contains(&TypeId::UNIT) {
                    self.error(
                        Diagnostic::error("a tuple member cannot have type `None`")
                            .with_label(span, "`None` is not a value type"),
                    );
                    return TypeId::ERROR;
                }
                self.types.tuple_of(args)
            }
            // RFC-0004: the builtin `Result<T, E>`. A type parameter named
            // `Result` was already reported as reserved; its uses stay quiet.
            "Result" if self.type_param(text).is_some() => TypeId::ERROR,
            "Result" => self.resolve_result(args, span),
            "int" | "float" | "bool" | "str" | "bytes" | "c_ptr" if !args.is_empty() => {
                arity_error(self, "no type arguments");
                TypeId::ERROR
            }
            "int" => TypeId::INT,
            "float" => TypeId::FLOAT,
            "bool" => TypeId::BOOL,
            "str" => TypeId::STR,
            "bytes" => TypeId::BYTES,
            "c_ptr" => self.types.c_ptr(),
            "c_int" | "c_str" => self.reject_signature_only_type(text, span),
            "dict" | "set" => self.resolve_hash_type(text, args, span),
            "i8" | "i16" | "i32" | "i64" | "u8" | "u16" | "u32" | "u64" | "f32" | "f64" => {
                let what = format!("the fixed-width type `{text}`");
                self.unsupported(span, &what, "M3");
                TypeId::ERROR
            }
            // DESIGN §3.9, RFC-0008 §4.2 #2: a type parameter, or a generic type.
            _ if self.type_param(text).is_some() => self.resolve_type_param(name, args, span),
            _ if self.has_type_template(name) => self.resolve_generic_nominal(name, args, span),
            // RFC-0006 §4.5: an opaque type of the standard library.
            _ if let Some(kind) = crate::stdlib::lookup_type(&self.key_of(name)) => {
                if !args.is_empty() {
                    arity_error(self, "no type arguments");
                    return TypeId::ERROR;
                }
                self.types.opaque_ty(kind)
            }
            _ if !args.is_empty() && self.nominal_by_key(&self.key_of(name)).is_some() => {
                arity_error(self, "no type arguments; it is not generic");
                TypeId::ERROR
            }
            _ if !args.is_empty() => {
                if self.poisoned.contains(&self.key_of(name)) {
                    return TypeId::ERROR;
                }
                self.error(
                    Diagnostic::error(format!("cannot find type `{text}` in this scope"))
                        .with_label(span, "not a known type"),
                );
                TypeId::ERROR
            }
            _ => match self.nominal_by_key(&self.key_of(name)) {
                Some(class) => self.types.nominal_ty(class),
                None => {
                    if self.poisoned.contains(&self.key_of(name)) {
                        return TypeId::ERROR;
                    }
                    if self.trait_as_type(text, span) {
                        return TypeId::ERROR;
                    }
                    self.error(
                        Diagnostic::error(format!("cannot find type `{text}` in this scope"))
                            .with_label(span, "not a known type")
                            .with_help(
                                "M2 has `int`, `float`, `bool`, `str`, `list<T>`, \
                                 `tuple<A, B>` and the structs declared in this file",
                            ),
                    );
                    TypeId::ERROR
                }
            },
        }
    }

    fn resolve_generic_nominal(
        &mut self,
        name: &ast::Ident,
        args: &[TypeId],
        span: Span,
    ) -> TypeId {
        if self.has_enum_template(name) {
            self.resolve_generic_enum(name, args, span)
        } else {
            self.resolve_generic_class(name, args, span)
        }
    }
}
