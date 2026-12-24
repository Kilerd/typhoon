//! Constructing enum values (RFC-0008 §4.3 #1): `E.V`, `E.V(args)` and
//! `E.V(name=value, ...)`, always through the enum or `Self`; and the
//! members of an enum value: its methods, and the misuse of a variant or a
//! payload field on it.

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use crate::check::Checker;
use crate::enums::{is_pure_enum_assoc, is_pure_enum_property};
use crate::hir;
use crate::types::{EnumId, EnumKind, Nominal, Type, TypeId, VariantShape};

impl Checker<'_> {
    /// The enum `expr` names when it is the bare name of an enum, or `Self`
    /// standing for one, and no local hides it.
    pub(crate) fn enum_named_by(&self, expr: &ast::Expr) -> Option<EnumId> {
        let ast::ExprKind::Name(name) = &expr.kind else {
            return None;
        };
        if self.fn_state.scope.contains(name.as_str()) {
            return None;
        }
        if name.as_str() == "Self" {
            return match self.types.get(self.type_param("Self")?) {
                Type::Enum(id) => Some(id),
                _ => None,
            };
        }
        self.enum_by_key(&self.key_of(name))
    }

    /// `E.name` read as a value: a unit variant (RFC-0008 §4.3 #1).
    pub(crate) fn check_variant_value(
        &mut self,
        id: EnumId,
        name: &ast::Ident,
        span: Span,
    ) -> hir::Expr {
        if self.types.enum_info(id).kind == EnumKind::Pure && is_pure_enum_property(name.as_str()) {
            self.report_property_on_type(id, name);
            return self.error_expr(span);
        }
        let Some(variant) = self.types.variant_index(id, name.as_str()) else {
            self.no_variant(id, name);
            return self.error_expr(span);
        };
        if let VariantShape::Unit = self.types.enum_info(id).variants[variant as usize].shape {
            return self.enum_ctor(id, variant, Vec::new(), Vec::new(), span);
        }
        let path = self.variant_path(id, name);
        self.error(
            Diagnostic::error(format!("variant `{path}` requires arguments"))
                .with_label(span, "this variant carries a payload")
                .with_help(format!("call it as `{path}(...)`")),
        );
        self.error_expr(span)
    }

    /// `E.name(args)`: constructs the variant `name`, or calls the
    /// associated function `name` of `E`.
    pub(crate) fn check_enum_call(
        &mut self,
        id: EnumId,
        name: &ast::Ident,
        args: &[ast::Arg],
        span: Span,
    ) -> hir::Expr {
        if let Some(expr) = self.check_pure_enum_assoc_call(id, name, args, span) {
            return expr;
        }
        let Some(variant) = self.types.variant_index(id, name.as_str()) else {
            return self.call_assoc(Nominal::Enum(id), name, args, span);
        };
        self.complete_instance(Nominal::Enum(id));
        let path = self.variant_path(id, name);
        let shape = self.types.enum_info(id).variants[variant as usize]
            .shape
            .clone();
        let checked = match shape {
            VariantShape::Unit => {
                let msg = match self.types.enum_info(id).kind {
                    EnumKind::Union => format!("unit variant `{path}` takes no arguments"),
                    EnumKind::Pure => format!("enum member `{path}` takes no arguments"),
                };
                self.error(
                    Diagnostic::error(msg)
                        .with_label(span, "called with `()`")
                        .with_help(format!("write `{path}` without `()`")),
                );
                None
            }
            VariantShape::Tuple(types) => self.tuple_variant_args(&path, &types, name.span, args),
            VariantShape::Named(fields) => match args.iter().find(|a| a.name.is_none()) {
                Some(arg) => {
                    self.error(
                        Diagnostic::error(format!(
                            "named variant `{path}` requires keyword arguments"
                        ))
                        .with_label(arg.span, "name the field, e.g. `x=1`"),
                    );
                    None
                }
                None => {
                    let fields: Vec<(String, TypeId)> =
                        fields.iter().map(|f| (f.name.clone(), f.ty)).collect();
                    self.keyword_fields(&path, &fields, &[], name.span, args, span)
                }
            },
        };
        match checked {
            Some((values, eval_order)) => self.enum_ctor(id, variant, values, eval_order, span),
            None => self.discard_call(args, span),
        }
    }

    /// Reports `E(args)`, whose arguments are checked already: an enum is a
    /// type, and a value is one of its variants (RFC-0008 §4.3 #1).
    pub(crate) fn enum_called(&mut self, id: EnumId, callee_span: Span, span: Span) -> hir::Expr {
        let enum_name = self.types.nominal_name(Nominal::Enum(id));
        let info = self.types.enum_info(id);
        let kind = info.kind.noun();
        let article = info.kind.article();
        let first = info
            .variants
            .first()
            .map_or_else(|| "Name".to_string(), |v| v.name.clone());
        let help = match info.kind {
            EnumKind::Union => format!("construct a variant such as `{enum_name}.{first}`"),
            EnumKind::Pure => format!("access a member such as `{enum_name}.{first}`"),
        };
        self.error(
            Diagnostic::error(format!("{kind} `{enum_name}` cannot be called"))
                .with_label(callee_span, format!("{article} is a type, not a function"))
                .with_help(help),
        );
        self.error_expr(span)
    }

    /// The positional arguments of a tuple variant, in order.
    fn tuple_variant_args(
        &mut self,
        path: &str,
        types: &[TypeId],
        callee_span: Span,
        args: &[ast::Arg],
    ) -> Option<(Vec<hir::Expr>, Vec<u32>)> {
        if let Some(arg) = args.iter().find(|a| a.name.is_some()) {
            self.error(
                Diagnostic::error(format!(
                    "tuple variant `{path}` takes positional arguments only"
                ))
                .with_label(arg.span, "remove the field name"),
            );
            return None;
        }
        if args.len() != types.len() {
            let at = args.get(types.len()).map_or(callee_span, |a| a.span);
            self.error(
                Diagnostic::error(format!(
                    "`{path}` takes {} argument{} but {} {} supplied",
                    types.len(),
                    if types.len() == 1 { "" } else { "s" },
                    args.len(),
                    if args.len() == 1 { "was" } else { "were" }
                ))
                .with_label(at, format!("`{path}` has {} field(s)", types.len())),
            );
            return None;
        }
        let mut values = Vec::with_capacity(args.len());
        let mut ok = true;
        for (arg, &want) in args.iter().zip(types) {
            let value = self.check_expr_hint(&arg.value, Some(want));
            if !self.assignable(want, value.ty) {
                self.mismatch(value.span, want, value.ty);
                ok = false;
                continue;
            }
            values.push(self.coerce(value, want));
        }
        ok.then(|| (values, (0..types.len() as u32).collect()))
    }

    pub(crate) fn enum_ctor(
        &mut self,
        id: EnumId,
        variant: u32,
        args: Vec<hir::Expr>,
        eval_order: Vec<u32>,
        span: Span,
    ) -> hir::Expr {
        hir::Expr {
            kind: hir::ExprKind::EnumCtor {
                enum_id: id,
                variant_idx: variant,
                args,
                eval_order,
            },
            ty: self.types.enum_ty(id),
            span,
        }
    }

    /// `Color.Red` as a diagnostic spells it.
    pub(crate) fn variant_path(&self, id: EnumId, name: &ast::Ident) -> String {
        format!(
            "{}.{}",
            self.types.nominal_name(Nominal::Enum(id)),
            name.as_str()
        )
    }

    /// Reports `E.name` where `E` has no variant `name`.
    pub(crate) fn no_variant(&mut self, id: EnumId, name: &ast::Ident) {
        let enum_name = self.types.nominal_name(Nominal::Enum(id));
        let item_noun = self.types.enum_info(id).kind.item_noun();
        let text = name.as_str();
        let mut diag = Diagnostic::error(format!("`{enum_name}` has no {item_noun} `{text}`"))
            .with_label(name.span, format!("unknown {item_noun}"));
        if self
            .methods
            .contains_key(&(Nominal::Enum(id), text.to_string()))
            || self.is_generic_method(Nominal::Enum(id), text)
            || (self.types.enum_info(id).kind == EnumKind::Pure && is_pure_enum_assoc(text))
        {
            diag = diag.with_help(format!("`{text}` is a function; call it"));
        } else {
            let names: Vec<String> = self
                .types
                .enum_info(id)
                .variants
                .iter()
                .map(|v| format!("`{}`", v.name))
                .collect();
            diag = diag.with_help(format!("`{enum_name}` has {}", names.join(", ")));
        }
        self.error(diag);
    }

    /// Reports `value.name` on an enum value where `name` is not a method:
    /// a variant, a payload field, or nothing (RFC-0008 §4.3 #1).
    pub(crate) fn enum_member_on_value(&mut self, id: EnumId, name: &ast::Ident) {
        let enum_name = self.types.nominal_name(Nominal::Enum(id));
        let text = name.as_str();
        let info = self.types.enum_info(id);
        let kind_noun = info.kind.noun();
        let item_noun = info.kind.item_noun();
        let is_variant = info.variants.iter().any(|v| v.name == text);
        let is_field = info.variants.iter().any(
            |v| matches!(&v.shape, VariantShape::Named(fields) if fields.iter().any(|f| f.name == text)),
        );
        let diag = if is_variant {
            Diagnostic::error(format!(
                "{item_noun} `{text}` must be accessed on the type `{enum_name}`, not a value"
            ))
            .with_label(name.span, "accessed on a value")
            .with_help(format!("write `{enum_name}.{text}`"))
        } else if is_field {
            Diagnostic::error(format!(
                "cannot access variant field `{text}` directly on {kind_noun} `{enum_name}`"
            ))
            .with_label(name.span, "a payload field of one variant")
            .with_help("extract it with `match`")
        } else if info.kind == EnumKind::Pure && is_pure_enum_assoc(text) {
            Diagnostic::error(format!("`{enum_name}` has no field `{text}`"))
                .with_label(name.span, "unknown field")
                .with_help(format!(
                    "`{text}` is an associated function; call it on the type: \
                     `{enum_name}.{text}(...)`"
                ))
        } else if self
            .methods
            .contains_key(&(Nominal::Enum(id), text.to_string()))
            || self.is_generic_method(Nominal::Enum(id), text)
        {
            Diagnostic::error(format!("`{enum_name}` has no field `{text}`"))
                .with_label(name.span, "unknown field")
                .with_help(format!("`{text}` is a method; call it"))
        } else {
            Diagnostic::error(format!("`{enum_name}` has no field `{text}`"))
                .with_label(name.span, "unknown field")
        };
        self.error(diag);
    }

    /// `value.name(args)` on an enum value: a method, or a misuse.
    pub(crate) fn enum_method_call(
        &mut self,
        id: EnumId,
        recv: hir::Expr,
        base_name: Option<&str>,
        name: &ast::Ident,
        args: &[ast::Arg],
        span: Span,
    ) -> hir::Expr {
        let class = Nominal::Enum(id);
        if self.types.enum_info(id).kind == EnumKind::Pure {
            if is_pure_enum_property(name.as_str()) {
                self.report_property_called(id, base_name, name);
                return self.discard_call(args, span);
            }
            if is_pure_enum_assoc(name.as_str()) {
                return self.assoc_on_instance(class, name, args, span);
            }
        }
        match self.class_method(class, name.as_str(), name.span) {
            Some(func) if !self.sigs[func.index()].has_receiver => {
                self.assoc_on_instance(class, name, args, span)
            }
            Some(func) => self.check_user_call(func, name.span, args, span, Some(recv)),
            None if self.is_generic_method(class, name.as_str()) => self.discard_call(args, span),
            None if self.types.variant_index(id, name.as_str()).is_some() => {
                self.enum_member_on_value(id, name);
                self.discard_call(args, span)
            }
            None => {
                let enum_name = self.types.nominal_name(class);
                self.error(
                    Diagnostic::error(format!("`{enum_name}` has no method `{}`", name.as_str()))
                        .with_label(name.span, "unknown method"),
                );
                self.discard_call(args, span)
            }
        }
    }

    /// Reports `x is E.V`, `E.V is x` and `x is E.V(...)`: `is` does not
    /// test enum variants (RFC-0008 §4.5 #3). `None` when neither operand is
    /// written as a variant; `E.f()` with `f` an associated function is not
    /// one, so it is checked like any other operand.
    pub(crate) fn reject_is_variant(
        &mut self,
        left: &ast::Expr,
        right: &ast::Expr,
        op_span: Span,
        span: Span,
    ) -> Option<hir::Expr> {
        let kinds = [
            self.enum_variant_expr_kind(left),
            self.enum_variant_expr_kind(right),
        ];
        let kind = kinds[0].or(kinds[1])?;
        for (operand, variant) in [left, right].into_iter().zip(kinds) {
            if variant.is_none() {
                self.check_expr(operand);
            }
        }
        let msg = match kind {
            EnumKind::Union => "`is` cannot test union variants; use `match` or `==`",
            EnumKind::Pure => "`is` cannot test enum members; use `match` or `==`",
        };
        self.error(
            Diagnostic::error(msg)
                .with_label(op_span, "`is` compares struct and `bytes` references"),
        );
        Some(self.error_expr(span))
    }

    /// The [`EnumKind`] when `expr` is written as a union variant or enum
    /// member (`E.V`, `E.V(...)`, `E<T>.V`, `E<T>.V(...)`).
    fn enum_variant_expr_kind(&self, expr: &ast::Expr) -> Option<EnumKind> {
        match &expr.kind {
            ast::ExprKind::AssocValue(val) => self
                .template_has_variant(val.target.last(), &val.member)
                .then_some(EnumKind::Union),
            ast::ExprKind::AssocCall(call) => self
                .template_has_variant(call.target.last(), &call.method)
                .then_some(EnumKind::Union),
            _ => variant_path(expr).and_then(|(base, attr)| {
                if let Some(id) = self.enum_named_by(base)
                    && self.types.variant_index(id, attr.as_str()).is_some()
                {
                    return Some(self.types.enum_info(id).kind);
                }
                matches!(&base.kind, ast::ExprKind::Name(name)
                    if !self.fn_state.scope.contains(name.as_str())
                        && self.template_has_variant(name, attr))
                .then_some(EnumKind::Union)
            }),
        }
    }

    fn template_has_variant(&self, target: &ast::Ident, variant: &ast::Ident) -> bool {
        self.generics
            .enums
            .get(&self.key_of(target))
            .is_some_and(|t| {
                t.decl
                    .variants
                    .iter()
                    .any(|v| v.name.as_str() == variant.as_str())
            })
    }

    /// Reports `is` between union or enum values (RFC-0008 §4.2 #1, RFC-0018 §4.8 #15).
    pub(crate) fn is_on_enums(&mut self, id: EnumId, op_span: Span) {
        let info = self.types.enum_info(id);
        let kind = info.kind.noun();
        let article = info.kind.article();
        self.error(
            Diagnostic::error(format!("`is` cannot compare {kind} values"))
                .with_label(op_span, format!("{article} value has no identity"))
                .with_help("use `==` or `match` instead"),
        );
    }
}

/// The `E` and `V` of an operand written `E.V` or `E.V(...)`.
fn variant_path(expr: &ast::Expr) -> Option<(&ast::Expr, &ast::Ident)> {
    let mut target = expr;
    if let ast::ExprKind::Call { callee, .. } = &expr.kind {
        target = callee;
    }
    let ast::ExprKind::Attribute { base, attr } = &target.kind else {
        return None;
    };
    Some((base, attr))
}
