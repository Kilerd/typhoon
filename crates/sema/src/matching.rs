//! `match` statements (RFC-0008 §4.4): the subject is an ordinary
//! expression evaluated once; each arm's pattern is checked against its
//! type, each arm body runs in a scope of its own with the pattern's
//! bindings, and the usefulness matrix makes every arm reachable and the
//! whole `match` exhaustive.
//!
//! Every arm starts from the state before the `match`; the states of the
//! arms that fall through are joined afterwards, as for the branches of an
//! `if` (RFC-0003 §4.4, RFC-0004 §4.3 #6).

mod analysis;
mod lower;
mod patterns;
mod tree;
mod usefulness;

use typhoon_ast as ast;
use typhoon_diag::Span;

use self::lower::ArmLowering;
use self::patterns::{ArmPattern, PatBinding};
use self::tree::Tree;
use crate::bindings::{Assigned, Binding, BindingKind};
use crate::check::{Checker, Flow};
use crate::hir;
use crate::narrow::{self, Narrowed};
use crate::protocols::build::{expr, local};
use crate::types::TypeId;

/// What one arm leaves behind when it falls through.
struct ArmExit {
    flow: Flow,
    assigned: Assigned,
    narrowed: Narrowed,
}

impl Checker<'_> {
    /// `match subject { arms }`; `span` is the `match` keyword.
    pub(crate) fn check_match(
        &mut self,
        subject: &ast::Expr,
        arms: &[ast::MatchArm],
        span: Span,
    ) -> (Option<hir::Stmt>, Flow) {
        let subject = self.check_expr(subject);
        let ty = subject.ty;
        let entry = self.fn_state.assigned.clone();
        let entry_narrow = self.fn_state.narrowed.clone();
        let mut patterns: Vec<ArmPattern> = Vec::with_capacity(arms.len());
        let mut lowered = Vec::with_capacity(arms.len());
        let mut exits = Vec::with_capacity(arms.len());
        let mut sound = true;
        for (index, arm) in arms.iter().enumerate() {
            patterns.push(self.check_arm_pattern(&arm.pattern, ty));
            if patterns.iter().any(|p| p.failed) || self.report_unreachable(&patterns, index, ty) {
                sound = false;
            }
            let types = self.binding_types(&patterns, index, ty);
            self.fn_state.assigned = entry.clone();
            self.fn_state.narrowed = entry_narrow.clone();
            let bindings = &patterns[index].bindings;
            let (locals, body, flow) = self.in_scope(|checker| {
                let locals = checker.declare_pattern_bindings(bindings, &types);
                let (body, flow) = checker.check_block(&arm.body);
                (locals, body, flow)
            });
            exits.push(ArmExit {
                flow,
                assigned: std::mem::take(&mut self.fn_state.assigned),
                narrowed: std::mem::take(&mut self.fn_state.narrowed),
            });
            lowered.push(ArmLowering {
                pat: patterns[index].pat.clone(),
                locals,
                body,
            });
        }
        if sound && !arms.is_empty() && self.report_non_exhaustive(&patterns, ty, span) {
            sound = false;
        }
        let flow = self.join_arms(exits, entry, entry_narrow);
        if !sound || arms.is_empty() {
            return (None, flow);
        }
        (Some(self.lower_match(subject, lowered, span)), flow)
    }

    /// Declares the bindings of one arm in the current scope, with their
    /// (possibly narrowed) `types`, returning their locals.
    fn declare_pattern_bindings(
        &mut self,
        bindings: &[PatBinding],
        types: &[TypeId],
    ) -> Vec<hir::LocalId> {
        let loop_depth = self.fn_state.loop_depth;
        bindings
            .iter()
            .zip(types)
            .map(|(binding, &ty)| {
                let kind = if ty == TypeId::ERROR {
                    Binding::HIDDEN
                } else {
                    Binding {
                        kind: BindingKind::Pattern,
                        mutable: binding.mutable,
                        loop_depth,
                    }
                };
                let name = &binding.name;
                self.declare_local(name.as_str(), ty, name.span, kind, true)
            })
            .collect()
    }

    /// The state after a `match` whose arms left `exits`: what every arm that
    /// falls through agrees on (RFC-0008 §4.4 #4). The `match` diverges when
    /// every arm does.
    fn join_arms(&mut self, exits: Vec<ArmExit>, entry: Assigned, entry_narrow: Narrowed) -> Flow {
        let mut exits = exits.into_iter();
        let Some(first) = exits.next() else {
            self.fn_state.assigned = entry;
            self.fn_state.narrowed = entry_narrow;
            return Flow::Falls;
        };
        let (mut flow, mut assigned, mut narrowed) = (first.flow, first.assigned, first.narrowed);
        for exit in exits {
            assigned = Assigned::join(flow, &assigned, exit.flow, &exit.assigned);
            narrowed = narrow::join(flow, narrowed, exit.flow, exit.narrowed);
            if !exit.flow.diverges() {
                flow = Flow::Falls;
            }
        }
        self.fn_state.assigned = assigned;
        self.fn_state.narrowed = narrowed;
        flow
    }

    /// The statement a checked `match` lowers to: the subject stored in a
    /// hidden local, then the arms. A `None` subject has one value, so it
    /// only runs for its effects.
    fn lower_match(&mut self, subject: hir::Expr, arms: Vec<ArmLowering>, span: Span) -> hir::Stmt {
        let ty = subject.ty;
        let (mut stmts, id) = if ty == TypeId::UNIT {
            (vec![hir::Stmt::Expr(subject)], None)
        } else {
            let id = self.declare_hidden("match", ty, span);
            let assign = hir::Stmt::Assign {
                local: id,
                value: subject,
            };
            (vec![assign], Some(id))
        };
        match Tree::build(self, &arms, ty) {
            Some(tree) => stmts.extend(self.emit_tree(tree, id, arms, span)),
            None => {
                let at = match id {
                    Some(id) => local(id, ty, span),
                    None => expr(hir::ExprKind::Unit, ty, span),
                };
                stmts.extend(self.lower_arms_linear(&at, arms).stmts);
            }
        }
        hir::Stmt::Group(hir::Block { stmts })
    }
}
