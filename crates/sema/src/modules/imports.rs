//! What each `import` binds (RFC-0005 §4.3 #1–#2).

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};
use typhoon_std_sources::invalid_import_segment_reason;

use super::std_diag::STD_INTERNAL_NOTE;
use super::{Binding, ItemInfo, ItemKind, ModuleId};
use crate::check::Checker;
use crate::traits::Builtin;

/// How the imports of a module are to be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ImportMode {
    /// A program the loader assembled: every import was looked up, and the
    /// ones that name nothing were reported.
    Program,
    /// A single in-memory source (`check_program_single_file` or
    /// `check_module`): the loader resolved any source `std` modules and left
    /// non-`std` imports `Unresolved` so they are reported here in source order
    /// alongside type errors (RFC-0005 §4.6 #2, RFC-0012 §4.7 #2).
    SingleFile,
}

impl Checker<'_> {
    /// Binds the imports of every module, in load order, so that the
    /// bindings of a module's dependencies are known when its own are
    /// resolved.
    pub(crate) fn bind_imports(&mut self, modules: &[ast::ParsedModule], mode: ImportMode) {
        self.modules.compute_entry_imports(modules);
        for (index, parsed) in modules.iter().enumerate() {
            let module = ModuleId(index as u32);
            for import in &parsed.module.imports {
                let binding = self.resolve_import(module, import, mode);
                self.add_binding(module, import, binding);
            }
        }
    }

    /// What one import binds, reporting an item that does not exist or is
    /// private.
    fn resolve_import(
        &mut self,
        module: ModuleId,
        import: &ast::ImportDecl,
        mode: ImportMode,
    ) -> Binding {
        let span = import.binding().span;
        let path = import.path.text();
        match import.kind {
            ast::ImportKind::Module => match self.modules.by_path(&path) {
                Some(target) => Binding::Module {
                    module: target,
                    span,
                },
                None => Binding::Poisoned { span },
            },
            ast::ImportKind::Item => {
                let item = import.path.last();
                let parent = path
                    .rsplit_once('.')
                    .map_or(path.as_str(), |(parent, _)| parent);
                let Some(target) = self.modules.by_path(parent) else {
                    return Binding::Poisoned { span };
                };
                match self.modules.get(target).items.get(item.as_str()).copied() {
                    Some(info) => {
                        if !info.is_pub && target != module {
                            self.private_item(info, item, target, import.path.span());
                        }
                        Binding::Item {
                            key: self.modules.key(target, item.as_str()),
                            span,
                        }
                    }
                    None => {
                        self.no_such_item(target, item, import.path.span());
                        Binding::Poisoned { span }
                    }
                }
            }
            ast::ImportKind::Std => self.resolve_std_import(import),
            ast::ImportKind::Unresolved => {
                if mode == ImportMode::SingleFile {
                    if import.path.first().as_str() == "std" {
                        return self.resolve_std_import(import);
                    }
                    self.error(
                        Diagnostic::error(format!("cannot find module `{path}`"))
                            .with_label(import.path.span(), "no modules are loaded")
                            .with_help("compile the entry file by path to load its imports"),
                    );
                }
                Binding::Poisoned { span }
            }
        }
    }

    /// Resolves an import whose first segment is `std` against the built-in
    /// virtual standard library table (RFC-0006 §4.1 #3–#4, §4.7 #3–#4,
    /// RFC-0012 §4.2 #2).
    fn resolve_std_import(&mut self, import: &ast::ImportDecl) -> Binding {
        let span = import.binding().span;
        // In single-file mode the loader skips `std.*` segment diagnostics so
        // `sema` reports them in source order (RFC-0012 §4.2 #2).
        for segment in &import.path.segments {
            let text = segment.as_str();
            if let Some(why) = invalid_import_segment_reason(text) {
                self.error(
                    Diagnostic::error(format!("`{text}` cannot appear in an import path"))
                        .with_label(segment.span, format!("`{text}` is {why}")),
                );
                return Binding::Poisoned { span };
            }
        }

        let segments: Vec<&str> = import.path.segments.iter().map(|s| s.as_str()).collect();
        if segments.len() >= 2 {
            let full = import.path.text();
            if !crate::stdlib::has_module(&full)
                && self.std_sources.first_with_prefix(&full).is_some()
            {
                self.unknown_std_module(&full, import.path.span());
                return Binding::Poisoned { span };
            }
        }
        match segments.as_slice() {
            ["std"] => {
                self.error(
                    Diagnostic::error("the standard library is not a module")
                        .with_label(import.path.span(), "not a module")
                        .with_help("import one of its modules, such as `import std.io`"),
                );
                Binding::Poisoned { span }
            }
            ["std", module_name] => {
                let mod_path = format!("std.{module_name}");
                if crate::stdlib::has_module(&mod_path) {
                    let target = self
                        .modules
                        .register_std_module(&mod_path, self.std_sources);
                    Binding::Module {
                        module: target,
                        span,
                    }
                } else {
                    self.unknown_std_module(&mod_path, import.path.span());
                    Binding::Poisoned { span }
                }
            }
            ["std", module_name, item_name] => {
                let mod_path = format!("std.{module_name}");
                if !crate::stdlib::has_module(&mod_path) {
                    self.unknown_std_module(&mod_path, import.path.span());
                    return Binding::Poisoned { span };
                }
                let target = self
                    .modules
                    .register_std_module(&mod_path, self.std_sources);
                if crate::stdlib::lookup_item(&mod_path, item_name).is_some() {
                    Binding::Item {
                        key: format!("{mod_path}.{item_name}"),
                        span,
                    }
                } else {
                    self.no_such_item(target, import.path.last(), import.path.span());
                    Binding::Poisoned { span }
                }
            }
            ["std", module_name, ty, member, ..] => {
                self.reject_std_member_import(import, module_name, ty, member, segments.len());
                Binding::Poisoned { span }
            }
            _ => Binding::Poisoned { span },
        }
    }

    /// Reports a four-or-more-segment virtual `std` import such as
    /// `import std.io.IoError.message`, adding a method-import help line when
    /// the third segment names a built-in type.
    fn reject_std_member_import(
        &mut self,
        import: &ast::ImportDecl,
        module_name: &str,
        ty: &str,
        member: &str,
        segment_count: usize,
    ) {
        let text = import.path.text();
        let mod_path = format!("std.{module_name}");
        let mut diag = Diagnostic::error(format!("cannot find module or item `{text}`"))
            .with_label(import.path.span(), "no module or item at this path");
        let is_type = crate::stdlib::lookup_item(&mod_path, ty)
            .is_some_and(|item| matches!(item.kind, crate::stdlib::StdItemKind::Type(_)));
        if segment_count == 4 && is_type {
            diag = diag.with_help(format!(
                "methods cannot be imported; write `import {mod_path}.{ty}` and call \
                 the method on a value: `e.{member}()`"
            ));
        }
        self.error(diag);
    }

    /// Reports an unknown `std.<name>` module with the sorted union of
    /// available virtual and source standard library modules (RFC-0006 §4.1 #4,
    /// RFC-0012 §4.2 #2).
    fn unknown_std_module(&mut self, mod_path: &str, at: Span) {
        let mut all: Vec<&str> = crate::stdlib::STD_MODULES
            .iter()
            .copied()
            .chain(self.std_sources.0.iter().map(|m| m.path))
            .collect();
        all.sort_unstable();
        all.dedup();
        let available = all
            .into_iter()
            .map(|m| format!("`{m}`"))
            .collect::<Vec<_>>()
            .join(", ");
        let mut diag = Diagnostic::error(format!("cannot find module `{mod_path}`"))
            .with_label(at, "no standard library module at this path")
            .with_note(format!("available standard library modules: {available}"));
        if let Some(child) = self.std_sources.first_with_prefix(mod_path) {
            diag = diag.with_help(format!(
                "`{mod_path}` is a namespace containing submodules; import one, such as `import {}`",
                child.path
            ));
        }
        self.error(diag);
    }

    /// Reports the use of `name`, a private item of `target`, from another
    /// module (§4.4 #1, RFC-0012 §4.5 #2).
    pub(crate) fn private_item(
        &mut self,
        info: ItemInfo,
        name: &ast::Ident,
        target: ModuleId,
        at: Span,
    ) {
        let target_info = self.modules.get(target);
        let path = target_info.path.clone();
        let is_std = target_info.is_std;
        let noun = info.kind.noun();
        let text = name.as_str();
        let diag = Diagnostic::error(format!("{noun} `{text}` is private to module `{path}`"))
            .with_label(at, format!("`{text}` is not `pub`"))
            .with_secondary(info.span, "declared here");
        let diag = if is_std {
            diag.with_note(STD_INTERNAL_NOTE)
        } else {
            diag.with_help("mark it `pub`")
        };
        self.error(diag);
    }

    /// Reports `name`, which module `target` does not declare (§4.3 #2,
    /// RFC-0012 §4.5 #2).
    pub(crate) fn no_such_item(&mut self, target: ModuleId, name: &ast::Ident, at: Span) {
        let info = self.modules.get(target);
        let path = info.path.clone();
        let is_std = info.is_std;
        let text = name.as_str();
        let mut diag = Diagnostic::error(format!("module `{path}` has no item `{text}`"))
            .with_label(at, format!("`{text}` is not declared in `{path}`"));
        if let Some(origin) = info.imported_from.get(text) {
            diag = diag.with_help(format!(
                "`{text}` is imported into `{path}`; write `import {origin}`"
            ));
        } else if is_std {
            if info.submodules.iter().any(|m| m == text) {
                diag = diag.with_help(format!("import it with `import {path}.{text}`"));
            } else if let Some(other) = crate::stdlib::find_item_elsewhere(text, &path) {
                diag = diag.with_help(format!(
                    "`{text}` is in `{}`; write `import {}.{text}`",
                    other.module, other.module
                ));
            } else if let Some(other_path) = self.find_pub_std_item_elsewhere(text, &path) {
                diag = diag.with_help(format!(
                    "`{text}` is in `{other_path}`; write `import {other_path}.{text}`"
                ));
            }
        } else if info.submodules.iter().any(|m| m == text) {
            diag = diag.with_help(format!("import it with `import {path}.{text}`"));
        } else {
            let file = format!("{}/{text}.ty", path.replace('.', "/"));
            diag = diag.with_note(format!("no file `{file}` exists either"));
        }
        self.error(diag);
    }

    /// Finds a `pub` top-level item named `name` in another loaded `std` module
    /// (never private helpers), for "did you mean" suggestions (RFC-0012 §4.5 #2).
    fn find_pub_std_item_elsewhere(&self, name: &str, exclude_module: &str) -> Option<String> {
        self.modules
            .iter()
            .filter(|m| m.is_std && m.path != exclude_module)
            .find(|m| m.items.get(name).is_some_and(|item| item.is_pub))
            .map(|m| m.path.clone())
    }

    /// Records what `import` binds in `module`, reporting a name that is
    /// taken (§4.3 #1) or cannot be bound.
    fn add_binding(&mut self, module: ModuleId, import: &ast::ImportDecl, binding: Binding) {
        let name = import.binding();
        let text = name.as_str();
        if Builtin::ALL.iter().any(|b| b.name() == text) {
            self.error(
                Diagnostic::error(format!("`{text}` is the name of a builtin trait"))
                    .with_label(name.span, "pick another name with `as`")
                    .with_note("see DESIGN.md section 3.11"),
            );
            return;
        }
        if text == "self" || text == "Self" {
            self.error(
                Diagnostic::error(format!("`{text}` cannot be the name of an import"))
                    .with_label(name.span, "pick another name with `as`"),
            );
            return;
        }
        if text == "bytes"
            && let Binding::Item { ref key, .. } = binding
            && self.is_type_item_key(key)
        {
            self.error(
                Diagnostic::error("the name `bytes` is reserved for the builtin type")
                    .with_label(name.span, "pick another name with `as`"),
            );
            return;
        }
        let info = self.modules.get(module);
        let previous = info
            .items
            .get(text)
            .map(|item| (item.span, "declared here"))
            .or_else(|| {
                info.bindings
                    .get(text)
                    .map(|binding| (binding.span(), "imported here first"))
            });
        if let Some((previous, what)) = previous {
            self.error(
                Diagnostic::error(format!("the name `{text}` is defined multiple times"))
                    .with_label(name.span, format!("`{text}` imported here"))
                    .with_secondary(previous, format!("`{text}` {what}"))
                    .with_help("rename one with `as`"),
            );
            return;
        }
        let info = self.modules.get_mut(module);
        info.imported_from
            .insert(text.to_string(), import.path.text());
        info.bindings.insert(text.to_string(), binding);
    }

    /// Whether `key` names a type item (struct, enum, trait, or opaque stdlib
    /// type), which cannot be bound to a reserved built-in type name (RFC-0009
    /// §4.14 #2).
    fn is_type_item_key(&self, key: &str) -> bool {
        let (target, bare) = self.modules.split_key(key);
        matches!(
            self.modules
                .get(target)
                .items
                .get(bare)
                .map(|item| item.kind),
            Some(ItemKind::Struct | ItemKind::Enum(_) | ItemKind::Trait | ItemKind::Type)
        )
    }
}
