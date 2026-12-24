//! Local bindings (RFC-0003): lexical scopes, `let` declarations, which
//! locals an assignment may write, and the definite single-assignment
//! analysis behind a deferred `let x: T`.
//!
//! Every `{ ... }` block is a scope. A `let` binds fresh locals in the
//! innermost one only after its initializer was checked, so `let x = x + 1`
//! reads the `x` that was visible before; leaving the block makes every name
//! it bound or shadowed denote what it denoted before. A `for` loop variable
//! and a comprehension variable are fresh locals of their own scope too.
//!
//! Each local has a [`Binding`] (how it was bound, whether it is `mut`, the
//! loop depth of its declaration), and [`Assigned`] records which locals hold
//! a value on every path (a read needs that) and on some path (a second write
//! to an immutable binding is caught by that) reaching the current point.

use std::collections::HashMap;

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use crate::block_values::{Branching, Context};
use crate::check::{Checker, Flow, a_type};
use crate::hir;
use crate::narrow::NarrowState;
use crate::types::{Type, TypeId};

/// How a local was bound, which names it in the diagnostic of a forbidden
/// assignment (RFC-0003 §4.4 #3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BindingKind {
    /// `let x`, or one name of `let (a, b)`.
    Let,
    /// A function parameter.
    Param,
    /// A `for` loop variable.
    LoopVar,
    /// The `self` receiver.
    SelfParam,
    /// A name bound by a `match` pattern (RFC-0008 §4.4 #2).
    Pattern,
    /// A compiler-generated local, a comprehension variable, or a name bound
    /// by error recovery: no assignment to it is ever reported.
    Hidden,
}

/// What the checker knows about a local besides its type.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Binding {
    pub(crate) kind: BindingKind,
    /// `let mut`, `mut x: T` or `for mut`: it may be assigned any number of
    /// times.
    pub(crate) mutable: bool,
    /// The loop depth of the declaration. An immutable local declared
    /// outside a loop cannot be initialized inside it, where the assignment
    /// could run twice.
    pub(crate) loop_depth: u32,
}

impl Binding {
    /// The binding of a local no assignment check reports.
    pub(crate) const HIDDEN: Binding = Binding {
        kind: BindingKind::Hidden,
        mutable: true,
        loop_depth: 0,
    };

    /// The binding of the parameter declared by `param` (`self` included);
    /// `None` for one without a declaration, which is immutable.
    pub(crate) fn param(param: Option<&ast::Param>) -> Binding {
        let (kind, mutable) = match param {
            Some(p) if p.is_self => (BindingKind::SelfParam, false),
            Some(p) => (BindingKind::Param, p.mutable),
            None => (BindingKind::Param, false),
        };
        Binding {
            kind,
            mutable,
            loop_depth: 0,
        }
    }
}

/// The names in scope in the function being checked (RFC-0003 §4.2).
#[derive(Debug, Default)]
pub(crate) struct Scopes {
    /// Every name in scope, to the local it denotes.
    names: HashMap<String, hir::LocalId>,
    /// One entry per [`Scopes::bind`]: the name and what it denoted before,
    /// so that leaving a scope can undo its bindings in reverse order.
    undo: Vec<(String, Option<hir::LocalId>)>,
}

impl Scopes {
    /// The local `name` denotes here, if any.
    pub(crate) fn get(&self, name: &str) -> Option<hir::LocalId> {
        self.names.get(name).copied()
    }

    /// Whether a local named `name` is in scope.
    pub(crate) fn contains(&self, name: &str) -> bool {
        self.names.contains_key(name)
    }

    /// Makes `name` denote `id` until the innermost scope ends.
    pub(crate) fn bind(&mut self, name: &str, id: hir::LocalId) {
        let previous = self.names.insert(name.to_string(), id);
        self.undo.push((name.to_string(), previous));
    }

    /// Undoes every binding made after `mark` was taken.
    fn restore(&mut self, mark: usize) {
        while self.undo.len() > mark {
            let Some((name, previous)) = self.undo.pop() else {
                break;
            };
            match previous {
                Some(id) => self.names.insert(name, id),
                None => self.names.remove(&name),
            };
        }
    }
}

