//! Native-only `std` import, call, and type-reference tracking during name
//! qualification (RFC-0007 §4.10, RFC-0010 §4.5, RFC-0012 §4.6, RFC-0013 §4.8,
//! RFC-0017 §4.9).

use typhoon_ast as ast;
use typhoon_diag::Span;

use super::qualify::Qualify;
use super::{Binding, ItemKind, ModuleId, ModuleInfo};
use crate::ffi::{NativeOnlyForm, NativeOnlyKind, NativeOnlyUse};

/// Classified native-only target of an `import` statement.
struct NativeOnlyImportHit {
    display: String,
    source: String,
    kind: NativeOnlyKind,
    form: NativeOnlyForm,
}

/// Classified native-only target of a name-resolvable call expression.
struct NativeOnlyCallHit {
    display: String,
    source: String,
    kind: NativeOnlyKind,
}

impl Qualify<'_, '_> {
    /// Returns `module`'s metadata when it is a native-only source-written
    /// standard library module (excluding virtual `std` modules).
    fn native_only_source(&self, module: ModuleId) -> Option<&ModuleInfo> {
        let info = self.checker.modules.get(module);
        (info.is_std && info.native_only && !crate::stdlib::has_module(&info.path)).then_some(info)
    }

    /// Returns `module`'s metadata when it is a native-only source `std` module
    /// declaring struct `name`.
    fn native_only_source_struct(&self, module: ModuleId, name: &str) -> Option<&ModuleInfo> {
        let info = self.native_only_source(module)?;
        info.items
            .get(name)
            .is_some_and(|item| item.kind == ItemKind::Struct)
            .then_some(info)
    }

    /// Returns the home module metadata when `name` is an unshadowed imported
    /// struct from a native-only source `std` module.
    fn native_only_imported_struct(&self, name: &str) -> Option<&ModuleInfo> {
        if self.locals.contains(name) {
            return None;
        }
        let Binding::Item { key, .. } = self.checker.modules.get(self.module).bindings.get(name)?
        else {
            return None;
        };
        let (home, bare) = self.checker.modules.split_key(key);
        self.native_only_source_struct(home, bare)
    }

    /// Records imports of native-only standard modules or items, both virtual
    /// and source-written (RFC-0007 §4.10 #1, RFC-0010 §4.5 #6, RFC-0012 §4.6
    /// #2–#3, RFC-0013 §4.8 #1).
    pub(super) fn record_native_only_std_imports(&mut self, imports: &[ast::ImportDecl]) {
        let entry_import = self.checker.modules.entry_import_of(self.module);
        for import in imports {
            if let Some(hit) = self.native_only_import_target(import) {
                self.checker.record_native_only(
                    self.module,
                    NativeOnlyUse {
                        display: hit.display,
                        source: hit.source,
                        span: import.path.span(),
                        entry_import,
                        kind: hit.kind,
                        form: hit.form,
                    },
                );
            }
        }
    }

