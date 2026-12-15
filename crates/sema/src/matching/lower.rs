//! Lowering a checked `match` into HIR (RFC-0008 §4.8 #2).
//!
//! The subject is evaluated once into a hidden local; every test and every
//! binding reads a part of it. The arms are tested one after another in
//! source order, each by one short-circuit condition over the parts of the
//! subject its pattern constrains; the first that holds binds its names and
//! runs its body, so every arm body is emitted exactly once.

use super::patterns::{Ctor, Pat, PatKind};
use crate::check::Checker;
use crate::hir;
use crate::protocols::build::{and, expr, int, int_cmp, not, or};
use crate::types::TypeId;

/// One arm, checked, ready to be lowered.
pub(crate) struct ArmLowering {
    pub(crate) pat: Pat,
    /// The local of each binding, in binding order.
    pub(crate) locals: Vec<hir::LocalId>,
    pub(crate) body: hir::Block,
}

impl Checker<'_> {
    /// The statements of a `match` whose subject was stored in the local
    /// `subject`: the arms tested in order (the `match` is exhaustive, so
    /// the last one needs no test).
    pub(crate) fn lower_arms_linear(
        &mut self,
        subject: &hir::Expr,
        arms: Vec<ArmLowering>,
    ) -> hir::Block {
        let mut chain: Option<hir::Block> = None;
        for arm in arms.into_iter().rev() {
            let mut binds = Vec::new();
            self.collect_binds(&arm.pat, subject, &mut binds);
            let mut stmts: Vec<hir::Stmt> = binds
                .into_iter()
                .map(|(binding, value)| {
                    let local = arm.locals[binding];
                    hir::Stmt::Assign {
                        local,
                        value: self.binding_value(local, value),
                    }
                })
                .collect();
            stmts.extend(arm.body.stmts);
            let then = hir::Block { stmts };
            chain = Some(match (chain, self.pattern_test(&arm.pat, subject)) {
                (Some(else_), Some(cond)) => hir::Block {
                    stmts: vec![hir::Stmt::If {
                        cond,
                        then,
                        else_: Some(else_),
                    }],
                },
                // The last arm, or one that matches anything (only the last
                // can: anything after it would be unreachable).
                (_, None) | (None, Some(_)) => then,
            });
        }
        chain.unwrap_or_default()
    }

    /// The value a binding stores into `local`: `value` itself, or its `T`
    /// when `value` is a `T | None` the binding was narrowed from
    /// (RFC-0008 §4.4 #2).
    pub(crate) fn binding_value(&self, local: hir::LocalId, value: hir::Expr) -> hir::Expr {
        if self.fn_state.locals[local.index()].ty == value.ty {
            return value;
        }
        self.present_value(&value)
    }

    /// The condition under which `pat` matches the value `at`; `None` when it
    /// matches anything.
    pub(crate) fn pattern_test(&self, pat: &Pat, at: &hir::Expr) -> Option<hir::Expr> {
        match &pat.kind {
            PatKind::Wild | PatKind::Bind(_) => None,
            PatKind::Or(alternatives) => {
                let mut tests = Vec::with_capacity(alternatives.len());
                for alt in alternatives {
                    tests.push(self.pattern_test(alt, at)?);
                }
                tests.into_iter().reduce(or)
            }
            PatKind::Ctor(ctor, fields) => {
                let own = self.ctor_test(ctor, at);
                let field_tys = self.ctor_field_types(ctor, at.ty);
                let parts = fields.iter().enumerate().filter_map(|(index, field)| {
                    let part = self.ctor_field(ctor, at, index, field_tys[index]);
                    self.pattern_test(field, &part)
                });
                own.into_iter().chain(parts).reduce(and)
            }
        }
    }

    /// The values the bindings of `pat` take when it matches `at`, by
    /// binding index.
    fn collect_binds(&self, pat: &Pat, at: &hir::Expr, out: &mut Vec<(usize, hir::Expr)>) {
        match &pat.kind {
            PatKind::Bind(binding) => out.push((*binding, at.clone())),
            PatKind::Ctor(ctor, fields) => {
                let field_tys = self.ctor_field_types(ctor, at.ty);
                for (index, field) in fields.iter().enumerate() {
                    let part = self.ctor_field(ctor, at, index, field_tys[index]);
                    self.collect_binds(field, &part, out);
                }
            }
            // A `|` binds nothing.
            PatKind::Wild | PatKind::Or(_) => {}
        }
    }

    /// The test that `at` was built by `ctor`, beyond what its type already
    /// says; `None` when the type has no other constructor.
    pub(crate) fn ctor_test(&self, ctor: &Ctor, at: &hir::Expr) -> Option<hir::Expr> {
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
    pub(crate) fn ctor_field_types(&self, ctor: &Ctor, ty: TypeId) -> Vec<TypeId> {
        super::usefulness::Matrix { types: &self.types }.fields(ctor, ty)
    }

    /// Field `index`, of type `ty`, of the value `at`, which `ctor` built.
    pub(crate) fn ctor_field(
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
    pub(crate) fn present_value(&self, at: &hir::Expr) -> hir::Expr {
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
