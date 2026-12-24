//! User-defined generics: generic functions and generic structs, implemented
//! by monomorphization (DESIGN §3.9, §4.4, §4.5).
//!
//! A generic declaration is kept as AST — a *template*. Every distinct tuple
//! of type arguments it is used with produces one *instance*: an ordinary
//! struct in the [`TypeTable`](crate::types::TypeTable), or an ordinary
//! [`FnSig`](crate::check::FnSig) plus a queued body. The body is checked like any other function,
//! with the type parameters bound to the concrete type arguments, so the HIR
//! both backends consume is entirely monomorphic: neither codegen knows that
//! generics exist.
//!
//! * Instances are memoized per `(template, type arguments)`.
//! * An item without trait bounds is a template: an operator applied to a
//!   `T` is checked once `T` is known, inside the instance, and every
//!   diagnostic raised there carries the instantiation stack
//!   (`in instantiation of `max<Point>``). An item with a bound is also
//!   checked once at its definition (DESIGN §3.11, see `traits.rs`), and its
//!   instances must satisfy the bounds.
//! * The methods of a generic class are instantiated lazily, on first call, so
//!   a method nobody calls costs nothing.
//! * Polymorphic recursion (`f<T>` calling `f<list<T>>`) cannot be
//!   monomorphized; it runs into a depth limit with a dedicated error.
//! * A template's signature (and a generic class's fields) are validated once
//!   at declaration, with the type parameters standing for "unknown"; its body
//!   is only checked through its instances, the way C++ checks templates.
//!
//! Instance names are spelled like source types (`max<int>`,
//! `Stack<list<int>>.push`); their symbols escape the punctuation with `.`,
//! which no identifier may contain, so they can never collide with a
//! non-generic symbol (see [`symbol_safe`]).

mod calls;
mod collect;
mod enums;
mod infer;
mod instantiate;

use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;

use typhoon_ast as ast;
use typhoon_diag::Span;

use crate::hir;
use crate::structs::Method;
use crate::symbols::symbol_safe;
use crate::types::{EnumId, Nominal, StructId, TypeId};

use infer::{count, shorten};

/// A generic function, or a method of one instance of a generic struct or enum.
pub(crate) struct FnTemplate {
    pub(crate) decl: Rc<ast::FnDecl>,
    /// The struct or enum instance a method belongs to; `None` for a free function.
    pub(crate) class: Option<Nominal>,
    /// The bindings of the enclosing type's type parameters.
    outer: Vec<(String, TypeId)>,
    /// The display name before type arguments: `max`, `Stack<int>.push`.
    name: String,
    /// The symbol before type arguments: `ty_user_max`.
    symbol: String,
    /// The signature was rejected; every use is silently an error.
    pub(crate) poisoned: bool,
    instances: HashMap<Vec<TypeId>, hir::FuncId>,
}

/// A generic struct.
pub(crate) struct StructTemplate {
    pub(crate) decl: Rc<ast::StructDecl>,
    /// Its methods and associated functions, from every `impl` block.
    pub(crate) methods: Vec<Method>,
    /// The declaration was rejected; every use is silently an error.
    pub(crate) poisoned: bool,
    instances: HashMap<Vec<TypeId>, StructId>,
}

/// A generic enum (RFC-0008 §4.2 #2).
pub(crate) struct EnumTemplate {
    pub(crate) decl: Rc<ast::EnumDecl>,
    /// Its methods and associated functions, from every `impl` block.
    pub(crate) methods: Vec<Method>,
    /// The declaration was rejected; every use is silently an error.
    pub(crate) poisoned: bool,
    pub(crate) instances: HashMap<Vec<TypeId>, EnumId>,
}

/// One frame of the instantiation stack.
#[derive(Debug, Clone)]
pub(crate) struct Frame {
    /// The instance, e.g. `max<Point>`.
    pub(crate) what: String,
    /// The use that required it.
    pub(crate) at: Span,
}

/// An instance whose body still has to be checked.
struct Pending {
    id: hir::FuncId,
    decl: Rc<ast::FnDecl>,
    env: Vec<(String, TypeId)>,
    stack: Vec<Frame>,
    checked: bool,
}

