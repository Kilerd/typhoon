//! Modules, imports and visibility (RFC-0005 §4.2–§4.5).
//!
//! The checker sees a program as one list of items, the items of every module
//! in load order (§4.2 #7), and keeps one program-wide table per kind of
//! item. What keeps the modules apart is the *key* every top-level item is
//! registered under: its bare name in the entry module, `a.b.Name` in module
//! `a.b`. A `.` never occurs in an identifier, so keys of different modules
//! never collide, and the entry module's keys are the names a single-file
//! program has always used.
//!
//! A name is looked up in the module of the file it is written in
//! ([`Checker::key_of`]): the module's own items and its item imports. That
//! is the whole of §4.3 #6: the body of a trait default copied into another
//! module's struct, or of a template instantiated from another module, keeps
//! the spans of the file it was written in, so its names resolve there.
//!
//! Before the checker runs, each module's syntax tree is rewritten by
//! [`qualify`]: a qualified name `alias.Item` (§4.3 #5) becomes a plain name
//! whose text is the item's key, once the item is found and found visible.
//! What reaches the checker is therefore a single-segment name everywhere.
//!
//! * [`imports`]: what each `import` binds, and the namespace rules of §4.3
//!   #1–#2;
//! * [`qualify`]: the rewrite of qualified names and the rules on module
//!   aliases (§4.3 #4, #5);
//! * [`interface`]: no private type in a public interface (§4.4 #4);
//! * [`visibility`]: who may call a method (§4.4 #2);
//! * [`coherence`]: where an `impl` may be written (§4.5).

mod coherence;
mod imports;
mod interface;
mod qualify;
mod qualify_native_only;
mod qualify_reflect;
mod std_diag;
mod visibility;

pub(crate) use imports::ImportMode;
pub(crate) use qualify::Qualify;
pub(crate) use std_diag::STD_INTERNAL_NOTE;

use std::collections::{HashMap, HashSet};

use typhoon_ast as ast;
use typhoon_diag::{FileId, Span};
use typhoon_std_sources::StdSources;

use crate::check::Checker;
use crate::traits::{Builtin, TraitId};
use crate::types::{StructPath, TypeId};

/// The text of a name whose import failed: it is poisoned, so every use of it
/// is silent. Not an identifier, so no source name can spell it.
pub(crate) const UNRESOLVED: &str = "{unresolved}";

/// A handle to one module of the program, its index in load order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ModuleId(pub(crate) u32);

impl ModuleId {
    fn index(self) -> usize {
        self.0 as usize
    }
}

/// What kind of item a top-level name declares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ItemKind {
    Fn,
    Struct,
    Enum(ast::EnumKind),
    Trait,
    Const,
    Type,
    Extern,
}

impl ItemKind {
    /// How a diagnostic calls it: ``function `f` is private``.
    pub(crate) fn noun(self) -> &'static str {
        match self {
            ItemKind::Fn => "function",
            ItemKind::Struct => "struct",
            ItemKind::Enum(kind) => kind.noun(),
            ItemKind::Trait => "trait",
            ItemKind::Const => "constant",
            ItemKind::Type => "type",
            ItemKind::Extern => "extern block",
        }
    }
}

/// A top-level item a module declares.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ItemInfo {
    pub(crate) kind: ItemKind,
    pub(crate) is_pub: bool,
    /// The span of its name.
    pub(crate) span: Span,
}

/// What an `import` binds in the importing module (§4.3 #2).
#[derive(Debug, Clone)]
pub(crate) enum Binding {
    /// A module alias: not a value, only the base of a qualified name.
    Module { module: ModuleId, span: Span },
    /// An imported item, by its key.
    Item { key: String, span: Span },
    /// An import that names nothing; it was reported, and its uses are
    /// silent.
    Poisoned { span: Span },
}

impl Binding {
    /// The span of the name the import binds.
    pub(crate) fn span(&self) -> Span {
        match self {
            Binding::Module { span, .. }
            | Binding::Item { span, .. }
            | Binding::Poisoned { span } => *span,
        }
    }
}

