//! `struct` and `enum` declarations and the `impl` blocks that give them
//! behavior (RFC-0001, RFC-0008 §4.2 #4).
//!
//! The checker sees a struct as one record: its fields, every method and
//! associated function of the `impl` blocks naming it, and the traits it
//! implements — derived by `@derive(...)` or written as `impl Trait for S`.
//! An enum is the same record with variants where a struct has fields.
//! [`Checker::lower_types`] builds those records before any type is
//! resolved and enforces the rules that only need names:
//!
//! * an `impl` targets a struct of this module, applying exactly the
//!   struct's type parameters with the struct's bounds (§4.5.2);
//! * fields (or variants), methods, associated functions, derived methods,
//!   trait methods and the trait defaults a struct adopts share one
//!   namespace (§4.5.3);
//! * an `impl Trait for S` holds only methods `Trait` declares, each taking
//!   `self`, and a trait is implemented once per struct (§4.5.4);
//! * `@derive` lists only `Eq`, `Ord`, `Hash` and `Repr`, once each, never
//!   alongside a hand-written implementation of the same trait (§4.5.5).
//!
//! What needs resolved types — trait signatures, required methods, the
//! `Ord` / `Hash` prerequisite on `Eq`, field-wise derivation — stays with
//! the conformance check in `traits.rs`.

use std::collections::HashMap;
use std::rc::Rc;

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use crate::check::Checker;
use crate::generics::is_builtin_type;
use crate::traits::{Builtin, TraitId};

/// The declaration of a [`TypeDef`].
#[derive(Clone)]
pub(crate) enum TypeDecl {
    Struct(Rc<ast::StructDecl>),
    Enum(Rc<ast::EnumDecl>),
}

impl TypeDecl {
    pub(crate) fn name(&self) -> &ast::Ident {
        match self {
            TypeDecl::Struct(decl) => &decl.name,
            TypeDecl::Enum(decl) => &decl.name,
        }
    }

    pub(crate) fn is_pub(&self) -> bool {
        match self {
            TypeDecl::Struct(decl) => decl.is_pub,
            TypeDecl::Enum(decl) => decl.is_pub,
        }
    }

    pub(crate) fn generics(&self) -> &[ast::GenericParam] {
        match self {
            TypeDecl::Struct(decl) => &decl.generics,
            TypeDecl::Enum(decl) => &decl.generics,
        }
    }

    fn derives(&self) -> &[ast::Ident] {
        match self {
            TypeDecl::Struct(decl) => &decl.derives,
            TypeDecl::Enum(decl) => &decl.derives,
        }
    }

    /// `a struct`, `a union`, or `an enum`, for a diagnostic.
    pub(crate) fn kind(&self) -> &'static str {
        match self {
            TypeDecl::Struct(_) => "a struct",
            TypeDecl::Enum(decl) => decl.kind.article(),
        }
    }

    fn enum_kind(&self) -> Option<ast::EnumKind> {
        match self {
            TypeDecl::Enum(decl) => Some(decl.kind),
            TypeDecl::Struct(_) => None,
        }
    }
}

/// A struct or an enum together with everything its `impl` blocks add to
/// it.
pub(crate) struct TypeDef {
    /// The declaration: name, type parameters, and fields or variants.
    pub(crate) decl: TypeDecl,
    /// The traits the struct implements, each with the span conformance
    /// problems are reported at: its name in `@derive(...)`, or in the
    /// header of its `impl Trait for S` block.
    pub(crate) traits: Vec<(TraitId, Span)>,
    /// The builtin traits among [`TypeDef::traits`] the compiler derives.
    pub(crate) derived: Vec<Builtin>,
    /// Every method and associated function, `impl` block by `impl` block
    /// in source order: an `impl Trait for S` adds the methods written in it,
    /// then the copies of the trait defaults it adopts.
    pub(crate) methods: Vec<Method>,
}

/// A method or associated function of a struct.
#[derive(Clone)]
pub(crate) struct Method {
    pub(crate) decl: Rc<ast::FnDecl>,
    /// The type parameters of the `impl` block it comes from. They name the
    /// struct's own parameters, position by position, inside that block
    /// (`impl<U> Stack<U>`); empty for a non-generic struct.
    pub(crate) params: Rc<[ast::GenericParam]>,
}