/// Everything the checker knows about generics.
#[derive(Default)]
pub(crate) struct Generics {
    /// Generic free functions by name, as indices into `templates`.
    fns: HashMap<String, usize>,
    pub(crate) templates: Vec<FnTemplate>,
    /// Method templates of generic struct and enum instances, created on first call.
    methods: HashMap<(Nominal, String), usize>,
    pub(crate) classes: HashMap<String, StructTemplate>,
    /// Generic classes in declaration order, so diagnostics are stable.
    pub(crate) class_order: Vec<String>,
    pub(crate) enums: HashMap<String, EnumTemplate>,
    /// Generic enums in declaration order, so diagnostics are stable.
    pub(crate) enum_order: Vec<String>,
    /// The template and type arguments every struct or enum instance came from.
    pub(crate) origins: HashMap<Nominal, (String, Vec<TypeId>)>,
    /// The type parameters in scope and what they stand for.
    pub(crate) env: Vec<(String, TypeId)>,
    /// The instantiation stack of the code being checked.
    pub(crate) stack: Vec<Frame>,
    pending: VecDeque<Pending>,
    /// Diagnostics already reported from generic code, so that a mistake in a
    /// template is reported once, not once per instance.
    seen: HashSet<(String, Option<Span>)>,
    /// Set while a template is validated at its declaration, and while a
    /// bounded item is checked at its definition (DESIGN §3.11).
    pub(crate) validating: bool,
    /// Every error reported so far, including suppressed duplicates.
    pub(crate) errors: usize,
    /// Instances created so far.
    pub(crate) count: usize,
    /// The must-use rule's view of generic code (RFC-0004 §4.5 #3).
    pub(crate) must_use: crate::must_use::MustUse,
    pub(crate) aug: crate::aug_assign::AugGenerics,
    /// Program-wide compile-time reflection budgets and coverage state
    /// (RFC-0016 §4.11 #4, §4.12 #2).
    pub(crate) reflect: crate::reflect::ProgramReflect,
}

/// What [`Generics::snapshot`] records, so that the definition-time check of
/// a bounded item leaves no instance behind (DESIGN §3.11).
///
/// `reflect.program_steps` is intentionally NOT rolled back so the
/// program-wide expansion budget stays strictly monotonic across definition
/// checks and concrete instantiations (RFC-0016 §4.12 #2).
pub(crate) struct GenericsMark {
    templates: usize,
    /// The queued bodies, set aside so that the check only drains its own.
    pending: VecDeque<Pending>,
    count: usize,
    poisoned_templates: Vec<bool>,
    poisoned_classes: Vec<(String, bool)>,
    poisoned_enums: Vec<(String, bool)>,
}

impl Generics {
    /// Records the current extent of the instance tables and sets the queued
    /// bodies aside.
    pub(crate) fn snapshot(&mut self) -> GenericsMark {
        GenericsMark {
            templates: self.templates.len(),
            pending: std::mem::take(&mut self.pending),
            count: self.count,
            poisoned_templates: self.templates.iter().map(|t| t.poisoned).collect(),
            poisoned_classes: self
                .classes
                .iter()
                .map(|(k, v)| (k.clone(), v.poisoned))
                .collect(),
            poisoned_enums: self
                .enums
                .iter()
                .map(|(k, v)| (k.clone(), v.poisoned))
                .collect(),
        }
    }

    /// Forgets every instance, method template and queued body created since
    /// `mark`; `sigs`, `classes` and `enums` are the sizes of the signature,
    /// class and enum tables at that point.
    pub(crate) fn restore(
        &mut self,
        mark: GenericsMark,
        sigs: usize,
        classes: usize,
        enums: usize,
    ) {
        let kept = |class: Nominal| match class {
            Nominal::Struct(id) => id.index() < classes,
            Nominal::Enum(id) => id.index() < enums,
        };
        self.templates.truncate(mark.templates);
        for (template, poisoned) in self.templates.iter_mut().zip(mark.poisoned_templates) {
            template.poisoned = poisoned;
            template.instances.retain(|_, id| id.index() < sigs);
        }
        self.methods
            .retain(|(class, _), index| kept(*class) && *index < mark.templates);
        for (key, poisoned) in mark.poisoned_classes {
            if let Some(template) = self.classes.get_mut(&key) {
                template.poisoned = poisoned;
                template.instances.retain(|_, id| id.index() < classes);
            }
        }
        for (key, poisoned) in mark.poisoned_enums {
            if let Some(template) = self.enums.get_mut(&key) {
                template.poisoned = poisoned;
                template.instances.retain(|_, id| id.index() < enums);
            }
        }
        self.origins.retain(|class, _| kept(*class));
        (self.pending, self.count) = (mark.pending, mark.count);
    }

