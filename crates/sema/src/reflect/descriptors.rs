//! Compile-time descriptors, shadowing checks, escape prohibition, property
//! reads, and `.Type` projections (RFC-0016 §4.3, §4.8 #3, §4.14 #4–#7).

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use super::ConstDescriptor;
use crate::check::{Checker, ConstValue};
use crate::generics::is_builtin_type;
use crate::hir;
use crate::types::TypeId;

impl Checker<'_> {
    /// Checks whether binding descriptor `ident` would shadow an enclosing
    /// descriptor, an in-scope runtime local/parameter, or a visible type
    /// (§4.3 #4, §4.14 #7). `_` is always allowed as a discard binder.
    pub(super) fn validate_descriptor_binder(&mut self, ident: &ast::Ident) {
        let name = ident.as_str();
        if name == "_" {
            return;
        }
        if let Some((_, prev_span)) = self.fn_state.reflect.bindings.get(name) {
            self.error(
                Diagnostic::error(format!(
                    "compile-time descriptor `{name}` shadows an existing `{name}` in scope"
                ))
                .with_label(ident.span, "shadows an outer compile-time descriptor")
                .with_secondary(prev_span, "previous descriptor bound here"),
            );
            return;
        }
        if let Some(local_id) = self.fn_state.scope.get(name) {
            let prev_span = self.fn_state.locals[local_id.index()].span;
            self.error(
                Diagnostic::error(format!(
                    "compile-time descriptor `{name}` shadows an existing `{name}` in scope"
                ))
                .with_label(ident.span, "shadows an in-scope variable or parameter")
                .with_secondary(prev_span, "previous binding here"),
            );
            return;
        }
        if self.names_visible_type(ident) {
            self.error(
                Diagnostic::error(format!(
                    "compile-time descriptor `{name}` shadows an existing `{name}` in scope"
                ))
                .with_label(ident.span, format!("`{name}` names a type in scope"))
                .with_help("pick another descriptor name"),
            );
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
        let help = match desc {
            ConstDescriptor::StructField { .. } => {
                format!("use `{text}.name`, `{text}.index`, `{text}.Type`, or `@field(x, {text})`")
            }
            ConstDescriptor::TupleMember { .. } => {
                format!("use `{text}.index`, `{text}.Type`, or `@field(x, {text})`")
            }
        };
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

    /// Resolves a descriptor type projection (`f.Type` / `m.Type`) in type
    /// position (§4.3 #2).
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
        if prop.as_str() != "Type" {
            self.error(
                Diagnostic::error(format!(
                    "compile-time descriptor `{}` has no type property `.{}`",
                    desc_ident.as_str(),
                    prop.as_str()
                ))
                .with_label(prop.span, "expected `.Type`")
                .with_help(format!("use `{}.Type`", desc_ident.as_str())),
            );
            return TypeId::ERROR;
        }
        if !args.is_empty() {
            self.error(
                Diagnostic::error(format!(
                    "`{}.Type` takes no type arguments",
                    desc_ident.as_str()
                ))
                .with_label(span, "unexpected type arguments"),
            );
            return TypeId::ERROR;
        }
        self.descriptor_ty(desc)
    }

    /// Returns the field or member [`TypeId`] of `desc`.
    pub(super) fn descriptor_ty(&self, desc: ConstDescriptor) -> TypeId {
        match desc {
            ConstDescriptor::StructField {
                struct_id,
                field_idx,
            } => self.types.class(struct_id).fields[field_idx as usize].ty,
            ConstDescriptor::TupleMember {
                tuple_id,
                member_idx,
            } => self.types.tuple_members(tuple_id)[member_idx as usize],
        }
    }

    /// Checks a descriptor attribute read (`f.name`, `f.index`,
    /// `f.has_default`, `f.default`, `f.Type`) in runtime expression position
    /// (§4.3 #2, §4.8 #3, §4.14 #5–#6). Returns `None` if `base` is not an
    /// active descriptor.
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
        if attr.as_str() == "Type" {
            self.report_type_as_expr(desc_ident.as_str(), span);
            return Some(self.error_expr(span));
        }
        if attr.as_str() == "default" {
            return Some(self.lower_descriptor_default(desc_ident.as_str(), desc, span));
        }
        match self.eval_descriptor_scalar_prop(desc_ident.as_str(), desc, attr, span) {
            Some(val) => Some(val.to_expr(span)),
            None => Some(self.error_expr(span)),
        }
    }

    /// Evaluates a scalar compile-time property of a descriptor (`f.name`,
    /// `f.index`, `f.has_default`, `m.index`), reporting §4.14 #5 for
    /// unavailable properties.
    pub(super) fn eval_descriptor_scalar_prop(
        &mut self,
        desc_name: &str,
        desc: ConstDescriptor,
        attr: &ast::Ident,
        span: Span,
    ) -> Option<ConstValue> {
        match (desc, attr.as_str()) {
            (
                ConstDescriptor::StructField {
                    struct_id,
                    field_idx,
                },
                "name",
            ) => Some(ConstValue::Str(
                self.types.class(struct_id).fields[field_idx as usize]
                    .name
                    .clone(),
            )),
            (ConstDescriptor::StructField { field_idx, .. }, "index")
            | (
                ConstDescriptor::TupleMember {
                    member_idx: field_idx,
                    ..
                },
                "index",
            ) => Some(ConstValue::Int(i64::from(field_idx))),
            (
                ConstDescriptor::StructField {
                    struct_id,
                    field_idx,
                },
                "has_default",
            ) => {
                let has = self
                    .defaults_by_struct
                    .get(&struct_id)
                    .and_then(|defs| defs.get(field_idx as usize))
                    .is_some_and(Option::is_some);
                Some(ConstValue::Bool(has))
            }
            (_, "Type") => {
                self.report_type_as_expr(desc_name, span);
                None
            }
            _ => {
                self.report_unavailable_descriptor_prop(desc_name, desc, attr);
                None
            }
        }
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
        };
        self.error(diag);
    }

    /// Lowers `f.default` via `self.coerce(const_val.to_expr(span), f.Type)`
    /// (RFC-0016 §4.8 #3), reporting §4.14 #5 when the field has no default or
    /// the descriptor is a tuple member.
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
            self.error(
                Diagnostic::error(format!(
                    "tuple member descriptor `{desc_name}` has no `.default` property"
                ))
                .with_label(span, "tuple members do not have default values"),
            );
            return self.error_expr(span);
        };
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

    /// Reports `` `f.Type` is a type, not a value `` (§4.14 #6).
    fn report_type_as_expr(&mut self, desc_name: &str, span: Span) {
        self.error(
            Diagnostic::error(format!("`{desc_name}.Type` is a type, not a value"))
                .with_label(span, "cannot use a type in an expression")
                .with_help(format!(
                    "use `@type_name({desc_name}.Type)` for its name as a `str`"
                )),
        );
    }
}