/// One module of the program.
pub(crate) struct ModuleInfo {
    /// The dotted path, `geo.shapes`; the entry file's stem for the entry.
    pub(crate) path: String,
    pub(crate) is_entry: bool,
    /// Whether this module is a built-in standard library module (source or
    /// virtual, RFC-0012 §4.2 #7).
    pub(crate) is_std: bool,
    /// Whether this `std` module is native-only (`Targets::NativeOnly`,
    /// RFC-0012 §4.2 #7, §4.6 #1).
    pub(crate) native_only: bool,
    /// The top-level items it declares, by name; the first of a repeated
    /// name (the repeat is reported with the item tables).
    pub(crate) items: HashMap<String, ItemInfo>,
    /// What its imports bind, by bound name.
    pub(crate) bindings: HashMap<String, Binding>,
    /// The written path of each import, by bound name, for the help that
    /// points at where an import binding comes from (§4.3 #2).
    pub(crate) imported_from: HashMap<String, String>,
    /// The module files directly below it.
    pub(crate) submodules: Vec<String>,
}

/// Every module of the program, and the file each was parsed from.
#[derive(Default)]
pub(crate) struct Modules {
    list: Vec<ModuleInfo>,
    by_file: HashMap<FileId, ModuleId>,
    by_path: HashMap<String, ModuleId>,
    entry: Option<ModuleId>,
    /// The methods not every module may call, by the span of their name.
    pub(crate) members: HashMap<Span, visibility::Member>,
    /// The `(use, declaration)` pairs reported as invisible, so that a
    /// builtin dispatching twice at one site reports once.
    pub(crate) reported: HashSet<(Span, Span)>,
    /// Set while the compiler itself calls methods, as the `key not found`
    /// message of a dict does (§4.4 #2).
    pub(crate) exempt: bool,
    /// For each non-entry module, the span of the entry module's `import`
    /// through which it is first reached (RFC-0007 §4.10 #2).
    entry_imports: HashMap<ModuleId, Span>,
}

impl Modules {
    /// The module table of `modules`, given in load order, with the items
    /// each one declares; imports are bound by [`Checker::bind_imports`].
    pub(crate) fn new(modules: &[ast::ParsedModule]) -> Modules {
        let mut table = Modules::default();
        for (index, parsed) in modules.iter().enumerate() {
            let id = ModuleId(index as u32);
            let mut items = HashMap::new();
            for item in &parsed.module.items {
                let (kind, is_pub) = match item {
                    ast::Item::Fn(d) => (ItemKind::Fn, d.is_pub),
                    ast::Item::Struct(d) => (ItemKind::Struct, d.is_pub),
                    ast::Item::Enum(d) => (ItemKind::Enum(d.kind), d.is_pub),
                    ast::Item::Trait(d) => (ItemKind::Trait, d.is_pub),
                    ast::Item::Const(d) => (ItemKind::Const, d.is_pub),
                    ast::Item::Extern(d) => (ItemKind::Extern, d.is_pub),
                    ast::Item::Impl(_) => continue,
                };
                let name = item.name();
                items.entry(name.name.clone()).or_insert(ItemInfo {
                    kind,
                    is_pub,
                    span: name.span,
                });
            }
            let mut submodules = parsed.submodules.clone();
            if parsed.is_std {
                for &vmod in crate::stdlib::STD_MODULES {
                    if let Some(child) = vmod
                        .strip_prefix(&parsed.path)
                        .and_then(|rest| rest.strip_prefix('.'))
                        && !child.contains('.')
                    {
                        submodules.push(child.to_string());
                    }
                }
                submodules.sort();
                submodules.dedup();
            }
            table.list.push(ModuleInfo {
                path: parsed.path.clone(),
                is_entry: parsed.is_entry,
                is_std: parsed.is_std,
                native_only: parsed.native_only,
                items,
                bindings: HashMap::new(),
                imported_from: HashMap::new(),
                submodules,
            });
            table.by_file.insert(parsed.file, id);
            if parsed.is_entry {
                table.entry.get_or_insert(id);
            } else {
                table.by_path.insert(parsed.path.clone(), id);
            }
        }
        table
    }

    /// The module behind `id`.
    pub(crate) fn get(&self, id: ModuleId) -> &ModuleInfo {
        &self.list[id.index()]
    }

