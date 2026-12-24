//! Calls to generic functions, generic struct constructors, and generic methods.

use std::collections::HashMap;
use std::rc::Rc;

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use super::{CheckedArg, FnTemplate, Site, Slot, bind, count};
use crate::check::{Checker, ConstValue};
use crate::hir;
use crate::types::{Nominal, Type, TypeId};

impl Checker<'_> {
    // -- calls ------------------------------------------------------------------

    /// Whether a call has to go through [`Checker::check_generic_call`]: it
    /// has explicit type arguments, or it names a generic function, class or enum.
    pub(crate) fn is_generic_call(&self, callee: &ast::Expr, explicit: bool) -> bool {
        if explicit {
            return true;
        }
        match &callee.kind {
            ast::ExprKind::Name(name) => {
                !self.fn_state.scope.contains(name.as_str())
                    && (self.generics.has_fn(&self.key_of(name))
                        || self.has_template(name)
                        || self.has_enum_template(name))
            }
            _ => false,
        }
    }

    /// A call of a generic function or constructor, or any call with explicit
    /// type arguments (DESIGN §3.9). `expected` is the type the context wants,
    /// which takes part in inference (DESIGN §4.4).
    pub(crate) fn check_generic_call(
        &mut self,
        callee: &ast::Expr,
        type_args: Option<&[ast::TypeExpr]>,
        args: &[ast::Arg],
        expected: Option<TypeId>,
        span: Span,
    ) -> hir::Expr {
        if let Some(ta) = type_args
            && let Some(err) = self.try_reject_extern_type_args(callee, ta, args, span)
        {
            return err;
        }
        let name = match &callee.kind {
            ast::ExprKind::Name(name) => name,
            ast::ExprKind::Attribute { base, attr } => {
                self.check_expr(base);
                self.check_args_plain(args);
                self.error(
                    Diagnostic::error(format!(
                        "the method `{}` takes no type arguments",
                        attr.as_str()
                    ))
                    .with_label(callee.span, "unexpected type arguments")
                    .with_help(
                        "a method uses the type parameters of its struct; remove the `<...>`",
                    )
                    .with_note("see DESIGN.md section 3.9"),
                );
                return self.error_expr(span);
            }
            _ => {
                self.check_args_plain(args);
                return self.error_expr(span);
            }
        };
        let (text, key) = (name.as_str(), self.key_of(name));
        if !self.fn_state.scope.contains(text) {
            if self.generics.has_class(&key) {
                return self.check_generic_construct(name, type_args, args, expected, span);
            }
            if self.generics.has_enum(&key) {
                self.check_args_plain(args);
                return self.generic_enum_called(&key, name, span);
            }
            if let Some(index) = self.generics.fns.get(&key).copied() {
                return self.check_generic_fn_call(index, name, type_args, args, expected, span);
            }
        }
        // Explicit type arguments on something that is not generic.
        self.check_args_plain(args);
        let known = self.fn_state.scope.contains(text)
            || self.names_item(&key)
            || crate::exprs::is_builtin(text);
        if self.poisoned.contains(&key) {
            return self.error_expr(span);
        }
        if !known {
            self.error(
                Diagnostic::error(format!("cannot find function `{text}` in this scope"))
                    .with_label(name.span, "not found in this scope"),
            );
            return self.error_expr(span);
        }
        self.error(
            Diagnostic::error(format!("`{text}` is not generic"))
                .with_label(callee.span, "unexpected type arguments")
                .with_help("remove the `<...>`"),
        );
        self.error_expr(span)
    }

    /// `f(args)` or `f<T>(args)` for a generic function `f`.
    fn check_generic_fn_call(
        &mut self,
        index: usize,
        name: &ast::Ident,
        type_args: Option<&[ast::TypeExpr]>,
        args: &[ast::Arg],
        expected: Option<TypeId>,
        span: Span,
    ) -> hir::Expr {
        let template = &self.generics.templates[index];
        let decl = Rc::clone(&template.decl);
        if template.poisoned {
            self.check_args_plain(args);
            return self.error_expr(span);
        }
        let site = Site {
            display: name.as_str(),
            callee_span: name.span,
            span,
            ctor: false,
            assoc: None,
        };
        let explicit = match type_args {
            Some(written) => match self.explicit_type_args(&site, &decl.generics, written) {
                Some(resolved) => Some(resolved),
                None => {
                    self.check_args_plain(args);
                    return self.error_expr(span);
                }
            },
            None => None,
        };
        let slots: Vec<Slot<'_>> = decl
            .params
            .iter()
            .map(|p| Slot {
                name: p.name.as_str(),
                ty: p.ty.as_ref(),
            })
            .collect();
        let Some((bindings, checked)) = self.infer_call(
            &site,
            &decl.generics,
            &slots,
            decl.ret.as_ref(),
            explicit,
            args,
            expected,
        ) else {
            return self.error_expr(span);
        };
        let Some(func) = self.instantiate_fn(index, bindings, span) else {
            return self.error_expr(span);
        };
        self.call_instance(&site, func, checked)
    }

    /// The call `site` of the function `func`, an instance, with the arguments
    /// that inference checked.
    pub(crate) fn call_instance(
        &mut self,
        site: &Site<'_>,
        func: hir::FuncId,
        checked: Vec<CheckedArg>,
    ) -> hir::Expr {
        let sig = &self.sigs[func.index()];
        let ret = sig.ret;
        let params: Vec<(String, TypeId, Span, Option<ConstValue>)> = sig
            .params
            .iter()
            .map(|p| (p.name.clone(), p.ty, p.span, p.default.clone()))
            .collect();
        let Some((args, eval_order)) = self.finish_args(site, &params, checked) else {
            return self.error_expr(site.span);
        };
        hir::Expr {
            kind: hir::ExprKind::Call {
                func,
                args,
                eval_order,
            },
            ty: ret,
            span: site.span,
        }
    }

    /// `C(field=…)` or `C<T>(field=…)` for a generic class `C`.
    fn check_generic_construct(
        &mut self,
        name: &ast::Ident,
        type_args: Option<&[ast::TypeExpr]>,
        args: &[ast::Arg],
        expected: Option<TypeId>,
        span: Span,
    ) -> hir::Expr {
        let key = self.key_of(name);
        let template = &self.generics.classes[&key];
        let decl = Rc::clone(&template.decl);
        if template.poisoned {
            self.check_args_plain(args);
            return self.error_expr(span);
        }
        let site = Site {
            display: name.as_str(),
            callee_span: name.span,
            span,
            ctor: true,
            assoc: None,
        };
        // Explicit type arguments, or an expected type that is an instance of
        // this class, pick the instance up front; the generated constructor
        // then checks the arguments against its fields as usual.
        let direct = match type_args {
            Some(written) => match self.explicit_type_args(&site, &decl.generics, written) {
                Some(resolved) => Some(resolved),
                None => {
                    self.check_args_plain(args);
                    return self.error_expr(span);
                }
            },
            None => expected.and_then(|ty| self.instance_args_of(&key, ty)),
        };
        if let Some(targs) = direct {
            let ty = self.instantiate_class(&key, targs, span);
            return match self.types.get(ty) {
                Type::Struct(class) => self.check_construct(class, name.span, args, span),
                _ => {
                    self.check_args_plain(args);
                    self.error_expr(span)
                }
            };
        }

        let slots: Vec<Slot<'_>> = decl
            .fields
            .iter()
            .map(|f| Slot {
                name: f.name.as_str(),
                ty: Some(&f.ty),
            })
            .collect();
        let Some((bindings, checked)) = self.infer_call(
            &site,
            &decl.generics,
            &slots,
            // An expected instance of this class was already used above.
            None,
            None,
            args,
            expected,
        ) else {
            return self.error_expr(span);
        };
        let ty = self.instantiate_class(&key, bindings, span);
        let Type::Struct(class) = self.types.get(ty) else {
            return self.error_expr(span);
        };
        self.complete_instance(Nominal::Struct(class));
        let instance = self.types.struct_name(class);
        let defaults = self
            .defaults_by_struct
            .get(&class)
            .cloned()
            .unwrap_or_default();
        let info = self.types.class(class);
        let params: Vec<(String, TypeId, Span, Option<ConstValue>)> = info
            .fields
            .iter()
            .enumerate()
            .map(|(i, f)| {
                let span = decl.fields.get(i).map_or(name.span, |d| d.name.span);
                let default = defaults.get(i).cloned().flatten();
                (f.name.clone(), f.ty, span, default)
            })
            .collect();
        let site = Site {
            display: &instance,
            ..site
        };
        let Some((fields, eval_order)) = self.finish_args(&site, &params, checked) else {
            return self.error_expr(span);
        };
        hir::Expr {
            kind: hir::ExprKind::New {
                class,
                fields,
                eval_order,
            },
            ty,
            span,
        }
    }

    /// The method `name` of an instance of a generic struct or enum,
    /// instantiated on its first call. `None` when the type has no such method.
    pub(crate) fn instantiate_method(
        &mut self,
        class: Nominal,
        name: &ast::Ident,
    ) -> Option<hir::FuncId> {
        let key = (class, name.name.clone());
        let index = match self.generics.methods.get(&key) {
            Some(index) => *index,
            None => {
                let (template, args) = self.generics.origins.get(&class)?.clone();
                let Some(method) = self.template_method(&template, name.as_str()) else {
                    // `@derive(Eq)` derives `__eq__` per instance (DESIGN §3.11).
                    return self.derive_for_instance(class, &template, name);
                };
                // The type parameters as the method's `impl` block names them.
                let outer = bind(&method.params, &args);
                let method = Rc::clone(&method.decl);
                let class_name = self.types.qualified_nominal_name(class);
                let index = self.generics.templates.len();
                self.generics.templates.push(FnTemplate {
                    decl: method,
                    class: Some(class),
                    outer,
                    name: format!("{class_name}.{}", name.as_str()),
                    symbol: crate::method_symbol(&self.types.nominal_symbol(class), name.as_str()),
                    poisoned: false,
                    instances: HashMap::new(),
                });
                self.generics.methods.insert(key.clone(), index);
                index
            }
        };
        let id = self.instantiate_fn(index, Vec::new(), name.span)?;
        self.methods.insert((class, key.1), id);
        Some(id)
    }

    /// Whether `name` is a method of the generic struct or enum `class` is an
    /// instance of, whether or not it has been instantiated yet.
    pub(crate) fn is_generic_method(&self, class: Nominal, name: &str) -> bool {
        let Some((template, _)) = self.generics.origins.get(&class) else {
            return false;
        };
        self.template_has_method(template, name) || self.template_derives(template, name)
    }

    /// Resolves explicitly written type arguments, checking their number.
    fn explicit_type_args(
        &mut self,
        site: &Site<'_>,
        params: &[ast::GenericParam],
        written: &[ast::TypeExpr],
    ) -> Option<Vec<TypeId>> {
        if written.len() != params.len() {
            let span = written
                .first()
                .zip(written.last())
                .map_or(site.callee_span, |(a, b)| a.span.merge(b.span));
            let names: Vec<&str> = params.iter().map(|p| p.name.as_str()).collect();
            self.error(
                Diagnostic::error(format!(
                    "`{}` takes {} but {} {} supplied",
                    site.display,
                    count(params.len(), "type argument"),
                    written.len(),
                    if written.len() == 1 { "was" } else { "were" }
                ))
                .with_label(span, "wrong number of type arguments")
                .with_help(format!(
                    "write `{}<{}>(...)`",
                    site.display,
                    names.join(", ")
                )),
            );
            return None;
        }
        let resolved: Vec<TypeId> = written.iter().map(|t| self.resolve_type(t)).collect();
        if resolved.contains(&TypeId::ERROR) {
            return None;
        }
        Some(resolved)
    }

    /// The type arguments of `ty` when it is (possibly `| None` of) an
    /// instance of the generic class `template`.
    fn instance_args_of(&self, template: &str, ty: TypeId) -> Option<Vec<TypeId>> {
        let class = self.types.class_of(ty)?;
        let (origin, args) = self.generics.origins.get(&Nominal::Struct(class))?;
        (origin == template).then(|| args.clone())
    }
}
