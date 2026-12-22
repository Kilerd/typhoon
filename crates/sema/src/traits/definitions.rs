//! Definition-time checking (DESIGN §3.11): every trait default and every
//! generic item with a bound is checked once with its type parameters
//! opaque, then everything the check created is rolled back.

use std::rc::Rc;

use typhoon_ast as ast;

use super::{Builtin, Mark, TraitId};
use crate::check::{Checker, FnSig, ParamSig};
use crate::generics::bind;
use crate::hir;
use crate::types::{Nominal, Type, TypeId};

impl Checker<'_> {
    /// Checks every trait default, every generic item with a bound, and every
    /// generic item declared in a source `std` module once, at its definition,
    /// with its type parameters opaque (DESIGN §3.11, RFC-0012 §4.5 #3).
    /// A failed item is poisoned, so that its uses add nothing.
    pub(crate) fn check_definitions(&mut self) {
        self.check_trait_default_definitions();
        self.check_generic_fn_definitions();
        self.check_generic_class_definitions();
        self.check_generic_enum_definitions();
    }

    fn check_trait_default_definitions(&mut self) {
        for index in Builtin::ALL.len()..self.traits.list.len() {
            if self.traits.list[index].poisoned {
                continue;
            }
            let defaults: Vec<(usize, Rc<ast::FnDecl>)> = self.traits.list[index]
                .methods
                .iter()
                .enumerate()
                .filter(|(_, m)| m.has_body)
                .map(|(i, m)| (i, Rc::clone(&m.decl)))
                .collect();
            if defaults.is_empty() {
                continue;
            }
            let trait_name = self.traits.list[index].name.clone();
            let mark = self.mark();
            let self_ty = self.opaque_param("Self", &[TraitId(index)]);
            let class = self.types.class_of(self_ty).map(Nominal::Struct);
            let mut failed = Vec::new();
            for (method, decl) in defaults {
                let before = self.generics.errors;
                let name = format!("{trait_name}.{}", decl.name.as_str());
                let saved_flag = std::mem::replace(&mut self.generics.validating, true);
                self.check_at_definition(&decl, class, vec![("Self".to_string(), self_ty)], name);
                let _ = self.drain_queues();
                self.generics.validating = saved_flag;
                if self.generics.errors != before {
                    failed.push(method);
                }
            }
            self.rollback(mark);
            for method in failed {
                self.traits.list[index].methods[method].poisoned = true;
            }
        }
    }

    fn check_generic_fn_definitions(&mut self) {
        for index in 0..self.generics.templates.len() {
            let template = &self.generics.templates[index];
            let in_std = self
                .modules
                .get(self.module_of(template.decl.name.span))
                .is_std;
            if template.class.is_some()
                || template.poisoned
                || (!in_std && template.decl.generics.iter().all(|g| g.bounds.is_empty()))
            {
                continue;
            }
            let decl = Rc::clone(&template.decl);
            let mark = self.mark();
            let before = self.generics.errors;
            let saved_flag = std::mem::replace(&mut self.generics.validating, true);
            let args = self.opaque_params(&decl.generics);
            let env = bind(&decl.generics, &args);
            self.check_at_definition(&decl, None, env, decl.name.name.clone());
            let _ = self.drain_queues();
            self.generics.validating = saved_flag;
            self.rollback(mark);
            if self.generics.errors != before {
                self.generics.templates[index].poisoned = true;
            }
        }
    }

    fn check_generic_class_definitions(&mut self) {
        for name in self.generics.class_order.clone() {
            let Some(template) = self.generics.classes.get(&name) else {
                continue;
            };
            let in_std = self
                .modules
                .get(self.module_of(template.decl.name.span))
                .is_std;
            if template.poisoned
                || (!in_std && template.decl.generics.iter().all(|g| g.bounds.is_empty()))
            {
                continue;
            }
            let decl = Rc::clone(&template.decl);
            let methods: Vec<ast::Ident> = template
                .methods
                .iter()
                .map(|m| m.decl.name.clone())
                .collect();
            let mark = self.mark();
            let before = self.generics.errors;
            let saved_flag = std::mem::replace(&mut self.generics.validating, true);
            let args = self.opaque_params(&decl.generics);
            let ty = self.instantiate_class(&name, args, decl.name.span);
            let saved_def_check = std::mem::replace(
                &mut self.generics.aug.def_check_class,
                self.types.nominal_of(ty),
            );
            if let Type::Struct(class) = self.types.get(ty) {
                for method in &methods {
                    self.instantiate_method(Nominal::Struct(class), method);
                }
            }
            let _ = self.drain_queues();
            self.generics.aug.def_check_class = saved_def_check;
            self.generics.validating = saved_flag;
            self.rollback(mark);
            if self.generics.errors != before
                && let Some(template) = self.generics.classes.get_mut(&name)
            {
                template.poisoned = true;
            }
        }
    }

    fn check_generic_enum_definitions(&mut self) {
        for name in self.generics.enum_order.clone() {
            let Some(template) = self.generics.enums.get(&name) else {
                continue;
            };
            let in_std = self
                .modules
                .get(self.module_of(template.decl.name.span))
                .is_std;
            if template.poisoned
                || (!in_std && template.decl.generics.iter().all(|g| g.bounds.is_empty()))
            {
                continue;
            }
            let decl = Rc::clone(&template.decl);
            let methods: Vec<ast::Ident> = template
                .methods
                .iter()
                .map(|m| m.decl.name.clone())
                .collect();
            let mark = self.mark();
            let before = self.generics.errors;
            let saved_flag = std::mem::replace(&mut self.generics.validating, true);
            let args = self.opaque_params(&decl.generics);
            let ty = self.instantiate_enum(&name, args, decl.name.span);
            let saved_def_check = std::mem::replace(
                &mut self.generics.aug.def_check_class,
                self.types.nominal_of(ty),
            );
            if let Type::Enum(id) = self.types.get(ty) {
                for method in &methods {
                    self.instantiate_method(Nominal::Enum(id), method);
                }
            }
            let _ = self.drain_queues();
            self.generics.aug.def_check_class = saved_def_check;
            self.generics.validating = saved_flag;
            self.rollback(mark);
            if self.generics.errors != before
                && let Some(template) = self.generics.enums.get_mut(&name)
            {
                template.poisoned = true;
            }
        }
    }

    /// Checks the body of `decl` once under `env`, as a throwaway function.
    pub(crate) fn check_at_definition(
        &mut self,
        decl: &ast::FnDecl,
        class: Option<Nominal>,
        env: Vec<(String, TypeId)>,
        name: String,
    ) {
        let saved_env = std::mem::replace(&mut self.generics.env, env);
        let saved_stack = std::mem::take(&mut self.generics.stack);
        let saved_flag = std::mem::replace(&mut self.generics.validating, true);
        let saved_checked = std::mem::replace(&mut self.generics.aug.in_checked_instance, false);
        let sig = self.instance_sig(decl, class, name, "ty_definition_check".to_string());
        let id = hir::FuncId(self.sigs.len() as u32);
        self.sigs.push(sig);
        let _ = self.check_function(decl, id);
        self.generics.aug.in_checked_instance = saved_checked;
        self.generics.validating = saved_flag;
        self.generics.stack = saved_stack;
        self.generics.env = saved_env;
    }

    /// One opaque type per type parameter.
    pub(crate) fn opaque_params(&mut self, params: &[ast::GenericParam]) -> Vec<TypeId> {
        params
            .iter()
            .map(|param| {
                let bounds = self.param_bounds(param);
                self.opaque_param(param.name.as_str(), &bounds)
            })
            .collect()
    }

    /// A pseudo-class standing for a type parameter bounded by `bounds`: no
    /// fields, and exactly the methods of its bounds (`Ord` and `Hash` bring
    /// `Eq` along, since every implementor declares it too).
    fn opaque_param(&mut self, name: &str, bounds: &[TraitId]) -> TypeId {
        let mut all = bounds.to_vec();
        let eq = Builtin::Eq.id();
        if all
            .iter()
            .any(|t| Builtin::of_id(*t).is_some_and(Builtin::requires_eq))
            && !all.contains(&eq)
        {
            all.push(eq);
        }
        let (class, ty) = self.types.declare_class(name);
        self.types.set_fields(class, Vec::new());
        self.traits.opaque.insert(class, all.clone());
        for id in all {
            if self.traits.list[id.0].poisoned {
                continue;
            }
            let decls: Vec<Rc<ast::FnDecl>> = self.traits.list[id.0]
                .methods
                .iter()
                .map(|m| Rc::clone(&m.decl))
                .collect();
            for decl in decls {
                let method = decl.name.name.clone();
                if self
                    .methods
                    .contains_key(&(Nominal::Struct(class), method.clone()))
                {
                    continue;
                }
                let (params, ret) = self.trait_method_sig(&decl, ty);
                let mut sig_params = vec![ParamSig {
                    name: "self".to_string(),
                    ty,
                    span: decl.name.span,
                    default: None,
                }];
                for (param, ty) in decl.params.iter().skip(1).zip(params) {
                    sig_params.push(ParamSig {
                        name: param.name.name.clone(),
                        ty,
                        span: param.name.span,
                        default: None,
                    });
                }
                let id = hir::FuncId(self.sigs.len() as u32);
                self.sigs.push(FnSig {
                    name: format!("{name}.{method}"),
                    symbol: "ty_definition_check".to_string(),
                    params: sig_params,
                    ret,
                    name_span: decl.name.span,
                    self_ty: Some(ty),
                    has_receiver: true,
                });
                self.methods.insert((Nominal::Struct(class), method), id);
            }
        }
        ty
    }

    /// Records the state a definition-time check rolls back to.
    pub(crate) fn mark(&mut self) -> Mark {
        Mark {
            types: self.types.clone(),
            sigs: self.sigs.len(),
            classes: self.types.classes().len(),
            enums: self.types.enums().len(),
            generics: self.generics.snapshot(),
            synth_pending: std::mem::take(&mut self.traits.pending),
            conformance: std::mem::take(&mut self.traits.conformance),
        }
    }

    /// Forgets every type, signature, instance and synthesized function
    /// created since `mark`; only the diagnostics remain.
    pub(crate) fn rollback(&mut self, mark: Mark) {
        let (sigs, classes, enums) = (mark.sigs, mark.classes, mark.enums);
        self.types = mark.types;
        self.sigs.truncate(sigs);
        self.methods
            .retain(|(class, _), func| kept(*class, classes, enums) && func.index() < sigs);
        self.classes.retain(|_, entry| entry.id.index() < classes);
        self.defaults_by_struct.retain(|id, _| id.index() < classes);
        self.generics.restore(mark.generics, sigs, classes, enums);
        let traits = &mut self.traits;
        traits
            .eq_fns
            .retain(|class, func| kept(*class, classes, enums) && func.index() < sigs);
        traits
            .repr_fns
            .retain(|class, func| kept(*class, classes, enums) && func.index() < sigs);
        traits
            .hash_fns
            .retain(|class, func| kept(*class, classes, enums) && func.index() < sigs);
        traits
            .key_probes
            .retain(|class, func| kept(*class, classes, enums) && func.index() < sigs);
        traits.synth.retain(|_, func| func.index() < sigs);
        traits.pending = mark.synth_pending;
        traits
            .derive_failed
            .retain(|(class, _)| kept(*class, classes, enums));
        traits.opaque.retain(|class, _| class.index() < classes);
        traits.conformance = mark.conformance;
    }
}

/// Whether `class` existed when a mark recorded `classes` structs and
/// `enums` enums.
fn kept(class: Nominal, classes: usize, enums: usize) -> bool {
    match class {
        Nominal::Struct(id) => id.index() < classes,
        Nominal::Enum(id) => id.index() < enums,
    }
}
