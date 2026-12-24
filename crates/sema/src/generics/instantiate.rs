//! Monomorphization, instance queues, limits, and instantiation-stack diagnostics.

use std::rc::Rc;

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use super::{Frame, Pending, bind, count, shorten, symbol_safe};
use crate::check::{Checker, FnSig, ParamSig};
use crate::hir;
use crate::types::{Nominal, Type, TypeId};

/// How deep a chain of instantiations may get before it is treated as
/// polymorphic recursion.
const MAX_DEPTH: usize = 64;

/// How many instances one program may create in total; a guard against a
/// recursion that branches instead of growing one chain.
const MAX_INSTANCES: usize = 10_000;

/// How many of them each type has left at least that a definition asks for in
/// the definition-time must-use pass.
const SPARE_INSTANCES: usize = 10;

/// How many frames of the instantiation stack a diagnostic lists.
const MAX_NOTES: usize = 8;

/// How many frames of the instantiation stack get a secondary label.
const MAX_LABELS: usize = 3;

impl Checker<'_> {
    /// Resolves `Name<args>` for a generic class, instantiating it.
    pub(crate) fn resolve_generic_class(
        &mut self,
        name: &ast::Ident,
        args: &[TypeId],
        span: Span,
    ) -> TypeId {
        let key = self.key_of(name);
        let Some(template) = self.generics.classes.get(&key) else {
            return TypeId::ERROR;
        };
        if template.poisoned {
            return TypeId::ERROR;
        }
        let wanted: Vec<String> = template
            .decl
            .generics
            .iter()
            .map(|g| g.name.name.clone())
            .collect();
        if args.len() != wanted.len() {
            self.error(
                Diagnostic::error(format!(
                    "`{}` takes {} but {} {} supplied",
                    name.as_str(),
                    count(wanted.len(), "type argument"),
                    args.len(),
                    if args.len() == 1 { "was" } else { "were" }
                ))
                .with_label(span, "wrong number of type arguments")
                .with_help(format!(
                    "write `{}<{}>`",
                    name.as_str(),
                    wanted.join(", ")
                )),
            );
            return TypeId::ERROR;
        }
        self.instantiate_class(&key, args.to_vec(), span)
    }

    // -- instantiation ----------------------------------------------------------

    /// The instance of the generic class `template` for `args`, created on
    /// first use (DESIGN §4.5).
    pub(crate) fn instantiate_class(
        &mut self,
        template: &str,
        args: Vec<TypeId>,
        at: Span,
    ) -> TypeId {
        if args.contains(&TypeId::ERROR) {
            return TypeId::ERROR;
        }
        let Some(entry) = self.generics.classes.get(template) else {
            return TypeId::ERROR;
        };
        if entry.poisoned {
            return TypeId::ERROR;
        }
        if let Some(id) = entry.instances.get(&args).copied() {
            return self.types.class_ty(id);
        }
        let decl = Rc::clone(&entry.decl);
        let what = self.instance_name(template, &args);
        if !self.check_type_args(&what, &args, at) {
            return TypeId::ERROR;
        }
        // DESIGN §3.11: every type argument declares the bounds of its
        // parameter.
        if !self.check_type_bounds(&what, &decl.generics, &args, at) {
            return TypeId::ERROR;
        }
        if !self.within_limits(&what, at) {
            if let Some(entry) = self.generics.classes.get_mut(template) {
                entry.poisoned = !self.generics.must_use.in_pass;
            }
            return TypeId::ERROR;
        }

        // Register the instance before resolving its fields, so that a
        // self-referential field (`next: Node<T> | None`) finds it.
        self.types.begin_instantiation();
        let (id, ty) = self
            .types
            .declare_struct(self.instance_path(template, &args));
        self.generics.count += 1;
        if let Some(entry) = self.generics.classes.get_mut(template) {
            entry.instances.insert(args.clone(), id);
        }
        self.generics
            .origins
            .insert(Nominal::Struct(id), (template.to_string(), args.clone()));

        let env = bind(&decl.generics, &args);
        let saved_env = std::mem::replace(&mut self.generics.env, env);
        self.generics.stack.push(Frame { what, at });
        let (fields, defaults) = self.resolve_fields(&decl);
        // The instance's trait conformance is checked once checking bodies
        // is safe, since it may instantiate methods (DESIGN §3.11).
        self.queue_conformance(Nominal::Struct(id), template);
        self.generics.stack.pop();
        self.generics.env = saved_env;

        self.note_cut(Nominal::Struct(id), fields.iter().map(|f| f.ty));
        self.types.set_fields(id, fields);
        self.types.end_instantiation();
        self.defaults_by_struct.insert(id, defaults);
        ty
    }

    /// The instance of a function template for `args`, created on first use:
    /// its signature is resolved now, its body is queued (DESIGN §4.5).
    pub(super) fn instantiate_fn(
        &mut self,
        index: usize,
        args: Vec<TypeId>,
        at: Span,
    ) -> Option<hir::FuncId> {
        if args.contains(&TypeId::ERROR) {
            return None;
        }
        let template = &self.generics.templates[index];
        if template.poisoned {
            return None;
        }
        if let Some(id) = template.instances.get(&args) {
            return Some(*id);
        }
        let decl = Rc::clone(&template.decl);
        let class = template.class;
        let mut env = template.outer.clone();
        let (name, symbol) = (template.name.clone(), template.symbol.clone());
        let (what, symbol) = if decl.generics.is_empty() {
            (name, symbol)
        } else {
            let (list, symbols) = (self.type_list(&args), self.symbol_list(&args));
            (format!("{name}<{list}>"), format!("{symbol}<{symbols}>"))
        };
        if !self.check_type_args(&what, &args, at) {
            return None;
        }
        if !self.check_type_bounds(&what, &decl.generics, &args, at) {
            return None;
        }
        if !self.within_limits(&what, at) {
            self.generics.templates[index].poisoned = !self.generics.must_use.in_pass;
            return None;
        }
        // Counted before its signature is resolved, which may instantiate
        // types in turn (`fn make<T>(x: T) -> Wrap<T>`). The must-use pass
        // only makes the types: it checks no body of an instance.
        if !self.generics.must_use.in_pass {
            self.generics.count += 1;
        }

        env.extend(bind(&decl.generics, &args));
        // Inside a method, `Self` is the struct or enum instance (DESIGN §3.11).
        if let Some(class) = class {
            env.push(("Self".to_string(), self.types.nominal_ty(class)));
        }
        let saved_env = std::mem::replace(&mut self.generics.env, env.clone());
        self.generics.stack.push(Frame {
            what: what.clone(),
            at,
        });
        let sig = self.instance_sig(&decl, class, what, symbol_safe(&symbol));
        let frame = self.generics.stack.pop().expect("pushed above");
        self.generics.env = saved_env;

        let id = hir::FuncId(self.sigs.len() as u32);
        self.sigs.push(sig);
        self.generics.templates[index].instances.insert(args, id);
        let mut stack = self.generics.stack.clone();
        stack.push(frame);
        self.generics.pending.push_back(Pending {
            checked: self.is_checked_generic_instance(class, &decl),
            id,
            decl,
            env,
            stack,
        });
        Some(id)
    }

    /// The signature of one instance, under the current bindings.
    pub(crate) fn instance_sig(
        &mut self,
        decl: &ast::FnDecl,
        class: Option<Nominal>,
        name: String,
        symbol: String,
    ) -> FnSig {
        let mut params = Vec::with_capacity(decl.params.len());
        for param in &decl.params {
            let ty = match (&param.ty, param.is_self, class) {
                (None, true, Some(class)) => self.types.nominal_ty(class),
                (Some(ty), _, _) => self.resolve_type(ty),
                _ => TypeId::ERROR,
            };
            let default = match &param.default {
                Some(expr) => match self.eval_const(expr) {
                    Some(value) if !self.assignable(ty, value.ty()) => {
                        self.mismatch(expr.span, ty, value.ty());
                        None
                    }
                    other => other,
                },
                None => None,
            };
            params.push(ParamSig {
                name: param.name.name.clone(),
                ty,
                span: param.name.span,
                default,
            });
        }
        let ret = match &decl.ret {
            Some(ty) => self.resolve_type(ty),
            None => TypeId::UNIT,
        };
        FnSig {
            name,
            symbol,
            params,
            ret,
            name_span: decl.name.span,
            self_ty: class.map(|class| self.types.nominal_ty(class)),
            has_receiver: decl.is_method(),
        }
    }

    /// Rejects `None` as a type argument: it has no values to store.
    pub(super) fn check_type_args(&mut self, what: &str, args: &[TypeId], at: Span) -> bool {
        if !args.contains(&TypeId::UNIT) {
            return true;
        }
        self.error(
            Diagnostic::error(format!("`None` cannot be a type argument, in `{what}`"))
                .with_label(at, "`None` is not a value type")
                .with_note("a type argument must be a type that has values"),
        );
        false
    }

    /// Enforces [`MAX_DEPTH`] and [`MAX_INSTANCES`].
    ///
    /// The must-use pass has to tell of every value that a definition drops
    /// whether it is a `Result`. So it never refuses a type that the
    /// definition or a signature it uses names, only one that a field of such
    /// a type has: there are [`SPARE_INSTANCES`] left for each, no matter what
    /// came before it, and a template stays in use after a refusal.
    pub(super) fn within_limits(&mut self, what: &str, at: Span) -> bool {
        if self.generics.must_use.in_pass && !self.types.is_instantiating() {
            let most = MAX_INSTANCES - SPARE_INSTANCES;
            self.generics.count = self.generics.count.min(most);
        }
        if self.generics.stack.len() < MAX_DEPTH && self.generics.count < MAX_INSTANCES {
            return true;
        }
        let limit = if self.generics.stack.len() >= MAX_DEPTH {
            format!("the depth limit of {MAX_DEPTH} nested instantiations")
        } else {
            format!("the limit of {MAX_INSTANCES} instantiations")
        };
        self.error(
            Diagnostic::error(format!("instantiating `{}` exceeds {limit}", shorten(what)))
                .with_label(at, "instantiated here")
                .with_help(
                    "a generic function that calls itself with ever larger type arguments \
                 (polymorphic recursion) cannot be monomorphized; make the recursive call \
                 use the same type arguments",
                )
                .with_note("generics are compiled by monomorphization, see DESIGN.md section 4.5"),
        );
        false
    }

    /// Notes in the must-use pass that `instance`, with fields of the types
    /// `fields`, lacks some of them.
    pub(super) fn note_cut(&mut self, instance: Nominal, fields: impl IntoIterator<Item = TypeId>) {
        if self.generics.must_use.in_pass && fields.into_iter().any(|ty| ty == TypeId::ERROR) {
            self.generics.must_use.cut.insert(instance);
        }
    }

    /// Resolves in the must-use pass the fields that an instance lacks because
    /// others were made before them ([`Checker::within_limits`]), now that an
    /// expression of the definition has the type `ty`, which is or holds it.
    /// Only the types of its own fields are made, so what this adds is bounded
    /// by the expressions of the definition.
    pub(crate) fn complete_type(&mut self, ty: TypeId) {
        if self.generics.must_use.cut.is_empty() {
            return;
        }
        let instance = match self.types.get(ty) {
            Type::Struct(id) => Nominal::Struct(id),
            Type::Enum(id) => Nominal::Enum(id),
            Type::Optional(inner) => return self.complete_type(inner),
            Type::Result(ok, err) => {
                self.complete_type(ok);
                return self.complete_type(err);
            }
            Type::Tuple(id) => {
                for member in self.types.tuple_members(id).to_vec() {
                    self.complete_type(member);
                }
                return;
            }
            _ => return,
        };
        if !self.generics.must_use.cut.remove(&instance) {
            return;
        }
        let Some((template, args)) = self.generics.origins.get(&instance).cloned() else {
            return;
        };
        match instance {
            Nominal::Struct(id) => {
                let decl = Rc::clone(&self.generics.classes[&template].decl);
                let env = bind(&decl.generics, &args);
                let saved_env = std::mem::replace(&mut self.generics.env, env);
                let (fields, _) = self.resolve_fields(&decl);
                self.generics.env = saved_env;
                self.types.set_fields(id, fields);
            }
            Nominal::Enum(id) => {
                let decl = Rc::clone(&self.generics.enums[&template].decl);
                let env = bind(&decl.generics, &args);
                let saved_env = std::mem::replace(&mut self.generics.env, env);
                let variants = self.resolve_enum_variants(&decl);
                self.generics.env = saved_env;
                self.types.set_variants(id, variants);
            }
        }
    }

    /// Checks the bodies of every queued instance and builds every queued
    /// synthesized function, including the ones those request in turn, and
    /// appends them to `functions`. Every signature registered after the
    /// collection pass has exactly one queued body, so after sorting by id
    /// `functions[id]` is the function `id`.
    pub(crate) fn check_instances(&mut self, functions: &mut Vec<hir::Function>) {
        let mut done = self.drain_queues();
        // Instance bodies and synthesized functions are numbered when they
        // are requested, so putting them in id order makes `functions[id]`
        // the function `id` again.
        done.sort_by_key(|(id, _)| *id);
        for (id, function) in done {
            debug_assert_eq!(functions.len(), id.index());
            functions.push(function);
        }
    }

    /// Checks every queued instance body and builds every queued synthesized
    /// function (DESIGN §3.11), including the ones those request in turn, and
    /// runs the pending conformance checks of class instances.
    pub(crate) fn drain_queues(&mut self) -> Vec<(hir::FuncId, hir::Function)> {
        let mut done = Vec::new();
        loop {
            self.run_conformance_queue();
            if let Some(pending) = self.generics.pending.pop_front() {
                let saved_env = std::mem::replace(&mut self.generics.env, pending.env);
                let saved_stack = std::mem::replace(&mut self.generics.stack, pending.stack);
                let saved_checked = self.generics.aug.swap_checked(pending.checked);
                done.push((pending.id, self.check_function(&pending.decl, pending.id)));
                self.generics.aug.swap_checked(saved_checked);
                (self.generics.stack, self.generics.env) = (saved_stack, saved_env);
                continue;
            }
            if let Some(job) = self.traits.pending.pop_front() {
                done.push((job.id, self.build_synth(job)));
                continue;
            }
            if !self.has_queued_conformance() {
                return done;
            }
        }
    }

    /// Adds the instantiation stack to a diagnostic raised inside generic code,
    /// or drops it when the same diagnostic was already reported from another
    /// instance of the same template.
    pub(crate) fn in_instantiation(&mut self, diag: Diagnostic) -> Option<Diagnostic> {
        if diag.is_error() {
            self.generics.errors += 1;
        }
        if !self.generics.validating && self.generics.stack.is_empty() {
            if self.fn_state.reflect.depth > 0
                && !self
                    .fn_state
                    .reflect
                    .seen_diags
                    .insert((diag.message.clone(), diag.span()))
            {
                return None;
            }
            return Some(diag);
        }
        if !self
            .generics
            .seen
            .insert((diag.message.clone(), diag.span()))
        {
            return None;
        }
        // Innermost first, like a backtrace. A deep stack keeps its innermost
        // frames and the outermost ones, where the user's code started it.
        let mut diag = diag;
        let depth = self.generics.stack.len();
        let (inner, outer) = if depth > MAX_NOTES {
            (MAX_NOTES - 2, 2)
        } else {
            (depth, 0)
        };
        for (index, frame) in self.generics.stack.iter().rev().enumerate() {
            if index == inner && outer > 0 {
                let skipped = depth - inner - outer;
                diag = diag.with_note(format!(
                    "... {skipped} more instantiation{} ...",
                    if skipped == 1 { "" } else { "s" }
                ));
            }
            if index >= inner && index < depth - outer {
                continue;
            }
            let what = shorten(&frame.what);
            let labelled = index < MAX_LABELS || index + 1 == depth;
            if labelled && !diag.labels.iter().any(|l| l.span == frame.at) {
                diag = diag.with_secondary(frame.at, format!("`{what}` instantiated here"));
            }
            diag = diag.with_note(format!("in instantiation of `{what}`"));
        }
        Some(diag)
    }
}
