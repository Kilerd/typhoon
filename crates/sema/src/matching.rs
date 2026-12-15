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
mod usefulness;

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use self::lower::ArmLowering;
use self::patterns::{ArmPattern, PatBinding};
use self::usefulness::{Checked, Usefulness};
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

/// The patterns of the arms of a `match`, checked before their bodies.
struct ArmPatterns {
    patterns: Vec<ArmPattern>,
    /// The type of each binding of each arm, narrowed where the arms before
    /// it leave no `None` (RFC-0008 §4.4 #2).
    types: Vec<Vec<TypeId>>,
    /// What the matrix found: unreachable arms and `|` alternatives, and the
    /// missing patterns, held back until it has decided everything.
    found: Vec<Diagnostic>,
    /// Whether a pattern failed to check.
    failed: bool,
}

impl Checker<'_> {
    /// `match subject { arms }`; `span` is the `match` keyword.
    ///
    /// The patterns are checked first, and the matrix asked about them;
    /// the arm bodies only once that is done. When the checks run out of
    /// work, the `match` gets that one error and nothing else: what the
    /// matrix found before is dropped, and neither the patterns after nor
    /// any arm body is checked (RFC-0008 §4.4 #3). The code after it is
    /// checked as after an error: as if the `match` did not fall through
    /// and its arms assigned every local, so that nothing they might have
    /// done is reported again.
    pub(crate) fn check_match(
        &mut self,
        subject: &ast::Expr,
        arms: &[ast::MatchArm],
        span: Span,
    ) -> (Option<hir::Stmt>, Flow) {
        let subject = self.check_expr(subject);
        let ty = subject.ty;
        let Ok(checked) = self.check_arm_patterns(arms, ty, span) else {
            self.report_too_complex(span);
            self.fn_state.assigned.assume_assigned();
            return (None, Flow::Diverges);
        };
        let rejected = checked.failed || !checked.found.is_empty() || arms.is_empty();
        for diag in checked.found {
            self.error(diag);
        }
        let entry = self.fn_state.assigned.clone();
        let entry_narrow = self.fn_state.narrowed.clone();
        let mut lowered = Vec::with_capacity(arms.len());
        let mut exits = Vec::with_capacity(arms.len());
        let parts = checked.patterns.into_iter().zip(checked.types);
        for (arm, (pattern, types)) in arms.iter().zip(parts) {
            self.fn_state.assigned = entry.clone();
            self.fn_state.narrowed = entry_narrow.clone();
            let (locals, body, flow) = self.in_scope(|checker| {
                let locals = checker.declare_pattern_bindings(&pattern.bindings, &types);
                let (body, flow) = checker.check_block(&arm.body);
                (locals, body, flow)
            });
            exits.push(ArmExit {
                flow,
                assigned: std::mem::take(&mut self.fn_state.assigned),
                narrowed: std::mem::take(&mut self.fn_state.narrowed),
            });
            lowered.push(ArmLowering {
                pat: pattern.pat,
                locals,
                body,
            });
        }
        let flow = self.join_arms(exits, entry, entry_narrow);
        if rejected {
            return (None, flow);
        }
        (Some(self.lower_match(subject, lowered, span)), flow)
    }

    /// Checks the pattern of each of `arms` against the subject type `ty`,
    /// and asks the matrix whether each is reachable, how its bindings
    /// narrow, and, at the `match` keyword `span`, what no arm matches. A
    /// pattern that failed to check stands for anything, so past one the
    /// matrix is asked nothing more; an arm or alternative that no value
    /// reaches does not keep the `match` from being checked for
    /// exhaustiveness (RFC-0008 §4.4 #3).
    fn check_arm_patterns(
        &mut self,
        arms: &[ast::MatchArm],
        ty: TypeId,
        span: Span,
    ) -> Checked<ArmPatterns> {
        let mut usefulness = Usefulness::new()?;
        let mut checked = ArmPatterns {
            patterns: Vec::with_capacity(arms.len()),
            types: Vec::with_capacity(arms.len()),
            found: Vec::new(),
            failed: false,
        };
        let mut catch_all = None;
        for arm in arms {
            let pattern = self.check_arm_pattern(&arm.pattern, ty);
            checked.failed |= pattern.failed;
            let types = if checked.failed {
                pattern.bindings.iter().map(|b| b.ty).collect()
            } else {
                let earlier = catch_all.map(|i: usize| &checked.patterns[i]);
                let arm = (&pattern, usefulness.intern(&pattern.pat)?);
                self.find_unreachable(&mut usefulness, earlier, arm, ty, &mut checked.found)?;
                let types = self.binding_types(&mut usefulness, arm, ty)?;
                usefulness.add_arm(arm.1)?;
                types
            };
            if catch_all.is_none() && pattern.pat.is_catch_all() {
                catch_all = Some(checked.patterns.len());
            }
            checked.patterns.push(pattern);
            checked.types.push(types);
        }
        if !checked.failed && !arms.is_empty() {
            let missing = self.non_exhaustive(&mut usefulness, ty, span)?;
            checked.found.extend(missing);
        }
        Ok(checked)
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
    /// every arm does, and then, as after an `if` whose branches all diverge,
    /// nothing counts as assigned or narrowed.
    fn join_arms(&mut self, exits: Vec<ArmExit>, entry: Assigned, entry_narrow: Narrowed) -> Flow {
        if exits.is_empty() {
            self.fn_state.assigned = entry;
            self.fn_state.narrowed = entry_narrow;
            return Flow::Falls;
        }
        let mut flow = Flow::Diverges;
        let mut assigned = Assigned::default();
        let mut narrowed = Narrowed::new();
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
        let (mut stmts, at) = if ty == TypeId::UNIT {
            let at = expr(hir::ExprKind::Unit, ty, span);
            (vec![hir::Stmt::Expr(subject)], at)
        } else {
            let id = self.declare_match_local("match", ty, span);
            let assign = hir::Stmt::Assign {
                local: id,
                value: subject,
            };
            (vec![assign], local(id, ty, span))
        };
        stmts.extend(self.lower_arms_linear(&at, arms).stmts);
        hir::Stmt::Group(hir::Block { stmts })
    }

    /// Declares a hidden local that the arms read the subject, or a part of
    /// it, from: a member of a tuple it holds is read where it is held, so
    /// an arm that tests every member of a wide tuple does not copy the
    /// tuple for each.
    fn declare_match_local(&mut self, prefix: &str, ty: TypeId, span: Span) -> hir::LocalId {
        let id = self.declare_hidden(prefix, ty, span);
        if let Some(local) = self.fn_state.locals.get_mut(id.index()) {
            local.members_in_place = true;
        }
        id
    }
}
