//! `match` statements and expressions (RFC-0008 §4.4, RFC-0015 §4.7): the
//! subject is an ordinary expression evaluated once; each arm's pattern is
//! checked against its type, each arm body runs in a scope of its own with
//! the pattern's bindings, and the usefulness matrix makes every arm
//! reachable and the whole `match` exhaustive.
//!
//! Every arm starts from the state before the `match`; the states of the
//! arms that fall through are joined afterwards, as for the branches of an
//! `if` (RFC-0003 §4.4, RFC-0004 §4.3 #6).

mod analysis;
mod arm_by_arm;
mod lower;
mod patterns;
mod render;
mod tree;
mod usefulness;

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

pub use self::arm_by_arm::{ArmByArm, arm_by_arm};
use self::lower::ArmLowering;
pub(crate) use self::lower::MatchScratch;
use self::patterns::{ArmPattern, Pat, PatBinding};
use self::tree::{MAX_DECISION_DEPTH, MAX_FUNCTION_TREE_NODES, MAX_TREE_SLOTS, Room, Tree};
use self::usefulness::{Checked, Usefulness};
use crate::bindings::{Assigned, Binding, BindingKind};
use crate::block_values::{
    self, Branch, Construct, Context, Discarded, Outcome, Sink, Tail, into_stmt,
};
use crate::check::{Checker, Flow};
use crate::hir;
use crate::narrow::{self, Narrowed};
use crate::protocols::build::{expr, local};
use crate::types::TypeId;

/// What the arms checked so far agree on, joined one arm at a time, as
/// each is checked: only one state is kept, however many arms there are.
pub(crate) struct ArmJoin {
    /// Whether any of them falls through.
    pub(crate) flow: Flow,
    pub(crate) assigned: Assigned,
    pub(crate) narrowed: Narrowed,
    /// How many arms were joined.
    pub(crate) arms: usize,
}

impl ArmJoin {
    pub(crate) fn new() -> ArmJoin {
        ArmJoin {
            flow: Flow::Diverges,
            assigned: Assigned::default(),
            narrowed: Narrowed::new(),
            arms: 0,
        }
    }

    /// Joins the state an arm left with `flow`, of which only the locals
    /// before the `match`, the first `visible`, are kept: those an arm
    /// declares are gone after it.
    pub(crate) fn add(
        &mut self,
        flow: Flow,
        mut assigned: Assigned,
        mut narrowed: Narrowed,
        visible: usize,
    ) {
        assigned.truncate(visible);
        narrowed.retain(|id, _| id.index() < visible);
        self.assigned = Assigned::join(self.flow, &self.assigned, flow, &assigned);
        let joined = std::mem::take(&mut self.narrowed);
        self.narrowed = narrow::join(self.flow, joined, flow, narrowed);
        if !flow.diverges() {
            self.flow = Flow::Falls;
        }
        self.arms += 1;
    }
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

/// The parts of a `match`, from a statement or an expression.
#[derive(Clone, Copy)]
pub(crate) struct MatchParts<'a> {
    pub(crate) subject: &'a ast::Expr,
    pub(crate) arms: &'a [ast::MatchArm],
    /// The `match` keyword, where exhaustiveness errors point.
    pub(crate) keyword: Span,
    /// From `match` to its closing `}`.
    pub(crate) span: Span,
}

