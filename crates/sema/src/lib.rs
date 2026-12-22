//! `typhoon-sema` — name resolution, type checking and lowering to a typed IR.
//!
//! [`check_module`] takes the AST the parser produced and returns a typed
//! [`hir::Program`] — or `None` when the program does not type-check, in which
//! case every problem has been pushed into the [`Diagnostics`] sink
//! (DESIGN §6.1, §6.3).
//!
//! ```
//! use typhoon_diag::{Diagnostics, SourceMap};
//!
//! let src = "fn main() {\n    print(1 + 2);\n}\n";
//! let mut sources = SourceMap::new();
//! let file = sources.add("main.ty", src);
//! let mut diags = Diagnostics::new();
//! let module = typhoon_parser::parse_module(file, src, &mut diags);
//!
//! let program = typhoon_sema::check_module(&module, file, &mut diags).unwrap();
//! assert_eq!(program.function(program.main).symbol, "ty_user_main");
//! ```
//!
//! # What the checker enforces (M0/M1 subset)
//!
//! * every name resolves in the lexical scope of its block, every local is
//!   declared with `let` (or is a parameter or a loop variable) and is
//!   definitely assigned on every path that reads it (DESIGN §3.4, RFC-0003);
//! * a local's type is fixed by its declaration and never changes; a `let`
//!   binding is assigned at most once, only a `mut` one any number of times;
//! * there are no implicit conversions and no truthiness (DESIGN §3.6, §4.3);
//! * a function with a return type returns on every path;
//! * a struct constructor is called with keyword arguments only, naming every
//!   field that has no default exactly once (DESIGN §3.8);
//! * a `T | None` optional type is narrowed by `is None` before it is used as
//!   a `T`, and `|` only forms optional types `T | None`;
//! * a struct's `impl` blocks give it methods and associated functions, and
//!   every member of a struct has its own name (RFC-0001);
//! * generic functions and structs are monomorphized: every instance is
//!   checked with its type arguments substituted, and lowered to ordinary
//!   functions and structs (DESIGN §3.9, §4.5);
//! * a struct implements every trait it derives or has an `impl` block for,
//!   with the trait's signatures; a generic item with a trait bound is
//!   checked once at its definition, and its type arguments implement the
//!   bounds; an operator on a struct instance calls its dunder method
//!   (DESIGN §3.11);
//! * a dict key or a set element is hashable (`int`, `bool`, `str`, a flat
//!   tuple of those, or a struct implementing `Hash`), and `{}` / `set()` get
//!   their types from the context, like `[]` (DESIGN §3.10, §3.11, §4.1);
//! * features that parse but belong to a later milestone are rejected with
//!   one diagnostic each.

#![warn(missing_docs)]

mod assoc;
mod aug_assign;
mod bindings;
mod block_values;
mod builtin_args;
mod bytes_api;
mod chain;
mod check;
mod collections;
mod comp;
mod consts;
mod dump;
mod dunder;
mod enums;
mod exprs;
mod ffi;
mod generics;
pub mod hir;
mod matching;
mod modules;
mod must_use;
mod narrow;
mod optional;
mod protocols;
mod reflect;
mod result;
mod result_api;
mod stdlib;
mod str_api;
mod structs;
mod symbols;
mod traits;
pub mod types;

use std::collections::HashSet;
use std::rc::Rc;

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Diagnostics, FileId, Span};
use typhoon_std_sources::StdSources;

use crate::bindings::Binding;
use crate::check::{Checker, ConstEntry, ConstValue, FnSig, FnState, ParamSig, StructEntry};
use crate::modules::{ImportMode, ModuleId, Modules, Qualify, UNRESOLVED};
use crate::structs::{TypeDecl, TypeDef};
use crate::types::{FieldInfo, Nominal, StructPath, Type, TypeId};

pub use dump::dump_program;
#[doc(hidden)]
pub use matching::{ArmByArm, arm_by_arm};
pub use symbols::mangle;
pub(crate) use symbols::method_symbol;

