//! Lowering a checked `match` into HIR (RFC-0008 §4.8 #2).
//!
//! The subject is evaluated once into a hidden local; every test and every
//! binding reads a part of it. The arms are tested one after another in
//! source order, each by one short-circuit condition over the parts of the
//! subject its pattern constrains; the first that holds binds its names and
//! runs its body, so every arm body is emitted exactly once.
//!
//! Nothing here nests deeper than the patterns do: the arms follow each
//! other rather than nest as `else` branches, and the tests of a wide tuple
//! or a long `|` join into a balanced tree. A part of the subject that the
//! arms read more than once is read once, before them ([`parts`]).

mod parts;

use typhoon_diag::Span;

use self::parts::{PartId, Parts, SUBJECT};
use super::patterns::{Ctor, Pat, PatKind};
use crate::check::Checker;
use crate::hir;
use crate::protocols::build::{and, boolean, expr, int, int_cmp, local, not, or};
use crate::types::TypeId;

/// Reusable hidden locals for arm-by-arm `match` lowering, indexed by
/// enclosing `match` arm nesting depth so nested `match`es never clobber an
/// enclosing `match`, while sequential `match`es at the same depth share one
/// set of locals.
#[derive(Default)]
pub(crate) struct MatchScratch {
    /// Current nesting depth of enclosing `match` arm bodies.
    pub(crate) depth: usize,
    /// Shared `match.done` (`bool`) local at each nesting depth.
    done: Vec<Option<hir::LocalId>>,
    /// Shared `match.tag` (`int`) locals at each `(depth, slot)` for enum tags.
    int_tags: Vec<Vec<hir::LocalId>>,
    /// Shared `match.tag` (`bool`) locals at each `(depth, slot)` for
    /// `T | None` and `Result` tags.
    bool_tags: Vec<Vec<hir::LocalId>>,
}

/// One arm, checked, ready to be lowered.
pub(crate) struct ArmLowering {
    pub(crate) pat: Pat,
    /// The local of each binding, in binding order.
    pub(crate) locals: Vec<hir::LocalId>,
    pub(crate) body: hir::Block,
    /// Whether the body may fall through to the code after the `match`.
    pub(crate) falls: bool,
}

