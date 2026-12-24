//! Field-wise derivation (DESIGN §3.11): whether every field implements the
//! derived trait, and the derived methods of generic struct instances.

use std::collections::HashSet;

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use super::Builtin;
use crate::check::Checker;
use crate::hir;
use crate::types::{Nominal, Type, TypeId, VariantShape};

/// How many instances the must-use pass completes to tell whether types derive
/// a trait.
const MAX_COMPLETED: usize = 1_000;

/// The `(class, trait)` pairs that count as implemented while one of them is
/// being decided: the fields of a class are looked at once, however many
/// others hold it, and a class that holds itself does not recurse forever.
#[derive(Default)]
pub(super) struct Satisfying {
    pairs: HashSet<(Nominal, Builtin)>,
    /// The same in the order they were met.
    order: Vec<(Nominal, Builtin)>,
}

impl Satisfying {
    /// Counts `pair` as implemented while its fields are looked at. Returns how
    /// many pairs came before it, or `None` when it is one of them.
    pub(super) fn assume(&mut self, pair: (Nominal, Builtin)) -> Option<usize> {
        if !self.pairs.insert(pair) {
            return None;
        }
        self.order.push(pair);
        Some(self.order.len() - 1)
    }

    /// Ends what [`Satisfying::assume`] began. A pair that is not implemented
    /// takes those with it that were met since, whose answer may rest on it.
    pub(super) fn settle(&mut self, before: usize, implemented: bool) {
        if !implemented || before == 0 {
            for pair in self.order.drain(before..) {
                self.pairs.remove(&pair);
            }
        }
    }
}

impl Checker<'_> {
    /// Whether the fields of `class`, which tell whether it derives a trait, are
    /// known. An instance may lack some in the must-use pass
    /// ([`Checker::complete_instance`]). When very many do, the instances of the
    /// definition tell, unless there can be none: a type without end counts as
    /// implemented, like a field that the depth limit cuts off.
    pub(super) fn fields_known(&mut self, class: Nominal) -> bool {
        let must_use = &mut self.generics.must_use;
        if !must_use.cut.contains(&class) || must_use.for_traits.contains(&class) {
            return true;
        }
        if must_use.for_traits.len() >= MAX_COMPLETED {
            let origin = self.generics.origins.get(&class);
            return origin.is_some_and(|(template, _)| must_use.endless.contains(template));
        }
        let saved = std::mem::replace(&mut must_use.deciding, true);
        let completed = self.complete_instance(class);
        self.generics.must_use.deciding = saved;
        if completed {
            self.generics.must_use.for_traits.insert(class);
        }
        completed
    }

    /// Checks that every field of `class` implements `builtin`, which a
    /// field-wise derivation needs.
    pub(super) fn derive_fields_ok(
        &mut self,
        class: Nominal,
        builtin: Builtin,
        span: Span,
    ) -> bool {
        self.complete_instance(class);
        let class_name = self.types.nominal_bare_name(class).to_string();
        let trait_name = builtin.name();
        let mut ok = true;
        for (field, field_ty) in self.member_fields(class) {
            if self.satisfies(field_ty, builtin.id()) {
                continue;
            }
            let ty = self.types.name(field_ty);
            let help = match self.types.get(field_ty) {
                Type::Struct(_) | Type::Enum(_) => format!(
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
                    "cannot derive `{trait_name}` for `{class_name}`: {field} has type `{ty}`, \
                     which does not implement `{trait_name}`"
                ))
                .with_label(span, format!("`{trait_name}` is derived field by field"))
                .with_help(help)
                .with_note("see DESIGN.md section 3.11"),
            );
            ok = false;
        }
        ok
    }

    /// Every field of a struct, or every payload field of an enum, with how
    /// a diagnostic names it: ``the field `x` ``, ``the field `x` of variant
    /// `V` `` or ``field 0 of variant `V` `` (RFC-0008 §4.6 #1).
    pub(super) fn member_fields(&self, class: Nominal) -> Vec<(String, TypeId)> {
        match class {
            Nominal::Struct(id) => self
                .types
                .class(id)
                .fields
                .iter()
                .map(|f| (format!("the field `{}`", f.name), f.ty))
                .collect(),
            Nominal::Enum(id) => {
                let mut out = Vec::new();
                for variant in &self.types.enum_info(id).variants {
                    let v = &variant.name;
                    match &variant.shape {
                        VariantShape::Unit => {}
                        VariantShape::Tuple(types) => out.extend(
                            types
                                .iter()
                                .enumerate()
                                .map(|(i, t)| (format!("field {i} of variant `{v}`"), *t)),
                        ),
                        VariantShape::Named(fields) => {
                            out.extend(fields.iter().map(|f| {
                                (format!("the field `{}` of variant `{v}`", f.name), f.ty)
                            }))
                        }
                    }
                }
                out
            }
        }
    }

    /// The derived method `name` of an instance of the generic struct or enum
    /// `template`, when the template derives the trait.
    pub(crate) fn derive_for_instance(
        &mut self,
        class: Nominal,
        template: &str,
        name: &ast::Ident,
    ) -> Option<hir::FuncId> {
        let builtin = Builtin::from_method(name.as_str()).filter(|b| b.derivable())?;
        if !self.template_derives(template, name.as_str()) {
            return None;
        }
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
            Type::Struct(_) | Type::Enum(_) => self.types.nominal_of(ty).is_some_and(|class| {
                builtins
                    .iter()
                    .any(|b| self.traits.derive_failed.contains(&(class, *b)))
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
