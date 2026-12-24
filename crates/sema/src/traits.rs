//! Nominal traits and trait bounds (DESIGN §3.11).
//!
//! A type implements a trait only when it says so (RFC-0001): an
//! `impl Trait for S { ... }` block, whose methods the checker compares with
//! the trait's signatures (`Self` standing for `S`), or `@derive(...)` for
//! the builtin traits `Eq` / `Ord` / `Hash` / `Repr`, which are then
//! *derived* field by field (the bodies are synthesized HIR, see
//! `protocols.rs`). Default methods of user traits are copied into the
//! struct unless its `impl` block overrides them (see `structs.rs`).
//!
//! # Checked and template generics
//!
//! A generic item with at least one bounded type parameter is checked **once,
//! at its definition**, with every type parameter opaque: a parameter is a
//! fieldless pseudo-struct whose methods are exactly the methods of its bounds
//! (an unbounded parameter has none), so `x.area()` on a `T: Shape`, `a < b`
//! on a `T: Ord` and `print(x)` on a `T: Repr` resolve exactly like the same
//! code on a struct that implements those traits, and anything else is an error
//! at the definition. Everything that check creates — the pseudo-classes,
//! instances of other generics, signatures — is rolled back afterwards
//! ([`Checker::check_definitions`]), so the definition check never reaches
//! codegen. Call sites then only check that the type arguments implement the
//! bounds ([`Checker::check_type_bounds`]), and the item is monomorphized
//! like any other generic. Items without a single bound keep the template
//! semantics of DESIGN §3.9.

use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use crate::check::Checker;
use crate::generics::{Frame, GenericsMark};
use crate::hir;
use crate::structs::TypeDef;
use crate::types::{Nominal, StructId, Type, TypeId, TypeTable};

mod builtin;
mod definitions;
mod derive;

pub(crate) use builtin::Builtin;
use builtin::builtin_decl;

/// A handle to one trait in [`Traits`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct TraitId(pub(crate) usize);

/// One declared trait.
pub(crate) struct TraitInfo {
    pub(crate) name: String,
    /// Where it is declared; a dummy span for a builtin trait.
    span: Span,
    builtin: Option<Builtin>,
    methods: Vec<TraitMethodInfo>,
    /// A method signature was rejected; the trait checks nothing.
    poisoned: bool,
}

/// One method of a trait.
struct TraitMethodInfo {
    decl: Rc<ast::FnDecl>,
    has_body: bool,
    /// The default body failed its definition-time check, so its copies in
    /// structs are not checked again.
    poisoned: bool,
}

/// A function the checker writes itself (DESIGN §3.11), built once its
/// signature is registered: a derived method or a helper behind an operator.
pub(crate) struct SynthJob {
    pub(crate) id: hir::FuncId,
    pub(crate) kind: SynthKind,
    /// The class for a derived method, the operand type for a helper.
    pub(crate) ty: TypeId,
    pub(crate) span: Span,
}

/// What a [`SynthJob`] builds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum SynthKind {
    /// The field-wise `__eq__` / `__lt__` / `__hash__` / `__repr__` of a class.
    Derive(Builtin),
    /// A lexicographic ordering (`<`, `<=`, `>` or `>=`) of two tuples, as
    /// Python compares them: the first members that differ decide.
    TupleOrder(hir::CmpOp),
    /// The hash of a flat tuple of `int`, `bool` and `str`.
    TupleHash,
    /// `min(a, b)` on an `Ord` type without a native minimum.
    Min,
    /// `max(a, b)` on an `Ord` type without a native maximum.
    Max,
    /// The probe function of a class used as a dict key or a set element
    /// (see [`hir::Protocols::key_probe`]); the operand type is the class.
    KeyProbe,
    /// `sorted(xs)` over an `Ord` element type the runtime cannot order
    /// itself: a stable merge sort calling `__lt__`; the operand type is the
    /// element type.
    Sort,
    /// `e.name` on a pure `enum`: `(self: E) -> str` (RFC-0018 §4.6 #2).
    EnumName,
    /// `e.value` on a backed pure `enum`: `(self: E) -> B` (RFC-0018 §4.6 #2).
    EnumValue,
    /// `E.values()` on a pure `enum`: `() -> list<E>` (RFC-0018 §4.6 #2).
    EnumValues,
    /// `E.from_name(name: str)` on a pure `enum`: `(str) -> E | None` (RFC-0018 §4.6 #2).
    EnumFromName,
    /// `E.from_value(value: B)` on a backed pure `enum`: `(B) -> E | None` (RFC-0018 §4.6 #2).
    EnumFromValue,
}