/// Where a member of a struct comes from, for the namespace check.
#[derive(Clone, Copy)]
enum Origin {
    Field,
    Variant,
    Derived(Builtin),
    /// A method or associated function of an inherent `impl S`.
    Inherent {
        has_receiver: bool,
    },
    /// A method written in an `impl Trait for S`.
    Trait(TraitId),
    /// A default method of `Trait` an `impl Trait for S` adopts unchanged.
    Default(TraitId),
    /// A required method of `Trait` its `impl Trait for S` leaves out: the
    /// name is still the trait's, so nothing else may provide it.
    Required(TraitId),
}

/// One name in a struct's member namespace.
struct Member {
    name: String,
    /// The definition, or what introduced it for a derived or adopted
    /// method.
    span: Span,
    origin: Origin,
}

/// A struct being assembled from its declaration and its `impl` blocks.
struct Pending {
    def: TypeDef,
    members: Vec<Member>,
    /// The `impl Trait for S` blocks seen so far, by trait, with their
    /// header spans.
    trait_impls: Vec<(TraitId, Span)>,
}

/// The type parameters of an inherent or trait `impl` once they have been
/// checked against the struct's.
type ImplParams = Rc<[ast::GenericParam]>;

/// The structs and enums of the module by name: an index into the
/// declaration list, and [`TypeDecl::kind`].
type StructNames = HashMap<String, (usize, &'static str)>;

impl Checker<'_> {
    /// Merges every `struct` and `enum` of `module`, in module order, with
    /// the `impl` blocks targeting it. Must run after
    /// [`Checker::register_traits`], so that trait names resolve.
    pub(crate) fn lower_types(&mut self, module: &ast::Module) -> Vec<TypeDef> {
        let decls: Vec<TypeDecl> = module
            .items
            .iter()
            .filter_map(|item| match item {
                ast::Item::Struct(decl) => Some(TypeDecl::Struct(Rc::new(decl.clone()))),
                ast::Item::Enum(decl) => Some(TypeDecl::Enum(Rc::new(decl.clone()))),
                _ => None,
            })
            .collect();
        // A repeated struct name is reported when the names are registered;
        // its `impl` blocks go to the first declaration.
        let mut by_name: StructNames = HashMap::new();
        for (index, decl) in decls.iter().enumerate() {
            by_name
                .entry(self.decl_key(decl.name()))
                .or_insert((index, decl.kind()));
        }
        let mut pending: Vec<Pending> = decls
            .iter()
            .map(|decl| self.start_struct(decl, &by_name))
            .collect();
        for item in &module.items {
            let ast::Item::Impl(decl) = item else {
                continue;
            };
            let Some(index) = self.impl_target(decl, &by_name) else {
                continue;
            };
            if !self.impl_at_home(decl, &pending[index].def.decl) {
                continue;
            }
            let Some(params) = self.impl_params(decl, &pending[index].def.decl) else {
                continue;
            };
            self.add_impl(&mut pending[index], decl, &params, &by_name);
        }
        pending.into_iter().map(|p| p.def).collect()
    }

    /// The record of a struct before its `impl` blocks: its fields (or
    /// variants) and the traits of its `@derive(...)` line.
    fn start_struct(&mut self, decl: &TypeDecl, structs: &StructNames) -> Pending {
        let mut pending = Pending {
            def: TypeDef {
                decl: decl.clone(),
                traits: Vec::new(),
                derived: Vec::new(),
                methods: Vec::new(),
            },
            members: Vec::new(),
            trait_impls: Vec::new(),
        };
        let names: Vec<(&ast::Ident, Origin)> = match decl {
            TypeDecl::Struct(decl) => decl
                .fields
                .iter()
                .map(|f| (&f.name, Origin::Field))
                .collect(),
            TypeDecl::Enum(decl) => decl
                .variants
                .iter()
                .map(|v| (&v.name, Origin::Variant))
                .collect(),
        };
        for (name, origin) in names {
            // A repeated field or variant is reported when the types are
            // resolved.
            if !pending.members.iter().any(|m| m.name == name.name) {
                pending.members.push(Member {
                    name: name.name.clone(),
                    span: name.span,
                    origin,
                });
            }
        }
        for name in decl.derives() {
            let Some(builtin) = self.derivable(name, decl, structs) else {
                continue;
            };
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
            if self.add_member(&mut pending, member) {
                pending.def.traits.push((builtin.id(), name.span));
                pending.def.derived.push(builtin);
            }
        }
        pending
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
                    .with_note("only `Eq`, `Ord`, `Hash` and `Repr` can be derived"),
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
        self.error(diag.with_help("only `Eq`, `Ord`, `Hash` and `Repr` can be derived"));
        None
    }

    /// The struct an `impl` block is for, or `None` after reporting a target
    /// that is not a struct of this module (RFC-0001 §4.5.2).
    fn impl_target(&mut self, decl: &ast::ImplDecl, by_name: &StructNames) -> Option<usize> {
        let target = decl.target_name.last();
        let key = self.key_of(target);
        if let Some((index, _)) = by_name.get(&key) {
            return Some(*index);
        }
        let text = target.as_str();
        if self.poisoned.contains(&key) {
            return None;
        }
        let diag = if self.trait_of(target).is_some() && decl.trait_name.is_none() {
            Diagnostic::error(format!("`{text}` is a trait, not a struct"))
                .with_label(target.span, "an `impl` block is for a struct")
                .with_help(format!(
                    "implement the trait for a struct: `impl {text} for Name {{ ... }}`"
                ))
        } else if let Some(kind) = crate::stdlib::lookup_type(&key) {
            Diagnostic::error(format!(
                "cannot implement anything for the builtin type `{}`",
                kind.qualified_name()
            ))
            .with_label(target.span, "not a struct of this file")
            .with_note("an `impl` block is for a struct declared in the same file")
        } else if crate::generics::is_builtin_type(text) {
            Diagnostic::error(format!(
                "cannot implement anything for the builtin type `{text}`"
            ))
            .with_label(target.span, "not a struct of this file")
            .with_note("an `impl` block is for a struct declared in the same file")
        } else {
            Diagnostic::error(format!("cannot find struct `{text}` in this scope"))
                .with_label(target.span, "not a struct of this file")
                .with_note("an `impl` block is for a struct declared in the same file")
        };
        self.error(diag);
        None
    }

    /// Checks that an `impl` applies exactly the struct's type parameters,
    /// in order and with the same bounds, and returns its own parameters
    /// (RFC-0001 §4.5.2). `None` when the block cannot be attached.
    fn impl_params(&mut self, decl: &ast::ImplDecl, def: &TypeDecl) -> Option<ImplParams> {
        let name = def.name().as_str();
        let wanted = def
            .generics()
            .iter()
            .map(|g| g.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        if def.generics().is_empty() {
            if let Some(param) = decl.generics.first() {
                self.error(
                    Diagnostic::error(format!("`{name}` is not generic"))
                        .with_label(param.span, "unexpected type parameter")
                        .with_help(format!("write `impl {name} {{ ... }}`")),
                );
                return None;
            }
            if let Some(arg) = decl.target_args.first() {
                self.error(
                    Diagnostic::error(format!("`{name}` takes no type arguments"))
                        .with_label(arg.span, "unexpected type argument")
                        .with_help(format!("write `impl {name} {{ ... }}`")),
                );
                return None;
            }
            return Some(Rc::from(Vec::new()));
        }
        if !self.impl_generics_ok(decl, name, &wanted) {
            return None;
        }
        let applied = decl.target_args.len() == def.generics().len()
            && decl.generics.len() == def.generics().len()
            && decl
                .target_args
                .iter()
                .zip(&decl.generics)
                .all(|(arg, param)| {
                    matches!(&arg.kind, ast::TypeExprKind::Named { name, args }
                    if args.is_empty() && name.is(param.name.as_str()))
                });
        if !applied {
            let span = decl
                .target_args
                .first()
                .zip(decl.target_args.last())
                .map_or(decl.target_name.span(), |(a, b)| a.span.merge(b.span));
            let specialized = decl.target_args.iter().any(|arg| {
                !matches!(&arg.kind, ast::TypeExprKind::Named { name, args }
                    if args.is_empty() && decl.generics.iter().any(|g| name.is(g.name.as_str())))
            });
            let message = if decl.target_args.is_empty() {
                format!("missing type arguments for `{name}`")
            } else if specialized && decl.target_args.len() == def.generics().len() {
                "specialized impls are not supported".to_string()
            } else {
                format!("the `impl` must apply its type parameters to `{name}` in order")
            };
            self.error(
                Diagnostic::error(message)
                    .with_label(span, format!("`{name}` is declared as `{name}<{wanted}>`"))
                    .with_help(format!("write `impl<{wanted}> {name}<{wanted}> {{ ... }}`"))
                    .with_note("an `impl` block applies to every instance of its struct"),
            );
            return None;
        }
        for (param, declared) in decl.generics.iter().zip(def.generics()) {
            self.check_impl_bounds(param, declared, name);
        }
        Some(Rc::from(decl.generics.clone()))
    }

    /// Checks the type parameters an `impl` of the generic struct `name`
    /// declares as those of a struct or a function are checked: no builtin
    /// type name, which would make `impl<int> Stack<int>` a specialization in
    /// disguise, and no name twice. `wanted` spells the struct's own
    /// parameters, `T, U`.
    fn impl_generics_ok(&mut self, decl: &ast::ImplDecl, name: &str, wanted: &str) -> bool {
        let Some(param) = decl
            .generics
            .iter()
            .find(|g| is_builtin_type(g.name.as_str()))
        else {
            return self.check_generic_params(&decl.generics);
        };
        self.error(
            Diagnostic::error("specialized impls are not supported")
                .with_label(
                    param.name.span,
                    format!(
                        "`{}` is a builtin type, not a type parameter",
                        param.name.as_str()
                    ),
                )
                .with_help(format!("write `impl<{wanted}> {name}<{wanted}> {{ ... }}`"))
                .with_note("an `impl` block applies to every instance of its struct"),
        );
        false
    }

    /// Reports an `impl` type parameter whose bounds differ from those of
    /// the struct's parameter it stands for.
    fn check_impl_bounds(
        &mut self,
        param: &ast::GenericParam,
        declared: &ast::GenericParam,
        name: &str,
    ) {
        for bound in &declared.bounds {
            if param.bounds.iter().any(|b| self.same_trait(b, bound)) {
                continue;
            }
            let (p, b) = (param.name.as_str(), bound.last().as_str());
            self.error(
                Diagnostic::error(format!(
                    "the `impl` is missing the bound `{p}: {b}` that `{name}` declares"
                ))
                .with_label(param.span, format!("add `{b}` to the bounds of `{p}`"))
                .with_secondary(
                    declared.span,
                    format!("`{name}` declares `{}: {b}` here", declared.name.as_str()),
                )
                .with_note("an `impl` repeats the bounds of its struct's type parameters"),
            );
        }
        for bound in &param.bounds {
            if declared.bounds.iter().any(|b| self.same_trait(b, bound)) {
                continue;
            }
            self.error(
                Diagnostic::error("conditional impls are not supported")
                    .with_label(
                        bound.span(),
                        format!("`{name}` does not declare this bound"),
                    )
                    .with_secondary(
                        declared.span,
                        format!("`{name}` declares its parameter here"),
                    )
                    .with_note(
                        "an `impl` applies to every instance of its struct, so its bounds \
                         must be exactly the struct's",
                    ),
            );
        }
    }

    /// Adds the functions of one `impl` block to the struct it targets.
    fn add_impl(
        &mut self,
        pending: &mut Pending,
        decl: &ast::ImplDecl,
        params: &ImplParams,
        structs: &StructNames,
    ) {
        for method in &decl.methods {
            self.check_receiver(method);
        }
        let Some(trait_ident) = &decl.trait_name else {
            for method in &decl.methods {
                if self.reject_reserved_aug_dunder(&method.name) {
                    continue;
                }
                let has_receiver = method.is_method();
                if !has_receiver && Builtin::from_method(method.name.as_str()).is_some() {
                    self.operator_needs_self(method);
                    continue;
                }
                self.add_method(pending, method, params, Origin::Inherent { has_receiver });
            }
            return;
        };
        let trait_ident = trait_ident.last();
        let Some(id) = self.impl_trait(trait_ident, decl, pending, structs) else {
            return;
        };
        if !self.trait_impl_allowed(id, trait_ident, decl, &pending.def.decl) {
            return;
        }
        pending.trait_impls.push((id, decl.header_span()));
        pending.def.traits.push((id, trait_ident.span));
        let declared = self.trait_methods(id);
        for method in &decl.methods {
            if self.reject_reserved_aug_dunder(&method.name) {
                continue;
            }
            if !self.in_trait(method, id, &declared, decl) {
                continue;
            }
            self.add_method(pending, method, params, Origin::Trait(id));
        }
        for (method, has_body) in &declared {
            let written = decl.methods.iter().any(|m| m.name.name == method.name.name);
            if written {
                continue;
            }
            // A required method left out is reported missing by the
            // conformance check; claiming its name keeps an inherent or
            // another trait's method from standing in for it.
            let member = Member {
                name: method.name.name.clone(),
                span: trait_ident.span,
                origin: if *has_body {
                    Origin::Default(id)
                } else {
                    Origin::Required(id)
                },
            };
            if self.add_member(pending, member) && *has_body {
                self.record_member(method, &pending.def.decl, Some(id));
                pending.def.methods.push(Method {
                    decl: Rc::clone(method),
                    params: Rc::clone(params),
                });
            }
        }
    }

    /// Adds one written function to the struct, unless its name is taken.
    fn add_method(
        &mut self,
        pending: &mut Pending,
        method: &ast::FnDecl,
        params: &ImplParams,
        origin: Origin,
    ) {
        let member = Member {
            name: method.name.name.clone(),
            span: method.name.span,
            origin,
        };
        if self.add_member(pending, member) {
            let via = match origin {
                Origin::Trait(id) => Some(id),
                _ => None,
            };
            self.record_member(method, &pending.def.decl, via);
            pending.def.methods.push(Method {
                decl: Rc::new(method.clone()),
                params: Rc::clone(params),
            });
        }
    }

    /// Reports a `self` parameter anywhere but first.
    fn check_receiver(&mut self, method: &ast::FnDecl) {
        for param in method.params.iter().skip(1).filter(|p| p.is_self) {
            self.error(
                Diagnostic::error(format!(
                    "`self` must be the first parameter of `{}`",
                    method.name.as_str()
                ))
                .with_label(param.span, "`self` in a later position")
                .with_help("move `self` to the front, or rename this parameter"),
            );
        }
    }

    /// Reports an operator method written as an associated function.
    fn operator_needs_self(&mut self, method: &ast::FnDecl) {
        let span = method.params.first().map_or(method.name.span, |p| p.span);
        self.error(
            Diagnostic::error(format!(
                "the method `{}` must take `self` as its first parameter",
                method.name.as_str()
            ))
            .with_label(span, "expected `self` here")
            .with_note("an operator method is called on an instance, see DESIGN.md section 3.11"),
        );
    }

    /// The trait of an `impl Trait for S`, or `None` after reporting one that
    /// is unknown, not a trait, or implemented already (RFC-0001 §4.5.4).
    fn impl_trait(
        &mut self,
        trait_ident: &ast::Ident,
        decl: &ast::ImplDecl,
        pending: &Pending,
        structs: &StructNames,
    ) -> Option<TraitId> {
        let text = trait_ident.as_str();
        let struct_name = decl.target_name.last().as_str();
        let Some(id) = self.trait_of(trait_ident) else {
            if self.poisoned.contains(&self.key_of(trait_ident)) {
                return None;
            }
            let diag = if let Some((_, kind)) = structs.get(&self.key_of(trait_ident)) {
                Diagnostic::error("inheritance is not supported")
                    .with_label(trait_ident.span, format!("`{text}` is {kind}, not a trait"))
                    .with_help("compose instead: give the struct a field of the other type")
            } else {
                Diagnostic::error(format!("cannot find trait `{text}` in this scope"))
                    .with_label(trait_ident.span, "not a known trait")
                    .with_help(
                        "the builtin traits are `Eq`, `Ord`, `Hash`, `Repr`, `Add`, `Sub`, \
                         `Mul`, `Div`, `FloorDiv`, `Mod` and `Neg`",
                    )
            };
            self.error(diag);
            return None;
        };
        if let Some((_, first)) = pending.trait_impls.iter().find(|(t, _)| *t == id) {
            self.error(
                Diagnostic::error(format!(
                    "the trait `{text}` is implemented twice for `{struct_name}`"
                ))
                .with_label(decl.header_span(), "second implementation")
                .with_secondary(*first, "first implementation"),
            );
            return None;
        }
        let derived = Builtin::of_id(id).filter(|b| pending.def.derived.contains(b));
        if let Some(builtin) = derived {
            let derive_span = pending
                .def
                .traits
                .iter()
                .find(|(t, _)| *t == id)
                .map_or(trait_ident.span, |(_, span)| *span);
            self.error(
                Diagnostic::error(format!(
                    "`{text}` is both derived and implemented for `{struct_name}`"
                ))
                .with_label(trait_ident.span, "implemented by hand here")
                .with_secondary(derive_span, "derived here")
                .with_help(format!(
                    "remove `{}` from `@derive(...)`, or remove this `impl` block",
                    builtin.name()
                )),
            );
            return None;
        }
        Some(id)
    }

    /// Whether `method` of an `impl Trait for S` is a method of the trait,
    /// reporting it when it is not (RFC-0001 §4.5.4).
    fn in_trait(
        &mut self,
        method: &ast::FnDecl,
        id: TraitId,
        declared: &[(Rc<ast::FnDecl>, bool)],
        decl: &ast::ImplDecl,
    ) -> bool {
        let name = method.name.as_str();
        let trait_name = self.trait_name(id).to_string();
        if !declared.iter().any(|(m, _)| m.name.name == name) {
            let list = declared
                .iter()
                .map(|(m, _)| format!("`{}`", m.name.as_str()))
                .collect::<Vec<_>>();
            let help = match list.as_slice() {
                [] => format!("`{trait_name}` declares no methods"),
                [one] => format!("`{trait_name}` declares {one}"),
                many => format!("`{trait_name}` declares {}", many.join(", ")),
            };
            self.error(
                Diagnostic::error(format!(
                    "`{name}` is not a method of the trait `{trait_name}`"
                ))
                .with_label(method.name.span, format!("not declared by `{trait_name}`"))
                .with_help(help)
                .with_note(format!(
                    "a method of `{}` that is not part of `{trait_name}` belongs in `impl {} {{ ... }}`",
                    decl.target_name,
                    decl.target_name
                )),
            );
            return false;
        }
        if !method.is_method() {
            let span = method.params.first().map_or(method.name.span, |p| p.span);
            self.error(
                Diagnostic::error(format!(
                    "the trait method `{name}` must take `self` as its first parameter"
                ))
                .with_label(span, "expected `self` here")
                .with_note("see DESIGN.md section 3.11"),
            );
            return false;
        }
        true
    }

    /// Adds a member to the struct's namespace, reporting a name that is
    /// taken already (RFC-0001 §4.5.3). Returns whether it was added.
    fn add_member(&mut self, pending: &mut Pending, member: Member) -> bool {
        let Some(previous) = pending.members.iter().find(|m| m.name == member.name) else {
            pending.members.push(member);
            return true;
        };
        // Named as the module of the later member reads it (RFC-0005 §4.3 #7).
        let struct_name = self.display_item(&self.decl_key(pending.def.decl.name()), member.span);
        let enum_kind = pending.def.decl.enum_kind();
        let diag = self.member_conflict(&struct_name, enum_kind, previous, &member);
        self.error(diag);
        false
    }

    /// The diagnostic for `later` reusing the name of `earlier`.
    fn member_conflict(
        &self,
        struct_name: &str,
        enum_kind: Option<ast::EnumKind>,
        earlier: &Member,
        later: &Member,
    ) -> Diagnostic {
        let name = later.name.as_str();
        match (earlier.origin, later.origin) {
            // RFC-0008 §4.2 #4, RFC-0018 §4.3 #2: so that `E.Name` is never ambiguous.
            (Origin::Variant, _) | (_, Origin::Variant) => {
                variant_conflict(struct_name, enum_kind, earlier, later)
            }
            (Origin::Inherent { .. }, Origin::Inherent { .. }) => Diagnostic::error(format!(
                "the method `{name}` is declared twice on `{struct_name}`"
            ))
            .with_label(later.span, "duplicate method")
            .with_secondary(earlier.span, "first declared here"),
            (Origin::Derived(builtin), Origin::Inherent { .. } | Origin::Trait(_))
            | (Origin::Inherent { .. } | Origin::Trait(_), Origin::Derived(builtin)) => {
                let (written, derived) = match later.origin {
                    Origin::Derived(_) => (earlier.span, later.span),
                    _ => (later.span, earlier.span),
                };
                let trait_name = builtin.name();
                Diagnostic::error(format!(
                    "`{name}` conflicts with `@derive({trait_name})` on `{struct_name}`"
                ))
                .with_label(written, format!("`{name}` written by hand"))
                .with_secondary(derived, format!("`{trait_name}` derives `{name}`"))
                .with_help(format!(
                    "either derive `{trait_name}` or write `{name}` in \
                     `impl {trait_name} for {struct_name} {{ ... }}`, not both"
                ))
            }
            _ => {
                let mut diag =
                    Diagnostic::error(format!("`{struct_name}` has two members named `{name}`"))
                        .with_label(later.span, self.describe(later, struct_name))
                        .with_secondary(earlier.span, self.describe(earlier, struct_name))
                        .with_note(
                            "the fields, methods, associated functions and trait methods of a \
                     struct share one namespace",
                        );
                match (earlier.origin, later.origin) {
                    (Origin::Default(id), Origin::Inherent { .. })
                    | (Origin::Inherent { .. }, Origin::Default(id)) => {
                        diag = diag.with_help(format!(
                            "move `{name}` into `impl {} for {struct_name} {{ ... }}` to \
                             override the default",
                            self.trait_name(id)
                        ));
                    }
                    (Origin::Required(id), Origin::Inherent { .. })
                    | (Origin::Inherent { .. }, Origin::Required(id)) => {
                        diag = diag.with_help(format!(
                            "move `{name}` into `impl {} for {struct_name} {{ ... }}`",
                            self.trait_name(id)
                        ));
                    }
                    (Origin::Field, _) | (_, Origin::Field) => {}
                    (Origin::Inherent { .. }, _) | (_, Origin::Inherent { .. }) => {}
                    _ => {
                        diag = diag.with_help(
                            "a struct cannot implement two traits that declare a method of \
                             the same name",
                        );
                    }
                }
                diag
            }
        }
    }

    /// How a member reads in a namespace diagnostic.
    fn describe(&self, member: &Member, struct_name: &str) -> String {
        let name = member.name.as_str();
        match member.origin {
            Origin::Field => format!("the field `{name}`"),
            Origin::Variant => format!("the variant `{name}`"),
            Origin::Derived(builtin) => format!("`@derive({})` defines `{name}`", builtin.name()),
            Origin::Inherent { has_receiver: true } => format!("the method `{name}`"),
            Origin::Inherent {
                has_receiver: false,
            } => {
                format!("the associated function `{name}`")
            }
            Origin::Trait(id) => format!(
                "`{name}` of `impl {} for {struct_name}`",
                self.trait_name(id)
            ),
            Origin::Default(id) => format!(
                "`impl {} for {struct_name}` adopts the default `{name}`",
                self.trait_name(id)
            ),
            Origin::Required(id) => format!(
                "`impl {} for {struct_name}` requires `{name}`",
                self.trait_name(id)
            ),
        }
    }
}

/// Formats a flat-namespace conflict between a variant/member and another
/// member of a `union` or `enum` (RFC-0008 §4.2 #4, RFC-0018 §4.3 #2).
fn variant_conflict(
    struct_name: &str,
    enum_kind: Option<ast::EnumKind>,
    earlier: &Member,
    later: &Member,
) -> Diagnostic {
    let name = later.name.as_str();
    let (variant, member) = match earlier.origin {
        Origin::Variant => (earlier.span, later.span),
        _ => (later.span, earlier.span),
    };
    let kind = enum_kind.unwrap_or(ast::EnumKind::Union);
    let kind_noun = kind.noun();
    let item_noun = kind.item_noun();
    Diagnostic::error(format!(
        "member `{name}` conflicts with {item_noun} `{name}` of {kind_noun} `{struct_name}`"
    ))
    .with_label(member, "the member is declared here")
    .with_secondary(variant, format!("the {item_noun} is declared here"))
}