    /// Classifies `import` if it names a native-only virtual or source `std`
    /// module or item.
    fn native_only_import_target(&self, import: &ast::ImportDecl) -> Option<NativeOnlyImportHit> {
        match import.kind {
            ast::ImportKind::Module => {
                let full = import.path.text();
                let target = self.checker.modules.by_path(&full)?;
                let info = self.native_only_source(target)?;
                return Some(NativeOnlyImportHit {
                    display: full,
                    source: info.path.clone(),
                    kind: NativeOnlyKind::StdSource,
                    form: NativeOnlyForm::ModuleImport,
                });
            }
            ast::ImportKind::Item => {
                let full = import.path.text();
                let parent = full.rsplit_once('.').map_or(full.as_str(), |(p, _)| p);
                let target = self.checker.modules.by_path(parent)?;
                let info = self.native_only_source(target)?;
                return Some(NativeOnlyImportHit {
                    display: full,
                    source: info.path.clone(),
                    kind: NativeOnlyKind::StdSource,
                    form: NativeOnlyForm::ItemImport,
                });
            }
            ast::ImportKind::Std | ast::ImportKind::Unresolved => {}
        }
        let segments: Vec<&str> = import.path.segments.iter().map(|s| s.as_str()).collect();
        match segments.as_slice() {
            ["std", module_name] => {
                let mod_path = format!("std.{module_name}");
                crate::stdlib::is_native_only_module(&mod_path).then(|| NativeOnlyImportHit {
                    display: mod_path.clone(),
                    source: mod_path,
                    kind: NativeOnlyKind::StdVirtual,
                    form: NativeOnlyForm::ModuleImport,
                })
            }
            ["std", module_name, item_name] => {
                let mod_path = format!("std.{module_name}");
                crate::stdlib::lookup_item(&mod_path, item_name)
                    .filter(|item| item.targets == crate::stdlib::Targets::NativeOnly)
                    .map(|_| NativeOnlyImportHit {
                        display: format!("{mod_path}.{item_name}"),
                        source: mod_path,
                        kind: NativeOnlyKind::StdVirtual,
                        form: NativeOnlyForm::ItemImport,
                    })
            }
            _ => None,
        }
    }

    /// Records a name-resolvable call to a native-only standard library item
    /// (virtual or source-written) before qualification rewrites `alias.item`
    /// into its program-wide key (RFC-0010 §4.5 #6, RFC-0012 §4.6 #3, RFC-0013
    /// §4.8 #1).
    pub(super) fn record_native_only_std_call(&mut self, callee: &ast::Expr, span: Span) {
        if !self.in_fn_body {
            return;
        }
        let hit = match &callee.kind {
            ast::ExprKind::Attribute { base, attr } => {
                self.native_only_attr_callee(base, attr.as_str())
            }
            ast::ExprKind::Name(ident) => self.native_only_name_callee(ident.as_str()),
            _ => None,
        };
        if let Some(hit) = hit {
            let entry_import = self.checker.modules.entry_import_of(self.module);
            self.checker.record_native_only(
                self.module,
                NativeOnlyUse {
                    display: hit.display,
                    source: hit.source,
                    span,
                    entry_import,
                    kind: hit.kind,
                    form: NativeOnlyForm::Call,
                },
            );
        }
    }

    /// Classifies `base.attr(...)` for native-only virtual or source `std`
    /// calls: `alias.f(...)`, `Item.f(...)`, and `alias.Item.f(...)`.
    fn native_only_attr_callee(&self, base: &ast::Expr, attr: &str) -> Option<NativeOnlyCallHit> {
        match &base.kind {
            ast::ExprKind::Name(first) => {
                if let Some(Binding::Module { module, .. }) = self.alias(first) {
                    let info = self.checker.modules.get(*module);
                    if let Some(item) = crate::stdlib::lookup_item(&info.path, attr) {
                        return (item.targets == crate::stdlib::Targets::NativeOnly).then(|| {
                            NativeOnlyCallHit {
                                display: format!("{}.{attr}", first.as_str()),
                                source: info.path.clone(),
                                kind: NativeOnlyKind::StdVirtual,
                            }
                        });
                    }
                    return (info.is_std && info.native_only && info.items.contains_key(attr))
                        .then(|| NativeOnlyCallHit {
                            display: format!("{}.{attr}", first.as_str()),
                            source: info.path.clone(),
                            kind: NativeOnlyKind::StdSource,
                        });
                }
                let home_info = self.native_only_imported_struct(first.as_str())?;
                Some(NativeOnlyCallHit {
                    display: format!("{}.{attr}", first.as_str()),
                    source: home_info.path.clone(),
                    kind: NativeOnlyKind::StdSource,
                })
            }
            ast::ExprKind::Attribute {
                base: inner,
                attr: item_name,
            } => {
                let ast::ExprKind::Name(alias) = &inner.kind else {
                    return None;
                };
                let Binding::Module { module, .. } = self.alias(alias)? else {
                    return None;
                };
                let info = self.native_only_source_struct(*module, item_name.as_str())?;
                Some(NativeOnlyCallHit {
                    display: format!("{}.{}.{attr}", alias.as_str(), item_name.as_str()),
                    source: info.path.clone(),
                    kind: NativeOnlyKind::StdSource,
                })
            }
            _ => None,
        }
    }

