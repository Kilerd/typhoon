//! Collection and declaration-time validation of generic structs and functions.

use std::collections::HashMap;
use std::rc::Rc;

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use super::{FnTemplate, StructTemplate, is_builtin_type, unknown_env};
use crate::check::{Checker, FieldDefault};
use crate::structs::Method;
use crate::types::{FieldInfo, TypeId};

impl Checker<'_> {
    // -- declarations -------------------------------------------------------

    /// Registers a generic struct (DESIGN §3.9); called with the other struct
    /// names, before any type is resolved.
    pub(crate) fn collect_generic_class(&mut self, decl: &Rc<ast::StructDecl>, methods: &[Method]) {
        let name = &self.decl_key(&decl.name);
        if self.duplicate_name(name, decl.name.span) {
            self.poisoned.insert(name.to_string());
            return;
        }
        let ok = self.check_generic_params(&decl.generics);
        self.generics.class_order.push(name.to_string());
        self.generics.classes.insert(
            name.to_string(),
            StructTemplate {
                decl: Rc::clone(decl),
                methods: methods.to_vec(),
                poisoned: !ok,
                instances: HashMap::new(),
            },
        );
    }

    /// Registers a generic free function and validates its signature.
    pub(crate) fn collect_generic_fn(&mut self, decl: &ast::FnDecl) {
        let name = &self.decl_key(&decl.name);
        if decl.is_method() {
            self.self_outside_impl(decl);
            return;
        }
        if name == "main" {
            self.error(
                Diagnostic::error("`main` cannot be generic")
                    .with_label(decl.generics[0].span, "unexpected type parameter")
                    .with_note("the entry point is `fn main() {}`, see DESIGN.md section 3.3"),
            );
            return;
        }
        if self.duplicate_name(name, decl.name.span) {
            return;
        }
        let before = self.generics.errors;
        let ok = self.check_generic_params(&decl.generics);
        let decl = Rc::new(decl.clone());
        if ok {
            let env = unknown_env(&decl.generics);
            self.with_validation(env, |checker| checker.validate_signature(&decl));
        }
        let index = self.generics.templates.len();
        self.generics.templates.push(FnTemplate {
            decl,
            class: None,
            outer: Vec::new(),
            name: name.to_string(),
            symbol: crate::mangle(&crate::symbols::symbol_of_key(name)),
            poisoned: self.generics.errors != before,
            instances: HashMap::new(),
        });
        self.generics.fns.insert(name.to_string(), index);
    }

    /// Validates the fields and the signatures of the methods and associated
    /// functions of every generic struct, with the type parameters standing
    /// for "unknown": whatever does not depend on them is reported once here
    /// instead of once per instance. Repeated names were reported by
    /// `lower_structs`.
    pub(crate) fn validate_generic_classes(&mut self) {
        for name in self.generics.class_order.clone() {
            let template = &self.generics.classes[&name];
            if template.poisoned {
                continue;
            }
            let decl = Rc::clone(&template.decl);
            let methods = template.methods.clone();
            let before = self.generics.errors;
            let env = unknown_env(&decl.generics);
            self.with_validation(env, |checker| {
                checker.resolve_fields(&decl);
            });
            for method in &methods {
                if !method.decl.generics.is_empty() {
                    self.reject_generic_method(&method.decl);
                    continue;
                }
                // Each `impl` block names the type parameters its own way;
                // `Self` is the instance, unknown until there is one.
                let mut env = unknown_env(&method.params);
                env.push(("Self".to_string(), TypeId::ERROR));
                self.with_validation(env, |checker| checker.validate_signature(&method.decl));
            }
            if self.generics.errors != before
                && let Some(template) = self.generics.classes.get_mut(&name)
            {
                template.poisoned = true;
            }
        }
    }

    /// Reports a method with type parameters of its own, which M3 does not
    /// have: a method takes the type parameters of its struct.
    pub(crate) fn reject_generic_method(&mut self, decl: &ast::FnDecl) {
        self.error(
            Diagnostic::error(format!(
                "the method `{}` cannot have type parameters of its own",
                decl.name.as_str()
            ))
            .with_label(decl.generics[0].span, "type parameter on a method")
            .with_help(
                "make the struct generic instead, or write a generic free function \
                 that takes the instance as a parameter",
            )
            .with_note("see DESIGN.md section 3.9"),
        );
    }

    /// Checks a list of type parameters: no duplicates, and no name that would
    /// hide a builtin type.
    pub(crate) fn check_generic_params(&mut self, params: &[ast::GenericParam]) -> bool {
        let mut ok = true;
        for (index, param) in params.iter().enumerate() {
            let name = param.name.as_str();
            if is_builtin_type(name) {
                self.error(
                    Diagnostic::error(format!(
                        "the type parameter `{name}` would hide the builtin type `{name}`"
                    ))
                    .with_label(param.span, "pick another name, e.g. `T`"),
                );
                ok = false;
            } else if params[..index].iter().any(|p| p.name.name == name) {
                self.error(
                    Diagnostic::error(format!("the type parameter `{name}` is declared twice"))
                        .with_label(param.span, "duplicate type parameter"),
                );
                ok = false;
            }
            ok &= self.check_bound_names(param);
        }
        ok
    }

    /// Runs `f` as the declaration-time validation of a template, with `env`
    /// binding its type parameters.
    pub(super) fn with_validation(
        &mut self,
        env: Vec<(String, TypeId)>,
        f: impl FnOnce(&mut Self),
    ) {
        let saved_env = std::mem::replace(&mut self.generics.env, env);
        let saved_stack = std::mem::take(&mut self.generics.stack);
        let saved_flag = std::mem::replace(&mut self.generics.validating, true);
        f(self);
        self.generics.validating = saved_flag;
        self.generics.stack = saved_stack;
        self.generics.env = saved_env;
    }

    /// The declaration-time checks of a signature that do not depend on the
    /// type arguments (the counterpart of `collect_fn`).
    pub(super) fn validate_signature(&mut self, decl: &ast::FnDecl) {
        let mut seen: Vec<&str> = Vec::new();
        let mut first_default: Option<usize> = None;
        for (index, param) in decl.params.iter().enumerate() {
            // `self` stands for an instance that does not exist yet.
            let ty = match &param.ty {
                Some(ty) => self.resolve_type(ty),
                None => TypeId::ERROR,
            };
            if seen.contains(&param.name.as_str()) {
                self.error(
                    Diagnostic::error(format!(
                        "the parameter `{}` is declared twice",
                        param.name.as_str()
                    ))
                    .with_label(param.name.span, "duplicate parameter"),
                );
            }
            seen.push(param.name.as_str());
            match &param.default {
                Some(expr) => {
                    first_default.get_or_insert(index);
                    if let Some(value) = self.eval_const(expr)
                        && !self.assignable(ty, value.ty())
                    {
                        self.mismatch(expr.span, ty, value.ty());
                    }
                }
                None if first_default.is_some() => {
                    self.error(
                        Diagnostic::error(format!(
                            "parameter `{}` has no default but follows one that has",
                            param.name.as_str()
                        ))
                        .with_label(
                            param.name.span,
                            "add a default, or move this parameter earlier",
                        ),
                    );
                }
                None => {}
            }
        }
        if let Some(ret) = &decl.ret {
            self.resolve_type(ret);
        }
    }

    /// Resolves the fields of a struct declaration and their constant defaults
    /// under the current type-parameter bindings (the counterpart of
    /// `collect_struct_fields`).
    pub(super) fn resolve_fields(
        &mut self,
        decl: &ast::StructDecl,
    ) -> (Vec<FieldInfo>, Vec<FieldDefault>) {
        let mut fields: Vec<FieldInfo> = Vec::with_capacity(decl.fields.len());
        let mut defaults: Vec<FieldDefault> = Vec::with_capacity(decl.fields.len());
        for field in &decl.fields {
            let ty = self.resolve_type(&field.ty);
            if ty == TypeId::UNIT {
                self.error(
                    Diagnostic::error(format!(
                        "the field `{}` cannot have type `None`",
                        field.name.as_str()
                    ))
                    .with_label(field.ty.span, "`None` is not a value type"),
                );
            }
            if let Some(previous) = fields.iter().position(|f| f.name == field.name.name) {
                let previous = decl.fields[previous].name.span;
                self.error(
                    Diagnostic::error(format!(
                        "the field `{}` is declared twice",
                        field.name.as_str()
                    ))
                    .with_label(field.name.span, "duplicate field")
                    .with_secondary(previous, "first declared here"),
                );
                continue;
            }
            let default = match &field.default {
                Some(expr) => match self.eval_const(expr) {
                    Some(value) if !self.assignable(ty, value.ty()) => {
                        self.mismatch(expr.span, ty, value.ty());
                        None
                    }
                    other => other,
                },
                None => None,
            };
            fields.push(FieldInfo {
                name: field.name.name.clone(),
                ty,
            });
            defaults.push(FieldDefault::new(field.default.is_some(), default));
        }
        (fields, defaults)
    }

    // -- type resolution ------------------------------------------------------

    /// What the type parameter `name` currently stands for, if one is in scope.
    pub(crate) fn type_param(&self, name: &str) -> Option<TypeId> {
        self.generics
            .env
            .iter()
            .rev()
            .find(|(n, _)| n == name)
            .map(|(_, ty)| *ty)
    }

    /// Resolves a use of a type parameter.
    pub(crate) fn resolve_type_param(
        &mut self,
        name: &ast::Ident,
        args: &[TypeId],
        span: Span,
    ) -> TypeId {
        let ty = self.type_param(name.as_str()).unwrap_or(TypeId::ERROR);
        if !args.is_empty() {
            self.error(
                Diagnostic::error(format!(
                    "the type parameter `{}` takes no type arguments",
                    name.as_str()
                ))
                .with_label(span, "unexpected type arguments"),
            );
            return TypeId::ERROR;
        }
        ty
    }
}
