//! `@derive(...)` handling and pure `enum` default built-in traits
//! (RFC-0001 §4.5.5, RFC-0018 §4.5).

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use super::{Member, Origin, Pending, StructNames, TypeDecl};
use crate::check::Checker;
use crate::enums::{PURE_ENUM_BUILTINS, is_pure_enum_builtin_trait};
use crate::traits::Builtin;

impl Checker<'_> {
    /// Automatically registers built-in `Eq`, `Hash`, and `Repr` on a pure
    /// `enum` (RFC-0018 §4.5 #1).
    pub(super) fn add_pure_enum_builtins(&mut self, pending: &mut Pending, enum_name: &ast::Ident) {
        for builtin in PURE_ENUM_BUILTINS {
            pending.def.traits.push((builtin.id(), enum_name.span));
            pending.def.derived.push(builtin);
            let method = builtin.method();
            if let Some(previous) = pending.members.iter().find(|m| m.name == method) {
                self.report_pure_enum_builtin_override(
                    enum_name.as_str(),
                    builtin.name(),
                    previous.span,
                    Some(enum_name.span),
                );
            } else {
                pending.members.push(Member {
                    name: method.to_string(),
                    span: enum_name.span,
                    origin: Origin::Builtin(builtin),
                });
            }
        }
    }

    /// Rejects an inherent `fn __eq__` / `__hash__` / `__repr__` on a pure
    /// `enum` (RFC-0018 §4.5 #3, §4.8 #14). Returns `true` when reported.
    pub(super) fn reject_pure_enum_inherent_override(
        &mut self,
        pending: &Pending,
        method: &ast::FnDecl,
    ) -> bool {
        if pending.def.decl.enum_kind() != Some(ast::EnumKind::Pure) {
            return false;
        }
        let Some(builtin) =
            Builtin::from_method(method.name.as_str()).filter(|b| is_pure_enum_builtin_trait(*b))
        else {
            return false;
        };
        let enum_name =
            self.display_item(&self.decl_key(pending.def.decl.name()), method.name.span);
        self.report_pure_enum_builtin_override(
            &enum_name,
            builtin.name(),
            method.name.span,
            Some(pending.def.decl.name().span),
        );
        true
    }

    /// Processes `@derive(...)` entries on a struct, union, or pure `enum`,
    /// coalescing redundant built-in derives on pure `enum` (RFC-0018 §4.5 #3).
    pub(super) fn add_decl_derives(
        &mut self,
        pending: &mut Pending,
        decl: &TypeDecl,
        structs: &StructNames,
    ) {
        let is_pure = decl.enum_kind() == Some(ast::EnumKind::Pure);
        let mut redundant_pure: Vec<(Builtin, Span)> = Vec::new();
        for name in decl.derives() {
            let Some(builtin) = self.derivable(name, decl, structs) else {
                continue;
            };
            if is_pure && is_pure_enum_builtin_trait(builtin) {
                if !redundant_pure.iter().any(|(b, _)| *b == builtin) {
                    redundant_pure.push((builtin, name.span));
                }
                continue;
            }
            if let Some((_, first)) = pending
                .def
                .traits
                .iter()
                .find(|(id, _)| *id == builtin.id())
            {
                let first = *first;
                self.error(
                    Diagnostic::error(format!("`{}` is derived twice", builtin.name()))
                        .with_label(name.span, "listed again here")
                        .with_secondary(first, "first listed here"),
                );
                continue;
            }
            let member = Member {
                name: builtin.method().to_string(),
                span: name.span,
                origin: Origin::Derived(builtin),
            };
            if self.add_member(pending, member) {
                pending.def.traits.push((builtin.id(), name.span));
                pending.def.derived.push(builtin);
            }
        }
        if !redundant_pure.is_empty() {
            self.report_redundant_pure_derives(decl.name().as_str(), &redundant_pure);
        }
    }

    /// The builtin trait a name in `@derive(...)` derives, or `None` after
    /// reporting a name that cannot be derived (RFC-0001 §4.5.5).
    fn derivable(
        &mut self,
        name: &ast::Ident,
        decl: &TypeDecl,
        structs: &StructNames,
    ) -> Option<Builtin> {
        let text = name.as_str();
        let derivable_note = if decl.enum_kind() == Some(ast::EnumKind::Pure) {
            "only `Ord` can be derived on an `enum` (`Eq`, `Hash` and `Repr` are built in)"
        } else {
            "only `Eq`, `Ord`, `Hash` and `Repr` can be derived"
        };
        if let Some(id) = self.trait_of(name) {
            if let Some(builtin) = Builtin::of_id(id).filter(|b| b.derivable()) {
                return Some(builtin);
            }
            let hint = match Builtin::of_id(id) {
                Some(builtin) => format!(
                    "implement it by hand: `impl {text} for {} {{ fn {}(...) }}`",
                    decl.name().as_str(),
                    builtin.method()
                ),
                None => format!(
                    "implement it by hand: `impl {text} for {} {{ ... }}`",
                    decl.name().as_str()
                ),
            };
            self.error(
                Diagnostic::error(format!("the trait `{text}` cannot be derived"))
                    .with_label(name.span, "not derivable")
                    .with_help(hint)
                    .with_note(derivable_note),
            );
            return None;
        }
        let diag = if let Some((_, kind)) = structs.get(&self.key_of(name)) {
            Diagnostic::error(format!("`{text}` is {kind}, not a trait"))
                .with_label(name.span, "not a trait")
        } else {
            Diagnostic::error(format!("cannot find trait `{text}` in this scope"))
                .with_label(name.span, "not a known trait")
        };
        self.error(diag.with_help(derivable_note));
        None
    }
}