impl Checker<'_> {
    /// The statements of a `match` whose subject was stored in the local
    /// `subject`: the parts of it read more than once, then the arms tested
    /// in order (the `match` is exhaustive, so the last one needs no test).
    /// An arm that matches and falls through sets a hidden flag that skips
    /// the tests of the arms after it; when no arm before another falls
    /// through, reaching that arm's test means none of them matched, so it
    /// needs no flag.
    pub(crate) fn lower_arms_linear(
        &mut self,
        subject: &hir::Expr,
        arms: Vec<ArmLowering>,
    ) -> hir::Block {
        let span = subject.span;
        let last = arms.len().saturating_sub(1);
        let mut parts = self.count_parts(subject, &arms);
        let mut stmts = self.hoist_parts(&mut parts);
        let falls = arms.iter().take(last).any(|arm| arm.falls);
        let done = falls.then(|| self.match_done_local(span));
        let mut fell = false;
        if let Some(done) = done {
            stmts.push(hir::Stmt::Assign {
                local: done,
                value: boolean(false, span),
            });
        }
        for (index, arm) in arms.into_iter().enumerate() {
            let test = if index == last {
                None
            } else {
                self.pattern_test(&arm.pat, SUBJECT, &mut parts)
            };
            let mut body = Vec::new();
            if let Some(done) = done
                && index != last
                && arm.falls
            {
                body.push(hir::Stmt::Assign {
                    local: done,
                    value: boolean(true, span),
                });
            }
            body.extend(self.arm_binds(&arm, &mut parts));
            body.extend(arm.body.stmts);
            let skip = done
                .filter(|_| fell)
                .map(|done| not(local(done, TypeId::BOOL, span)));
            fell |= arm.falls;
            let cond = match (skip, test) {
                (Some(skip), Some(test)) => Some(and(skip, test)),
                (skip, test) => skip.or(test),
            };
            match cond {
                Some(cond) => stmts.push(hir::Stmt::If {
                    cond,
                    then: hir::Block { stmts: body },
                    else_: None,
                }),
                None => stmts.extend(body),
            }
        }
        hir::Block { stmts }
    }

    /// The shared `match.done` (`bool`) local for the current `match` nesting
    /// depth, declaring it on first use at that depth.
    fn match_done_local(&mut self, span: Span) -> hir::LocalId {
        let depth = self.fn_state.match_scratch.depth;
        if self.fn_state.match_scratch.done.len() <= depth {
            self.fn_state.match_scratch.done.resize(depth + 1, None);
        }
        if let Some(id) = self.fn_state.match_scratch.done[depth] {
            return id;
        }
        let id = self.declare_hidden("match.done", TypeId::BOOL, span);
        self.fn_state.match_scratch.done[depth] = Some(id);
        id
    }

    /// The shared `match.tag` local of type `ty` (`int` for enum tags, `bool`
    /// for `T | None` / `Result` tags) at `(depth, slot)`, declaring it on
    /// first use.
    pub(super) fn match_tag_local(&mut self, ty: TypeId, slot: usize, span: Span) -> hir::LocalId {
        let depth = self.fn_state.match_scratch.depth;
        let existing = {
            let pool = if ty == TypeId::INT {
                &mut self.fn_state.match_scratch.int_tags
            } else {
                &mut self.fn_state.match_scratch.bool_tags
            };
            if pool.len() <= depth {
                pool.resize_with(depth + 1, Vec::new);
            }
            pool[depth].get(slot).copied()
        };
        if let Some(id) = existing {
            return id;
        }
        let id = self.declare_hidden("match.tag", ty, span);
        let pool = if ty == TypeId::INT {
            &mut self.fn_state.match_scratch.int_tags
        } else {
            &mut self.fn_state.match_scratch.bool_tags
        };
        pool[depth].push(id);
        id
    }

    /// The assignments of the bindings of `arm` when it matches the subject.
    fn arm_binds(&self, arm: &ArmLowering, parts: &mut Parts) -> Vec<hir::Stmt> {
        let mut binds = Vec::new();
        self.collect_binds(&arm.pat, SUBJECT, parts, &mut binds);
        binds
            .into_iter()
            .map(|(binding, value)| {
                let local = arm.locals[binding];
                hir::Stmt::Assign {
                    local,
                    value: self.binding_value(local, value),
                }
            })
            .collect()
    }

    /// The value a binding stores into `local`: `value` itself, or its `T`
    /// when `value` is a `T | None` the binding was narrowed from
    /// (RFC-0008 §4.4 #2).
    pub(super) fn binding_value(&self, local: hir::LocalId, value: hir::Expr) -> hir::Expr {
        if self.fn_state.locals[local.index()].ty == value.ty {
            return value;
        }
        self.present_value(&value)
    }

    /// The condition under which `pat` matches the part `at`; `None` when
    /// it matches anything. A part is tested for its constructor before its
    /// fields are read.
    fn pattern_test(&self, pat: &Pat, at: PartId, parts: &mut Parts) -> Option<hir::Expr> {
        match &pat.kind {
            PatKind::Wild | PatKind::Bind(_) => None,
            PatKind::Or(alternatives) => {
                let mut tests = Vec::with_capacity(alternatives.len());
                for alt in alternatives {
                    tests.push(self.pattern_test(alt, at, parts)?);
                }
                balanced(tests, or)
            }
            PatKind::Ctor(ctor, fields) => {
                let mut tests: Vec<hir::Expr> =
                    self.part_test(parts, ctor, at).into_iter().collect();
                let field_tys = self.ctor_field_types(ctor, parts.ty(at));
                for (index, (field, &ty)) in fields.iter().zip(&field_tys).enumerate() {
                    if !matches!(field.kind, PatKind::Wild | PatKind::Bind(_)) {
                        let part = self.field_part(parts, at, ctor, index, ty);
                        tests.extend(self.pattern_test(field, part, parts));
                    }
                }
                balanced(tests, and)
            }
        }
    }

    /// The values the bindings of `pat` take when it matches the part `at`,
    /// by binding index.
    fn collect_binds(
        &self,
        pat: &Pat,
        at: PartId,
        parts: &mut Parts,
        out: &mut Vec<(usize, hir::Expr)>,
    ) {
        match &pat.kind {
            PatKind::Bind(binding) => out.push((*binding, parts.value(at).clone())),
            PatKind::Ctor(ctor, fields) => {
                let field_tys = self.ctor_field_types(ctor, parts.ty(at));
                for (index, (field, &ty)) in fields.iter().zip(&field_tys).enumerate() {
                    if matches!(field.kind, PatKind::Bind(_) | PatKind::Ctor(..)) {
                        let part = self.field_part(parts, at, ctor, index, ty);
                        self.collect_binds(field, part, parts, out);
                    }
                }
            }
            // A `|` binds nothing.
            PatKind::Wild | PatKind::Or(_) => {}
        }
    }

    /// The test that `at` was built by `ctor`, beyond what its type already
    /// says; `None` when the type has no other constructor.
    pub(super) fn ctor_test(&self, ctor: &Ctor, at: &hir::Expr) -> Option<hir::Expr> {
        let span = at.span;
        let boxed = || Box::new(at.clone());
        let kind = match ctor {
            Ctor::Variant(tag) => {
                let id = self.types.enum_of(at.ty)?;
                if self.types.enum_info(id).variants.len() == 1 {
                    return None;
                }
                let tag_of = expr(hir::ExprKind::EnumTag(boxed()), TypeId::INT, span);
                return Some(int_cmp(hir::CmpOp::Eq, tag_of, int(i64::from(*tag), span)));
            }
            Ctor::Bool(true) => return Some(at.clone()),
            Ctor::Bool(false) => return Some(not(at.clone())),
            Ctor::None if at.ty == TypeId::UNIT => return None,
            Ctor::None | Ctor::Present => hir::ExprKind::IsNone {
                value: boxed(),
                negated: matches!(ctor, Ctor::Present),
            },
            Ctor::Result(variant) => hir::ExprKind::IsVariant {
                value: boxed(),
                variant: *variant,
                negated: false,
            },
            Ctor::Tuple => return None,
            Ctor::Int(value) => {
                return Some(int_cmp(hir::CmpOp::Eq, at.clone(), int(*value, span)));
            }
            Ctor::Str(value) => hir::ExprKind::StrCmp {
                op: hir::CmpOp::Eq,
                lhs: boxed(),
                rhs: Box::new(expr(hir::ExprKind::Str(value.clone()), TypeId::STR, span)),
            },
        };
        Some(expr(kind, TypeId::BOOL, span))
    }

    /// The field types of `ctor` on a value of type `ty`.
    fn ctor_field_types(&self, ctor: &Ctor, ty: TypeId) -> Vec<TypeId> {
        super::usefulness::ctor_fields(&self.types, ctor, ty)
            .iter()
            .collect()
    }

    /// Field `index`, of type `ty`, of the value `at`, which `ctor` built.
    pub(super) fn ctor_field(
        &self,
        ctor: &Ctor,
        at: &hir::Expr,
        index: usize,
        ty: TypeId,
    ) -> hir::Expr {
        let span = at.span;
        let value = Box::new(at.clone());
        let kind = match ctor {
            Ctor::Variant(tag) => match self.types.enum_of(at.ty) {
                Some(enum_id) => hir::ExprKind::EnumField {
                    value,
                    enum_id,
                    variant_idx: *tag,
                    field_idx: index as u32,
                },
                None => hir::ExprKind::Unit,
            },
            Ctor::Present => return self.present_value(at),
            Ctor::Result(variant) => hir::ExprKind::ResultPayload {
                value,
                variant: *variant,
            },
            Ctor::Tuple => hir::ExprKind::TupleGet {
                tuple: value,
                index: index as u32,
            },
            // No field.
            Ctor::Bool(_) | Ctor::None | Ctor::Int(_) | Ctor::Str(_) => hir::ExprKind::Unit,
        };
        expr(kind, ty, span)
    }

    /// The `T` of the `T | None` value `at`, known not to be `None`: the same
    /// pointer for a reference, the payload of the pair otherwise.
    fn present_value(&self, at: &hir::Expr) -> hir::Expr {
        let Some(inner) = self.types.as_optional(at.ty) else {
            return at.clone();
        };
        if self.types.is_tagged_optional(at.ty) {
            return expr(
                hir::ExprKind::OptionalValue(Box::new(at.clone())),
                inner,
                at.span,
            );
        }
        hir::Expr {
            ty: inner,
            ..at.clone()
        }
    }
}

/// `items` joined by `op` into a balanced tree, evaluated left to right as
/// a chain would be, but nested only logarithmically deep.
fn balanced(
    mut items: Vec<hir::Expr>,
    op: fn(hir::Expr, hir::Expr) -> hir::Expr,
) -> Option<hir::Expr> {
    while items.len() > 1 {
        let mut joined = Vec::with_capacity(items.len().div_ceil(2));
        let mut rest = items.into_iter();
        while let Some(first) = rest.next() {
            joined.push(match rest.next() {
                Some(second) => op(first, second),
                None => first,
            });
        }
        items = joined;
    }
    items.pop()
}
