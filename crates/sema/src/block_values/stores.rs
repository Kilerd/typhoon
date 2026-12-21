//! The statements whose whole value is an `if` (RFC-0015 §4.6 #1, §4.11
//! #2): `let x [: T] = if ...;` and `x = if ...;` assign the local in each
//! branch, `return if ...;` returns from each branch. The branches are
//! checked before the store is committed (§4.6 #4), and the store is
//! recorded as every store is, after coercion to the local's type (§4.6 #5).

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use super::{Context, Discarded, IfParts, Outcome, Sink, into_stmt};
use crate::check::{Checker, Flow};
use crate::hir;
use crate::types::TypeId;

impl Checker<'_> {
    /// `let [mut] x [: T] = if ...;`, where `declared` is the resolved
    /// annotation: the branches are checked against it, or fix the type of
    /// `x` without one, before `x` is declared as a deferred `let x: T`.
    pub(crate) fn check_let_if(
        &mut self,
        elem: &ast::LetElem,
        declared: Option<TypeId>,
        parts: IfParts<'_>,
    ) -> (Option<hir::Stmt>, Flow) {
        let ctx = match declared {
            Some(ty) => Context::Target { ty, returns: false },
            None => Context::NoTarget,
        };
        let checked = self.check_if_value(parts, ctx);
        let flow = checked.outcome.flow();
        let name = &elem.name;
        let Some(ty) = self.let_if_type(name.as_str(), declared, &checked.outcome, parts.span)
        else {
            self.bind_poisoned(name);
            return (None, flow);
        };
        let binding = self.let_binding(elem.mutable);
        let id = self.declare_local(name.as_str(), ty, name.span, binding, false);
        let block = checked.store(Sink::Assign(id));
        self.mark_assigned_ty(id, ty);
        (into_stmt(block), flow)
    }

    /// The type of the local an `if` initializes, `None` after an error:
    /// the annotation, or the type of the branches without one, which a
    /// variable must be able to hold (RFC-0015 §4.5 #3, §4.10 #8).
    fn let_if_type(
        &mut self,
        name: &str,
        declared: Option<TypeId>,
        outcome: &Outcome,
        span: Span,
    ) -> Option<TypeId> {
        let ty = match (declared, outcome) {
            (Some(ty), _) => ty,
            (None, Outcome::Value(_, ty)) => *ty,
            (None, _) => {
                self.report_uninferred_if(span);
                return None;
            }
        };
        if ty == TypeId::UNIT {
            self.error(
                Diagnostic::error(format!("cannot declare `{name}` with type `None`"))
                    .with_label(span, "this expression produces no value")
                    .with_help("a variable must hold a value; annotate it to store `None`"),
            );
            return None;
        }
        (ty != TypeId::ERROR).then_some(ty)
    }

    /// `let (a, mut b) [: tuple<A, B>] = if ...;`: the branches store the
    /// tuple into a hidden local, which the members are then unpacked from.
    pub(crate) fn check_let_tuple_if(
        &mut self,
        elems: &[ast::LetElem],
        ty: Option<&ast::TypeExpr>,
        parts: IfParts<'_>,
        span: Span,
    ) -> (Option<hir::Stmt>, Flow) {
        let declared = ty.map(|ty| (ty.span, self.resolve_type(ty)));
        let ctx = match declared {
            Some((_, ty)) => Context::Target { ty, returns: false },
            None => Context::NoTarget,
        };
        let checked = self.check_if_value(parts, ctx);
        let flow = checked.outcome.flow();
        let tuple_ty = match (declared, &checked.outcome) {
            (Some((ty_span, ty)), _) => self.is_tuple_of(ty, elems.len(), ty_span).then_some(ty),
            (None, Outcome::Value(_, ty)) => Some(*ty),
            (None, _) => {
                self.report_uninferred_if(parts.span);
                None
            }
        };
        let members = tuple_ty
            .filter(|_| self.distinct_let_names(elems))
            .and_then(|ty| {
                let targets = targets_span(elems, span);
                self.tuple_members(parts.span, ty, elems.len(), targets)
                    .map(|members| (ty, members))
            });
        let Some((tuple_ty, members)) = members else {
            for elem in elems {
                self.bind_poisoned(&elem.name);
            }
            return (None, flow);
        };
        if flow.diverges() {
            // Nothing after the `if` runs: the names are bound for the dead
            // code that follows, with no store and no unpacking.
            for (elem, &member) in elems.iter().zip(&members) {
                let binding = self.let_binding(elem.mutable);
                let name = &elem.name;
                let id = self.declare_local(name.as_str(), member, name.span, binding, false);
                self.mark_assigned_ty(id, member);
            }
            return (into_stmt(checked.store(Sink::Discard)), flow);
        }
        let temp = self.declare_temp(tuple_ty, span);
        let mut block = checked.store(Sink::Assign(temp));
        block
            .stmts
            .extend(self.bind_let_members(elems, temp, tuple_ty, &members));
        (Some(hir::Stmt::Group(block)), flow)
    }

    /// `x = if ...;` (also `(x) = if ...;`): the branches are checked against
    /// the declared type of `x`, never its narrowed one (RFC-0015 §4.6 #3).
    pub(crate) fn check_name_assign_if(
        &mut self,
        target_span: Span,
        name: &ast::Ident,
        parts: IfParts<'_>,
    ) -> (Option<hir::Stmt>, Flow) {
        let Some(id) = self.fn_state.scope.get(name.as_str()) else {
            let unknown = Context::Target {
                ty: TypeId::ERROR,
                returns: false,
            };
            let flow = self.check_if_value(parts, unknown).outcome.flow();
            self.reject_unbound_target(name, target_span);
            return (None, flow);
        };
        let declared = self.fn_state.locals[id.index()].ty;
        let ctx = Context::Target {
            ty: declared,
            returns: false,
        };
        let assigned_before = self.fn_state.assigned.is_maybe(id);
        let checked = self.check_if_value(parts, ctx);
        let flow = checked.outcome.flow();
        // When every branch exits, the join counts nothing as assigned; a
        // local assigned before the `if` still cannot be rebound.
        if assigned_before {
            self.fn_state.assigned.set(id);
        }
        self.check_rebind(id, name);
        let block = checked.store(Sink::Assign(id));
        self.mark_assigned_ty(id, declared);
        (into_stmt(block), flow)
    }

    /// `return if ...;`, which always diverges (RFC-0015 §4.6 #4). In a
    /// function that returns `None`, the branches are in discard context and
    /// the paths that fall through return afterwards (§4.11 #2).
    pub(crate) fn check_return_if(&mut self, parts: IfParts<'_>) -> Option<hir::Stmt> {
        let ret = self.fn_state.ret_ty;
        if ret != TypeId::UNIT {
            let ctx = Context::Target {
                ty: ret,
                returns: true,
            };
            return into_stmt(self.check_if_value(parts, ctx).store(Sink::Return));
        }
        let checked = self.check_if_value(parts, Context::Discard(Discarded::Return));
        let falls = !checked.outcome.flow().diverges();
        let mut block = checked.store(Sink::Discard);
        if falls {
            block.stmts.push(hir::Stmt::Return(None));
        }
        into_stmt(block)
    }
}

/// Where the names of a tuple pattern are, for a count mismatch; `span`
/// when there are none.
fn targets_span(elems: &[ast::LetElem], span: Span) -> Span {
    match (elems.first(), elems.last()) {
        (Some(first), Some(last)) => first.name.span.merge(last.name.span),
        _ => span,
    }
}
