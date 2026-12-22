//! Built-in capabilities, reserved names, properties, and associated functions
//! of pure `enum` types (RFC-0018 §4.5–§4.6, §4.8).

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use crate::check::Checker;
use crate::hir;
use crate::traits::{Builtin, SynthKind};
use crate::types::{EnumId, EnumKind, Nominal, Type, TypeId};

/// The six reserved built-in member names on every pure `enum` (RFC-0018 §4.5 #4).
const PURE_ENUM_RESERVED: [&str; 6] = [
    "name",
    "ordinal",
    "value",
    "values",
    "from_name",
    "from_value",
];

/// The three built-in traits implemented automatically on every pure `enum`
/// (RFC-0018 §4.5 #1).
pub(crate) const PURE_ENUM_BUILTINS: [Builtin; 3] = [Builtin::Eq, Builtin::Hash, Builtin::Repr];

/// Whether `name` is one of the six reserved built-in pure `enum` names.
pub(crate) fn is_pure_enum_reserved(name: &str) -> bool {
    PURE_ENUM_RESERVED.contains(&name)
}

/// Whether `builtin` is one of the three default built-in traits of a pure `enum`.
pub(crate) fn is_pure_enum_builtin_trait(builtin: Builtin) -> bool {
    PURE_ENUM_BUILTINS.contains(&builtin)
}

/// Whether `name` is a built-in read-only instance property of a pure `enum`.
pub(crate) fn is_pure_enum_property(name: &str) -> bool {
    matches!(name, "name" | "ordinal" | "value")
}

/// Whether `name` is a built-in associated function of a pure `enum`.
pub(crate) fn is_pure_enum_assoc(name: &str) -> bool {
    matches!(name, "values" | "from_name" | "from_value")
}