/// Everything the checker knows about traits.
#[derive(Default)]
pub(crate) struct Traits {
    list: Vec<TraitInfo>,
    by_name: HashMap<String, TraitId>,
    /// The traits each non-generic struct implements, with the span its
    /// conformance is reported at.
    declared: HashMap<Nominal, Vec<(TraitId, Span)>>,
    /// The traits each generic struct template implements, by template name.
    template_declared: HashMap<String, Vec<(TraitId, Span)>>,
    /// The builtin traits each non-generic struct derives (`@derive`).
    derived: HashMap<Nominal, Vec<Builtin>>,
    /// The builtin traits each generic struct template derives.
    template_derived: HashMap<String, Vec<Builtin>>,
    /// The pseudo-classes standing for type parameters during a
    /// definition-time check, with their bounds (closed under `Eq`).
    pub(crate) opaque: HashMap<StructId, Vec<TraitId>>,
    /// The name span of every default method of a user trait, which is also
    /// the name span of its copies in classes.
    defaults_by_span: HashMap<Span, (TraitId, usize)>,
    /// The `__eq__` / `__repr__` codegen calls inside containers.
    pub(crate) eq_fns: HashMap<Nominal, hir::FuncId>,
    pub(crate) repr_fns: HashMap<Nominal, hir::FuncId>,
    /// The `__hash__` and the probe function of every class used as a key,
    /// filled in once checking is done ([`Checker::register_class_keys`]).
    pub(crate) hash_fns: HashMap<Nominal, hir::FuncId>,
    pub(crate) key_probes: HashMap<Nominal, hir::FuncId>,
    /// Synthesized helpers, memoized per kind and operand type.
    pub(crate) synth: HashMap<(SynthKind, TypeId), hir::FuncId>,
    /// Synthesized functions whose bodies are still to be built.
    pub(crate) pending: VecDeque<SynthJob>,
    /// Classes a trait could not be derived for; the error was reported.
    pub(crate) derive_failed: HashSet<(Nominal, Builtin)>,
    /// Generic struct or enum instances whose conformance is still to be
    /// checked, with the instantiation stack that created them.
    conformance: VecDeque<(Nominal, Vec<Frame>)>,
    /// What [`Checker::satisfies`] is deciding.
    satisfying: derive::Satisfying,
}

/// The state [`Checker::check_definitions`] rolls back to. The queues are
/// set aside rather than measured, so that the check drains only its own work.
pub(crate) struct Mark {
    types: TypeTable,
    sigs: usize,
    classes: usize,
    enums: usize,
    generics: GenericsMark,
    synth_pending: VecDeque<SynthJob>,
    conformance: VecDeque<(Nominal, Vec<Frame>)>,
}

/// Help text when a nominal type fails a generic trait bound.
fn nominal_bound_help(
    article: &str,
    needs_eq_in_derive: bool,
    id: TraitId,
    trait_name: &str,
    ty: &str,
) -> String {
    let derivable = Builtin::of_id(id).is_some_and(Builtin::derivable);
    let list = if needs_eq_in_derive && Builtin::of_id(id).is_some_and(Builtin::requires_eq) {
        format!("Eq, {trait_name}")
    } else {
        trait_name.to_string()
    };
    let how = if derivable {
        format!("`@derive({list})` or `impl {trait_name} for {ty} {{ ... }}`")
    } else {
        format!("`impl {trait_name} for {ty} {{ ... }}`")
    };
    format!("{article} implements a trait only when it says so: {how}")
}

/// `fn name(self, other: T) -> R`, for a diagnostic.
fn signature_text(name: &str, params: &[(String, String)], ret: &str) -> String {
    let mut text = format!("fn {name}(self");
    for (param, ty) in params {
        text.push_str(&format!(", {param}: {ty}"));
    }
    text.push(')');
    if ret != "None" {
        text.push_str(&format!(" -> {ret}"));
    }
    text
}