/// Type-checks a parsed module and lowers it to the typed IR.
///
/// Returns `None` when the module contains errors; in that case the
/// diagnostics describing them have been pushed into `diags`. `file` must be
/// the [`FileId`] the module was parsed from, so that synthesized diagnostics
/// point at the right file.
///
/// The module is checked on its own: an `import` in it reports that no
/// module is loaded (RFC-0005 §4.6 #2).
pub fn check_module(
    module: &ast::Module,
    file: FileId,
    diags: &mut Diagnostics,
) -> Option<hir::Program> {
    let parsed = ast::ParsedModule {
        path: "main".to_string(),
        is_entry: true,
        is_std: false,
        native_only: false,
        file,
        module: module.clone(),
        submodules: Vec::new(),
    };
    check_modules(
        &[parsed],
        ImportMode::SingleFile,
        StdSources::production(),
        diags,
    )
}

/// Type-checks a whole program, the modules the loader produced in load
/// order (dependencies first, the entry module last), and lowers it to one
/// typed IR (RFC-0005 §4.6 #2).
///
/// Returns `None` when the program contains errors, as [`check_module`]
/// does. Items of the entry module keep their bare symbols; those of a
/// module `a.b` are qualified as `a$b$Name` (RFC-0005 §4.6 #3).
pub fn check_program(
    modules: &[ast::ParsedModule],
    diags: &mut Diagnostics,
) -> Option<hir::Program> {
    check_program_with_std_sources(modules, StdSources::production(), diags)
}

/// Like [`check_program`], consulting an explicit [`StdSources`] table
/// (RFC-0012 §4.9 #1).
pub fn check_program_with_std_sources(
    modules: &[ast::ParsedModule],
    std_sources: StdSources,
    diags: &mut Diagnostics,
) -> Option<hir::Program> {
    check_modules(modules, ImportMode::Program, std_sources, diags)
}

/// Type-checks a single-file program loaded via
/// `typhoon_loader::load_single_source` (RFC-0012 §4.7 #2).
///
/// Non-`std` imports left [`ast::ImportKind::Unresolved`] by the loader are
/// reported with the single-file diagnostic in source order alongside type
/// errors.
pub fn check_program_single_file(
    modules: &[ast::ParsedModule],
    diags: &mut Diagnostics,
) -> Option<hir::Program> {
    check_program_single_file_with_std_sources(modules, StdSources::production(), diags)
}

/// Like [`check_program_single_file`], consulting an explicit [`StdSources`]
/// table (RFC-0012 §4.9 #1).
pub fn check_program_single_file_with_std_sources(
    modules: &[ast::ParsedModule],
    std_sources: StdSources,
    diags: &mut Diagnostics,
) -> Option<hir::Program> {
    check_modules(modules, ImportMode::SingleFile, std_sources, diags)
}

/// Runs `check_program_with_std_sources` and also returns the `is_std`
/// deferred reflection branch-coverage report (RFC-0016 §4.11 #4).
#[cfg(test)]
pub(crate) fn check_program_with_reflect_coverage(
    modules: &[ast::ParsedModule],
    std_sources: StdSources,
    diags: &mut Diagnostics,
) -> (Option<hir::Program>, reflect::StdReflectCoverage) {
    let mut coverage = reflect::StdReflectCoverage::default();
    let program = check_modules_with_coverage(
        modules,
        ImportMode::Program,
        std_sources,
        diags,
        Some(&mut coverage),
    );
    (program, coverage)
}

fn check_modules(
    modules: &[ast::ParsedModule],
    mode: ImportMode,
    std_sources: StdSources,
    diags: &mut Diagnostics,
) -> Option<hir::Program> {
    #[cfg(test)]
    {
        check_modules_with_coverage(modules, mode, std_sources, diags, None)
    }
    #[cfg(not(test))]
    {
        check_modules_inner(modules, mode, std_sources, diags)
    }
}

#[cfg(test)]
fn check_modules_with_coverage(
    modules: &[ast::ParsedModule],
    mode: ImportMode,
    std_sources: StdSources,
    diags: &mut Diagnostics,
    coverage: Option<&mut reflect::StdReflectCoverage>,
) -> Option<hir::Program> {
    let (program, report) = check_modules_run(modules, mode, std_sources, diags);
    if let Some(out) = coverage {
        *out = report;
    }
    program
}