impl Checker<'_> {
    /// Reports a member or method name colliding with one of the six reserved
    /// pure `enum` built-in names (RFC-0018 §4.8 #6).
    pub(crate) fn report_pure_enum_reserved(
        &mut self,
        enum_name: &str,
        name: &str,
        span: Span,
        help: &str,
    ) {
        self.error(
            Diagnostic::error(format!(
                "`{name}` is a reserved built-in member of pure `enum` `{enum_name}`"
            ))
            .with_label(span, "reserved built-in member name")
            .with_help(help),
        );
    }

    /// Reports redundant `@derive(Eq | Hash | Repr)` on a pure `enum`,
    /// coalesced into a single diagnostic per `@derive(...)` attribute
    /// (RFC-0018 §4.5 #3, §4.8 #13).
    pub(crate) fn report_redundant_pure_derives(
        &mut self,
        enum_name: &str,
        redundant: &[(Builtin, Span)],
    ) {
        let Some(&(_, first_span)) = redundant.first() else {
            return;
        };
        let list = redundant
            .iter()
            .map(|(b, _)| format!("`{}`", b.name()))
            .collect::<Vec<_>>()
            .join(", ");
        let mut diag = Diagnostic::error(format!(
            "pure `enum` `{enum_name}` already implements {list} by default"
        ))
        .with_label(first_span, "redundant in `@derive(...)`")
        .with_help(format!(
            "remove {list} from `@derive(...)`; only `Ord` needs to be derived on an `enum`"
        ));
        for &(_, span) in redundant.iter().skip(1) {
            diag = diag.with_secondary(span, "also redundant in `@derive(...)`");
        }
        self.error(diag);
    }

    /// Reports an attempt to override built-in `Eq`, `Hash`, or `Repr` on a
    /// pure `enum` (RFC-0018 §4.5 #3, §4.8 #14).
    pub(crate) fn report_pure_enum_builtin_override(
        &mut self,
        enum_name: &str,
        trait_name: &str,
        span: Span,
        decl_span: Option<Span>,
    ) {
        let mut diag = Diagnostic::error(format!(
            "cannot override built-in `{trait_name}` on pure `enum` `{enum_name}`"
        ))
        .with_label(
            span,
            format!("`{trait_name}` is built in on every pure `enum`"),
        )
        .with_help(format!(
            "pure `enum` `{enum_name}` already implements `{trait_name}` by default"
        ));
        if let Some(decl_span) = decl_span {
            diag = diag.with_secondary(
                decl_span,
                format!("pure `enum` `{enum_name}` declared here"),
            );
        }
        self.error(diag);
    }

    /// Lowers a built-in property read (`e.name`, `e.ordinal`, `e.value`) on a
    /// pure `enum` value; returns `Err(obj)` unchanged when `obj` is not a
    /// pure `enum` or `attr` is not a built-in property (RFC-0018 §4.6, §4.8 #16).
    pub(crate) fn check_pure_enum_property(
        &mut self,
        obj: hir::Expr,
        attr: &ast::Ident,
        span: Span,
    ) -> Result<hir::Expr, hir::Expr> {
        let Type::Enum(id) = self.types.get(obj.ty) else {
            return Err(obj);
        };
        if self.types.enum_info(id).kind != EnumKind::Pure {
            return Err(obj);
        }
        match attr.as_str() {
            "ordinal" => Ok(hir::Expr {
                kind: hir::ExprKind::EnumTag(Box::new(obj)),
                ty: TypeId::INT,
                span,
            }),
            "name" => {
                let func = self.synth_fn(SynthKind::EnumName, obj.ty, span);
                Ok(self.call_fn(func, vec![obj], vec![0], span))
            }
            "value" => {
                let info = self.types.enum_info(id);
                if info.backing_type().is_some() {
                    let func = self.synth_fn(SynthKind::EnumValue, obj.ty, span);
                    return Ok(self.call_fn(func, vec![obj], vec![0], span));
                }
                if info.backing_invalid {
                    return Ok(self.error_expr(span));
                }
                let enum_name = self.types.nominal_name(Nominal::Enum(id));
                let bare_name = self.types.nominal_bare_name(Nominal::Enum(id)).to_string();
                self.error(
                    Diagnostic::error(format!(
                        "enum `{enum_name}` has no backing type, so `.value` is not available"
                    ))
                    .with_label(attr.span, "no backing type on this enum")
                    .with_help(format!(
                        "use `.ordinal` for the 0-based index, or declare a backing type such as \
                         `enum {bare_name}: int` or `enum {bare_name}: str`"
                    )),
                );
                Ok(self.error_expr(span))
            }
            _ => Err(obj),
        }
    }

    /// Reports assignment (`=` or compound `op=`) to a read-only built-in
    /// property of a pure `enum` (RFC-0018 §4.8 #18). Returns `true` when
    /// reported.
    pub(crate) fn reject_pure_enum_prop_assign(
        &mut self,
        obj: &hir::Expr,
        attr: &ast::Ident,
    ) -> bool {
        let Type::Enum(id) = self.types.get(obj.ty) else {
            return false;
        };
        if self.types.enum_info(id).kind != EnumKind::Pure || !is_pure_enum_property(attr.as_str())
        {
            return false;
        }
        let enum_name = self.types.nominal_name(Nominal::Enum(id));
        self.error(
            Diagnostic::error(format!(
                "cannot assign to built-in property `{}` of enum `{enum_name}`",
                attr.as_str()
            ))
            .with_label(attr.span, "built-in enum properties are read-only"),
        );
        true
    }

    /// Reports reading or calling an instance property on the enum type itself,
    /// e.g. `Color.name` (RFC-0018 §4.8 #19).
    pub(crate) fn report_property_on_type(&mut self, id: EnumId, name: &ast::Ident) {
        let enum_name = self.types.nominal_name(Nominal::Enum(id));
        let prop = name.as_str();
        self.error(
            Diagnostic::error(format!(
                "property `{prop}` must be accessed on a value of enum `{enum_name}`, not the type"
            ))
            .with_label(name.span, "accessed on the type")
            .with_help(format!("read `.{prop}` on a `{enum_name}` value")),
        );
    }

    /// Reports calling a built-in property as a method on an enum value,
    /// e.g. `c.name()` (RFC-0018 §4.8 #19).
    pub(crate) fn report_property_called(
        &mut self,
        id: EnumId,
        base_name: Option<&str>,
        name: &ast::Ident,
    ) {
        let enum_name = self.types.nominal_name(Nominal::Enum(id));
        let prop = name.as_str();
        let help = match base_name {
            Some(recv) => format!("write `{recv}.{prop}` without `()`"),
            None => format!("remove `()` to read `.{prop}`"),
        };
        self.error(
            Diagnostic::error(format!(
                "`{prop}` is a property of enum `{enum_name}`, not a method"
            ))
            .with_label(name.span, "not a method")
            .with_help(help),
        );
    }

    /// Checks a built-in associated function call (`E.values()`,
    /// `E.from_name(str)`, `E.from_value(...)`) or a misplaced property call
    /// (`E.name()`) on a pure `enum`. Returns `None` for non-built-in names.
    pub(crate) fn check_pure_enum_assoc_call(
        &mut self,
        id: EnumId,
        name: &ast::Ident,
        args: &[ast::Arg],
        span: Span,
    ) -> Option<hir::Expr> {
        if self.types.enum_info(id).kind != EnumKind::Pure {
            return None;
        }
        let text = name.as_str();
        if is_pure_enum_property(text) {
            self.report_property_on_type(id, name);
            return Some(self.discard_call(args, span));
        }
        match text {
            "values" => Some(self.check_enum_values_call(id, args, span)),
            "from_name" => Some(self.check_enum_lookup_call(
                id,
                name,
                args,
                TypeId::STR,
                SynthKind::EnumFromName,
                span,
            )),
            "from_value" => Some(self.check_enum_from_value_call(id, name, args, span)),
            _ => None,
        }
    }

    fn check_enum_values_call(&mut self, id: EnumId, args: &[ast::Arg], span: Span) -> hir::Expr {
        if !args.is_empty() {
            let enum_name = self.types.nominal_name(Nominal::Enum(id));
            self.error(
                Diagnostic::error(format!(
                    "`{enum_name}.values` takes 0 arguments but {} {} supplied",
                    args.len(),
                    if args.len() == 1 { "was" } else { "were" }
                ))
                .with_label(args[0].span, "unexpected argument"),
            );
            return self.discard_call(args, span);
        }
        let ty = self.types.enum_ty(id);
        let func = self.synth_fn(SynthKind::EnumValues, ty, span);
        self.call_fn(func, Vec::new(), Vec::new(), span)
    }

    fn check_enum_from_value_call(
        &mut self,
        id: EnumId,
        name: &ast::Ident,
        args: &[ast::Arg],
        span: Span,
    ) -> hir::Expr {
        let info = self.types.enum_info(id);
        let Some(want_ty) = info.backing_type() else {
            if info.backing_invalid {
                return self.discard_call(args, span);
            }
            let enum_name = self.types.nominal_name(Nominal::Enum(id));
            let bare_name = self.types.nominal_bare_name(Nominal::Enum(id)).to_string();
            self.error(
                Diagnostic::error(format!(
                    "enum `{enum_name}` has no backing type, so `{enum_name}.from_value` is \
                     not available"
                ))
                .with_label(name.span, "no backing type on this enum")
                .with_help(format!(
                    "use `{enum_name}.from_name(...)` or declare a backing type such as \
                     `enum {bare_name}: int` or `enum {bare_name}: str`"
                )),
            );
            return self.discard_call(args, span);
        };
        self.check_enum_lookup_call(id, name, args, want_ty, SynthKind::EnumFromValue, span)
    }

    fn check_enum_lookup_call(
        &mut self,
        id: EnumId,
        name: &ast::Ident,
        args: &[ast::Arg],
        want_ty: TypeId,
        kind: SynthKind,
        span: Span,
    ) -> hir::Expr {
        let enum_name = self.types.nominal_name(Nominal::Enum(id));
        let fn_name = name.as_str();
        let want_name = self.types.name(want_ty);
        if let Some(kw) = args.iter().find(|a| a.name.is_some()) {
            let example = if want_ty == TypeId::STR {
                "\"...\""
            } else {
                "..."
            };
            self.error(
                Diagnostic::error(format!(
                    "`{enum_name}.{fn_name}` takes a positional argument only"
                ))
                .with_label(kw.span, "unexpected keyword argument")
                .with_help(format!("write `{enum_name}.{fn_name}({example})`")),
            );
            return self.discard_call(args, span);
        }
        if args.len() != 1 {
            let at = args.get(1).map_or(name.span, |a| a.span);
            self.error(
                Diagnostic::error(format!(
                    "`{enum_name}.{fn_name}` takes 1 argument but {} {} supplied",
                    args.len(),
                    if args.len() == 1 { "was" } else { "were" }
                ))
                .with_label(at, format!("expected 1 argument (`{want_name}`)")),
            );
            return self.discard_call(args, span);
        }
        let arg = self.check_expr_hint(&args[0].value, Some(want_ty));
        if arg.ty == TypeId::ERROR {
            return self.error_expr(span);
        }
        if arg.ty != want_ty {
            self.mismatch(arg.span, want_ty, arg.ty);
            return self.error_expr(span);
        }
        let ty = self.types.enum_ty(id);
        let func = self.synth_fn(kind, ty, span);
        self.call_fn(func, vec![arg], vec![0], span)
    }
}