    /// Every registered module in the program.
    pub(crate) fn iter(&self) -> impl Iterator<Item = &ModuleInfo> {
        self.list.iter()
    }

    fn get_mut(&mut self, id: ModuleId) -> &mut ModuleInfo {
        &mut self.list[id.index()]
    }

    /// The entry module; the first module when none is marked, which only a
    /// hand-built table can be.
    pub(crate) fn entry(&self) -> ModuleId {
        self.entry.unwrap_or(ModuleId(0))
    }

    /// The non-entry module at `path`.
    pub(crate) fn by_path(&self, path: &str) -> Option<ModuleId> {
        self.by_path.get(path).copied()
    }

    /// Registers a virtual standard library module (RFC-0006 §4.7 #3), or
    /// returns the existing [`ModuleId`] if it was already registered.
    pub(crate) fn register_std_module(&mut self, path: &str, std_sources: StdSources) -> ModuleId {
        if let Some(id) = self.by_path.get(path).copied() {
            return id;
        }
        let id = ModuleId(self.list.len() as u32);
        let mut items = HashMap::new();
        for item in crate::stdlib::module_items(path) {
            let kind = match item.kind {
                crate::stdlib::StdItemKind::Fn(_) => ItemKind::Fn,
                crate::stdlib::StdItemKind::Type(_) => ItemKind::Type,
            };
            items.insert(
                item.name.to_string(),
                ItemInfo {
                    kind,
                    is_pub: true,
                    span: Span::dummy(),
                },
            );
        }
        self.list.push(ModuleInfo {
            path: path.to_string(),
            is_entry: false,
            is_std: true,
            native_only: crate::stdlib::is_native_only_module(path),
            items,
            bindings: HashMap::new(),
            imported_from: HashMap::new(),
            submodules: std_sources.direct_submodules(path),
        });
        self.by_path.insert(path.to_string(), id);
        id
    }

    /// The module whose file `span` points into. A synthesized node, whose
    /// span points nowhere, belongs to the entry module.
    pub(crate) fn of_span(&self, span: Span) -> ModuleId {
        self.by_file
            .get(&span.file)
            .copied()
            .unwrap_or_else(|| self.entry())
    }

    /// The key of the item `name` of `module`: the bare name in the entry
    /// module, `a.b.name` in module `a.b`.
    pub(crate) fn key(&self, module: ModuleId, name: &str) -> String {
        let info = self.get(module);
        if info.is_entry {
            name.to_string()
        } else {
            format!("{}.{name}", info.path)
        }
    }

    /// The dotted path diagnostics qualify `module`'s items with; empty for
    /// the entry module, whose items are always named bare.
    pub(crate) fn qualifier(&self, module: ModuleId) -> &str {
        let info = self.get(module);
        if info.is_entry { "" } else { &info.path }
    }

    /// The module that declares the item `key`, and its bare name.
    pub(crate) fn split_key<'k>(&self, key: &'k str) -> (ModuleId, &'k str) {
        match key.rsplit_once('.') {
            Some((path, name)) => match self.by_path(path) {
                Some(module) => (module, name),
                None => (self.entry(), key),
            },
            None => (self.entry(), key),
        }
    }

    /// The module path of the module `key` belongs to, `geo` for `geo.Point`;
    /// empty for an entry-module item.
    pub(crate) fn path_of_key<'k>(&self, key: &'k str) -> &'k str {
        key.rsplit_once('.').map_or("", |(path, _)| path)
    }

    /// Whether `key` names an `extern` block item in its declaring module.
    pub(crate) fn extern_block_name_of_key<'k>(&self, key: &'k str) -> Option<&'k str> {
        let (home, bare) = self.split_key(key);
        let item = self.get(home).items.get(bare)?;
        (item.kind == ItemKind::Extern).then_some(bare)
    }

    /// Computes, for every non-entry module, the entry module's `import` span
    /// through which that module is first reached (RFC-0007 §4.10 #2).
    pub(crate) fn compute_entry_imports(&mut self, modules: &[ast::ParsedModule]) {
        let entry = self.entry();
        let Some(entry_parsed) = modules.get(entry.index()) else {
            return;
        };
        let mut adj: Vec<Vec<ModuleId>> = vec![Vec::new(); modules.len()];
        for (idx, parsed) in modules.iter().enumerate() {
            for import in &parsed.module.imports {
                let Some(target_path) = import_target_module_path(import) else {
                    continue;
                };
                if let Some(target) = self.by_path(&target_path) {
                    adj[idx].push(target);
                }
            }
        }
        for import in &entry_parsed.module.imports {
            let Some(target_path) = import_target_module_path(import) else {
                continue;
            };
            let Some(start) = self.by_path(&target_path) else {
                continue;
            };
            let mut stack = vec![start];
            let mut visited = HashSet::new();
            while let Some(m) = stack.pop() {
                if !visited.insert(m) {
                    continue;
                }
                self.entry_imports.entry(m).or_insert(import.span);
                if let Some(nexts) = adj.get(m.index()) {
                    for &next in nexts {
                        if !visited.contains(&next) {
                            stack.push(next);
                        }
                    }
                }
            }
        }
    }

    /// The entry module's `import` span through which `module` was reached,
    /// or `None` for the entry module itself.
    pub(crate) fn entry_import_of(&self, module: ModuleId) -> Option<Span> {
        if module == self.entry() {
            return None;
        }
        self.entry_imports.get(&module).copied()
    }
}

