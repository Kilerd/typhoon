//! Cross-module visibility for compile-time reflection (RFC-0016 §4.10,
//! Option V1).
//!
//! A nominal type declared in module `home` is reflectable at span `at` iff:
//! 1. It is marked `pub`; OR
//! 2. `home == module_of(at)` (same module); OR
//! 3. Any non-dummy frame on `generics.stack` originates in `home`.

use typhoon_diag::{Diagnostic, Span};

use crate::check::Checker;
use crate::modules::{ModuleId, STD_INTERNAL_NOTE};
use crate::types::StructId;

impl Checker<'_> {
    /// Checks whether `class` may be reflected upon at `at` under Option V1,
    /// reporting §4.14 #18 when forbidden. Returns `true` when reflectable.
    pub(super) fn check_reflect_struct_visibility(&mut self, class: StructId, at: Span) -> bool {
        if self.modules.exempt || at.is_dummy() || self.is_opaque(class) {
            return true;
        }
        let Some((home, decl_span)) = self.hidden_reflect_struct(class, at) else {
            return true;
        };
        if self.modules.reported.insert((at, decl_span)) {
            let base = self.types.class(class).path.base.clone();
            let owner = self.display_item(&self.modules.key(home, &base), at);
            let home_info = self.modules.get(home);
            let module = home_info.path.clone();
            let is_std = home_info.is_std;
            let diag = Diagnostic::error(format!(
                "cannot reflect on private struct `{owner}` from module `{module}`"
            ))
            .with_label(at, format!("`{owner}` is not `pub`"))
            .with_secondary(decl_span, format!("`{owner}` declared here"));
            let diag = if is_std {
                diag.with_note(STD_INTERNAL_NOTE)
            } else {
                diag.with_help(format!("make `{owner}` pub"))
            };
            self.error(diag);
        }
        false
    }

    /// Returns `Some((home, decl_span))` when `class` is private and neither
    /// `at` nor any active caller frame on `generics.stack` belongs to `home`.
    fn hidden_reflect_struct(&self, class: StructId, at: Span) -> Option<(ModuleId, Span)> {
        let path = &self.types.class(class).path;
        let home = match path.module.as_str() {
            "" => self.modules.entry(),
            module => self.modules.by_path(module)?,
        };
        let item = self.modules.get(home).items.get(&path.base)?;
        if item.is_pub || home == self.module_of(at) {
            return None;
        }
        let on_caller_stack = self
            .generics
            .stack
            .iter()
            .any(|frame| !frame.at.is_dummy() && self.module_of(frame.at) == home);
        if on_caller_stack {
            return None;
        }
        Some((home, item.span))
    }
}