/// Which locals hold a value at the current point (DESIGN §3.4, RFC-0003
/// §4.4). Both vectors are indexed by [`hir::LocalId`]; a local past their
/// end holds nothing yet.
#[derive(Debug, Clone, Default)]
pub(crate) struct Assigned {
    /// `definite[i]`: local `i` is assigned on every path reaching here, so
    /// it may be read.
    definite: Vec<bool>,
    /// `maybe[i]`: local `i` is assigned on some path reaching here, so an
    /// immutable one may not be assigned again.
    maybe: Vec<bool>,
}

impl Assigned {
    /// Whether `id` holds a value on every path reaching here.
    pub(crate) fn is_definite(&self, id: hir::LocalId) -> bool {
        self.definite.get(id.index()).copied().unwrap_or(false)
    }

    /// Whether `id` was assigned on some path reaching here.
    pub(crate) fn is_maybe(&self, id: hir::LocalId) -> bool {
        self.maybe.get(id.index()).copied().unwrap_or(false)
    }

    /// Records that `id` was assigned (or not) where it is declared.
    fn declare(&mut self, id: hir::LocalId, assigned: bool) {
        let len = (id.index() + 1).max(self.definite.len());
        self.definite.resize(len, false);
        self.maybe.resize(len, false);
        self.definite[id.index()] = assigned;
        self.maybe[id.index()] = assigned;
    }

    /// Records that `id` was assigned on this path.
    pub(crate) fn set(&mut self, id: hir::LocalId) {
        self.declare(id, true);
    }

    /// Forgets every local from the `len`th on: past the scope that
    /// declared them, nothing reads them.
    pub(crate) fn truncate(&mut self, len: usize) {
        self.definite.truncate(len);
        self.maybe.truncate(len);
    }

    /// Counts `id` as assigned on every path, but not as assigned on some:
    /// after code that was rejected without being checked and might have
    /// assigned it, neither a read of it nor a later assignment is
    /// reported for what that code might have done.
    pub(crate) fn assume_assigned(&mut self, id: hir::LocalId) {
        if let Some(definite) = self.definite.get_mut(id.index()) {
            *definite = true;
        }
    }

    /// The state where the two branches of an `if` meet. A branch that
    /// cannot fall through does not reach the join; when neither does, the
    /// join is unreachable and nothing counts as assigned.
    pub(crate) fn join(a_flow: Flow, a: &Assigned, b_flow: Flow, b: &Assigned) -> Assigned {
        let merge = |a: &[bool], b: &[bool], both: fn(bool, bool) -> bool| -> Vec<bool> {
            let len = a.len().max(b.len());
            let get = |v: &[bool], i: usize| v.get(i).copied().unwrap_or(false);
            (0..len)
                .map(|i| match (a_flow.diverges(), b_flow.diverges()) {
                    (true, true) => false,
                    (true, false) => get(b, i),
                    (false, true) => get(a, i),
                    (false, false) => both(get(a, i), get(b, i)),
                })
                .collect()
        };
        Assigned {
            definite: merge(&a.definite, &b.definite, |x, y| x && y),
            maybe: merge(&a.maybe, &b.maybe, |x, y| x || y),
        }
    }
}

