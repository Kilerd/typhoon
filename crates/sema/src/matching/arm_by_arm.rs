//! Every `match` lowered arm by arm, against what [`linear_cost`] counted
//! for it, for the tests that hold that count to the code (RFC-0008 §4.8
//! #2): the bound of a tree is set from it, so it must never count more
//! than the arm-by-arm lowering emits.
//!
//! While [`arm_by_arm`] runs, no `match` is given a tree. Each is lowered
//! arm by arm with every arm body set apart as one `Stmt::Group`, which the
//! lowering itself never emits, and what it emitted besides the bodies is
//! counted in the units of [`linear_cost`]: each `if`, each test in the
//! condition of one (what is not an `and`, an `or` or a `not` of others),
//! and each store.

use std::cell::RefCell;

use super::lower::ArmLowering;
use super::tree::linear_cost;
use crate::check::Checker;
use crate::hir;

thread_local! {
    /// The `match`es lowered on this thread while [`arm_by_arm`] runs;
    /// `None` when it does not.
    static LOWERED: RefCell<Option<Vec<ArmByArm>>> = const { RefCell::new(None) };
}

/// One `match` lowered arm by arm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArmByArm {
    /// What [`linear_cost`] counted for it.
    pub counted: usize,
    /// What the lowering emitted, besides the store of the subject and the
    /// arm bodies.
    pub emitted: usize,
}

/// Puts back, when dropped, what [`LOWERED`] held before [`arm_by_arm`].
struct Restore(Option<Vec<ArmByArm>>);

impl Drop for Restore {
    fn drop(&mut self) {
        LOWERED.set(self.0.take());
    }
}

/// Runs `check`, which type-checks programs on this thread, with every
/// `match` lowered arm by arm; and the `match`es it lowered, in the order
/// lowered, or a message naming those counted as costing more than they
/// emitted.
#[doc(hidden)]
pub fn arm_by_arm<R>(check: impl FnOnce() -> R) -> (R, Result<Vec<ArmByArm>, String>) {
    let restore = Restore(LOWERED.replace(Some(Vec::new())));
    let result = check();
    let lowered = LOWERED.replace(None).unwrap_or_default();
    drop(restore);
    let over: Vec<&ArmByArm> = lowered.iter().filter(|m| m.counted > m.emitted).collect();
    if over.is_empty() {
        return (result, Ok(lowered));
    }
    let message = format!(
        "`match`es counted as costing more arm by arm than lowering them so emits: {over:?}"
    );
    (result, Err(message))
}

/// Whether [`arm_by_arm`] is running on this thread.
pub(super) fn recording() -> bool {
    LOWERED.with_borrow(Option::is_some)
}

impl Checker<'_> {
    /// The arms of a `match` whose subject is `subject`, lowered arm by arm
    /// and counted while [`arm_by_arm`] runs.
    pub(super) fn lower_counted(
        &mut self,
        subject: &hir::Expr,
        mut arms: Vec<ArmLowering>,
    ) -> Vec<hir::Stmt> {
        let counted = linear_cost(&self.types, &arms, subject.ty);
        for arm in &mut arms {
            let body = std::mem::take(&mut arm.body);
            arm.body.stmts.push(hir::Stmt::Group(body));
        }
        let stmts = self.lower_arms_linear(subject, arms).stmts;
        let emitted = emitted(&stmts);
        LOWERED.with_borrow_mut(|lowered| {
            if let Some(lowered) = lowered {
                lowered.push(ArmByArm { counted, emitted });
            }
        });
        stmts
    }
}

/// The `if`s, the tests in their conditions and the stores in `stmts`, but
/// for those in an arm body.
fn emitted(stmts: &[hir::Stmt]) -> usize {
    stmts
        .iter()
        .map(|stmt| match stmt {
            hir::Stmt::If { cond, then, else_ } => {
                let other = else_.as_ref().map_or(0, |block| emitted(&block.stmts));
                tests(cond)
                    .saturating_add(emitted(&then.stmts))
                    .saturating_add(other)
                    .saturating_add(1)
            }
            hir::Stmt::Assign { .. } => 1,
            // An arm body.
            hir::Stmt::Group(_) => 0,
            // Not emitted by the lowering.
            hir::Stmt::Expr(_)
            | hir::Stmt::While { .. }
            | hir::Stmt::ForRange { .. }
            | hir::Stmt::ForEach { .. }
            | hir::Stmt::Switch { .. }
            | hir::Stmt::SetIndex { .. }
            | hir::Stmt::SetByte { .. }
            | hir::Stmt::DictSet { .. }
            | hir::Stmt::SetField { .. }
            | hir::Stmt::Return(_)
            | hir::Stmt::Panic(_)
            | hir::Stmt::ProcessExit(_)
            | hir::Stmt::Break
            | hir::Stmt::Continue => 0,
        })
        .fold(0, usize::saturating_add)
}

/// The tests in the condition `cond`: what is not an `and`, an `or` or a
/// `not` of others.
fn tests(cond: &hir::Expr) -> usize {
    if let hir::ExprKind::And { lhs, rhs } | hir::ExprKind::Or { lhs, rhs } = &cond.kind {
        tests(lhs).saturating_add(tests(rhs))
    } else if let hir::ExprKind::Not(value) = &cond.kind {
        tests(value)
    } else {
        1
    }
}
