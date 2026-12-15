//! Who may call a method or use a field (RFC-0005 §4.4 #2).
//!
//! A method or associated function of an inherent `impl` is private to the
//! struct's module unless both it and the struct are `pub`, and a field is
//! exactly as visible as its struct; a method that comes from a trait
//! (written in an `impl Trait for S`, or a default it adopts) is as visible
//! as the trait; derived methods and the builtin traits' are visible
//! everywhere. Each is recorded under the span of its declaration's name,
//! which every signature, instance and default copy of it keeps, and checked
//! where it is called: by name, through an operator, or by a builtin that
//! dispatches to it. A use inside a template or a trait default is judged
//! from the module that declares the body (§4.3 #6), so a template of
//! another module can reach a private struct only through a trait that the
//! template's module can see.

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use super::ModuleId;
use super::std_diag::STD_INTERNAL_NOTE;
use crate::check::Checker;
use crate::hir;
use crate::structs::TypeDecl;
use crate::traits::{Builtin, TraitId};
use crate::types::StructId;

/// Who may call one method.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MemberVis {
    /// Every module.
    Public,
    /// Only the module of its struct.
    Private(ModuleId),
    /// Only the module of its struct, as for [`MemberVis::Private`]: the
    /// member is `pub`, but its struct is not.
    Struct(ModuleId),
    /// The modules that may name the trait it comes from.
    Trait(TraitId),
}

/// A recorded method: who may call it, and how diagnostics name it.
#[derive(Debug, Clone)]
pub(crate) struct Member {
    pub(crate) vis: MemberVis,
    pub(crate) name: String,
    /// The key of its struct, or of its trait for [`MemberVis::Trait`].
    pub(crate) owner: String,
    pub(crate) has_receiver: bool,
}

impl Checker<'_> {
    /// Records `method` of the struct `owner`, from the trait `via` when it
    /// comes from one.
    pub(crate) fn record_member(
        &mut self,
        method: &ast::FnDecl,
        owner: &TypeDecl,
        via: Option<TraitId>,
    ) {
        let (vis, owner) = match via {
            Some(id) if Builtin::of_id(id).is_some() => (MemberVis::Public, String::new()),
            Some(id) => (MemberVis::Trait(id), self.trait_name(id).to_string()),
            None if method.is_pub && owner.is_pub() => (MemberVis::Public, String::new()),
            None => {
                let home = self.module_of(owner.name().span);
                let vis = if method.is_pub {
                    MemberVis::Struct(home)
                } else {
                    MemberVis::Private(home)
                };
                (vis, self.decl_key(owner.name()))
            }
        };
        if vis == MemberVis::Public {
            return;
        }
        let member = Member {
            vis,
            name: method.name.name.clone(),
            owner,
            has_receiver: method.is_method(),
        };
        self.modules.members.insert(method.name.span, member);
    }

    /// Reports a call at `at` of `func` that its module may not make.
    pub(crate) fn check_member(&mut self, func: hir::FuncId, at: Span) {
        let decl = self.sigs[func.index()].name_span;
        let Some(member) = self.modules.members.get(&decl).cloned() else {
            return;
        };
        let here = self.module_of(at);
        let visible = match member.vis {
            MemberVis::Public => true,
            MemberVis::Private(home) | MemberVis::Struct(home) => home == here,
            MemberVis::Trait(_) => self.trait_visible_in(&member.owner, here),
        };
        if visible || self.modules.exempt || at.is_dummy() {
            return;
        }
        if !self.modules.reported.insert((at, decl)) {
            return;
        }
        let kind = if member.has_receiver {
            "method"
        } else {
            "associated function"
        };
        let (name, owner) = (&member.name, self.display_item(&member.owner, at));
        let diag = match member.vis {
            MemberVis::Trait(id) => {
                let trait_span = self.trait_name_span(self.trait_name(id)).unwrap_or(decl);
                let trait_is_std =
                    !trait_span.is_dummy() && self.modules.get(self.module_of(trait_span)).is_std;
                let diag = Diagnostic::error(format!(
                    "{kind} `{name}` comes from the private trait `{owner}`"
                ))
                .with_label(at, format!("`{owner}` is not `pub`"))
                .with_secondary(trait_span, "the trait is declared here");
                if trait_is_std {
                    diag.with_note(STD_INTERNAL_NOTE)
                } else {
                    diag.with_help("mark the trait `pub`")
                }
            }
            MemberVis::Struct(home) => {
                let home_info = self.modules.get(home);
                let module = &home_info.path;
                let diag = Diagnostic::error(format!(
                    "{kind} `{name}` of `{owner}` is private to module `{module}`"
                ))
                .with_label(at, format!("`{owner}` is not `pub`"))
                .with_secondary(decl, "declared here");
                if home_info.is_std {
                    diag.with_note(STD_INTERNAL_NOTE)
                } else {
                    diag.with_help(format!(
                        "make `{owner}` pub; a `pub` method is only visible where its struct is"
                    ))
                }
            }
            MemberVis::Private(home) => {
                let diag = Diagnostic::error(format!("{kind} `{name}` of `{owner}` is private"))
                    .with_label(at, format!("`{name}` is not `pub`"))
                    .with_secondary(decl, "declared here");
                if self.modules.get(home).is_std {
                    diag.with_note(STD_INTERNAL_NOTE)
                } else {
                    diag.with_help("mark it `pub`")
                }
            }
            MemberVis::Public => return,
        };
        self.error(diag);
    }

    /// The index of the field `name` of `class`, reporting a use from a
    /// module that may not see the struct: a field is exactly as visible as
    /// its struct (§4.4 #2).
    pub(crate) fn visible_field(&mut self, class: StructId, name: &ast::Ident) -> Option<u32> {
        let index = self.types.field_index(class, name.as_str())?;
        let Some((home, decl)) = self.hidden_struct(class, name.span) else {
            return Some(index);
        };
        if self.modules.reported.insert((name.span, decl)) {
            let base = &self.types.class(class).path.base;
            let owner = self.display_item(&self.modules.key(home, base), name.span);
            let home_info = self.modules.get(home);
            let module = &home_info.path;
            let diag = Diagnostic::error(format!(
                "field `{}` of `{owner}` is private to module `{module}`",
                name.as_str()
            ))
            .with_label(name.span, format!("`{owner}` is not `pub`"))
            .with_secondary(decl, format!("`{owner}` declared here"));
            let diag = if home_info.is_std {
                diag.with_note(STD_INTERNAL_NOTE)
            } else {
                diag.with_help(format!(
                    "make `{owner}` pub; every field of a `pub struct` is public"
                ))
            };
            self.error(diag);
        }
        Some(index)
    }

    /// The module and the declaration of `class` when that struct is private
    /// to a module other than the one of the code at `at`.
    fn hidden_struct(&self, class: StructId, at: Span) -> Option<(ModuleId, Span)> {
        let path = &self.types.class(class).path;
        let home = match path.module.as_str() {
            "" => self.modules.entry(),
            module => self.modules.by_path(module)?,
        };
        let item = self.modules.get(home).items.get(&path.base)?;
        let hidden = !item.is_pub && home != self.module_of(at);
        (hidden && !self.modules.exempt && !at.is_dummy()).then_some((home, item.span))
    }
}