impl Checker<'_> {
    // -- declarations -----------------------------------------------------

    /// Registers the builtin traits and the name of every user trait; the
    /// signatures are validated by [`Checker::validate_traits`] once class
    /// names are known.
    pub(crate) fn register_traits(&mut self, module: &ast::Module) {
        for builtin in Builtin::ALL {
            let id = TraitId(self.traits.list.len());
            debug_assert_eq!(id, builtin.id());
            self.traits.list.push(TraitInfo {
                name: builtin.name().to_string(),
                span: Span::dummy(),
                builtin: Some(builtin),
                methods: vec![TraitMethodInfo {
                    decl: Rc::new(builtin_decl(builtin)),
                    has_body: false,
                    poisoned: false,
                }],
                poisoned: false,
            });
            self.traits.by_name.insert(builtin.name().to_string(), id);
        }
        for item in &module.items {
            let ast::Item::Trait(decl) = item else {
                continue;
            };
            let (name, key) = (decl.name.as_str(), self.decl_key(&decl.name));
            let builtin = self
                .trait_id(name)
                .filter(|id| Builtin::of_id(*id).is_some());
            if let Some(existing) = builtin.or_else(|| self.trait_id(&key)) {
                let previous = &self.traits.list[existing.0];
                let diag = if previous.builtin.is_some() {
                    Diagnostic::error(format!("`{name}` is a builtin trait"))
                        .with_label(decl.name.span, "a builtin trait cannot be redeclared")
                        .with_help("pick another name")
                        .with_note("see DESIGN.md section 3.11")
                } else {
                    Diagnostic::error(format!("the name `{name}` is defined multiple times"))
                        .with_label(decl.name.span, format!("`{name}` redefined here"))
                        .with_secondary(previous.span, "previous definition here")
                };
                self.error(diag);
                continue;
            }
            let id = TraitId(self.traits.list.len());
            let mut methods = Vec::with_capacity(decl.methods.len());
            for (index, method) in decl.methods.iter().enumerate() {
                if method.has_body {
                    self.traits
                        .defaults_by_span
                        .insert(method.decl.name.span, (id, index));
                }
                methods.push(TraitMethodInfo {
                    decl: Rc::new(method.decl.clone()),
                    has_body: method.has_body,
                    poisoned: false,
                });
            }
            self.traits.list.push(TraitInfo {
                name: key.clone(),
                span: decl.name.span,
                builtin: None,
                methods,
                poisoned: false,
            });
            self.traits.by_name.insert(key, id);
        }
    }

    /// Validates the method signatures of every user trait, with `Self`
    /// unknown.
    pub(crate) fn validate_traits(&mut self) {
        for index in Builtin::ALL.len()..self.traits.list.len() {
            let trait_name = self.traits.list[index].name.clone();
            let decls: Vec<Rc<ast::FnDecl>> = self.traits.list[index]
                .methods
                .iter()
                .map(|m| Rc::clone(&m.decl))
                .collect();
            let before = self.generics.errors;
            let saved = std::mem::replace(
                &mut self.generics.env,
                vec![("Self".to_string(), TypeId::ERROR)],
            );
            let mut seen: Vec<&str> = Vec::new();
            for decl in &decls {
                let name = decl.name.as_str();
                if !decl.generics.is_empty() {
                    self.reject_generic_method(decl);
                }
                if !decl.is_method() {
                    let span = decl.params.first().map_or(decl.name.span, |p| p.span);
                    self.error(
                        Diagnostic::error(format!(
                            "the trait method `{name}` must take `self` as its first parameter"
                        ))
                        .with_label(span, "expected `self` here")
                        .with_note("see DESIGN.md section 3.11"),
                    );
                }
                if seen.contains(&name) {
                    self.error(
                        Diagnostic::error(format!(
                            "the method `{name}` is declared twice in the trait `{trait_name}`"
                        ))
                        .with_label(decl.name.span, "duplicate method"),
                    );
                }
                seen.push(name);
                if name == "__ne__" {
                    self.reject_ne(decl.name.span);
                }
                self.reject_reserved_aug_dunder(&decl.name);
                for param in decl.params.iter().skip(1) {
                    if let Some(ty) = &param.ty {
                        self.resolve_type(ty);
                    }
                }
                if let Some(ret) = &decl.ret {
                    self.resolve_type(ret);
                }
            }
            self.generics.env = saved;
            if self.generics.errors != before {
                self.traits.list[index].poisoned = true;
            }
        }
    }

    /// Reports a `__ne__` method: `!=` is always `not __eq__`.
    fn reject_ne(&mut self, span: Span) {
        self.error(
            Diagnostic::error("`__ne__` cannot be defined")
                .with_label(span, "`!=` is always `not __eq__`")
                .with_help("define `__eq__` instead; `a != b` calls it and negates the result")
                .with_note("see DESIGN.md section 3.11"),
        );
    }

    /// Records the traits a struct or an enum implements and derives, which
    /// [`Checker::lower_types`] resolved, and checks that `Ord` and `Hash`
    /// come with `Eq` (RFC-0001 §4.5.4).
    pub(crate) fn collect_struct_traits(&mut self, def: &TypeDef) {
        for method in &def.methods {
            if method.decl.name.as_str() == "__ne__" {
                self.reject_ne(method.decl.name.span);
            }
        }
        let list = def.traits.clone();
        let has_eq = list.iter().any(|(t, _)| *t == Builtin::Eq.id());
        let struct_name = def.decl.name().as_str();
        for (id, span) in &list {
            if let Some(builtin) = Builtin::of_id(*id)
                && builtin.requires_eq()
                && !has_eq
            {
                let name = builtin.name();
                self.error(
                    Diagnostic::error(format!("the trait `{name}` requires `Eq`"))
                        .with_label(
                            *span,
                            format!("`{struct_name}` implements `{name}` but not `Eq`"),
                        )
                        .with_help(format!(
                            "derive both, `@derive(Eq, {name})`, or add \
                             `impl Eq for {struct_name} {{ ... }}`"
                        ))
                        .with_note("see DESIGN.md section 3.11"),
                );
            }
        }
        if list.is_empty() {
            return;
        }
        let name = self.decl_key(def.decl.name());
        if !def.decl.generics().is_empty() {
            self.traits
                .template_derived
                .insert(name.clone(), def.derived.clone());
            self.traits.template_declared.insert(name, list);
        } else if let Some(id) = self.nominal_by_key(&name) {
            if let Nominal::Enum(enum_id) = id {
                let derived =
                    def.derived.contains(&Builtin::Eq) && def.derived.contains(&Builtin::Hash);
                self.types.set_enum_derived_eq_hash(enum_id, derived);
            }
            self.traits.derived.insert(id, def.derived.clone());
            self.traits.declared.insert(id, list);
        }
    }

    /// Where the trait `name` is declared, for a duplicate-name error; a
    /// dummy span for a builtin trait.
    pub(crate) fn trait_name_span(&self, name: &str) -> Option<Span> {
        let id = self.traits.by_name.get(name)?;
        Some(self.traits.list[id.0].span)
    }

    /// The trait called `name`, builtin or declared in this module.
    pub(crate) fn trait_id(&self, name: &str) -> Option<TraitId> {
        self.traits.by_name.get(name).copied()
    }

    /// The name of the trait `id`.
    pub(crate) fn trait_name(&self, id: TraitId) -> &str {
        &self.traits.list[id.0].name
    }

    /// The methods of the trait `id`, each with whether it has a default
    /// body.
    pub(crate) fn trait_methods(&self, id: TraitId) -> Vec<(Rc<ast::FnDecl>, bool)> {
        self.traits.list[id.0]
            .methods
            .iter()
            .map(|m| (Rc::clone(&m.decl), m.has_body))
            .collect()
    }

    /// Reports a trait written where a type is expected, returning whether
    /// `name` is a trait: traits are only bounds (DESIGN §3.11 rule 4).
    pub(crate) fn trait_as_type(&mut self, name: &str, span: Span) -> bool {
        if !self.traits.by_name.contains_key(name) {
            return false;
        }
        self.error(
            Diagnostic::error(format!("the trait `{name}` cannot be used as a type"))
                .with_label(span, "a trait is not a type")
                .with_help(format!(
                    "take a type parameter bounded by it instead: `fn f<T: {name}>(x: T)`"
                ))
                .with_note(
                    "traits are dispatched statically and have no values of their own, \
                     see DESIGN.md section 3.11",
                ),
        );
        true
    }

    /// Whether `decl` is the copy of a trait default that failed its own
    /// definition-time check.
    pub(crate) fn is_poisoned_default(&self, decl: &ast::FnDecl) -> bool {
        self.traits
            .defaults_by_span
            .get(&decl.name.span)
            .is_some_and(|(t, m)| self.traits.list[t.0].methods[*m].poisoned)
    }

    /// The generic struct or enum `class` is an instance of, if it is one.
    fn template_of(&self, class: Nominal) -> Option<&str> {
        self.generics.origins.get(&class).map(|(t, _)| t.as_str())
    }

    /// The traits `class` implements: its own list, or its template's.
    fn declared_of(&self, class: Nominal) -> Vec<(TraitId, Span)> {
        if let Some(list) = self.traits.declared.get(&class) {
            return list.clone();
        }
        self.template_of(class)
            .and_then(|template| self.traits.template_declared.get(template))
            .cloned()
            .unwrap_or_default()
    }

    /// Whether `class`, or the template it is an instance of, derives
    /// `builtin` with `@derive(...)`.
    fn derives(&self, class: Nominal, builtin: Builtin) -> bool {
        if let Some(list) = self.traits.derived.get(&class) {
            return list.contains(&builtin);
        }
        self.template_of(class)
            .and_then(|template| self.traits.template_derived.get(template))
            .is_some_and(|list| list.contains(&builtin))
    }

    /// Whether `class` is the pseudo-class of a type parameter.
    pub(crate) fn is_opaque(&self, class: StructId) -> bool {
        self.traits.opaque.contains_key(&class)
    }

    /// The protocol tables codegen reads (DESIGN §3.11).
    pub(crate) fn protocols(&self) -> hir::Protocols {
        hir::Protocols {
            eq: self.traits.eq_fns.clone(),
            repr: self.traits.repr_fns.clone(),
            hash: self.traits.hash_fns.clone(),
            key_probe: self.traits.key_probes.clone(),
        }
    }

    // -- conformance ------------------------------------------------------

    /// Checks the trait conformance of every non-generic struct and enum and
    /// registers its derived methods; generic struct instances are checked as
    /// they are created ([`Checker::queue_conformance`]).
    pub(crate) fn check_conformance(&mut self, structs: &[TypeDef]) {
        for def in structs {
            if !def.decl.generics().is_empty() {
                continue;
            }
            let Some(class) = self.nominal_by_key(&self.decl_key(def.decl.name())) else {
                continue;
            };
            let list = self.declared_of(class);
            self.check_class_conformance(class, &list);
        }
    }

    /// Queues the conformance check of a new instance of `template`.
    pub(crate) fn queue_conformance(&mut self, class: Nominal, template: &str) {
        if let Nominal::Enum(enum_id) = class {
            let derived = self
                .traits
                .template_derived
                .get(template)
                .is_some_and(|list| list.contains(&Builtin::Eq) && list.contains(&Builtin::Hash));
            self.types.set_enum_derived_eq_hash(enum_id, derived);
        }
        if self.traits.template_declared.contains_key(template) {
            let stack = self.generics.stack.clone();
            self.traits.conformance.push_back((class, stack));
        }
    }

    /// Runs the queued conformance checks of generic struct and enum instances.
    pub(crate) fn run_conformance_queue(&mut self) {
        while let Some((class, stack)) = self.traits.conformance.pop_front() {
            let saved = std::mem::replace(&mut self.generics.stack, stack);
            let list = self.declared_of(class);
            self.check_class_conformance(class, &list);
            self.generics.stack = saved;
        }
    }

    /// Whether a conformance check is still queued.
    pub(crate) fn has_queued_conformance(&self) -> bool {
        !self.traits.conformance.is_empty()
    }

    /// Checks that `class` has every method of every trait in `list`,
    /// deriving the methods of the builtin traits it derives.
    fn check_class_conformance(&mut self, class: Nominal, list: &[(TraitId, Span)]) {
        let generic = self.template_of(class).is_some();
        // A method name belongs to one trait only (RFC-0001 §4.5.3), so no
        // trait finds its methods through another and the order of `list`
        // (the `@derive` line, then the `impl` blocks) does not matter.
        for &(id, span) in list {
            if self.traits.list[id.0].poisoned {
                continue;
            }
            let builtin = self.traits.list[id.0].builtin;
            let decls: Vec<Rc<ast::FnDecl>> = self.traits.list[id.0]
                .methods
                .iter()
                .map(|m| Rc::clone(&m.decl))
                .collect();
            for decl in decls {
                let name = decl.name.name.clone();
                // A generic struct derives per instance and only when the
                // method is used, so `Pair<Inner>` is fine until it is
                // printed (DESIGN §3.11: template semantics).
                if generic && builtin.is_some_and(|b| self.derived_lazily(class, b)) {
                    continue;
                }
                let found = match self.methods.get(&(class, name.clone())).copied() {
                    Some(func) => Some(func),
                    // A generic instance instantiates it now.
                    None if generic => {
                        self.instantiate_method(class, &ast::Ident::new(name.clone(), span))
                    }
                    None => None,
                };
                match (found, builtin) {
                    (Some(func), _) => self.compare_with_trait(class, id, &decl, func),
                    (None, Some(b)) if b.derivable() && self.derives(class, b) => {
                        if generic || self.traits.derive_failed.contains(&(class, b)) {
                            // Reported by the instance's derivation already.
                            continue;
                        }
                        if self.derive_fields_ok(class, b, span) {
                            self.register_derived(class, b, span);
                        } else {
                            self.traits.derive_failed.insert((class, b));
                        }
                    }
                    // The variant (or pure-enum reserved built-in) keeps the
                    // name, and the conflict is reported where the `impl`
                    // claims it (RFC-0008 §4.2 #4, RFC-0018 §4.5 #4); the
                    // method is not missing as well.
                    (None, _)
                        if self.is_variant_of(class, &name)
                            || self.is_pure_enum_reserved_of(class, &name) => {}
                    (None, _) => self.missing_method(class, id, &decl, span),
                }
            }
        }
    }

    /// The parameter types (after `self`) and return type of a trait method
    /// with `Self` bound to `self_ty`.
    pub(crate) fn trait_method_sig(
        &mut self,
        decl: &ast::FnDecl,
        self_ty: TypeId,
    ) -> (Vec<TypeId>, TypeId) {
        let saved = std::mem::replace(&mut self.generics.env, vec![("Self".to_string(), self_ty)]);
        let params = decl
            .params
            .iter()
            .skip(1)
            .map(|p| match &p.ty {
                Some(ty) => self.resolve_type(ty),
                None => TypeId::ERROR,
            })
            .collect();
        let ret = match &decl.ret {
            Some(ty) => self.resolve_type(ty),
            None => TypeId::UNIT,
        };
        self.generics.env = saved;
        (params, ret)
    }

    /// Compares the signature of a class's method with the trait's.
    fn compare_with_trait(
        &mut self,
        class: Nominal,
        id: TraitId,
        decl: &ast::FnDecl,
        func: hir::FuncId,
    ) {
        let class_ty = self.types.nominal_ty(class);
        let (want, want_ret) = self.trait_method_sig(decl, class_ty);
        let sig = &self.sigs[func.index()];
        let got: Vec<TypeId> = sig.params.iter().skip(1).map(|p| p.ty).collect();
        let got_ret = sig.ret;
        if got == want && got_ret == want_ret {
            return;
        }
        if got.contains(&TypeId::ERROR)
            || want.contains(&TypeId::ERROR)
            || got_ret == TypeId::ERROR
            || want_ret == TypeId::ERROR
        {
            return;
        }
        let name = decl.name.as_str();
        let class_name = self.types.nominal_bare_name(class).to_string();
        let trait_name = self.traits.list[id.0].name.clone();
        let want_params: Vec<(String, String)> = decl
            .params
            .iter()
            .skip(1)
            .zip(&want)
            .map(|(p, t)| (p.name.name.clone(), self.types.name(*t)))
            .collect();
        let got_params: Vec<(String, String)> = sig
            .params
            .iter()
            .skip(1)
            .map(|p| (p.name.clone(), self.types.name(p.ty)))
            .collect();
        let expected = signature_text(name, &want_params, &self.types.name(want_ret));
        let found = signature_text(name, &got_params, &self.types.name(got_ret));
        let name_span = sig.name_span;
        let mut diag = Diagnostic::error(format!(
            "the method `{name}` of `{class_name}` does not match the trait `{trait_name}`"
        ))
        .with_label(name_span, format!("expected `{expected}`"))
        .with_note(format!("found `{found}`"));
        if !decl.name.span.is_dummy() {
            diag = diag.with_secondary(decl.name.span, format!("`{trait_name}` declares it here"));
        }
        self.error(diag.with_note("`Self` in a trait stands for the implementing struct"));
    }

    /// Reports a required method a class does not define.
    fn missing_method(&mut self, class: Nominal, id: TraitId, decl: &ast::FnDecl, span: Span) {
        let class_ty = self.types.nominal_ty(class);
        let (want, want_ret) = self.trait_method_sig(decl, class_ty);
        let name = decl.name.as_str();
        let class_name = self.types.nominal_bare_name(class).to_string();
        let trait_name = self.traits.list[id.0].name.clone();
        let params: Vec<(String, String)> = decl
            .params
            .iter()
            .skip(1)
            .zip(&want)
            .map(|(p, t)| (p.name.name.clone(), self.types.name(*t)))
            .collect();
        let expected = signature_text(name, &params, &self.types.name(want_ret));
        let mut diag = Diagnostic::error(format!(
            "`{class_name}` does not implement the method `{name}` required by the trait \
             `{trait_name}`"
        ))
        .with_label(span, format!("`{name}` is missing"))
        .with_help(format!(
            "add `{expected}` to `impl {trait_name} for {class_name} {{ ... }}`"
        ));
        if !decl.name.span.is_dummy() {
            diag = diag.with_secondary(decl.name.span, "required by this declaration");
        }
        self.error(diag);
    }

    /// Whether `class` is an enum with a variant named `name`.
    fn is_variant_of(&self, class: Nominal, name: &str) -> bool {
        match class {
            Nominal::Enum(id) => self.types.variant_index(id, name).is_some(),
            Nominal::Struct(_) => false,
        }
    }

    /// Whether `class` is a pure `enum` and `name` is one of its six reserved
    /// built-in member names (RFC-0018 §4.5 #4).
    fn is_pure_enum_reserved_of(&self, class: Nominal, name: &str) -> bool {
        match class {
            Nominal::Enum(id) => {
                self.types.enum_info(id).kind == crate::types::EnumKind::Pure
                    && crate::enums::is_pure_enum_reserved(name)
            }
            Nominal::Struct(_) => false,
        }
    }

    // -- bounds -------------------------------------------------------------

    /// Checks that every bound of a type parameter names a trait.
    pub(crate) fn check_bound_names(&mut self, param: &ast::GenericParam) -> bool {
        let mut ok = true;
        for bound in param.bounds.iter().map(ast::Path::last) {
            let (text, key) = (bound.as_str(), self.key_of(bound));
            if self.trait_of(bound).is_some() {
                continue;
            }
            ok = false;
            if self.poisoned.contains(&key) {
                continue;
            }
            let diag = if self.classes.contains_key(&key) || self.generics.has_class(&key) {
                Diagnostic::error(format!("`{text}` is a struct, not a trait"))
                    .with_label(bound.span, "a bound must be a trait")
                    .with_help(format!(
                        "declare a trait for what `{}` needs, and implement it on `{text}`",
                        param.name.as_str()
                    ))
            } else if self.enum_by_key(&key).is_some() || self.generics.has_enum(&key) {
                let article = self
                    .enum_by_key(&key)
                    .map(|id| self.types.enum_info(id).kind.article())
                    .unwrap_or("a union");
                Diagnostic::error(format!("`{text}` is {article}, not a trait"))
                    .with_label(bound.span, "a bound must be a trait")
                    .with_help(format!(
                        "declare a trait for what `{}` needs, and implement it on `{text}`",
                        param.name.as_str()
                    ))
            } else {
                Diagnostic::error(format!("cannot find trait `{text}` in this scope"))
                    .with_label(bound.span, "not a known trait")
            };
            self.error(diag.with_note("see DESIGN.md section 3.11"));
        }
        ok
    }

    /// The traits a type parameter is bounded by.
    fn param_bounds(&self, param: &ast::GenericParam) -> Vec<TraitId> {
        param
            .bounds
            .iter()
            .filter_map(|b| self.trait_of(b.last()))
            .collect()
    }

    /// Checks that each type argument implements the bounds of its parameter
    /// (DESIGN §3.11), reporting every one that does not.
    pub(crate) fn check_type_bounds(
        &mut self,
        what: &str,
        params: &[ast::GenericParam],
        args: &[TypeId],
        at: Span,
    ) -> bool {
        let mut ok = true;
        let item = what.split('<').next().unwrap_or(what).to_string();
        for (param, &arg) in params.iter().zip(args) {
            if arg == TypeId::ERROR {
                continue;
            }
            for bound in param.bounds.iter().map(ast::Path::last) {
                let Some(id) = self.trait_of(bound) else {
                    continue;
                };
                if self.satisfies(arg, id) {
                    continue;
                }
                let ty = self.types.name(arg);
                let trait_name = bound.as_str();
                let mut diag = Diagnostic::error(format!(
                    "the type `{ty}` does not implement the trait `{trait_name}`"
                ))
                .with_label(
                    at,
                    format!(
                        "required by the bound `{}: {trait_name}` of `{item}`",
                        param.name.as_str()
                    ),
                )
                .with_secondary(bound.span, "bound declared here");
                let hash = id == Builtin::Hash.id();
                diag = match self.types.get(arg) {
                    Type::Struct(class) if self.is_opaque(class) => {
                        diag.with_help(format!("add the bound: `{ty}: {trait_name}`"))
                    }
                    Type::Optional(_) | Type::Tuple(_) if hash => diag.with_help(
                        "`Hash` is what a dict key needs, and a `T | None` or a tuple holding \
                         a struct, union or enum cannot be a key yet",
                    ),
                    Type::Struct(_) => {
                        diag.with_help(nominal_bound_help("a struct", true, id, trait_name, &ty))
                    }
                    Type::Enum(eid) => {
                        diag.with_help(self.enum_bound_help(eid, id, trait_name, &ty))
                    }
                    _ => diag,
                };
                self.error(diag.with_note("see DESIGN.md section 3.11"));
                ok = false;
            }
        }
        ok
    }

    /// Help text when a union or pure `enum` fails a generic trait bound.
    fn enum_bound_help(
        &self,
        eid: crate::types::EnumId,
        id: TraitId,
        trait_name: &str,
        ty: &str,
    ) -> String {
        let kind = self.types.enum_info(eid).kind;
        nominal_bound_help(
            kind.article(),
            kind == crate::types::EnumKind::Union,
            id,
            trait_name,
            ty,
        )
    }

    /// Whether every type argument implements its parameter's bounds, without
    /// reporting anything.
    pub(crate) fn bounds_hold(&mut self, params: &[ast::GenericParam], args: &[TypeId]) -> bool {
        for (param, &arg) in params.iter().zip(args) {
            for id in self.param_bounds(param) {
                if !self.satisfies(arg, id) {
                    return false;
                }
            }
        }
        true
    }

    /// Whether `ty` implements the trait `id` (DESIGN §3.11): a struct when it
    /// derives or implements it, a type parameter when it is bounded by it,
    /// and the builtin types per the table of §3.11.
    pub(crate) fn satisfies(&mut self, ty: TypeId, id: TraitId) -> bool {
        match self.types.get(ty) {
            Type::Error => true,
            Type::Struct(class) => {
                if let Some(bounds) = self.traits.opaque.get(&class) {
                    return bounds.contains(&id);
                }
                let class = Nominal::Struct(class);
                if !self.declared_of(class).iter().any(|(t, _)| *t == id) {
                    return false;
                }
                // An instance of a generic struct that derives the trait
                // implements it when its fields do.
                match Builtin::of_id(id) {
                    Some(b) if self.derived_lazily(class, b) => self.fields_satisfy(class, b),
                    _ => true,
                }
            }
            Type::Enum(e) => {
                let class = Nominal::Enum(e);
                if !self.declared_of(class).iter().any(|(t, _)| *t == id) {
                    return false;
                }
                match Builtin::of_id(id) {
                    Some(b) if self.derived_lazily(class, b) => self.fields_satisfy(class, b),
                    _ => true,
                }
            }
            _ => match Builtin::of_id(id) {
                Some(builtin) => self.builtin_satisfies(ty, builtin),
                None => false,
            },
        }
    }

    /// Whether `class` is an instance of a generic struct or enum that derives
    /// `builtin`, so that the method is derived on first use.
    fn derived_lazily(&self, class: Nominal, builtin: Builtin) -> bool {
        let Some(template) = self.template_of(class) else {
            return false;
        };
        builtin.derivable()
            && self.template_derives(template, builtin.method())
            && !self.template_has_method(template, builtin.method())
    }

    /// Whether every field of `class` implements `builtin`, silently. A cycle
    /// through the class itself (`next: Node<T> | None`) counts as implemented,
    /// and so does a type the fields before came across.
    fn fields_satisfy(&mut self, class: Nominal, builtin: Builtin) -> bool {
        if self.traits.derive_failed.contains(&(class, builtin)) {
            return false;
        }
        let Some(before) = self.traits.satisfying.assume((class, builtin)) else {
            return true;
        };
        let known = self.fields_known(class);
        let fields: Vec<TypeId> = self
            .member_fields(class)
            .into_iter()
            .map(|(_, ty)| ty)
            .collect();
        let ok = known
            && fields
                .into_iter()
                .all(|ty| self.satisfies(ty, builtin.id()));
        self.traits.satisfying.settle(before, ok);
        ok
    }

    /// Which builtin traits the builtin types implement.
    fn builtin_satisfies(&mut self, ty: TypeId, builtin: Builtin) -> bool {
        use Builtin::*;
        match self.types.get(ty) {
            Type::Int => matches!(
                builtin,
                Eq | Ord | Hash | Repr | Add | Sub | Mul | FloorDiv | Mod | Neg
            ),
            Type::Bool => matches!(builtin, Eq | Ord | Hash | Repr),
            Type::Str => matches!(builtin, Eq | Ord | Hash | Repr | Add),
            Type::Bytes => matches!(builtin, Eq | Repr | Add),
            // No `Hash`: NaN breaks hash consistency.
            Type::Float => matches!(
                builtin,
                Eq | Ord | Repr | Add | Sub | Mul | Div | FloorDiv | Mod | Neg
            ),
            // `Hash` only for the flat tuples a dict takes as keys in M3.
            Type::Tuple(_) if builtin == Hash => self.types.is_hashable(ty),
            Type::Tuple(id) => {
                matches!(builtin, Eq | Ord | Repr) && {
                    let members = self.types.tuple_members(id).to_vec();
                    members.into_iter().all(|m| self.satisfies(m, builtin.id()))
                }
            }
            // Mutable, so no `Hash`.
            Type::List(elem) => match builtin {
                Eq | Repr => self.satisfies(elem, builtin.id()),
                Add => true,
                _ => false,
            },
            // No `Hash` yet: a `T | None` key is deferred (DESIGN §3.10).
            Type::Optional(inner) => {
                matches!(builtin, Eq | Repr) && self.satisfies(inner, builtin.id())
            }
            // No `==` on dicts and sets yet, and they are mutable.
            Type::Set(elem) => builtin == Repr && self.satisfies(elem, builtin.id()),
            Type::Dict(key, value) => {
                builtin == Repr
                    && self.satisfies(key, builtin.id())
                    && self.satisfies(value, builtin.id())
            }
            // RFC-0004 §4.2 #5: `Eq` and `Repr` when both payloads are; a
            // unit payload counts as implementing both.
            Type::Result(ok, err) => {
                matches!(builtin, Eq | Repr)
                    && [ok, err]
                        .into_iter()
                        .all(|p| p == TypeId::UNIT || self.satisfies(p, builtin.id()))
            }
            Type::Opaque(kind) => kind.has_repr() && builtin == Repr,
            Type::Error => true,
            Type::Unit | Type::Struct(_) | Type::Enum(_) | Type::CPtr => false,
        }
    }
}
