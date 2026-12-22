//! No private types in public interfaces (RFC-0005 §4.4 #4).
//!
//! A syntactic check on the written signatures of a module's `pub` items:
//! every struct, enum or trait they name must be `pub` too, or other modules
//! could not name the types they are handed.

use typhoon_ast as ast;
use typhoon_diag::Diagnostic;

use super::{ItemKind, ModuleId};
use crate::check::Checker;

impl Checker<'_> {
    /// Reports every private struct, enum or trait of `module` named in the
    /// interface of one of its `pub` items.
    pub(crate) fn check_interfaces(&mut self, module: ModuleId, items: &[ast::Item]) {
        let public_struct = |name: &str| {
            items.iter().any(|i| match i {
                ast::Item::Struct(d) => d.is_pub && d.name.as_str() == name,
                ast::Item::Enum(d) => d.is_pub && d.name.as_str() == name,
                _ => false,
            })
        };
        for item in items {
            match item {
                ast::Item::Fn(decl) if decl.is_pub => {
                    self.check_signature(module, decl, decl.name.as_str(), &[]);
                }
                ast::Item::Struct(decl) if decl.is_pub => {
                    let scope = type_params(&decl.generics);
                    let owner = decl.name.as_str();
                    self.check_bounds(module, &decl.generics, owner, &scope);
                    for field in &decl.fields {
                        self.check_type(module, &field.ty, owner, &scope);
                    }
                }
                // RFC-0008 §4.3 #2: every payload field of a `pub enum`.
                ast::Item::Enum(decl) if decl.is_pub => {
                    let scope = type_params(&decl.generics);
                    let owner = decl.name.as_str();
                    self.check_bounds(module, &decl.generics, owner, &scope);
                    for variant in &decl.variants {
                        match &variant.payload {
                            ast::VariantPayload::Unit => {}
                            ast::VariantPayload::Tuple(types) => {
                                for ty in types {
                                    self.check_type(module, ty, owner, &scope);
                                }
                            }
                            ast::VariantPayload::Named(fields) => {
                                for field in fields {
                                    self.check_type(module, &field.ty, owner, &scope);
                                }
                            }
                        }
                    }
                }
                ast::Item::Impl(decl)
                    if decl.trait_name.is_none()
                        && public_struct(decl.target_name.last().as_str()) =>
                {
                    let target = decl.target_name.last().as_str();
                    let outer = type_params(&decl.generics);
                    for method in decl.methods.iter().filter(|m| m.is_pub) {
                        let owner = format!("{target}.{}", method.name.as_str());
                        self.check_signature(module, method, &owner, &outer);
                    }
                }
                ast::Item::Trait(decl) if decl.is_pub => {
                    for method in &decl.methods {
                        self.check_signature(module, &method.decl, decl.name.as_str(), &[]);
                    }
                }
                ast::Item::Const(decl) if decl.is_pub => {
                    self.check_type(module, &decl.ty, decl.name.as_str(), &[]);
                }
                _ => {}
            }
        }
    }

    /// The parameter and return types and the bounds of a function in a
    /// public interface; `outer` are the type parameters of its `impl`.
    fn check_signature(
        &mut self,
        module: ModuleId,
        decl: &ast::FnDecl,
        owner: &str,
        outer: &[&str],
    ) {
        let mut scope = outer.to_vec();
        scope.extend(type_params(&decl.generics));
        self.check_bounds(module, &decl.generics, owner, &scope);
        for param in &decl.params {
            if let Some(ty) = &param.ty {
                self.check_type(module, ty, owner, &scope);
            }
        }
        if let Some(ret) = &decl.ret {
            self.check_type(module, ret, owner, &scope);
        }
    }

    fn check_bounds(
        &mut self,
        module: ModuleId,
        generics: &[ast::GenericParam],
        owner: &str,
        scope: &[&str],
    ) {
        for bound in generics.iter().flat_map(|g| &g.bounds) {
            if let Some(name) = bound.as_ident() {
                self.check_named(module, name, owner, scope);
            }
        }
    }

    fn check_type(&mut self, module: ModuleId, ty: &ast::TypeExpr, owner: &str, scope: &[&str]) {
        match &ty.kind {
            ast::TypeExprKind::Named { name, args } => {
                if let Some(name) = name.as_ident() {
                    self.check_named(module, name, owner, scope);
                }
                for arg in args {
                    self.check_type(module, arg, owner, scope);
                }
            }
            ast::TypeExprKind::Union(members) => {
                for member in members {
                    self.check_type(module, member, owner, scope);
                }
            }
            ast::TypeExprKind::None | ast::TypeExprKind::Error => {}
        }
    }

    /// Reports `name` when it is a private struct, enum or trait of `module`.
    fn check_named(&mut self, module: ModuleId, name: &ast::Ident, owner: &str, scope: &[&str]) {
        let text = name.as_str();
        if scope.contains(&text) {
            return;
        }
        let Some(item) = self.modules.get(module).items.get(text).copied() else {
            return;
        };
        if item.is_pub
            || !matches!(
                item.kind,
                ItemKind::Struct | ItemKind::Enum(_) | ItemKind::Trait
            )
        {
            return;
        }
        let noun = item.kind.noun();
        self.error(
            Diagnostic::error(format!(
                "private {noun} `{text}` in the public interface of `{owner}`"
            ))
            .with_label(name.span, format!("`{text}` is not `pub`"))
            .with_secondary(item.span, format!("`{text}` declared here"))
            .with_help(format!("make `{text}` pub, or make `{owner}` private")),
        );
    }
}

/// The names of `generics`, which shadow items in the types they scope.
fn type_params(generics: &[ast::GenericParam]) -> Vec<&str> {
    generics.iter().map(|g| g.name.as_str()).collect()
}
