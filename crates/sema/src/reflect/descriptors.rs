//! Compile-time descriptors, shadowing checks, escape prohibition, property
//! reads, and `.Type` / `.ValueType` projections (RFC-0016 §4.3, §4.8 #3,
//! §4.14 #4–#7, RFC-0018 §4.7 #3, §4.8 #21).

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use super::ConstDescriptor;
use crate::check::{Checker, ConstValue};
use crate::generics::is_builtin_type;
use crate::hir;
use crate::types::{EnumBacking, EnumId, Nominal, TypeId, VariantShape};

impl Checker<'_> {
    /// Checks whether binding descriptor `ident` would shadow an enclosing
    /// descriptor, an in-scope runtime local/parameter, or a visible type
    /// (§4.3 #4, §4.14 #7). `_` is always allowed as a discard binder.
    pub(super) fn validate_descriptor_binder(&mut self, ident: &ast::Ident) {
        let name = ident.as_str();
        if name == "_" {
            return;
        }
        if let Some((_, previous)) = self.fn_state.reflect.bindings.get(name) {
            self.error(hides_descriptor_diag(ident, previous));
        } else if let Some(local) = self.fn_state.scope.get(name) {
            let previous = self.fn_state.locals[local.index()].span;
            self.error(hides_local_diag(ident, previous));
        } else if self.names_visible_type(ident) {
            self.error(hides_type_diag(ident));
        }
    }

    /// Whether `ident` names a visible type in the current scope (builtin,
    /// `Result`, active type parameter, struct, enum, generic struct, generic
    /// enum, or imported opaque stdlib type).
    pub(super) fn names_visible_type(&self, ident: &ast::Ident) -> bool {
        let name = ident.as_str();
        if is_builtin_type(name) || name == "Result" || self.type_param(name).is_some() {
            return true;
        }
        let key = self.key_of(ident);
        self.nominal_by_key(&key).is_some()
            || self.has_type_template(ident)
            || crate::stdlib::lookup_type(&key).is_some()
    }

    /// Reports a local declaration or pattern binding that attempts to shadow
    /// an active compile-time descriptor (§4.3 #4, §4.14 #7). Returns `true`
    /// when a collision was reported.
    pub(crate) fn check_local_shadows_descriptor(&mut self, name: &str, span: Span) -> bool {
        let Some((_, desc_span)) = self.fn_state.reflect.bindings.get(name) else {
            return false;
        };
        self.error(
            Diagnostic::error(format!(
                "local variable `{name}` cannot shadow compile-time descriptor `{name}`"
            ))
            .with_label(
                span,
                format!("`{name}` is an active compile-time descriptor"),
            )
            .with_secondary(desc_span, "descriptor bound here")
            .with_help("pick a different variable name"),
        );
        true
    }

    /// Checks a bare identifier `name` for descriptor escape (§4.3 #3,
    /// §4.14 #4). Returns `Some(error_expr)` when `name` is an active
    /// descriptor.
    pub(crate) fn check_descriptor_name(&mut self, name: &ast::Ident) -> Option<hir::Expr> {
        let (desc, _) = self.fn_state.reflect.bindings.get(name.as_str())?;
        // A poisoned inner `let` with the same name was already reported.
        if let Some(id) = self.fn_state.scope.get(name.as_str())
            && self.fn_state.locals[id.index()].ty == TypeId::ERROR
        {
            return Some(self.error_expr(name.span));
        }
        let text = name.as_str();
        let help = self.descriptor_escape_help(text, desc);
        self.error(
            Diagnostic::error(format!(
                "compile-time descriptor `{text}` cannot be used as a runtime value"
            ))
            .with_label(
                name.span,
                "compile-time descriptors cannot escape to runtime",
            )
            .with_help(help),
        );
        Some(self.error_expr(name.span))
    }

    fn descriptor_escape_help(&self, text: &str, desc: ConstDescriptor) -> String {
        match desc {
            ConstDescriptor::StructField { .. } => {
                format!("use `{text}.name`, `{text}.index`, `{text}.Type`, or `@field(x, {text})`")
            }
            ConstDescriptor::TupleMember { .. } => {
                format!("use `{text}.index`, `{text}.Type`, or `@field(x, {text})`")
            }
            ConstDescriptor::EnumVariant { .. } => format!(
                "use `{text}.name`, `{text}.tag`, `{text}.arity`, `@variant_fields({text})`, \
                 or `const build {text} ...`"
            ),
            ConstDescriptor::VariantField {
                enum_id,
                variant_idx,
                ..
            } => {
                let is_named = matches!(
                    self.types.enum_info(enum_id).variants[variant_idx as usize].shape,
                    VariantShape::Named(_)
                );
                if is_named {
                    format!(
                        "use `{text}.name`, `{text}.index`, `{text}.Type`, or \
                         `@field(payload, {text})`"
                    )
                } else {
                    format!("use `{text}.index`, `{text}.Type`, or `@field(payload, {text})`")
                }
            }
            ConstDescriptor::VariantPayload { .. } => {
                format!("read its fields with `@field({text}, f)`")
            }
            ConstDescriptor::EnumMember { .. } => format!(
                "use `{text}.name`, `{text}.ordinal`, `{text}.has_value`, or \
                 `const build {text} {{}}`"
            ),
        }
    }

    /// Reports an attempt to assign to a descriptor or descriptor property
    /// (`f = ...` or `f.name = ...`). Returns `true` when handled.
    pub(crate) fn reject_descriptor_assign(&mut self, target: &ast::Expr) -> bool {
        match &target.kind {
            ast::ExprKind::Name(name) if self.fn_state.reflect.bindings.contains(name.as_str()) => {
                let text = name.as_str();
                self.error(
                    Diagnostic::error(format!("cannot assign to compile-time descriptor `{text}`"))
                        .with_label(target.span, "compile-time descriptors are immutable"),
                );
                true
            }
            ast::ExprKind::Attribute { base, attr } => {
                let ast::ExprKind::Name(name) = &base.kind else {
                    return false;
                };
                if !self.fn_state.reflect.bindings.contains(name.as_str()) {
                    return false;
                }
                self.error(
                    Diagnostic::error(format!(
                        "cannot assign to compile-time descriptor property `{}.{}`",
                        name.as_str(),
                        attr.as_str()
                    ))
                    .with_label(
                        target.span,
                        "compile-time descriptor properties are read-only",
                    ),
                );
                true
            }
            _ => false,
        }
    }

    /// Resolves a descriptor type projection (`f.Type` / `m.ValueType`) in type
    /// position (RFC-0016 §4.3 #2, RFC-0018 §4.7 #3, §4.8 #21).
    pub(crate) fn resolve_descriptor_type(
        &mut self,
        path: &ast::Path,
        args: &[TypeId],
        span: Span,
    ) -> TypeId {
        let [desc_ident, prop] = path.segments.as_slice() else {
            return TypeId::ERROR;
        };
        let Some((desc, _)) = self.fn_state.reflect.bindings.get(desc_ident.as_str()) else {
            return TypeId::ERROR;
        };
        let expected = match desc {
            ConstDescriptor::StructField { .. }
            | ConstDescriptor::TupleMember { .. }
            | ConstDescriptor::VariantField { .. } => Some("Type"),
            ConstDescriptor::EnumMember { .. } => Some("ValueType"),
            ConstDescriptor::EnumVariant { .. } | ConstDescriptor::VariantPayload { .. } => None,
        };
        if expected != Some(prop.as_str()) {
            let mut diag = Diagnostic::error(format!(
                "compile-time descriptor `{}` has no type property `.{}`",
                desc_ident.as_str(),
                prop.as_str()
            ));
            if let Some(want) = expected {
                diag = diag
                    .with_label(prop.span, format!("expected `.{want}`"))
                    .with_help(format!("use `{}.{want}`", desc_ident.as_str()));
            } else {
                diag = diag.with_label(prop.span, "this descriptor has no type property");
            }
            self.error(diag);
            return TypeId::ERROR;
        }
        if !args.is_empty() {
            self.error(
                Diagnostic::error(format!(
                    "`{}.{}` takes no type arguments",
                    desc_ident.as_str(),
                    prop.as_str()
                ))
                .with_label(span, "unexpected type arguments"),
            );
            return TypeId::ERROR;
        }
        if let ConstDescriptor::EnumMember { enum_id, .. } = desc {
            return match self.enum_member_value_type(enum_id) {
                Some(ty) => ty,
                None => {
                    self.report_unbacked_enum_member_prop(
                        enum_id,
                        desc_ident.as_str(),
                        "ValueType",
                        prop.span,
                    );
                    TypeId::ERROR
                }
            };
        }
        self.descriptor_ty(desc)
    }

    /// Returns the field or member [`TypeId`] of `desc`.
    pub(super) fn descriptor_ty(&mut self, desc: ConstDescriptor) -> TypeId {
        match desc {
            ConstDescriptor::StructField {
                struct_id,
                field_idx,
            } => {
                self.complete_instance(Nominal::Struct(struct_id));
                self.types.class(struct_id).fields[field_idx as usize].ty
            }
            ConstDescriptor::TupleMember {
                tuple_id,
                member_idx,
            } => self.types.tuple_members(tuple_id)[member_idx as usize],
            ConstDescriptor::VariantField {
                enum_id,
                variant_idx,
                field_idx,
            } => {
                self.complete_instance(Nominal::Enum(enum_id));
                match &self.types.enum_info(enum_id).variants[variant_idx as usize].shape {
                    VariantShape::Tuple(tys) => tys[field_idx as usize],
                    VariantShape::Named(fields) => fields[field_idx as usize].ty,
                    VariantShape::Unit => TypeId::ERROR,
                }
            }
            ConstDescriptor::EnumVariant { .. }
            | ConstDescriptor::VariantPayload { .. }
            | ConstDescriptor::EnumMember { .. } => TypeId::ERROR,
        }
    }

    /// Whether pure `enum` `enum_id` declares a valid backing type (`: int` / `: str`).
    pub(super) fn enum_member_has_value(&self, enum_id: EnumId) -> bool {
        self.types.enum_info(enum_id).backing.is_some()
    }

    /// Backing [`TypeId`] of pure `enum` `enum_id` (`int` or `str`), or `None`
    /// when unbacked or when its backing annotation failed validation.
    pub(super) fn enum_member_value_type(&self, enum_id: EnumId) -> Option<TypeId> {
        self.types.enum_info(enum_id).backing_type()
    }

    /// Backing [`ConstValue`] of pure `enum` member `(enum_id, member_idx)`,
    /// or `None` when unbacked or out of bounds.
    fn enum_member_value(&self, enum_id: EnumId, member_idx: u32) -> Option<ConstValue> {
        match self.types.enum_info(enum_id).backing.as_ref()? {
            EnumBacking::Int(vals) => vals.get(member_idx as usize).copied().map(ConstValue::Int),
            EnumBacking::Str(vals) => vals.get(member_idx as usize).cloned().map(ConstValue::Str),
        }
    }

    /// Checks a descriptor attribute read in runtime expression position
    /// (RFC-0016 §4.3 #2, §4.8 #3, §4.14 #5–#6, RFC-0018 §4.7 #3, §4.8 #21).
    /// Returns `None` if `base` is not an active descriptor.
    pub(crate) fn check_descriptor_attr(
        &mut self,
        base: &ast::Expr,
        attr: &ast::Ident,
        span: Span,
    ) -> Option<hir::Expr> {
        let ast::ExprKind::Name(desc_ident) = &base.kind else {
            return None;
        };
        let (desc, _) = self.fn_state.reflect.bindings.get(desc_ident.as_str())?;
        if attr.as_str() == "default" {
            return Some(self.lower_descriptor_default(desc_ident.as_str(), desc, span));
        }
        match self.eval_descriptor_scalar_prop(desc_ident.as_str(), desc, attr, span) {
            Some(val) => Some(val.to_expr(span)),
            None => Some(self.error_expr(span)),
        }
    }

    /// Evaluates a scalar compile-time property of a descriptor, reporting
    /// §4.14 #5–#6 or RFC-0018 §4.8 #21 for unavailable properties.
    pub(super) fn eval_descriptor_scalar_prop(
        &mut self,
        desc_name: &str,
        desc: ConstDescriptor,
        attr: &ast::Ident,
        span: Span,
    ) -> Option<ConstValue> {
        match desc {
            ConstDescriptor::StructField {
                struct_id,
                field_idx,
            } => self.eval_struct_field_prop(desc_name, struct_id, field_idx, attr, span),
            ConstDescriptor::TupleMember { member_idx, .. } => {
                self.eval_tuple_member_prop(desc_name, desc, member_idx, attr, span)
            }
            ConstDescriptor::EnumVariant {
                enum_id,
                variant_idx,
            } => self.eval_enum_variant_prop(desc_name, desc, enum_id, variant_idx, attr),
            ConstDescriptor::VariantField {
                enum_id,
                variant_idx,
                field_idx,
            } => self.eval_variant_field_prop(
                desc_name,
                desc,
                (enum_id, variant_idx, field_idx),
                attr,
                span,
            ),
            ConstDescriptor::EnumMember {
                enum_id,
                member_idx,
            } => self.eval_enum_member_prop(desc_name, desc, enum_id, member_idx, attr, span),
            ConstDescriptor::VariantPayload { .. } => {
                self.report_unavailable_descriptor_prop(desc_name, desc, attr);
                None
            }
        }
    }

    fn eval_struct_field_prop(
        &mut self,
        desc_name: &str,
        struct_id: crate::types::StructId,
        field_idx: u32,
        attr: &ast::Ident,
        span: Span,
    ) -> Option<ConstValue> {
        match attr.as_str() {
            "name" => Some(ConstValue::Str(
                self.types.class(struct_id).fields[field_idx as usize]
                    .name
                    .clone(),
            )),
            "index" => Some(ConstValue::Int(i64::from(field_idx))),
            "has_default" => {
                self.complete_instance(Nominal::Struct(struct_id));
                let has = self
                    .defaults_by_struct
                    .get(&struct_id)
                    .and_then(|defs| defs.get(field_idx as usize))
                    .is_some_and(Option::is_some);
                Some(ConstValue::Bool(has))
            }
            "Type" => {
                self.report_type_prop_as_expr(desc_name, "Type", span);
                None
            }
            _ => {
                let desc = ConstDescriptor::StructField {
                    struct_id,
                    field_idx,
                };
                self.report_unavailable_descriptor_prop(desc_name, desc, attr);
                None
            }
        }
    }

    fn eval_tuple_member_prop(
        &mut self,
        desc_name: &str,
        desc: ConstDescriptor,
        member_idx: u32,
        attr: &ast::Ident,
        span: Span,
    ) -> Option<ConstValue> {
        match attr.as_str() {
            "index" => Some(ConstValue::Int(i64::from(member_idx))),
            "Type" => {
                self.report_type_prop_as_expr(desc_name, "Type", span);
                None
            }
            _ => {
                self.report_unavailable_descriptor_prop(desc_name, desc, attr);
                None
            }
        }
    }

    fn eval_enum_variant_prop(
        &mut self,
        desc_name: &str,
        desc: ConstDescriptor,
        enum_id: EnumId,
        variant_idx: u32,
        attr: &ast::Ident,
    ) -> Option<ConstValue> {
        let variant = &self.types.enum_info(enum_id).variants[variant_idx as usize];
        match attr.as_str() {
            "name" => Some(ConstValue::Str(variant.name.clone())),
            "tag" => Some(ConstValue::Int(i64::from(variant_idx))),
            "is_unit" => Some(ConstValue::Bool(matches!(
                variant.shape,
                VariantShape::Unit
            ))),
            "is_tuple" => Some(ConstValue::Bool(matches!(
                variant.shape,
                VariantShape::Tuple(_)
            ))),
            "is_named" => Some(ConstValue::Bool(matches!(
                variant.shape,
                VariantShape::Named(_)
            ))),
            "arity" => {
                let arity = match &variant.shape {
                    VariantShape::Unit => 0,
                    VariantShape::Tuple(tys) => tys.len(),
                    VariantShape::Named(fields) => fields.len(),
                };
                Some(ConstValue::Int(arity as i64))
            }
            _ => {
                self.report_unavailable_descriptor_prop(desc_name, desc, attr);
                None
            }
        }
    }

    fn eval_variant_field_prop(
        &mut self,
        desc_name: &str,
        desc: ConstDescriptor,
        (enum_id, variant_idx, field_idx): (EnumId, u32, u32),
        attr: &ast::Ident,
        span: Span,
    ) -> Option<ConstValue> {
        match attr.as_str() {
            "index" => Some(ConstValue::Int(i64::from(field_idx))),
            "name" => match &self.types.enum_info(enum_id).variants[variant_idx as usize].shape {
                VariantShape::Named(fields) => {
                    Some(ConstValue::Str(fields[field_idx as usize].name.clone()))
                }
                _ => {
                    self.error(
                        Diagnostic::error(format!(
                            "tuple variant field descriptor `{desc_name}` has no `.name` property"
                        ))
                        .with_label(attr.span, "tuple variant fields are positional, not named")
                        .with_help(
                            "guard with a nested `const if v.is_named { ... }` (`and` does not \
                             guard descriptor properties)",
                        ),
                    );
                    None
                }
            },
            "Type" => {
                self.report_type_prop_as_expr(desc_name, "Type", span);
                None
            }
            _ => {
                self.report_unavailable_descriptor_prop(desc_name, desc, attr);
                None
            }
        }
    }

    fn eval_enum_member_prop(
        &mut self,
        desc_name: &str,
        desc: ConstDescriptor,
        enum_id: EnumId,
        member_idx: u32,
        attr: &ast::Ident,
        span: Span,
    ) -> Option<ConstValue> {
        match attr.as_str() {
            "name" => Some(ConstValue::Str(
                self.types.enum_info(enum_id).variants[member_idx as usize]
                    .name
                    .clone(),
            )),
            "ordinal" => Some(ConstValue::Int(i64::from(member_idx))),
            "has_value" => Some(ConstValue::Bool(self.enum_member_has_value(enum_id))),
            "value" => match self.enum_member_value(enum_id, member_idx) {
                Some(val) => Some(val),
                None => {
                    self.report_unbacked_enum_member_prop(enum_id, desc_name, "value", attr.span);
                    None
                }
            },
            "ValueType" => {
                self.report_type_prop_as_expr(desc_name, "ValueType", span);
                None
            }
            _ => {
                self.report_unavailable_descriptor_prop(desc_name, desc, attr);
                None
            }
        }
    }

    /// Reports RFC-0018 §4.8 #21 when `m.value` or `m.ValueType` is read on
    /// an unbacked pure `enum`. Suppressed when the enum's backing annotation
    /// itself failed validation (`backing_invalid`).
    pub(super) fn report_unbacked_enum_member_prop(
        &mut self,
        enum_id: EnumId,
        desc_name: &str,
        prop: &str,
        span: Span,
    ) {
        let info = self.types.enum_info(enum_id);
        if info.backing_invalid {
            return;
        }
        let enum_name = info.name.clone();
        self.error(
            Diagnostic::error(format!(
                "pure `enum` `{enum_name}` has no backing type, so `{desc_name}.{prop}` is not \
                 available"
            ))
            .with_label(span, "this pure enum has no backing type")
            .with_help(format!(
                "guard with a nested `const if {desc_name}.has_value {{ ... }}` (`and` does not \
                 guard descriptor properties)"
            )),
        );
    }

    fn report_unavailable_descriptor_prop(
        &mut self,
        desc_name: &str,
        desc: ConstDescriptor,
        attr: &ast::Ident,
    ) {
        let prop = attr.as_str();
        let diag = match (desc, prop) {
            (ConstDescriptor::TupleMember { .. }, "name") => Diagnostic::error(format!(
                "tuple member descriptor `{desc_name}` has no `.name` property"
            ))
            .with_label(attr.span, "tuple members are positional, not named")
            .with_help(format!("use `{desc_name}.index`")),
            (ConstDescriptor::TupleMember { .. }, "has_default" | "default") => Diagnostic::error(
                format!("tuple member descriptor `{desc_name}` has no `.{prop}` property"),
            )
            .with_label(attr.span, "tuple members do not have default values"),
            (ConstDescriptor::VariantField { .. }, "has_default" | "default") => Diagnostic::error(
                format!("union variant field descriptor `{desc_name}` has no `.{prop}` property"),
            )
            .with_label(attr.span, "union variant fields do not have default values"),
            (ConstDescriptor::StructField { .. }, _) => Diagnostic::error(format!(
                "struct field descriptor `{desc_name}` has no `.{prop}` property"
            ))
            .with_label(attr.span, "unknown descriptor property")
            .with_help(format!(
                "available properties: `{desc_name}.name`, `{desc_name}.index`, \
                 `{desc_name}.Type`, `{desc_name}.has_default`, `{desc_name}.default`"
            )),
            (ConstDescriptor::TupleMember { .. }, _) => Diagnostic::error(format!(
                "tuple member descriptor `{desc_name}` has no `.{prop}` property"
            ))
            .with_label(attr.span, "unknown descriptor property")
            .with_help(format!(
                "available properties: `{desc_name}.index`, `{desc_name}.Type`"
            )),
            (ConstDescriptor::EnumVariant { .. }, _) => Diagnostic::error(format!(
                "union variant descriptor `{desc_name}` has no `.{prop}` property"
            ))
            .with_label(attr.span, "unknown descriptor property")
            .with_help(format!(
                "available properties: `{desc_name}.name`, `{desc_name}.tag`, \
                 `{desc_name}.is_unit`, `{desc_name}.is_tuple`, `{desc_name}.is_named`, \
                 `{desc_name}.arity`"
            )),
            (ConstDescriptor::VariantField { .. }, _) => Diagnostic::error(format!(
                "union variant field descriptor `{desc_name}` has no `.{prop}` property"
            ))
            .with_label(attr.span, "unknown descriptor property")
            .with_help(format!(
                "available properties: `{desc_name}.index`, `{desc_name}.Type` \
                 (and `{desc_name}.name` for named variants)"
            )),
            (ConstDescriptor::VariantPayload { .. }, _) => Diagnostic::error(format!(
                "variant payload handle `{desc_name}` has no `.{prop}` property"
            ))
            .with_label(attr.span, "payload handles only work with `@field`")
            .with_help(format!("read payload fields with `@field({desc_name}, f)`")),
            (ConstDescriptor::EnumMember { .. }, _) => Diagnostic::error(format!(
                "pure `enum` member descriptor `{desc_name}` has no `.{prop}` property"
            ))
            .with_label(attr.span, "unknown descriptor property")
            .with_help(format!(
                "available properties: `{desc_name}.name`, `{desc_name}.ordinal`, \
                 `{desc_name}.has_value`, `{desc_name}.value`, `{desc_name}.ValueType`"
            )),
        };
        self.error(diag);
    }

    /// Lowers `f.default` via `self.coerce(const_val.to_expr(span), f.Type)`
    /// (RFC-0016 §4.8 #3), reporting §4.14 #5 when the field has no default or
    /// the descriptor does not support defaults.
    fn lower_descriptor_default(
        &mut self,
        desc_name: &str,
        desc: ConstDescriptor,
        span: Span,
    ) -> hir::Expr {
        let ConstDescriptor::StructField {
            struct_id,
            field_idx,
        } = desc
        else {
            let ident = ast::Ident::new("default", span);
            self.report_unavailable_descriptor_prop(desc_name, desc, &ident);
            return self.error_expr(span);
        };
        self.complete_instance(Nominal::Struct(struct_id));
        let default = self
            .defaults_by_struct
            .get(&struct_id)
            .and_then(|defs| defs.get(field_idx as usize))
            .and_then(Option::clone);
        let Some(const_val) = default else {
            let field_name = self.types.class(struct_id).fields[field_idx as usize]
                .name
                .clone();
            let struct_name = self.types.struct_name(struct_id);
            self.error(
                Diagnostic::error(format!(
                    "field `{field_name}` of `{struct_name}` has no default value"
                ))
                .with_label(span, "this field has no default")
                .with_help(format!("guard with `const if {desc_name}.has_default`")),
            );
            return self.error_expr(span);
        };
        let field_ty = self.descriptor_ty(desc);
        self.coerce(const_val.to_expr(span), field_ty)
    }

    /// Reports `` `f.Type` is a type, not a value `` (or `m.ValueType`, §4.14 #6).
    fn report_type_prop_as_expr(&mut self, desc_name: &str, prop: &str, span: Span) {
        self.error(
            Diagnostic::error(format!("`{desc_name}.{prop}` is a type, not a value"))
                .with_label(span, "cannot use a type in an expression")
                .with_help(format!(
                    "use `@type_name({desc_name}.{prop})` for its name as a `str`"
                )),
        );
    }
}

/// The error for the descriptor `ident`, which hides the one bound at
/// `previous`.
pub(super) fn hides_descriptor_diag(ident: &ast::Ident, previous: Span) -> Diagnostic {
    shadowing_diag(ident, "shadows an outer compile-time descriptor")
        .with_secondary(previous, "previous descriptor bound here")
}

/// The error for the descriptor `ident`, which hides the local bound at
/// `previous`.
pub(super) fn hides_local_diag(ident: &ast::Ident, previous: Span) -> Diagnostic {
    shadowing_diag(ident, "shadows an in-scope variable or parameter")
        .with_secondary(previous, "previous binding here")
}

/// The error for the descriptor `ident`, which hides a type.
pub(super) fn hides_type_diag(ident: &ast::Ident) -> Diagnostic {
    let label = format!("`{}` names a type in scope", ident.as_str());
    shadowing_diag(ident, label).with_help("pick another descriptor name")
}

fn shadowing_diag(ident: &ast::Ident, label: impl Into<String>) -> Diagnostic {
    let name = ident.as_str();
    Diagnostic::error(format!(
        "compile-time descriptor `{name}` shadows an existing `{name}` in scope"
    ))
    .with_label(ident.span, label)
}
