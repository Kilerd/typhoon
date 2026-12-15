//! Field-wise derivation (DESIGN §3.11): whether every field implements the
//! derived trait, and the derived methods of generic struct instances.

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use super::Builtin;
use crate::check::Checker;
use crate::hir;
use crate::types::{Nominal, StructId, Type, TypeId};

impl Checker<'_> {
    /// Checks that every field of `class` implements `builtin`, which a
    /// field-wise derivation needs.
    pub(super) fn derive_fields_ok(
        &mut self,
        class: Nominal,
        builtin: Builtin,
        span: Span,
    ) -> bool {
        let fields = match class {
            Nominal::Struct(id) => self.types.class(id).fields.clone(),
        };
        let class_name = self.types.nominal_bare_name(class).to_string();
        let trait_name = builtin.name();
        let mut ok = true;
        for field in fields {
            if self.satisfies(field.ty, builtin.id()) {
                continue;
            }
            let ty = self.types.name(field.ty);
            let help = match self.types.get(field.ty) {
                Type::Struct(_) => format!(
                    "derive or implement `{trait_name}` for `{ty}`, or write `{}` in \
                     `impl {trait_name} for {class_name} {{ ... }}`",
                    builtin.method()
                ),
                _ => format!(
                    "write `{}` in `impl {trait_name} for {class_name} {{ ... }}`",
                    builtin.method()
                ),
            };
            self.error(
                Diagnostic::error(format!(
                    "cannot derive `{trait_name}` for `{class_name}`: the field `{}` has type \
                     `{ty}`, which does not implement `{trait_name}`",
                    field.name
                ))
                .with_label(span, format!("`{trait_name}` is derived field by field"))
                .with_help(help)
                .with_note("see DESIGN.md section 3.11"),
            );
            ok = false;
        }
        ok
    }

    /// The derived method `name` of an instance of the generic struct
    /// `template`, when the template derives the trait.
    pub(crate) fn derive_for_instance(
        &mut self,
        class: StructId,
        template: &str,
        name: &ast::Ident,
    ) -> Option<hir::FuncId> {
        let builtin = Builtin::from_method(name.as_str()).filter(|b| b.derivable())?;
        if !self.template_derives(template, name.as_str()) {
            return None;
        }
        let class = Nominal::Struct(class);
        let (_, span) = self
            .traits
            .template_declared
            .get(template)?
            .iter()
            .find(|(t, _)| *t == builtin.id())
            .copied()?;
        if self.traits.derive_failed.contains(&(class, builtin)) {
            return None;
        }
        if !self.derive_fields_ok(class, builtin, span) {
            self.traits.derive_failed.insert((class, builtin));
            return None;
        }
        Some(self.register_derived(class, builtin, span))
    }

    /// Whether the generic struct `template` derives the method `name`.
    pub(crate) fn template_derives(&self, template: &str, name: &str) -> bool {
        let Some(builtin) = Builtin::from_method(name).filter(|b| b.derivable()) else {
            return false;
        };
        self.traits
            .template_derived
            .get(template)
            .is_some_and(|list| list.contains(&builtin))
    }

    /// Whether `ty` holds a struct whose derivation of one of `builtins` failed:
    /// that was reported, so an operation needing the missing method adds no
    /// second error (DESIGN §3.11).
    pub(crate) fn derive_failed_in(&self, ty: TypeId, builtins: &[Builtin]) -> bool {
        match self.types.get(ty) {
            Type::Struct(class) => builtins.iter().any(|b| {
                self.traits
                    .derive_failed
                    .contains(&(Nominal::Struct(class), *b))
            }),
            Type::List(elem) | Type::Set(elem) | Type::Optional(elem) => {
                self.derive_failed_in(elem, builtins)
            }
            Type::Dict(key, value) => {
                self.derive_failed_in(key, builtins) || self.derive_failed_in(value, builtins)
            }
            Type::Tuple(id) => self
                .types
                .tuple_members(id)
                .iter()
                .any(|m| self.derive_failed_in(*m, builtins)),
            _ => false,
        }
    }
}
