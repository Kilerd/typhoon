//! Who may call a method (RFC-0005 §4.4 #2).
//!
//! A method or associated function of an inherent `impl` is private to the
//! struct's module unless it is `pub`; a method that comes from a trait
//! (written in an `impl Trait for S`, or a default it adopts) is as visible
//! as the trait; derived methods and the builtin traits' are visible
//! everywhere. Each is recorded under the span of its declaration's name,
//! which every signature, instance and default copy of it keeps, and checked
//! where it is called: by name, through an operator, or by a builtin that
//! dispatches to it. A use inside a template or a trait default is judged
//! from the module that declares the body (§4.3 #6).

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use super::ModuleId;
use crate::check::Checker;
use crate::hir;
use crate::traits::{Builtin, TraitId};

/// Who may call one method.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MemberVis {
    /// Every module.
    Public,
    /// Only the module of its struct.
    Private(ModuleId),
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
        owner: &ast::StructDecl,
        via: Option<TraitId>,
    ) {
        let (vis, owner) = match via {
            Some(id) if Builtin::of_id(id).is_some() => (MemberVis::Public, String::new()),
            Some(id) => (MemberVis::Trait(id), self.trait_name(id).to_string()),
            None if method.is_pub => (MemberVis::Public, String::new()),
            None => (
                MemberVis::Private(self.module_of(owner.name.span)),
                self.decl_key(&owner.name),
            ),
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
            MemberVis::Private(home) => home == here,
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
            MemberVis::Trait(id) => Diagnostic::error(format!(
                "{kind} `{name}` comes from the private trait `{owner}`"
            ))
            .with_label(at, format!("`{owner}` is not `pub`"))
            .with_secondary(
                self.trait_name_span(self.trait_name(id)).unwrap_or(decl),
                "the trait is declared here",
            )
            .with_help("mark the trait `pub`"),
            _ => Diagnostic::error(format!("{kind} `{name}` of `{owner}` is private"))
                .with_label(at, format!("`{name}` is not `pub`"))
                .with_secondary(decl, "declared here")
                .with_help("mark it `pub`"),
        };
        self.error(diag);
    }
}
