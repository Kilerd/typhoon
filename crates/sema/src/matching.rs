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
use typhoon_diag::Span;

use self::lower::ArmLowering;
use self::patterns::{ArmPattern, PatBinding};
use self::usefulness::{Checked, TooComplex, Usefulness};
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
        let mut usefulness = Usefulness::new();
        let mut patterns: Vec<ArmPattern> = Vec::with_capacity(arms.len());
        let mut lowered = Vec::with_capacity(arms.len());
        let mut exits = Vec::with_capacity(arms.len());
        // A pattern that failed to check stands for anything, and checks
        // that ran out of work decide nothing, so after either the matrix is
        // asked nothing more. An arm or alternative that no value reaches
        // does not keep the `match` from being checked for exhaustiveness
        // (RFC-0008 §4.4 #3).
        let mut failed = false;
        let mut too_complex = false;
        let mut unreachable = false;
        let mut catch_all = None;
        for arm in arms {
            let pattern = self.check_arm_pattern(&arm.pattern, ty);
            failed |= pattern.failed;
            let mut types = pattern.bindings.iter().map(|b| b.ty).collect();
            if !failed && !too_complex {
                let earlier = catch_all.map(|i: usize| &patterns[i]);
                match self.analyze_arm(&mut usefulness, earlier, &pattern, ty) {
                    Ok((reported, narrowed)) => {
                        unreachable |= reported;
                        types = narrowed;
                    }
                    Err(TooComplex) => {
                        too_complex = true;
                        self.report_too_complex(span);
                    }
                }
            }
            if catch_all.is_none() && pattern.pat.is_catch_all() {
                catch_all = Some(patterns.len());
            }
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
                pat: pattern.pat.clone(),
                locals,
                body,
            });
            patterns.push(pattern);
        }
        let mut missing = false;
        if !failed && !too_complex && !arms.is_empty() {
            match self.report_non_exhaustive(&mut usefulness, ty, span) {
                Ok(reported) => missing = reported,
                Err(TooComplex) => {
                    too_complex = true;
                    self.report_too_complex(span);
                }
            }
        }
        let flow = self.join_arms(exits, entry, entry_narrow);
        if failed || too_complex || unreachable || missing || arms.is_empty() {
            return (None, flow);
        }
        (Some(self.lower_match(subject, lowered, span)), flow)
    }

    /// Asks the arms before `pattern`, which `usefulness` holds, whether it
    /// is reachable and how its bindings narrow, reporting what is
    /// unreachable, then adds it to them. `catch_all` is the first
    /// catch-all of the earlier arms.
    fn analyze_arm(
        &mut self,
        usefulness: &mut Usefulness,
        catch_all: Option<&ArmPattern>,
        pattern: &ArmPattern,
        ty: TypeId,
    ) -> Checked<(bool, Vec<TypeId>)> {
        let reported = self.report_unreachable(usefulness, catch_all, pattern, ty)?;
        let types = self.binding_types(usefulness, pattern, ty)?;
        let id = usefulness.intern(&pattern.pat);
        usefulness.add_arm(id)?;
        Ok((reported, types))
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
            let id = self.declare_hidden("match", ty, span);
            let assign = hir::Stmt::Assign {
                local: id,
                value: subject,
            };
            (vec![assign], local(id, ty, span))
        };
        stmts.extend(self.lower_arms_linear(&at, arms).stmts);
        hir::Stmt::Group(hir::Block { stmts })
    }
}
