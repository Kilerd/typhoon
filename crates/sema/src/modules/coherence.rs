//! `impl` blocks across modules (RFC-0005 §4.5 #1, #2, #5).
//!
//! An inherent `impl` lives with its struct; an `impl Trait for S` lives
//! with the trait or with the struct (the orphan rule); and every dunder
//! method of a struct comes from the struct's own module, so that how a
//! struct prints, compares and hashes is fixed where it is declared.

use std::rc::Rc;

use typhoon_ast as ast;
use typhoon_diag::Diagnostic;

use crate::check::Checker;
use crate::structs::TypeDecl;
use crate::traits::{Builtin, TraitId};

impl Checker<'_> {
    /// Whether an inherent `impl` for `target` is in the module that
    /// declares it, reporting one that is not (§4.5 #1). A trait impl is
    /// judged by [`Checker::trait_impl_allowed`].
    pub(crate) fn impl_at_home(&mut self, decl: &ast::ImplDecl, target: &TypeDecl) -> bool {
        let home = self.module_of(target.name().span);
        if decl.trait_name.is_some() || self.module_of(decl.span) == home {
            return true;
        }
        let name = self.display_item(&self.decl_key(target.name()), decl.span);
        let home_info = self.modules.get(home);
        let path = home_info.path.clone();
        let help = if home_info.is_std {
            "wrap the struct in a local struct".to_string()
        } else {
            format!("move this `impl` block into module `{path}`")
        };
        self.error(
            Diagnostic::error(format!(
                "inherent `impl` for `{name}` must be in module `{path}`"
            ))
            .with_label(decl.target_name.span(), "declared in another module")
            .with_help(help),
        );
        false
    }

    /// Whether `impl Trait for target` may be written where `decl` is: the
    /// trait or the struct is declared in this module (§4.5 #2), and no
    /// dunder method comes from it unless the struct is (§4.5 #5).
    pub(crate) fn trait_impl_allowed(
        &mut self,
        id: TraitId,
        trait_ident: &ast::Ident,
        decl: &ast::ImplDecl,
        target: &TypeDecl,
    ) -> bool {
        let here = self.module_of(decl.span);
        let home = self.module_of(target.name().span);
        if home == here {
            return true;
        }
        let struct_name = self.display_item(&self.decl_key(target.name()), decl.span);
        let home_info = self.modules.get(home);
        let path = home_info.path.clone();
        let home_is_std = home_info.is_std;
        let trait_span = self.trait_name_span(self.trait_name(id));
        let declared_here = Builtin::of_id(id).is_none()
            && trait_span.is_some_and(|span| self.module_of(span) == here);
        if !declared_here {
            let trait_name = trait_ident.as_str();
            let help = if home_is_std {
                "wrap the struct in a local struct".to_string()
            } else {
                format!("implement it in module `{path}`, or wrap the struct in a local struct")
            };
            self.error(
                Diagnostic::error(format!(
                    "neither `{trait_name}` nor `{struct_name}` is defined in this module"
                ))
                .with_label(
                    decl.header_span(),
                    "an `impl` of a foreign trait for a foreign struct",
                )
                .with_help(help),
            );
            return false;
        }
        let mut ok = true;
        let written = |name: &str| decl.methods.iter().any(|m| m.name.as_str() == name);
        let inherited: Vec<Rc<ast::FnDecl>> = self
            .trait_methods(id)
            .into_iter()
            .filter(|(m, has_body)| *has_body && !written(m.name.as_str()))
            .map(|(m, _)| m)
            .collect();
        let spans = decl
            .methods
            .iter()
            .map(|m| (m.name.as_str(), m.name.span))
            .chain(
                inherited
                    .iter()
                    .map(|m| (m.name.as_str(), trait_ident.span)),
            );
        for (name, span) in spans.collect::<Vec<_>>() {
            if !is_dunder(name) {
                continue;
            }
            ok = false;
            self.error(
                Diagnostic::error(format!(
                    "dunder method `{name}` of `{struct_name}` must be defined in module `{path}`"
                ))
                .with_label(span, "defined outside the struct's module")
                .with_note("how a struct prints, compares and hashes is fixed by its own module"),
            );
        }
        ok
    }

    /// Whether the bounds `a` and `b` name the same trait, however each is
    /// written.
    pub(crate) fn same_trait(&self, a: &ast::Path, b: &ast::Path) -> bool {
        match (self.trait_of(a.last()), self.trait_of(b.last())) {
            (Some(a), Some(b)) => a == b,
            _ => a.last().name == b.last().name,
        }
    }
}

/// Whether `name` is a dunder method name, `__repr__`.
fn is_dunder(name: &str) -> bool {
    name.len() > 4 && name.starts_with("__") && name.ends_with("__")
}