    /// The record of reported diagnostics, which a pass whose diagnostics
    /// are discarded restores afterwards.
    pub(crate) fn report_state(&self) -> (HashSet<(String, Option<Span>)>, usize) {
        (self.seen.clone(), self.errors)
    }

    /// Restores what [`Generics::report_state`] returned.
    pub(crate) fn restore_report_state(&mut self, state: (HashSet<(String, Option<Span>)>, usize)) {
        (self.seen, self.errors) = state;
    }

    /// Whether `name` is a generic function.
    pub(crate) fn has_fn(&self, name: &str) -> bool {
        self.fns.contains_key(name)
    }

    /// Whether `name` is a generic class.
    pub(crate) fn has_class(&self, name: &str) -> bool {
        self.classes.contains_key(name)
    }

    /// Whether `name` is a generic enum.
    pub(crate) fn has_enum(&self, name: &str) -> bool {
        self.enums.contains_key(name)
    }

    /// Where the generic function, class or enum `name` is declared.
    pub(crate) fn name_span(&self, name: &str) -> Option<Span> {
        self.fns
            .get(name)
            .map(|t| self.templates[*t].decl.name.span)
            .or_else(|| self.classes.get(name).map(|c| c.decl.name.span))
            .or_else(|| self.enums.get(name).map(|e| e.decl.name.span))
    }
}

/// One parameter (or constructor field) a call's arguments are matched to.
pub(crate) struct Slot<'d> {
    pub(crate) name: &'d str,
    pub(crate) ty: Option<&'d ast::TypeExpr>,
}

/// A call site, for diagnostics.
pub(crate) struct Site<'s> {
    /// How the callee is named in diagnostics.
    pub(crate) display: &'s str,
    pub(crate) callee_span: Span,
    pub(crate) span: Span,
    /// A generated constructor, which is keyword-only.
    pub(crate) ctor: bool,
    /// For an associated function of a generic struct, the struct and the
    /// function: explicit type arguments go on the struct, `Name<T>.f(...)`.
    pub(crate) assoc: Option<(&'s str, &'s str)>,
}

impl Site<'_> {
    /// How to write the type arguments of this call explicitly, for a
    /// call whose `count` type arguments could not be inferred.
    fn explicit_args_help(&self, count: usize) -> String {
        let example = vec!["int"; count].join(", ");
        match self.assoc {
            Some((name, f)) => format!(
                "write the type arguments explicitly, e.g. `{name}<{example}>.{f}(...)`, \
                 or annotate the variable the result is stored in"
            ),
            None => format!(
                "write the type arguments explicitly, e.g. `{}<{example}>(...)`",
                self.display
            ),
        }
    }
}

/// One argument of a generic call, checked during inference.
pub(crate) struct CheckedArg {
    /// The slot it fills.
    slot: usize,
    value: hir::Expr,
    /// When its parameter type mentions a type parameter another argument
    /// fixed: that argument and what it fixed, to explain a mismatch.
    why: Option<(Span, String)>,
}

/// The arguments of a call after inference: the type arguments, and every
/// checked argument, in source order.
pub(crate) type Inferred = (Vec<TypeId>, Vec<CheckedArg>);

/// Binds each type parameter to "unknown", for declaration-time validation.
pub(crate) fn unknown_env(params: &[ast::GenericParam]) -> Vec<(String, TypeId)> {
    params
        .iter()
        .map(|p| (p.name.name.clone(), TypeId::ERROR))
        .collect()
}

/// Binds each type parameter to its type argument.
pub(crate) fn bind(params: &[ast::GenericParam], args: &[TypeId]) -> Vec<(String, TypeId)> {
    params
        .iter()
        .map(|p| p.name.name.clone())
        .zip(args.iter().copied())
        .collect()
}

pub(crate) use crate::types::is_builtin_type;

#[cfg(test)]
mod tests;