#[cfg(not(test))]
fn check_modules_inner(
    modules: &[ast::ParsedModule],
    mode: ImportMode,
    std_sources: StdSources,
    diags: &mut Diagnostics,
) -> Option<hir::Program> {
    check_modules_run(modules, mode, std_sources, diags).0
}

fn check_modules_run(
    modules: &[ast::ParsedModule],
    mode: ImportMode,
    std_sources: StdSources,
    diags: &mut Diagnostics,
) -> (Option<hir::Program>, CheckReflectReport) {
    let errors_before = diags.iter().filter(|d| d.is_error()).count();
    let mut checker = Checker::new(diags, std_sources);
    checker.modules = Modules::new(modules);
    checker.poisoned.insert(UNRESOLVED.to_string());
    // What every import binds, then every qualified name rewritten into the
    // key of its item (RFC-0005 §4.3); the checker sees the items of all
    // modules as one list, in load order.
    checker.bind_imports(modules, mode);
    checker.check_std_invariants(modules);
    let entry = checker.modules.entry();
    let entry_file = modules.get(entry.0 as usize).map_or(FileId(0), |m| m.file);
    let module = qualify_program_modules(&mut checker, modules, entry_file);
    let module = &module;
    // Diagnostics about the program as a whole point at the start of the
    // entry file.
    let whole_file = Span::new(entry_file, 0, 0);

    // Trait names first, so that `impl Trait for S` and `@derive(...)`
    // resolve; then every struct and enum gathers its `impl` blocks
    // (RFC-0001, RFC-0008 §4.2 #4).
    checker.register_traits(module);
    checker.check_reserved_names(module);
    let structs = checker.lower_types(module);

    let fn_decls = checker.collect_items(module, &structs);
    // Trait conformance of every struct, and the derived `Eq` / `Ord` /
    // `Hash` / `Repr` methods; then the definition-time check of every trait
    // default and every generic item with a bound (DESIGN §3.11).
    checker.check_conformance(&structs);
    checker.check_definitions();
    // The definition-time must-use judgement of the unbounded generic items
    // (RFC-0004 §4.5 #3).
    checker.check_template_must_use();
    let mut functions = Vec::with_capacity(fn_decls.len());
    for (id, decl) in fn_decls.iter().enumerate() {
        functions.push(checker.check_function(decl, hir::FuncId(id as u32)));
    }
    // The instances of generic functions and methods requested so far, and
    // the ones those request in turn (DESIGN §4.5).
    checker.check_instances(&mut functions);
    // Every struct or enum used as a dict key or a set element gets the probe
    // function (or missing-key `__repr__`) codegen calls (DESIGN §3.11,
    // RFC-0008 §4.6 #3); building it may instantiate a derived method or a
    // nested table key in turn.
    let mut seen_keys = HashSet::new();
    register_all_key_protocols(&mut checker, &mut seen_keys, &mut functions, whole_file);
    let main = checker.check_entry_point(&fn_decls, whole_file);
    // The `Repr` of the error type of a `main` returning `Result` may be a
    // derived or generic method still to build — and its body may introduce
    // another key type.
    checker.check_instances(&mut functions);
    register_all_key_protocols(&mut checker, &mut seen_keys, &mut functions, whole_file);
    finish_checked_program(checker, functions, main, errors_before)
}

fn register_all_key_protocols(
    checker: &mut Checker<'_>,
    seen_keys: &mut HashSet<crate::types::Nominal>,
    functions: &mut Vec<hir::Function>,
    whole_file: Span,
) {
    loop {
        checker.modules.exempt = true;
        let added = checker.register_class_keys(seen_keys, whole_file);
        checker.modules.exempt = false;
        if !added {
            break;
        }
        checker.check_instances(functions);
    }
}