impl<'a> MatchParts<'a> {
    /// The parts of `stmt` when it is a `match` statement.
    pub(crate) fn of(stmt: &'a ast::Stmt) -> Option<MatchParts<'a>> {
        let ast::StmtKind::Match {
            subject,
            arms,
            span,
        } = &stmt.kind
        else {
            return None;
        };
        Some(MatchParts {
            subject,
            arms,
            keyword: *span,
            span: stmt.span,
        })
    }

    /// The parts of `expr` when it is a `match` expression.
    pub(crate) fn of_expr(expr: &'a ast::Expr) -> Option<MatchParts<'a>> {
        let ast::ExprKind::Match {
            subject,
            arms,
            span,
        } = &expr.kind
        else {
            return None;
        };
        Some(MatchParts {
            subject,
            arms,
            keyword: *span,
            span: expr.span,
        })
    }
}

/// A checked `match` whose arms store their own values: its decision tree
/// is built once the store is known (RFC-0015 §4.7 #4).
pub(crate) struct MatchTail {
    subject: hir::Expr,
    arms: Vec<ArmValue>,
    /// The `match` keyword.
    keyword: Span,
    /// From `match` to its closing `}`, where the value is written.
    pub(crate) span: Span,
    /// How many tests the trees in the statements of its arms add to a
    /// path, as [`check::FnState::tree_depth`](crate::check::FnState)
    /// counts them.
    nested: usize,
}

/// One arm of a checked `match`, whose value is not stored yet.
struct ArmValue {
    pat: Pat,
    /// The local of each binding, in binding order.
    locals: Vec<hir::LocalId>,
    body: block_values::Checked,
}

impl Checker<'_> {
    /// `match subject { arms }` as a statement: its arms are in discard
    /// context (RFC-0015 §4.7 #2).
    pub(crate) fn check_match(&mut self, parts: MatchParts<'_>) -> (Option<hir::Stmt>, Flow) {
        let checked = self.check_match_value(parts, Context::Discard(Discarded::MatchArm));
        let flow = checked.outcome.flow();
        let block = self.store(checked, Sink::Discard);
        (into_stmt(block), flow)
    }

    /// `match subject { arms }`, whose arm bodies are checked in `ctx`
    /// (RFC-0015 §4.7 #3): its value has the target's type in a target
    /// context, and that of its first arm with a value in the no-target
    /// one. It diverges when every arm does.
    ///
    /// The patterns are checked first, and the matrix asked about them;
    /// the arm bodies only once that is done. When the checks run out of
    /// work, the `match` gets that one error and nothing else: what the
    /// patterns and the matrix found before is dropped, and neither the
    /// patterns after nor any arm body is checked (RFC-0008 §4.4 #3). The
    /// code after it is checked as after an error: as if a statement did
    /// not fall through, and as if its arms assigned each local they might
    /// assign, so that nothing they might have done is reported again.
    pub(crate) fn check_match_value(
        &mut self,
        parts: MatchParts<'_>,
        ctx: Context,
    ) -> block_values::Checked {
        let subject = self.check_expr(parts.subject);
        let mark = self.diags.len();
        let Ok(checked) = self.check_arm_patterns(parts.arms, subject.ty, parts.keyword) else {
            self.diags.truncate(mark);
            self.report_too_complex(parts.keyword);
            self.assume_arms_ran(parts.arms);
            let outcome = match ctx {
                Context::Discard(_) => Outcome::Diverges,
                _ => Outcome::reported(parts.span),
            };
            return block_values::Checked::bare(outcome);
        };
        let rejected = checked.failed || !checked.found.is_empty() || parts.arms.is_empty();
        for diag in checked.found {
            self.error(diag);
        }
        // The depth of the trees nested in these arms, from zero.
        let outer_depth = std::mem::take(&mut self.fn_state.tree_depth);
        let patterns = checked.patterns.into_iter().zip(checked.types);
        let (arms, branches, flow) = self.check_arm_bodies(parts.arms, patterns, ctx);
        let nested = std::mem::replace(&mut self.fn_state.tree_depth, outer_depth);
        let ty = self.judge_branches(Construct::Match, ctx, branches);
        if rejected {
            self.fn_state.tree_depth = nested.max(outer_depth);
            return block_values::Checked::bare(match flow {
                Flow::Diverges => Outcome::Diverges,
                Flow::Falls => Outcome::reported(parts.span),
            });
        }
        let tail = MatchTail {
            subject,
            arms,
            keyword: parts.keyword,
            span: parts.span,
            nested,
        };
        match (flow, ctx) {
            (Flow::Falls, Context::Target { .. } | Context::NoTarget) => {
                block_values::Checked::bare(Outcome::Value(Tail::Match(Box::new(tail)), ty))
            }
            // A statement, or arms that all exit: nothing is stored, and
            // the tree is built now.
            _ => {
                let stmt = self.store_match(tail, Sink::Discard);
                let outcome = match flow {
                    Flow::Diverges => Outcome::Diverges,
                    Flow::Falls => {
                        let unit = expr(hir::ExprKind::Unit, TypeId::UNIT, parts.span);
                        Outcome::Value(Tail::Expr(unit), TypeId::UNIT)
                    }
                };
                block_values::Checked {
                    block: hir::Block { stmts: vec![stmt] },
                    outcome,
                }
            }
        }
    }

    /// Checks the body of each of `arms`, whose checked patterns are
    /// `patterns`, in `ctx`: every arm starts from the state before the
    /// `match`, and the states of those that fall through are joined after
    /// it, whose flow is returned with the arms and what their diagnostics
    /// need.
    fn check_arm_bodies(
        &mut self,
        arms: &[ast::MatchArm],
        patterns: impl Iterator<Item = (ArmPattern, Vec<TypeId>)>,
        ctx: Context,
    ) -> (Vec<ArmValue>, Vec<Branch>, Flow) {
        let entry = self.fn_state.assigned.clone();
        let entry_narrow = self.fn_state.narrowed.clone();
        let visible = self.fn_state.locals.len();
        let mut values = Vec::with_capacity(arms.len());
        let mut branches = Vec::with_capacity(arms.len());
        let mut join = ArmJoin::new();
        self.in_match_arm(|checker| {
            for (arm, (pattern, types)) in arms.iter().zip(patterns) {
                checker.fn_state.assigned = entry.clone();
                checker.fn_state.narrowed = entry_narrow.clone();
                let (locals, mut body) = checker.in_scope(|checker| {
                    let locals = checker.declare_pattern_bindings(&pattern.bindings, &types);
                    (locals, checker.check_block_in(&arm.body, ctx))
                });
                branches.push(Branch::of("match arm", &arm.body, &mut body));
                let assigned = std::mem::take(&mut checker.fn_state.assigned);
                let narrowed = std::mem::take(&mut checker.fn_state.narrowed);
                join.add(body.outcome.flow(), assigned, narrowed, visible);
                values.push(ArmValue {
                    pat: pattern.pat,
                    locals,
                    body,
                });
            }
        });
        let flow = self.join_arms(join, entry, entry_narrow);
        (values, branches, flow)
    }

    /// The statement `tail` lowers to once each arm stores its value by
    /// `sink`: the trees in the arms first, then that of the `match`.
    pub(crate) fn store_match(&mut self, tail: MatchTail, sink: Sink) -> hir::Stmt {
        let outer_depth = std::mem::replace(&mut self.fn_state.tree_depth, tail.nested);
        let arms = self.in_match_arm(|checker| {
            tail.arms
                .into_iter()
                .map(|arm| {
                    let falls = !arm.body.outcome.flow().diverges();
                    ArmLowering {
                        pat: arm.pat,
                        locals: arm.locals,
                        body: checker.store(arm.body, sink),
                        falls,
                    }
                })
                .collect()
        });
        let stmt = self.lower_match(tail.subject, arms, tail.keyword);
        self.fn_state.tree_depth = self.fn_state.tree_depth.max(outer_depth);
        stmt
    }

    /// Runs `f` with `match_scratch.depth` incremented by one and restores it
    /// unconditionally before returning.
    fn in_match_arm<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        self.fn_state.match_scratch.depth += 1;
        let out = f(self);
        self.fn_state.match_scratch.depth -= 1;
        out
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
            let pattern = self.check_arm_pattern(&arm.pattern, ty, &mut usefulness)?;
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

    /// The state after a `match` whose arms were joined into `join`: what
    /// every arm that falls through agrees on (RFC-0008 §4.4 #4). The
    /// `match` diverges when every arm does, and then, as after an `if`
    /// whose branches all diverge, nothing counts as assigned or narrowed.
    fn join_arms(&mut self, join: ArmJoin, entry: Assigned, entry_narrow: Narrowed) -> Flow {
        if join.arms == 0 {
            self.fn_state.assigned = entry;
            self.fn_state.narrowed = entry_narrow;
            return Flow::Falls;
        }
        self.fn_state.assigned = join.assigned;
        self.fn_state.narrowed = join.narrowed;
        join.flow
    }

    /// The statement a checked `match` lowers to: the subject stored in a
    /// hidden local, then its decision tree, or the arms one after another
    /// when no tree within the bounds of [`tree`] fits them. A `None`
    /// subject has one value, so it only runs for its effects.
    fn lower_match(&mut self, subject: hir::Expr, arms: Vec<ArmLowering>, span: Span) -> hir::Stmt {
        let ty = subject.ty;
        // The trees in the arms add tests to the paths through this one
        // already, and a tree of `d` tests on a path counts as `d - 1` more
        // for the `match` whose arm holds it.
        let nested = self.fn_state.tree_depth;
        let room = Room {
            slots: MAX_TREE_SLOTS.saturating_sub(self.fn_state.tree_slots),
            nodes: MAX_FUNCTION_TREE_NODES.saturating_sub(self.fn_state.tree_nodes),
            depth: MAX_DECISION_DEPTH.saturating_sub(nested),
        };
        // A test may have every `match` lowered arm by arm, to count what
        // that lowering emits.
        let counting = arm_by_arm::recording();
        let tree = if counting {
            None
        } else {
            Tree::build(&self.types, &arms, ty, room)
        };
        // The subject of a tree is `match.tree`, so that every local a tree
        // declares is known by its name (see `hir::Function::tree_slots`).
        let name = if tree.is_some() {
            "match.tree"
        } else {
            "match"
        };
        let (mut stmts, at) = if ty == TypeId::UNIT {
            let at = expr(hir::ExprKind::Unit, ty, span);
            (vec![hir::Stmt::Expr(subject)], at)
        } else {
            let id = self.declare_match_local(name, ty, span);
            let assign = hir::Stmt::Assign {
                local: id,
                value: subject,
            };
            (vec![assign], local(id, ty, span))
        };
        match tree {
            Some(tree) => {
                self.fn_state.tree_slots = self.fn_state.tree_slots.saturating_add(tree.slots);
                self.fn_state.tree_nodes = self.fn_state.tree_nodes.saturating_add(tree.nodes);
                self.fn_state.tree_depth = nested + tree.depth.saturating_sub(1);
                stmts.extend(self.emit_tree(tree, at, arms));
            }
            None if counting => stmts.extend(self.lower_counted(&at, arms)),
            None => stmts.extend(self.lower_arms_linear(&at, arms).stmts),
        }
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
