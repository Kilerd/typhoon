//! What each `import` binds (RFC-0005 §4.3 #1–#2).

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use super::{Binding, ItemInfo, ModuleId};
use crate::check::Checker;
use crate::traits::Builtin;

/// How the imports of a module are to be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ImportMode {
    /// A program the loader assembled: every import was looked up, and the
    /// ones that name nothing were reported.
    Program,
    /// One file checked on its own (`check_module`): no import was looked
    /// up, so every one of them is reported here (§4.6 #2).
    SingleFile,
}

impl Checker<'_> {
    /// Binds the imports of every module, in load order, so that the
    /// bindings of a module's dependencies are known when its own are
    /// resolved.
    pub(crate) fn bind_imports(&mut self, modules: &[ast::ParsedModule], mode: ImportMode) {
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
            ast::ImportKind::Unresolved => {
                if mode == ImportMode::SingleFile {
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

    /// Reports the use of `name`, a private item of `target`, from another
    /// module (§4.4 #1).
    pub(crate) fn private_item(
        &mut self,
        info: ItemInfo,
        name: &ast::Ident,
        target: ModuleId,
        at: Span,
    ) {
        let path = self.modules.get(target).path.clone();
        let noun = info.kind.noun();
        let text = name.as_str();
        self.error(
            Diagnostic::error(format!("{noun} `{text}` is private to module `{path}`"))
                .with_label(at, format!("`{text}` is not `pub`"))
                .with_secondary(info.span, "declared here")
                .with_help("mark it `pub`"),
        );
    }

    /// Reports `name`, which module `target` does not declare (§4.3 #2).
    pub(crate) fn no_such_item(&mut self, target: ModuleId, name: &ast::Ident, at: Span) {
        let info = self.modules.get(target);
        let path = info.path.clone();
        let text = name.as_str();
        let mut diag = Diagnostic::error(format!("module `{path}` has no item `{text}`"))
            .with_label(at, format!("`{text}` is not declared in `{path}`"));
        if let Some(origin) = info.imported_from.get(text) {
            diag = diag.with_help(format!(
                "`{text}` is imported into `{path}`; write `import {origin}`"
            ));
        } else if info.submodules.iter().any(|m| m == text) {
            diag = diag.with_help(format!("import it with `import {path}.{text}`"));
        } else {
            let file = format!("{}/{text}.ty", path.replace('.', "/"));
            diag = diag.with_note(format!("no file `{file}` exists either"));
        }
        self.error(diag);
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
}