/// The module path referenced by a non-`std` module or item `import`.
fn import_target_module_path(import: &ast::ImportDecl) -> Option<String> {
    match import.kind {
        ast::ImportKind::Module => Some(import.path.text()),
        ast::ImportKind::Item => {
            let text = import.path.text();
            Some(
                text.rsplit_once('.')
                    .map_or(text.as_str(), |(parent, _)| parent)
                    .to_string(),
            )
        }
        _ => None,
    }
}

/// The bare name of the item `key`, `Point` for `geo.Point`.
pub(crate) fn bare(key: &str) -> &str {
    key.rsplit_once('.').map_or(key, |(_, name)| name)
}

/// How the item `key` reads in a diagnostic about the module whose
/// [`Modules::qualifier`] is `qualifier`: bare for an item of that module or
/// of the entry module, the full path otherwise (§4.3 #7).
pub(crate) fn display_key(key: &str, qualifier: &str) -> String {
    match key.rsplit_once('.') {
        Some((path, name)) if path == qualifier => name.to_string(),
        _ => key.to_string(),
    }
}

/// `name`, a function name the module with `qualifier` declares
/// (`geo.Point.dist`, `geo.max_of<int>`), as that module reads it:
/// without its module path.
pub(crate) fn strip_qualifier(name: &str, qualifier: &str) -> String {
    match name
        .strip_prefix(qualifier)
        .and_then(|rest| rest.strip_prefix('.'))
    {
        Some(rest) if !qualifier.is_empty() => rest.to_string(),
        _ => name.to_string(),
    }
}

