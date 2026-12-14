//! Standard library diagnostic rewriting, table invariants, and native-only
//! tracking (RFC-0012 §4.2 #3–#4, §4.5 #3–#4, §4.6 #3).

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Label, Span};
use typhoon_std_sources::{
    REACHED_THROUGH_IMPORT_LABEL, STD_BUG_NOTE, item_file_conflict_texts,
    std_submodule_display_path,
};

use super::ModuleId;
use crate::check::Checker;
use crate::ffi::NativeOnlyUse;

/// Note replacing user-edit help strings when referencing a private `std` item
/// (RFC-0012 §4.5 #2).
pub(crate) const STD_INTERNAL_NOTE: &str = "this item is internal to the standard library";

impl Checker<'_> {
    /// Verifies standard library table invariants for the active `StdSources`
    /// (RFC-0012 §4.2 #3–#4):
    /// 1. `StdSources` and virtual `STD_MODULES` are strictly disjoint.
    /// 2. No loaded source `std` module declares a top-level item colliding
    ///    with a virtual `std` module path.
    pub(crate) fn check_std_invariants(&mut self, modules: &[ast::ParsedModule]) {
        for entry in self.std_sources.0 {
            if crate::stdlib::has_module(entry.path) {
                let mut diag = Diagnostic::error(format!(
                    "standard library module `{}` is defined as both a source module and a virtual module",
                    entry.path
                ))
                .with_note(STD_BUG_NOTE);
                if let Some(loaded) = modules.iter().find(|m| m.is_std && m.path == entry.path) {
                    diag = diag.with_label(
                        Span::new(loaded.file, 0, 0),
                        "collides with a built-in virtual standard library module",
                    );
                }
                self.error(diag);
            }
        }
        for parsed in modules {
            if !parsed.is_std {
                continue;
            }
            for item in &parsed.module.items {
                if matches!(item, ast::Item::Impl(_)) {
                    continue;
                }
                let name = item.name();
                let full = format!("{}.{}", parsed.path, name.as_str());
                if crate::stdlib::has_module(&full) {
                    let file = std_submodule_display_path(&parsed.path, name.as_str());
                    let (headline, label, help) =
                        item_file_conflict_texts(&parsed.path, name.as_str(), &file);
                    self.error(
                        Diagnostic::error(headline)
                            .with_label(name.span, label)
                            .with_help(help),
                    );
                }
            }
        }
    }

    /// Records a native-only use from `using_module`, suppressing internal uses
    /// inside native-only source `std` modules and rejecting native-only
    /// dependencies from portable (`Targets::Both`) source `std` modules
    /// (RFC-0012 §4.6 #3).
    pub(crate) fn record_native_only(&mut self, using_module: ModuleId, use_info: NativeOnlyUse) {
        let info = self.modules.get(using_module);
        if info.is_std && info.native_only {
            return;
        }
        if info.is_std && !info.native_only && !self.ffi.has_seen_use(use_info.span) {
            let mod_path = info.path.clone();
            let target = use_info.display.clone();
            let span = use_info.span;
            self.error(
                Diagnostic::error(format!(
                    "portable standard library module `{mod_path}` cannot depend on native-only module or item `{target}`"
                ))
                .with_label(span, "native-only dependency in a portable `std` module"),
            );
        }
        self.ffi.record_native_only(use_info);
    }

    /// Rewrites or annotates diagnostics whose primary span falls in a source
    /// `std` module (`<std>/...`, RFC-0012 §4.5 #3–#4):
    ///
    /// * During a user-requested generic instantiation (non-`std` frame on the
    ///   instantiation stack), promotes the user's call/instantiation site to
    ///   primary, demotes `<std>/...` labels to secondary, and omits the
    ///   compiler-bug note.
    /// * Otherwise (an internal error originating inside `<std>/...`), keeps
    ///   the `<std>/...` primary label, attaches the reaching entry `import`
    ///   as a secondary label when known, and adds the compiler-bug note.
    pub(crate) fn finalize_std_diag(&self, mut diag: Diagnostic) -> Diagnostic {
        let Some(span) = diag.span() else {
            return diag;
        };
        if span.is_dummy() {
            return diag;
        }
        let std_mod = self.module_of(span);
        if !self.modules.get(std_mod).is_std {
            return diag;
        }

        if let Some(user_frame) = self.generics.stack.iter().rev().find(|frame| {
            !frame.at.is_dummy() && !self.modules.get(self.module_of(frame.at)).is_std
        }) {
            for label in &mut diag.labels {
                label.primary = false;
            }
            if let Some(existing) = diag.labels.iter_mut().find(|l| l.span == user_frame.at) {
                existing.primary = true;
            } else {
                diag.labels.push(Label::primary(
                    user_frame.at,
                    format!("`{}` instantiated here", user_frame.what),
                ));
            }
            return diag;
        }

        if let Some(import_span) = self.modules.entry_import_of(std_mod) {
            diag.ensure_secondary(import_span, REACHED_THROUGH_IMPORT_LABEL);
        }
        diag.ensure_note(STD_BUG_NOTE);
        diag
    }
}
