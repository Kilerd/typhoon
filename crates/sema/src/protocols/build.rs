//! Small constructors for the HIR the checker synthesizes (DESIGN §3.11).

use typhoon_diag::Span;

use crate::hir;
use crate::types::TypeId;

/// FNV-1a's 64-bit offset basis and prime, the field / member hash mixer.
pub(super) const HASH_SEED: i64 = 0xcbf2_9ce4_8422_2325_u64 as i64;
const HASH_PRIME: i64 = 0x0000_0100_0000_01b3;

/// Small constructors for synthesized HIR.
pub(crate) fn expr(kind: hir::ExprKind, ty: TypeId, span: Span) -> hir::Expr {
    hir::Expr { kind, ty, span }
}

pub(crate) fn local(id: hir::LocalId, ty: TypeId, span: Span) -> hir::Expr {
    expr(hir::ExprKind::Local(id), ty, span)
}

pub(crate) fn int(value: i64, span: Span) -> hir::Expr {
    expr(hir::ExprKind::Int(value), TypeId::INT, span)
}

pub(crate) fn boolean(value: bool, span: Span) -> hir::Expr {
    expr(hir::ExprKind::Bool(value), TypeId::BOOL, span)
}

pub(crate) fn not(value: hir::Expr) -> hir::Expr {
    let span = value.span;
    expr(hir::ExprKind::Not(Box::new(value)), TypeId::BOOL, span)
}

pub(crate) fn and(lhs: hir::Expr, rhs: hir::Expr) -> hir::Expr {
    let span = lhs.span;
    expr(
        hir::ExprKind::And {
            lhs: Box::new(lhs),
            rhs: Box::new(rhs),
        },
        TypeId::BOOL,
        span,
    )
}

pub(crate) fn or(lhs: hir::Expr, rhs: hir::Expr) -> hir::Expr {
    let span = lhs.span;
    expr(
        hir::ExprKind::Or {
            lhs: Box::new(lhs),
            rhs: Box::new(rhs),
        },
        TypeId::BOOL,
        span,
    )
}

pub(crate) fn int_cmp(op: hir::CmpOp, lhs: hir::Expr, rhs: hir::Expr) -> hir::Expr {
    let span = lhs.span;
    expr(
        hir::ExprKind::IntCmp {
            op,
            lhs: Box::new(lhs),
            rhs: Box::new(rhs),
        },
        TypeId::BOOL,
        span,
    )
}

pub(super) fn assign(local: hir::LocalId, value: hir::Expr) -> hir::Stmt {
    hir::Stmt::Assign { local, value }
}

/// Adds a local to a synthesized function. The names are distinct within
/// each function, since the native backend names its stack slots after them.
pub(super) fn push_local(
    locals: &mut Vec<hir::Local>,
    name: &str,
    ty: TypeId,
    span: Span,
) -> hir::LocalId {
    locals.push(hir::Local {
        name: name.to_string(),
        ty,
        span,
        is_param: false,
        members_in_place: false,
    });
    hir::LocalId(locals.len() as u32 - 1)
}

/// `(acc ^ value) * PRIME`, wrapping.
pub(super) fn mix(acc: hir::Expr, value: hir::Expr) -> hir::Expr {
    let span = acc.span;
    let xored = expr(
        hir::ExprKind::IntBin {
            op: hir::IntOp::BitXor,
            lhs: Box::new(acc),
            rhs: Box::new(value),
        },
        TypeId::INT,
        span,
    );
    expr(
        hir::ExprKind::IntBin {
            op: hir::IntOp::Mul,
            lhs: Box::new(xored),
            rhs: Box::new(int(HASH_PRIME, span)),
        },
        TypeId::INT,
        span,
    )
}

pub(super) fn ret(value: hir::Expr) -> hir::Stmt {
    hir::Stmt::Return(Some(value))
}

/// `if cond: then`.
pub(super) fn when(cond: hir::Expr, then: Vec<hir::Stmt>) -> hir::Stmt {
    hir::Stmt::If {
        cond,
        then: hir::Block { stmts: then },
        else_: None,
    }
}

/// Member `index` of the tuple local `tuple`.
pub(super) fn member(
    tuple: hir::LocalId,
    ty: TypeId,
    index: usize,
    member_ty: TypeId,
    span: Span,
) -> hir::Expr {
    expr(
        hir::ExprKind::TupleGet {
            tuple: Box::new(local(tuple, ty, span)),
            index: index as u32,
        },
        member_ty,
        span,
    )
}