impl Checker<'_> {
    /// The key a name written at `name.span` refers to, among the items of
    /// the module of its file (§4.3 #3): an item import, or the module's own
    /// item of that name. A name [`qualify`] rewrote already is a key.
    ///
    /// Whether an item with that key exists is for the caller's table to say;
    /// locals and builtins are checked by the caller as well.
    pub(crate) fn key_of(&self, name: &ast::Ident) -> String {
        let text = name.as_str();
        if text.contains('.') || text == UNRESOLVED {
            return text.to_string();
        }
        let module = self.modules.of_span(name.span);
        match self.modules.get(module).bindings.get(text) {
            Some(Binding::Item { key, .. }) => key.clone(),
            Some(Binding::Poisoned { .. }) => UNRESOLVED.to_string(),
            _ => self.modules.key(module, text),
        }
    }

    /// Whether the called name `name` means the builtin function of that
    /// name: no local shadows it, and no struct, function, template or
    /// standard-library item that the module declares or imports under it
    /// (§4.3 #3, RFC-0006 §4.1 #3). Every check that treats a builtin call
    /// specially (`panic`, `range`, `set()`, `dict()`) asks this first.
    pub(crate) fn means_builtin(&self, name: &ast::Ident) -> bool {
        if self.fn_state.scope.contains(name.as_str()) {
            return false;
        }
        let key = self.key_of(name);
        !(key == UNRESOLVED || self.names_item(&key))
    }

    /// Whether `key` names a struct, a function, a template or a
    /// standard-library item, which a call by that name reaches.
    pub(crate) fn names_item(&self, key: &str) -> bool {
        self.classes.contains_key(key)
            || self.enums.by_key.contains_key(key)
            || self.fn_index.contains_key(key)
            || self.consts.contains_key(key)
            || self.generics.has_fn(key)
            || self.generics.has_enum(key)
            || self.ffi.blocks.contains_key(key)
            || crate::stdlib::lookup_key(key).is_some()
    }

    /// How the instance of the template `key` for `args` is filed in the
    /// type table.
    pub(crate) fn instance_path(&self, key: &str, args: &[TypeId]) -> StructPath {
        let (module, base) = key.rsplit_once('.').unwrap_or(("", key));
        StructPath {
            module: module.to_string(),
            base: base.to_string(),
            args: args.to_vec(),
        }
    }

    /// `int, geo$Point`: the symbol names of `args`, for the symbol of an
    /// instance (§4.6 #3).
    pub(crate) fn symbol_list(&self, args: &[TypeId]) -> String {
        let names: Vec<String> = args.iter().map(|t| self.types.symbol_name(*t)).collect();
        names.join(", ")
    }

    /// Whether `name` names a function, generic or not.
    pub(crate) fn names_fn(&self, name: &ast::Ident) -> bool {
        let key = self.key_of(name);
        self.fn_index.contains_key(&key)
            || self.generics.has_fn(&key)
            || crate::stdlib::lookup_fn(&key).is_some()
    }

    /// Whether `name` names a generic struct.
    pub(crate) fn has_template(&self, name: &ast::Ident) -> bool {
        self.generics.has_class(&self.key_of(name))
    }

    /// Whether `name` names a generic enum.
    pub(crate) fn has_enum_template(&self, name: &ast::Ident) -> bool {
        self.generics.has_enum(&self.key_of(name))
    }

    /// Whether `name` names a generic struct or enum.
    pub(crate) fn has_type_template(&self, name: &ast::Ident) -> bool {
        let key = self.key_of(name);
        self.generics.has_class(&key) || self.generics.has_enum(&key)
    }

    /// The key the declaration named `name` registers.
    pub(crate) fn decl_key(&self, name: &ast::Ident) -> String {
        self.modules
            .key(self.modules.of_span(name.span), name.as_str())
    }

    /// The module the code at `span` belongs to.
    pub(crate) fn module_of(&self, span: Span) -> ModuleId {
        self.modules.of_span(span)
    }

    /// How the item `key` reads in a diagnostic about the code at `at`.
    pub(crate) fn display_item(&self, key: &str, at: Span) -> String {
        display_key(key, self.modules.qualifier(self.module_of(at)))
    }

    /// Makes diagnostics name structs relative to the module of the code at
    /// `at` (§4.3 #7).
    pub(crate) fn display_from(&mut self, at: Span) {
        self.display_module(self.module_of(at));
    }

    /// Makes diagnostics name structs relative to `module`.
    pub(crate) fn display_module(&mut self, module: ModuleId) {
        let qualifier = self.modules.qualifier(module).to_string();
        self.types.set_display_module(&qualifier);
    }

    /// The trait `name` names where it is written: a builtin trait, or a
    /// trait of the program by its key.
    pub(crate) fn trait_of(&self, name: &ast::Ident) -> Option<TraitId> {
        let builtin = self
            .trait_id(name.as_str())
            .filter(|id| Builtin::of_id(*id).is_some());
        builtin.or_else(|| self.trait_id(&self.key_of(name)))
    }

    /// Whether the user trait whose key is `key` may be named, and its
    /// methods called, in `module` (§4.4 #2): declared there, or `pub`.
    pub(crate) fn trait_visible_in(&self, key: &str, module: ModuleId) -> bool {
        let (home, name) = self.modules.split_key(key);
        home == module
            || self
                .modules
                .get(home)
                .items
                .get(name)
                .is_some_and(|item| item.is_pub)
    }
}