    /// Classifies a bare imported-item call `f(...)` for native-only virtual or
    /// source `std` items.
    fn native_only_name_callee(&self, name: &str) -> Option<NativeOnlyCallHit> {
        if self.shadowed.contains(name) || self.locals.contains(name) {
            return None;
        }
        let Binding::Item { key, .. } = self.checker.modules.get(self.module).bindings.get(name)?
        else {
            return None;
        };
        if let Some(item) = crate::stdlib::lookup_key(key) {
            return (item.targets == crate::stdlib::Targets::NativeOnly).then(|| {
                NativeOnlyCallHit {
                    display: key.strip_prefix("std.").unwrap_or(key).to_string(),
                    source: item.module.to_string(),
                    kind: NativeOnlyKind::StdVirtual,
                }
            });
        }
        let (home, _) = self.checker.modules.split_key(key);
        let home_info = self.native_only_source(home)?;
        Some(NativeOnlyCallHit {
            display: key.strip_prefix("std.").unwrap_or(key).to_string(),
            source: home_info.path.clone(),
            kind: NativeOnlyKind::StdSource,
        })
    }

    /// Records an associated call with explicit type arguments (`Item<T>.f(...)`
    /// or `alias.Item<T>.f(...)`) targeting a native-only source `std` struct
    /// (RFC-0012 §4.6 #3).
    pub(super) fn record_native_only_assoc_call(&mut self, call: &ast::AssocCall, span: Span) {
        if !self.in_fn_body {
            return;
        }
        let method = call.method.as_str();
        let hit = match call.target.segments.as_slice() {
            [item] => self
                .native_only_imported_struct(item.as_str())
                .map(|info| (format!("{}.{method}", item.as_str()), info.path.clone())),
            [alias, item] => self.alias(alias).and_then(|binding| match binding {
                Binding::Module { module, .. } => self
                    .native_only_source_struct(*module, item.as_str())
                    .map(|info| {
                        (
                            format!("{}.{}.{method}", alias.as_str(), item.as_str()),
                            info.path.clone(),
                        )
                    }),
                _ => None,
            }),
            _ => None,
        };
        if let Some((display, source)) = hit {
            let entry_import = self.checker.modules.entry_import_of(self.module);
            self.checker.record_native_only(
                self.module,
                NativeOnlyUse {
                    display,
                    source,
                    span,
                    entry_import,
                    kind: NativeOnlyKind::StdSource,
                    form: NativeOnlyForm::Call,
                },
            );
        }
    }

    /// Records a qualified type annotation targeting a native-only virtual
    /// standard library type (RFC-0017 §4.9 #2). Runs unconditionally across
    /// all type positions (signatures, struct fields, generic arguments), not
    /// gated on `in_fn_body`.
    pub(super) fn record_native_only_type_ref(&mut self, key: &str, display: String, span: Span) {
        let Some(item) = crate::stdlib::lookup_key(key) else {
            return;
        };
        if item.targets != crate::stdlib::Targets::NativeOnly
            || !matches!(item.kind, crate::stdlib::StdItemKind::Type(_))
        {
            return;
        }
        let entry_import = self.checker.modules.entry_import_of(self.module);
        self.checker.record_native_only(
            self.module,
            NativeOnlyUse {
                display,
                source: item.module.to_string(),
                span,
                entry_import,
                kind: NativeOnlyKind::StdVirtual,
                form: NativeOnlyForm::TypeRef,
            },
        );
    }
}