fn finish_checked_program(
    mut checker: Checker<'_>,
    functions: Vec<hir::Function>,
    main: Option<hir::FuncId>,
    errors_before: usize,
) -> (Option<hir::Program>, CheckReflectReport) {
    checker.types.set_display_module("");
    #[cfg(test)]
    let report = reflect::StdReflectCoverage {
        deferred: std::mem::take(&mut checker.generics.reflect.std_deferred_arms),
        entered: std::mem::take(&mut checker.generics.reflect.std_entered_arms),
    };
    #[cfg(not(test))]
    let report = ();
    let types = checker.types.clone();
    let protocols = checker.protocols();
    let links = std::mem::take(&mut checker.ffi.links);
    let native_only_uses = take_sorted_native_only_uses(&mut checker);
    let errors_after = checker.diags.iter().filter(|d| d.is_error()).count();
    if errors_after > errors_before {
        return (None, report);
    }
    let Some(main) = main else {
        return (None, report);
    };
    (
        Some(hir::Program {
            types,
            functions,
            main,
            protocols,
            links,
            native_only_uses,
        }),
        report,
    )
}

#[cfg(test)]
type CheckReflectReport = reflect::StdReflectCoverage;
#[cfg(not(test))]
type CheckReflectReport = ();

/// Qualifies every module in load order, checks public interfaces, and flattens
/// all items into one program-wide AST module (RFC-0005 §4.3).
fn qualify_program_modules(
    checker: &mut Checker<'_>,
    modules: &[ast::ParsedModule],
    entry_file: FileId,
) -> ast::Module {
    let mut all = Vec::new();
    for (index, parsed) in modules.iter().enumerate() {
        let module = ModuleId(index as u32);
        let mut tree = parsed.module.clone();
        checker.display_module(module);
        Qualify::new(checker, module).module(&mut tree);
        checker.check_interfaces(module, &tree.items);
        all.extend(tree.items);
    }
    ast::Module {
        imports: Vec::new(),
        items: all,
        span: Span::new(entry_file, 0, 0),
    }
}

/// Returns recorded native-only uses sorted deterministically by
/// `(module_index, span.start, span.end)` (RFC-0012 §4.6 #3).
///
/// [`Ffi::record_native_only`] already deduplicates by source span, so every
/// key is unique and an unstable sort produces the exact same order without
/// pulling in a stable-sort monomorphization.
fn take_sorted_native_only_uses(checker: &mut Checker<'_>) -> Vec<hir::NativeOnlyUse> {
    let mut keyed: Vec<((u32, u32, u32), hir::NativeOnlyUse)> =
        std::mem::take(&mut checker.ffi.native_only_uses)
            .into_iter()
            .map(|u| {
                (
                    (checker.modules.of_span(u.span).0, u.span.start, u.span.end),
                    u,
                )
            })
            .collect();
    keyed.sort_unstable_by_key(|(key, _)| *key);
    keyed.into_iter().map(|(_, u)| u).collect()
}