impl Checker<'_> {
    /// Runs `f` in a new lexical scope: every name it binds is gone
    /// afterwards, and every name it shadowed is visible again. The scope
    /// ends however `f` returns.
    pub(crate) fn in_scope<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        let mark = self.fn_state.scope.undo.len();
        let out = f(self);
        self.fn_state.scope.restore(mark);
        out
    }

    /// The binding of a `let` here.
    pub(crate) fn let_binding(&self, mutable: bool) -> Binding {
        Binding {
            kind: BindingKind::Let,
            mutable,
            loop_depth: self.fn_state.loop_depth,
        }
    }

    /// Adds a local with its binding; `assigned` is whether it holds a value
    /// from the start. The local is not bound to any name.
    fn push_local(&mut self, local: hir::Local, binding: Binding, assigned: bool) -> hir::LocalId {
        let id = hir::LocalId(self.fn_state.locals.len() as u32);
        self.fn_state.locals.push(local);
        self.fn_state.bindings.push(binding);
        self.fn_state.assigned.declare(id, assigned);
        id
    }

    /// Declares the local `name` in the innermost scope, shadowing any local
    /// of that name until the scope ends.
    pub(crate) fn declare_local(
        &mut self,
        name: &str,
        ty: TypeId,
        span: Span,
        binding: Binding,
        assigned: bool,
    ) -> hir::LocalId {
        let is_param = matches!(binding.kind, BindingKind::Param | BindingKind::SelfParam);
        // A parameter named `Result` is reported with its signature.
        if !is_param {
            self.reserved_name(name, span);
        }
        let ty = if !is_param
            && binding.kind != BindingKind::Hidden
            && self.check_local_shadows_descriptor(name, span)
        {
            TypeId::ERROR
        } else {
            ty
        };
        let local = hir::Local {
            name: name.to_string(),
            ty,
            span,
            is_param,
            members_in_place: false,
        };
        let id = self.push_local(local, binding, assigned);
        self.fn_state.scope.bind(name, id);
        id
    }

    /// Declares a compiler-generated local named `<prefix>.<index>`, which no
    /// source name can reach (identifiers have no `.`). It counts as
    /// assigned.
    pub(crate) fn declare_hidden(&mut self, prefix: &str, ty: TypeId, span: Span) -> hir::LocalId {
        let index = self.fn_state.locals.len();
        let local = hir::Local {
            name: format!("{prefix}.{index}"),
            ty,
            span,
            is_param: false,
            members_in_place: false,
        };
        self.push_local(local, Binding::HIDDEN, true)
    }

    /// Declares the temporary a tuple is unpacked from, so that the
    /// right-hand side is evaluated exactly once.
    pub(crate) fn declare_temp(&mut self, ty: TypeId, span: Span) -> hir::LocalId {
        self.declare_hidden("unpack", ty, span)
    }

    /// Binds `name` with the error type in the innermost scope.
    ///
    /// A rejected declaration must still bind its name, so that later reads
    /// of it, and assignments to it, are silent: one mistake stays one
    /// diagnostic.
    pub(crate) fn bind_poisoned(&mut self, name: &ast::Ident) {
        self.declare_local(
            name.as_str(),
            TypeId::ERROR,
            name.span,
            Binding::HIDDEN,
            true,
        );
    }

    /// [`Checker::bind_poisoned`], unless a local of that name is in scope.
    pub(crate) fn declare_poisoned_local(&mut self, name: &ast::Ident) {
        if !self.fn_state.scope.contains(name.as_str()) {
            self.bind_poisoned(name);
        }
    }

    /// Records that `local` now holds `value`, updating both the
    /// definite-assignment state and the `is None` narrowing.
    pub(crate) fn mark_assigned(&mut self, local: hir::LocalId, value: &hir::Expr) {
        self.mark_assigned_ty(local, value.ty);
    }

    /// Records that `local` now holds a value of type `value_ty` (before any
    /// widening coercion), retaining `NotNone` when a `T` is written into a
    /// `T | None` local (RFC-0011 §4.6 #2).
    pub(crate) fn mark_assigned_ty(&mut self, local: hir::LocalId, value_ty: TypeId) {
        self.fn_state.assigned.set(local);
        // Storing a `T` into a `T | None` local proves it non-null; storing
        // anything else (including a `T | None`) forgets what we knew.
        let declared = self.fn_state.locals[local.index()].ty;
        let proven = matches!(self.types.get(declared), Type::Optional(want)
            if value_ty == want);
        if proven {
            self.fn_state.narrowed.insert(local, NarrowState::NotNone);
        } else {
            self.fn_state.narrowed.remove(&local);
        }
    }

    // -- `let` ------------------------------------------------------------

    /// `let [mut] x [: T] [= value]` or `let (a, mut b) [: T] = value`
    /// (RFC-0003 §4.1–§4.4). Its flow is that of an `if` or `match`
    /// initializer (RFC-0015 §4.6 #4, §4.7 #3).
    pub(crate) fn check_let(
        &mut self,
        pattern: &ast::LetPattern,
        ty: Option<&ast::TypeExpr>,
        value: Option<&ast::Expr>,
        span: Span,
    ) -> (Option<hir::Stmt>, Flow) {
        let branching = value.and_then(Branching::of_expr);
        match (pattern, branching) {
            (ast::LetPattern::Single(elem), None) => {
                (self.check_let_single(elem, ty, value), Flow::Falls)
            }
            (ast::LetPattern::Single(elem), Some(parts)) => {
                self.check_let_single_branching(elem, ty, parts)
            }
            (ast::LetPattern::Tuple(elems), None) => {
                (self.check_let_tuple(elems, ty, value, span), Flow::Falls)
            }
            (ast::LetPattern::Tuple(elems), Some(parts)) => {
                self.check_let_tuple_branching(elems, ty, parts, span)
            }
        }
    }

    /// `let x [: T] = if ...;` or `= match ...;`, after the check that `T`
    /// is not `None`.
    fn check_let_single_branching(
        &mut self,
        elem: &ast::LetElem,
        ty: Option<&ast::TypeExpr>,
        parts: Branching<'_>,
    ) -> (Option<hir::Stmt>, Flow) {
        let declared = ty.map(|ty| (ty.span, self.resolve_type(ty)));
        if let Some((ty_span, TypeId::UNIT)) = declared {
            self.reject_none_declaration(&elem.name, ty_span);
            let unknown = Context::Target {
                ty: TypeId::ERROR,
                returns: false,
            };
            let flow = self.check_branching(parts, unknown).outcome.flow();
            return (None, flow);
        }
        self.check_let_branching(elem, declared.map(|(_, ty)| ty), parts)
    }

    /// Reports `let name: None` and binds `name`.
    fn reject_none_declaration(&mut self, name: &ast::Ident, ty_span: Span) {
        self.error(
            Diagnostic::error(format!(
                "cannot declare `{}` with type `None`",
                name.as_str()
            ))
            .with_label(ty_span, "`None` is not a value type"),
        );
        self.bind_poisoned(name);
    }

    fn check_let_single(
        &mut self,
        elem: &ast::LetElem,
        ty: Option<&ast::TypeExpr>,
        value: Option<&ast::Expr>,
    ) -> Option<hir::Stmt> {
        let name = &elem.name;
        let declared = ty.map(|ty| (ty.span, self.resolve_type(ty)));
        if let Some((ty_span, TypeId::UNIT)) = declared {
            if let Some(value) = value {
                self.check_expr(value);
            }
            self.reject_none_declaration(name, ty_span);
            return None;
        }
        let declared = declared.map(|(_, ty)| ty);
        let binding = self.let_binding(elem.mutable);
        let Some(value) = value else {
            // `let x: T`, assigned later (RFC-0003 §4.4). Without the type the
            // parser has already reported the declaration.
            match declared {
                Some(ty) => {
                    self.declare_local(name.as_str(), ty, name.span, binding, false);
                }
                None => self.bind_poisoned(name),
            }
            return None;
        };
        // The initializer sees the names as they were before this `let`.
        let value = self.check_expr_hint(value, declared);
        let ty = match declared {
            Some(declared) if !self.assignable(declared, value.ty) => {
                self.mismatch(value.span, declared, value.ty);
                // Bind the name anyway, so that reading it later is silent.
                self.declare_local(name.as_str(), declared, name.span, binding, true);
                return None;
            }
            Some(declared) => declared,
            None if value.ty == TypeId::UNIT => {
                self.error(
                    Diagnostic::error(format!(
                        "cannot declare `{}` with type `None`",
                        name.as_str()
                    ))
                    .with_label(value.span, "this expression produces no value")
                    .with_help("a variable must hold a value; annotate it to store `None`"),
                );
                self.bind_poisoned(name);
                return None;
            }
            None => value.ty,
        };
        let value = self.coerce(value, ty);
        let id = self.declare_local(name.as_str(), ty, name.span, binding, false);
        self.mark_assigned(id, &value);
        if ty == TypeId::ERROR || value.ty == TypeId::ERROR {
            return None;
        }
        Some(hir::Stmt::Assign { local: id, value })
    }

    /// `let (a, mut b) [: tuple<A, B>] = value`: the value is evaluated once
    /// into a temporary, then each member is bound to a fresh local.
    fn check_let_tuple(
        &mut self,
        elems: &[ast::LetElem],
        ty: Option<&ast::TypeExpr>,
        value: Option<&ast::Expr>,
        span: Span,
    ) -> Option<hir::Stmt> {
        let declared = ty.map(|ty| (ty.span, self.resolve_type(ty)));
        let poison = |checker: &mut Self| {
            for elem in elems {
                checker.bind_poisoned(&elem.name);
            }
        };
        // The parser has already reported a tuple pattern without a value.
        let Some(value) = value else {
            poison(self);
            return None;
        };
        let value = self.check_expr_hint(value, declared.map(|(_, ty)| ty));
        if !self.distinct_let_names(elems) {
            poison(self);
            return None;
        }
        let tuple_ty = match declared {
            Some((ty_span, declared)) => {
                if !self.is_tuple_of(declared, elems.len(), ty_span) {
                    poison(self);
                    return None;
                }
                if !self.assignable(declared, value.ty) {
                    self.mismatch(value.span, declared, value.ty);
                    poison(self);
                    return None;
                }
                declared
            }
            None => value.ty,
        };
        // A count mismatch points at the names, not the whole statement.
        let targets = match (elems.first(), elems.last()) {
            (Some(first), Some(last)) => first.name.span.merge(last.name.span),
            _ => span,
        };
        let members = self.tuple_members((value.span, "this"), tuple_ty, elems.len(), targets);
        let Some(members) = members else {
            poison(self);
            return None;
        };
        let value = self.coerce(value, tuple_ty);
        let temp = self.declare_temp(tuple_ty, span);
        let mut stmts = vec![hir::Stmt::Assign { local: temp, value }];
        stmts.extend(self.bind_let_members(elems, temp, tuple_ty, &members));
        Some(hir::Stmt::Group(hir::Block { stmts }))
    }

    /// Binds each name of a tuple pattern to a fresh local holding its
    /// member of the tuple in `temp`, of type `tuple_ty` with `members`.
    pub(crate) fn bind_let_members(
        &mut self,
        elems: &[ast::LetElem],
        temp: hir::LocalId,
        tuple_ty: TypeId,
        members: &[TypeId],
    ) -> Vec<hir::Stmt> {
        let mut stmts = Vec::with_capacity(elems.len());
        for (index, elem) in elems.iter().enumerate() {
            let member = hir::Expr {
                kind: hir::ExprKind::TupleGet {
                    tuple: Box::new(hir::Expr {
                        kind: hir::ExprKind::Local(temp),
                        ty: tuple_ty,
                        span: elem.name.span,
                    }),
                    index: index as u32,
                },
                ty: members[index],
                span: elem.name.span,
            };
            let binding = self.let_binding(elem.mutable);
            let name = &elem.name;
            let id = self.declare_local(name.as_str(), members[index], name.span, binding, false);
            self.mark_assigned(id, &member);
            stmts.push(hir::Stmt::Assign {
                local: id,
                value: member,
            });
        }
        stmts
    }

    /// Reports a name a tuple pattern binds twice, as in `let (x, x) = t`.
    pub(crate) fn distinct_let_names(&mut self, elems: &[ast::LetElem]) -> bool {
        for (index, elem) in elems.iter().enumerate() {
            let name = elem.name.as_str();
            if let Some(first) = elems[..index].iter().find(|e| e.name.as_str() == name) {
                self.error(
                    Diagnostic::error(format!(
                        "the name `{name}` is bound more than once in this pattern"
                    ))
                    .with_label(elem.name.span, "bound again here")
                    .with_secondary(first.name.span, "first bound here"),
                );
                return false;
            }
        }
        true
    }

    /// Whether the annotation of a tuple pattern of `count` names is a
    /// `tuple<...>` of `count` members, reporting it when it is not.
    pub(crate) fn is_tuple_of(&mut self, declared: TypeId, count: usize, span: Span) -> bool {
        if declared == TypeId::ERROR {
            return false;
        }
        if self
            .types
            .as_tuple(declared)
            .is_some_and(|m| m.len() == count)
        {
            return true;
        }
        let found = self.types.name(declared);
        self.error(
            Diagnostic::error(format!(
                "a tuple pattern of {count} name{} needs a `tuple` of {count} member{}",
                if count == 1 { "" } else { "s" },
                if count == 1 { "" } else { "s" },
            ))
            .with_label(span, format!("this is `{found}`")),
        );
        false
    }

    /// The member types of `ty`, the type of a value, when it is a tuple of
    /// exactly `count` members; reports why it cannot be unpacked otherwise.
    /// `at` is where the value comes from and what it is there, such as
    /// `this`; `span` covers the targets.
    pub(crate) fn tuple_members(
        &mut self,
        (at, what): (Span, &str),
        ty: TypeId,
        count: usize,
        span: Span,
    ) -> Option<Vec<TypeId>> {
        if ty == TypeId::ERROR {
            return None;
        }
        let Some(members) = self.types.as_tuple(ty).map(<[TypeId]>::to_vec) else {
            let found = self.types.name(ty);
            self.error(
                Diagnostic::error(format!("cannot unpack {}", a_type(&found)))
                    .with_label(at, format!("{what} is {}", a_type(&found)))
                    .with_help("only a tuple can be unpacked"),
            );
            return None;
        };
        if members.len() != count {
            self.error(
                Diagnostic::error(format!(
                    "expected {} value{} to unpack, found {}",
                    count,
                    if count == 1 { "" } else { "s" },
                    members.len()
                ))
                .with_label(span, format!("{count} target(s) here"))
                .with_secondary(at, format!("{what} is `{}`", self.types.name(ty))),
            );
            return None;
        }
        Some(members)
    }

    // -- assignment to a name ---------------------------------------------

    /// `name = value` (RFC-0003 §4.2 #4, §4.4 #3): `name` must be a local in
    /// scope that its binding lets this assignment write. Its flow is that
    /// of an `if` or `match` value (RFC-0015 §4.6 #4, §4.7 #3).
    pub(crate) fn check_name_assign(
        &mut self,
        target_span: Span,
        name: &ast::Ident,
        value: &ast::Expr,
    ) -> (Option<hir::Stmt>, Flow) {
        match Branching::of_expr(value) {
            Some(parts) => self.check_name_assign_branching(target_span, name, parts),
            None => (
                self.check_name_assign_value(target_span, name, value),
                Flow::Falls,
            ),
        }
    }

    fn check_name_assign_value(
        &mut self,
        target_span: Span,
        name: &ast::Ident,
        value: &ast::Expr,
    ) -> Option<hir::Stmt> {
        let Some(id) = self.fn_state.scope.get(name.as_str()) else {
            self.check_expr(value);
            self.reject_unbound_target(name, target_span);
            return None;
        };
        let declared = self.fn_state.locals[id.index()].ty;
        // The value is checked before the local counts as assigned, so a
        // deferred `let x: int` followed by `x = x + 1` reads it too early.
        let value = self.check_expr_hint(value, Some(declared));
        self.check_rebind(id, name);
        if !self.assignable(declared, value.ty) {
            let span = value.span;
            let decl_span = self.fn_state.locals[id.index()].span;
            let (d, v) = (self.types.name(declared), self.types.name(value.ty));
            self.error(
                Diagnostic::error(format!("mismatched types: expected `{d}`, found `{v}`"))
                    .with_label(span, format!("expected `{d}`, found `{v}`"))
                    .with_secondary(
                        decl_span,
                        format!("`{}` was declared with type `{d}` here", name.as_str()),
                    )
                    .with_note(
                        "a variable's type is fixed where it is declared, \
                         see DESIGN.md section 3.4",
                    ),
            );
            return None;
        }
        let value = self.coerce(value, declared);
        self.mark_assigned(id, &value);
        Some(hir::Stmt::Assign { local: id, value })
    }

    /// Stores an already-checked `value` into the local `name` denotes, as
    /// one target of a tuple assignment.
    pub(crate) fn assign_checked_name(
        &mut self,
        name: &ast::Ident,
        target_span: Span,
        value: hir::Expr,
    ) -> Option<hir::Stmt> {
        let Some(id) = self.fn_state.scope.get(name.as_str()) else {
            self.reject_unbound_target(name, target_span);
            return None;
        };
        self.check_rebind(id, name);
        let declared = self.fn_state.locals[id.index()].ty;
        if !self.assignable(declared, value.ty) {
            self.mismatch(value.span, declared, value.ty);
            return None;
        }
        let value = self.coerce(value, declared);
        self.mark_assigned(id, &value);
        Some(hir::Stmt::Assign { local: id, value })
    }

    /// Reports an assignment to a name that no local in scope has: a
    /// constant, or a variable that was never declared (RFC-0003 §4.6 #1).
    pub(crate) fn reject_unbound_target(&mut self, name: &ast::Ident, span: Span) {
        let text = name.as_str();
        if self.consts.contains_key(&self.key_of(name)) {
            self.error(
                Diagnostic::error(format!("cannot assign to the constant `{text}`"))
                    .with_label(span, "constants are immutable")
                    .with_note("top-level constants are not variables, see DESIGN.md section 3.3"),
            );
            return;
        }
        self.error(
            Diagnostic::error(format!("cannot assign to undeclared variable `{text}`"))
                .with_label(span, "not declared in this scope")
                .with_help(format!(
                    "declare it with `let {text} = ...` or `let mut {text} = ...`"
                )),
        );
        // Later reads and assignments of the name stay silent.
        self.bind_poisoned(name);
    }

    /// Reports an assignment to `id` that its binding does not allow: a
    /// second one to an immutable binding, or the initialization of an outer
    /// immutable binding inside a loop (RFC-0003 §4.4 #3).
    pub(crate) fn check_rebind(&mut self, id: hir::LocalId, name: &ast::Ident) {
        let binding = self.fn_state.bindings[id.index()];
        let local = &self.fn_state.locals[id.index()];
        if binding.mutable || local.ty == TypeId::ERROR {
            return;
        }
        let text = name.as_str();
        let decl = local.span;
        let ty = self.types.name(local.ty);
        let diag = if self.fn_state.assigned.is_maybe(id) {
            match binding.kind {
                BindingKind::Let => Diagnostic::error(format!(
                    "cannot assign twice to immutable variable `{text}`"
                ))
                .with_label(name.span, "cannot assign twice to immutable variable")
                .with_secondary(decl, format!("`{text}` is declared here"))
                .with_help(format!(
                    "consider making this binding mutable: `let mut {text}`"
                )),
                BindingKind::Param => {
                    Diagnostic::error(format!("cannot assign to immutable parameter `{text}`"))
                        .with_label(name.span, "cannot assign to immutable parameter")
                        .with_secondary(decl, format!("`{text}` is declared here"))
                        .with_help(format!(
                            "consider making this parameter mutable: `mut {text}: {ty}`"
                        ))
                }
                BindingKind::LoopVar => {
                    Diagnostic::error(format!("cannot assign to immutable loop variable `{text}`"))
                        .with_label(name.span, "cannot assign to immutable loop variable")
                        .with_secondary(decl, format!("`{text}` is declared here"))
                        .with_help(format!(
                            "consider making this binding mutable: `for mut {text} in ...`"
                        ))
                }
                BindingKind::Pattern => Diagnostic::error(format!(
                    "cannot assign twice to immutable variable `{text}`"
                ))
                .with_label(name.span, "cannot assign twice to immutable variable")
                .with_secondary(decl, format!("`{text}` is bound by this pattern"))
                .with_help(format!(
                    "consider making this binding mutable: `mut {text}`"
                )),
                BindingKind::SelfParam => Diagnostic::error("cannot assign to `self`")
                    .with_label(name.span, "`self` cannot be rebound")
                    .with_help("assign to a field instead, e.g. `self.x = ...`"),
                BindingKind::Hidden => return,
            }
        } else if self.fn_state.loop_depth > binding.loop_depth {
            Diagnostic::error(format!(
                "cannot initialize outer immutable variable `{text}` inside a loop"
            ))
            .with_label(name.span, "this loop may assign it more than once")
            .with_secondary(decl, format!("`{text}` is declared outside the loop"))
            .with_help(format!(
                "declare `let mut {text}` before the loop or initialize `{text}` outside the loop"
            ))
        } else {
            return;
        };
        self.error(diag);
    }
}

#[cfg(test)]
#[path = "bindings_tests.rs"]
mod tests;