impl<'a> Checker<'a> {
    /// First pass: collect structs, enums, constants and function
    /// signatures, so that every declaration may refer to every other one in
    /// any order.
    ///
    /// The order matters: struct and enum *names* come first so that fields
    /// and signatures may mention types declared later (and the type itself,
    /// which is what makes `Node | None` trees possible); constants next,
    /// because a field default may use one; then field and payload types;
    /// then the signatures of free functions, then of the methods and
    /// associated functions of every struct and enum, in the order their
    /// bodies are checked. Last, every enum's layout is frozen (RFC-0008
    /// §4.2 #3).
    fn collect_items<'m>(
        &mut self,
        module: &'m ast::Module,
        structs: &'m [TypeDef],
    ) -> Vec<&'m ast::FnDecl> {
        for def in structs {
            match &def.decl {
                TypeDecl::Struct(decl) => self.collect_struct_name(decl, def),
                TypeDecl::Enum(decl) => self.collect_enum_name(decl, def),
            }
        }
        for item in &module.items {
            if let ast::Item::Extern(decl) = item {
                self.collect_extern(decl);
            }
        }
        for item in &module.items {
            if let ast::Item::Const(decl) = item {
                self.collect_const(decl);
            }
        }
        self.validate_traits();
        for def in structs {
            self.collect_struct_traits(def);
        }
        self.validate_generic_classes();
        self.validate_generic_enums();
        for def in structs {
            match &def.decl {
                TypeDecl::Struct(decl) => self.collect_struct_fields(decl),
                TypeDecl::Enum(decl) => self.collect_enum_variants(decl),
            }
        }

        // `structs` holds the struct items in module order, so the functions
        // of each struct are numbered where the struct is declared.
        let mut decls: Vec<&'m ast::FnDecl> = Vec::new();
        let mut defs = structs.iter();
        for item in &module.items {
            match item {
                ast::Item::Fn(decl) if !decl.generics.is_empty() => self.collect_generic_fn(decl),
                ast::Item::Fn(decl) => {
                    if self.collect_fn(decl, hir::FuncId(decls.len() as u32), None) {
                        decls.push(decl);
                    }
                }
                ast::Item::Struct(_) | ast::Item::Enum(_) => {
                    if let Some(def) = defs.next() {
                        self.collect_methods(def, &mut decls);
                    }
                }
                ast::Item::Impl(_)
                | ast::Item::Const(_)
                | ast::Item::Trait(_)
                | ast::Item::Extern(_) => {}
            }
        }
        self.types.freeze_layouts();
        decls
    }

    /// Records the signatures of the methods and associated functions of a
    /// non-generic struct or enum; a generic one's are instantiated on first
    /// use.
    fn collect_methods<'m>(&mut self, def: &'m TypeDef, decls: &mut Vec<&'m ast::FnDecl>) {
        if !def.decl.generics().is_empty() {
            return;
        }
        let Some(class) = self.nominal_by_key(&self.decl_key(def.decl.name())) else {
            return;
        };
        for method in &def.methods {
            if self.collect_fn(&method.decl, hir::FuncId(decls.len() as u32), Some(class)) {
                decls.push(&method.decl);
            }
        }
    }

    /// Registers a struct name, before any field type is resolved.
    fn collect_struct_name(&mut self, decl: &Rc<ast::StructDecl>, def: &TypeDef) {
        if !decl.generics.is_empty() {
            self.collect_generic_class(decl, &def.methods);
            return;
        }
        // A repeated struct name is reported too: `duplicate_name` knows the
        // structs registered so far.
        let key = self.decl_key(&decl.name);
        if self.duplicate_name(&key, decl.name.span) {
            self.poisoned.insert(key);
            return;
        }
        let module = self.modules.path_of_key(&key).to_string();
        let (id, _) = self.types.declare_struct(StructPath {
            module,
            base: decl.name.name.clone(),
            args: Vec::new(),
        });
        self.classes.insert(
            key,
            StructEntry {
                id,
                name_span: decl.name.span,
                defaults: Vec::new(),
            },
        );
    }

    /// Resolves the field types and constant defaults of a struct (DESIGN §3.8).
    fn collect_struct_fields(&mut self, decl: &ast::StructDecl) {
        let key = self.decl_key(&decl.name);
        let Some(id) = self.classes.get(&key).map(|c| c.id) else {
            return;
        };
        self.display_from(decl.name.span);
        let mut fields: Vec<FieldInfo> = Vec::with_capacity(decl.fields.len());
        let mut defaults: Vec<Option<ConstValue>> = Vec::with_capacity(decl.fields.len());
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
                Some(expr) => {
                    let value = self.eval_const(expr);
                    match value {
                        Some(value) if !self.assignable(ty, value.ty()) => {
                            self.mismatch(expr.span, ty, value.ty());
                            None
                        }
                        other => other,
                    }
                }
                None => None,
            };
            fields.push(FieldInfo {
                name: field.name.name.clone(),
                ty,
            });
            defaults.push(default);
        }
        self.types.set_fields(id, fields);
        self.defaults_by_struct.insert(id, defaults.clone());
        if let Some(entry) = self.classes.get_mut(&key) {
            entry.defaults = defaults;
        }
    }

    fn collect_const(&mut self, decl: &ast::ConstDecl) {
        let key = self.decl_key(&decl.name);
        self.display_from(decl.name.span);
        let declared = self.resolve_type(&decl.ty);
        let Some(value) = self.eval_const(&decl.value) else {
            self.poisoned.insert(key);
            return;
        };
        if declared != TypeId::ERROR
            && !matches!(self.types.get(declared), Type::Optional(_))
            && value.ty() != declared
        {
            self.mismatch(decl.value.span, declared, value.ty());
            self.poisoned.insert(key);
            return;
        }
        if declared == TypeId::ERROR {
            self.poisoned.insert(key);
            return;
        }
        if self.duplicate_name(&key, decl.name.span) {
            return;
        }
        self.consts.insert(
            key,
            ConstEntry {
                value,
                span: decl.name.span,
            },
        );
    }

    /// Records the signature of `decl`, returning whether its body should be
    /// checked. `class` is `Some` for a function of an `impl` block: a method
    /// when its first parameter is the untyped `self` receiver (DESIGN §3.8),
    /// an associated function otherwise (RFC-0001).
    fn collect_fn(&mut self, decl: &ast::FnDecl, id: hir::FuncId, class: Option<Nominal>) -> bool {
        // Generic free functions never get here; a method takes the type
        // parameters of its struct, never its own (DESIGN §3.9).
        if !decl.generics.is_empty() {
            self.reject_generic_method(decl);
            return false;
        }
        self.display_from(decl.name.span);
        let key = self.decl_key(&decl.name);
        let Some((qualified, symbol)) = self.fn_names(decl, id, class, &key) else {
            return false;
        };

        // `Self` names the struct inside its `impl` blocks (DESIGN §3.11).
        let self_ty = class.map(|class| self.types.nominal_ty(class));
        if let Some(ty) = self_ty {
            self.generics.env.push(("Self".to_string(), ty));
        }
        let mut params = Vec::with_capacity(decl.params.len());
        let mut seen: Vec<&str> = Vec::new();
        for param in &decl.params {
            let ty = match (&param.ty, param.is_self, class) {
                // `self` is never annotated; its type is the enclosing struct.
                (None, true, Some(class)) => self.types.nominal_ty(class),
                (Some(ty), _, _) => self.resolve_type(ty),
                // The parser already reported the missing annotation.
                _ => TypeId::ERROR,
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
            let default = match &param.default {
                Some(expr) => {
                    let value = self.eval_const(expr);
                    match value {
                        Some(value) if !self.assignable(ty, value.ty()) => {
                            self.mismatch(expr.span, ty, value.ty());
                            None
                        }
                        other => other,
                    }
                }
                None => None,
            };
            params.push(ParamSig {
                name: param.name.name.clone(),
                ty,
                span: param.name.span,
                default,
            });
        }
        // A parameter without a default may not follow one with a default.
        if let Some(first_default) = params.iter().position(|p| p.default.is_some())
            && let Some(bad) = params
                .iter()
                .skip(first_default)
                .find(|p| p.default.is_none())
        {
            let span = bad.span;
            let name = bad.name.clone();
            self.error(
                Diagnostic::error(format!(
                    "parameter `{name}` has no default but follows one that has"
                ))
                .with_label(span, "add a default, or move this parameter earlier"),
            );
        }

        let ret = match &decl.ret {
            Some(ty) => self.resolve_type(ty),
            None => TypeId::UNIT,
        };
        if self_ty.is_some() {
            self.generics.env.pop();
        }
        self.sigs.push(FnSig {
            name: qualified,
            symbol,
            params,
            ret,
            name_span: decl.name.span,
            self_ty,
            has_receiver: decl.is_method(),
        });
        if class.is_none() {
            self.fn_index.insert(key, id);
        }
        true
    }

    /// Reports `self` on a function outside an `impl` block.
    pub(crate) fn self_outside_impl(&mut self, decl: &ast::FnDecl) {
        self.error(
            Diagnostic::error("`self` is only allowed on a method of a struct")
                .with_label(decl.params[0].span, "not inside an `impl` block")
                .with_help("declare this function in an `impl Name { ... }` block"),
        );
    }

    /// Reports a name that is already taken by a function or a constant.
    fn duplicate_name(&mut self, name: &str, span: Span) -> bool {
        let previous = self
            .fn_index
            .get(name)
            .map(|id| self.sigs[id.index()].name_span)
            .or_else(|| self.consts.get(name).map(|c| c.span))
            .or_else(|| self.classes.get(name).map(|c| c.name_span))
            .or_else(|| self.enums.by_key.get(name).map(|e| e.name_span))
            .or_else(|| self.ffi.block_span(name))
            .or_else(|| self.generics.name_span(name))
            .or_else(|| self.trait_name_span(name))
            // A builtin trait is named bare in every module.
            .or_else(|| {
                self.trait_name_span(modules::bare(name))
                    .filter(|s| s.is_dummy())
            });
        match previous {
            // A builtin trait has no definition to point at (DESIGN §3.11).
            Some(previous) if previous.is_dummy() => {
                let name = modules::display_key(name, self.modules.path_of_key(name));
                self.error(
                    Diagnostic::error(format!("`{name}` is the name of a builtin trait"))
                        .with_label(span, "pick another name")
                        .with_note("see DESIGN.md section 3.11"),
                );
                true
            }
            Some(previous) => {
                let name = modules::display_key(name, self.modules.path_of_key(name));
                self.error(
                    Diagnostic::error(format!("the name `{name}` is defined multiple times"))
                        .with_label(span, format!("`{name}` redefined here"))
                        .with_secondary(previous, "previous definition here"),
                );
                true
            }
            None => false,
        }
    }

    /// Second pass: check one function body.
    fn check_function(&mut self, decl: &ast::FnDecl, id: hir::FuncId) -> hir::Function {
        self.display_from(decl.span);
        let sig = &self.sigs[id.index()];
        let own = self.modules.qualifier(self.module_of(decl.span));
        let module = own.to_string();
        let shown = modules::strip_qualifier(&sig.name, own);
        self.fn_state = FnState::new(shown, sig.ret);
        self.fn_state.ret_span = decl.ret.as_ref().map(|ty| ty.span);
        self.fn_state.is_main = self.fn_index.get("main") == Some(&id);
        // A copy of a trait default that failed its own check would only
        // repeat those diagnostics (DESIGN §3.11).
        if self.is_poisoned_default(decl) {
            return hir::Function {
                name: self.sigs[id.index()].name.clone(),
                symbol: self.sigs[id.index()].symbol.clone(),
                module,
                params: Vec::new(),
                ret: self.fn_state.ret_ty,
                locals: Vec::new(),
                body: hir::Block::default(),
                span: decl.span,
                tree_slots: 0,
            };
        }
        let self_ty = self.sigs[id.index()].self_ty;
        if let Some(ty) = self_ty {
            self.generics.env.push(("Self".to_string(), ty));
        }

        // Parameters are assigned on entry; only a `mut` one may be assigned
        // again (RFC-0003 §4.3 #2).
        let params: Vec<(String, TypeId, Span, Binding)> = self.sigs[id.index()]
            .params
            .iter()
            .enumerate()
            .map(|(index, p)| {
                let binding = Binding::param(decl.params.get(index));
                (p.name.clone(), p.ty, p.span, binding)
            })
            .collect();
        let param_ids = params
            .iter()
            .map(|(name, ty, span, binding)| self.declare_local(name, *ty, *span, *binding, true))
            .collect();

        // RFC-0015 §4.5 #6: the body's value is the function's result.
        let checked = self.check_block_in(&decl.body, self.body_context());
        let body = self.finish_body(&decl.name, checked);
        if self_ty.is_some() {
            self.generics.env.pop();
        }

        hir::Function {
            name: self.sigs[id.index()].name.clone(),
            symbol: self.sigs[id.index()].symbol.clone(),
            module,
            params: param_ids,
            ret: self.fn_state.ret_ty,
            locals: std::mem::take(&mut self.fn_state.locals),
            body,
            span: decl.span,
            tree_slots: self.fn_state.tree_slots,
        }
    }

    /// Checks the `fn main() {}` entry point (DESIGN §3.3).
    fn check_entry_point(
        &mut self,
        decls: &[&ast::FnDecl],
        whole_file: Span,
    ) -> Option<hir::FuncId> {
        let Some(id) = self.fn_index.get("main").copied() else {
            self.error(
                Diagnostic::error("this program has no `main` function")
                    .with_label(whole_file, "this file declares no entry point")
                    .with_help("add `fn main() {}` as the entry point")
                    .with_note("every program needs an entry point, see DESIGN.md section 3.3"),
            );
            return None;
        };
        let decl = decls[id.index()];
        if let Some(param) = decl.params.first() {
            self.error(
                Diagnostic::error("`main` must not take parameters")
                    .with_label(param.span, "unexpected parameter"),
            );
        }
        if let Some(ret) = &decl.ret {
            self.check_main_return(self.sigs[id.index()].ret, ret.span);
        }
        Some(id)
    }
}
