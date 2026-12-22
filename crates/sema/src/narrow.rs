//! Flow-sensitive narrowing (DESIGN §3.8, RFC-0004 §4.3): what an `if`, a
//! `while` or a comprehension `if` proves about a local, and how a read of a
//! narrowed local is lowered.
//!
//! A local holds at most one [`NarrowState`], and only for the outermost
//! layer of its *declared* type: `NotNone` for a local declared `T | None`,
//! `IsOk` / `IsErr` for a local declared `Result<T, E>`. States never stack;
//! an inner layer is narrowed through a new local (`let inner = x`).

use std::collections::{HashMap, HashSet};

use typhoon_ast as ast;

use crate::check::{Checker, Flow};
use crate::hir;
use crate::types::Type;

/// What the control flow has proved about one local.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NarrowState {
    /// A `T | None` local is not `None`; it reads as its `T`.
    NotNone,
    /// A `Result<T, E>` local holds an `Ok`; it reads as its `T`.
    IsOk,
    /// A `Result<T, E>` local holds an `Err`; it reads as its `E`.
    IsErr,
}

/// The narrowed locals at one point of a function body.
pub(crate) type Narrowed = HashMap<hir::LocalId, NarrowState>;

/// The narrowing a condition performs: the local it talks about, and its
/// state when the condition holds and when it fails (`None` forgets what was
/// known).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Narrowing {
    local: hir::LocalId,
    when_true: Option<NarrowState>,
    when_false: Option<NarrowState>,
}

impl Narrowing {
    /// The narrowing of the negated condition.
    fn negated(self) -> Narrowing {
        Narrowing {
            when_true: self.when_false,
            when_false: self.when_true,
            ..self
        }
    }
}

/// Keeps the narrowing both branches of an `if` agree on; a branch that
/// diverges (`return`, `break`, `continue`, `panic(...)`) is ignored, which is
/// what gives early-return narrowing.
pub(crate) fn join(then_flow: Flow, then: Narrowed, else_flow: Flow, else_: Narrowed) -> Narrowed {
    match (then_flow.diverges(), else_flow.diverges()) {
        (true, true) => Narrowed::new(),
        (true, false) => else_,
        (false, true) => then,
        (false, false) => then
            .into_iter()
            .filter(|(id, state)| else_.get(id) == Some(state))
            .collect(),
    }
}

impl Checker<'_> {
    /// The narrowing an `if` / `while` / comprehension condition performs.
    ///
    /// Only the shapes DESIGN §3.8 and RFC-0004 §4.3 #4 promise are
    /// recognised — `x is None`, `x is not None`, `x is Ok`, `x is Err` and
    /// their `is not` forms, behind any number of `not`s — on a local whose
    /// declared type has the tested layer outermost.
    pub(crate) fn narrowing_of(&self, cond: &ast::Expr) -> Option<Narrowing> {
        match &cond.kind {
            ast::ExprKind::Unary {
                op: ast::UnaryOp::Not,
                expr,
                ..
            } => self.narrowing_of(expr).map(Narrowing::negated),
            ast::ExprKind::Compare { left, tail } if tail.len() == 1 => {
                let not_none = match tail[0].op {
                    ast::CmpOp::Is => false,
                    ast::CmpOp::IsNot => true,
                    _ => return None,
                };
                let (name, other) = match (&left.kind, &tail[0].rhs.kind) {
                    (ast::ExprKind::Name(name), other) => (name, other),
                    (other, ast::ExprKind::Name(name)) => (name, other),
                    _ => return None,
                };
                if !matches!(other, ast::ExprKind::None) {
                    return None;
                }
                let local = self.fn_state.scope.get(name.as_str())?;
                let declared = self.fn_state.locals[local.index()].ty;
                self.types.as_optional(declared)?;
                let narrowing = Narrowing {
                    local,
                    when_true: None,
                    when_false: Some(NarrowState::NotNone),
                };
                Some(if not_none {
                    narrowing.negated()
                } else {
                    narrowing
                })
            }
            ast::ExprKind::IsVariant {
                value,
                variant,
                negated,
            } => {
                let ast::ExprKind::Name(name) = &value.kind else {
                    return None;
                };
                let local = self.fn_state.scope.get(name.as_str())?;
                let declared = self.fn_state.locals[local.index()].ty;
                self.types.as_result(declared)?;
                let (holds, fails) = match variant {
                    ast::Variant::Ok => (NarrowState::IsOk, NarrowState::IsErr),
                    ast::Variant::Err => (NarrowState::IsErr, NarrowState::IsOk),
                };
                let narrowing = Narrowing {
                    local,
                    when_true: Some(holds),
                    when_false: Some(fails),
                };
                Some(if *negated {
                    narrowing.negated()
                } else {
                    narrowing
                })
            }
            _ => None,
        }
    }

    /// Applies the narrowing of a condition to the current state; `holds` is
    /// whether the condition is known true on this path.
    pub(crate) fn apply_narrowing(&mut self, narrow: Option<Narrowing>, holds: bool) {
        let Some(narrow) = narrow else {
            return;
        };
        let state = if holds {
            narrow.when_true
        } else {
            narrow.when_false
        };
        match state {
            Some(state) => self.fn_state.narrowed.insert(narrow.local, state),
            None => self.fn_state.narrowed.remove(&narrow.local),
        };
    }

    /// Forgets what is known about every local the block assigns, because a
    /// loop body runs an unknown number of times. `loop_var` is the variable
    /// of a `for` loop whose body this is.
    ///
    /// The names are resolved here, at the loop header (RFC-0003 §4.5 #2): a
    /// name the body binds itself with `let` or `for` is skipped, so a
    /// shadowing local never costs an outer one its narrowing.
    pub(crate) fn forget_narrowing_assigned_in(
        &mut self,
        body: &ast::Block,
        loop_var: Option<&ast::Ident>,
    ) {
        let mut shadowed: Vec<&str> = loop_var.map(ast::Ident::as_str).into_iter().collect();
        let mut names = HashSet::new();
        assigned_names(body, &mut shadowed, &mut names);
        for name in names {
            if let Some(id) = self.fn_state.scope.get(name) {
                self.fn_state.narrowed.remove(&id);
            }
        }
    }

    /// The state after the arms of a `match` that was too complex to check,
    /// whose bodies were not checked (RFC-0008 §4.4 #3): a local that one of
    /// them might assign counts as assigned and loses its narrowing, as
    /// after a loop; every other local keeps what was known of it.
    pub(crate) fn assume_arms_ran(&mut self, arms: &[ast::MatchArm]) {
        let mut shadowed = Vec::new();
        let mut names = HashSet::new();
        for arm in arms {
            pattern_names(&arm.pattern, &mut shadowed);
            assigned_names(&arm.body, &mut shadowed, &mut names);
            shadowed.clear();
        }
        self.assume_assigned(names);
    }

    /// The state after a `const match` that was deferred or rejected without
    /// being checked, as after [`Checker::assume_arms_ran`].
    pub(crate) fn assume_const_match_ran(&mut self, dispatch: &ast::ConstMatch) {
        let mut names = HashSet::new();
        dispatch_names(dispatch, &mut Vec::new(), &mut names);
        self.assume_assigned(names);
    }

    /// The state after a `const if` that was deferred without being checked.
    pub(crate) fn assume_const_if_ran(&mut self, chain: &ast::ConstIf) {
        let mut names = HashSet::new();
        branch_names(
            &chain.then,
            &chain.elifs,
            chain.else_.as_ref(),
            &mut Vec::new(),
            &mut names,
        );
        self.assume_assigned(names);
    }

    /// The state after a `const for` that was deferred or rejected without
    /// being checked.
    pub(crate) fn assume_const_for_ran(&mut self, unrolled: &ast::ConstFor) {
        let mut names = HashSet::new();
        assigned_names(&unrolled.body, &mut Vec::new(), &mut names);
        self.assume_assigned(names);
    }

    /// The state after a `const build` that was deferred or rejected without
    /// being checked.
    pub(crate) fn assume_const_build_ran(&mut self, build: &ast::ConstBuild) {
        if let Some(fields) = &build.fields {
            let mut names = HashSet::new();
            assigned_names(&fields.body, &mut Vec::new(), &mut names);
            self.assume_assigned(names);
        }
    }

    /// Counts every local of `names` as assigned, and forgets its
    /// narrowing.
    fn assume_assigned(&mut self, names: HashSet<&str>) {
        for name in names {
            if let Some(id) = self.fn_state.scope.get(name) {
                self.fn_state.narrowed.remove(&id);
                self.fn_state.assigned.assume_assigned(id);
            }
        }
    }

    /// The read of the local `id`, as the flow has narrowed it: the payload
    /// of a `T | None` proved non-`None` (the same pointer for a reference),
    /// or the `Ok` / `Err` payload of a `Result` whose variant is known.
    pub(crate) fn narrowed_read(&self, id: hir::LocalId, read: hir::Expr) -> hir::Expr {
        let span = read.span;
        match (self.fn_state.narrowed.get(&id), self.types.get(read.ty)) {
            (Some(NarrowState::NotNone), Type::Optional(inner)) => {
                if self.types.is_tagged_optional(read.ty) {
                    hir::Expr {
                        kind: hir::ExprKind::OptionalValue(Box::new(read)),
                        ty: inner,
                        span,
                    }
                } else {
                    hir::Expr { ty: inner, ..read }
                }
            }
            (Some(NarrowState::IsOk), Type::Result(ok, _)) => hir::Expr {
                kind: hir::ExprKind::ResultPayload {
                    value: Box::new(read),
                    variant: hir::Variant::Ok,
                },
                ty: ok,
                span,
            },
            (Some(NarrowState::IsErr), Type::Result(_, err)) => hir::Expr {
                kind: hir::ExprKind::ResultPayload {
                    value: Box::new(read),
                    variant: hir::Variant::Err,
                },
                ty: err,
                span,
            },
            _ => read,
        }
    }

    /// The local behind `value` when `value` is a narrowed read of it.
    pub(crate) fn narrowed_local(&self, value: &hir::Expr) -> Option<hir::LocalId> {
        match &value.kind {
            // A narrowed reference `T | None` reads as the same pointer.
            hir::ExprKind::Local(id) => {
                let declared = self.fn_state.locals[id.index()].ty;
                (self.types.as_optional(declared) == Some(value.ty)).then_some(*id)
            }
            hir::ExprKind::OptionalValue(inner)
            | hir::ExprKind::ResultPayload { value: inner, .. } => match inner.kind {
                hir::ExprKind::Local(id) => Some(id),
                _ => None,
            },
            _ => None,
        }
    }

    /// The un-narrowed reading of `value`: when it is a narrowed read of a
    /// local, the local itself with its declared type. A `None` test or a
    /// variant test always tests the declared layer (RFC-0004 §4.3 #3).
    pub(crate) fn unnarrowed(&self, value: hir::Expr) -> hir::Expr {
        let Some(id) = self.narrowed_local(&value) else {
            return value;
        };
        hir::Expr {
            kind: hir::ExprKind::Local(id),
            ty: self.fn_state.locals[id.index()].ty,
            span: value.span,
        }
    }

    /// The help a failed `None` or variant test on the narrowed local `id`
    /// adds: narrowing is one layer deep.
    pub(crate) fn inner_layer_help(&self, id: hir::LocalId) -> String {
        let name = &self.fn_state.locals[id.index()].name;
        format!(
            "`{name}` is narrowed, and a test always applies to its declared type; to test \
             the narrowed value, bind it to a new local first (`let inner = {name}`) and test \
             that local"
        )
    }
}

/// Collects every name a block assigns, at any depth, so that a loop can
/// forget the narrowing of the locals its body may overwrite.
///
/// `shadowed` holds the names bound inside the loop body at the current
/// point (a `let` of the block, the variable of a nested `for`, ...): an
/// assignment to one of them writes that inner local, never an outer one, so
/// it is not collected. Every block drops what it added before returning,
/// so an inner `let x` never hides a later assignment to an outer `x`.
fn assigned_names<'a>(
    block: &'a ast::Block,
    shadowed: &mut Vec<&'a str>,
    out: &mut HashSet<&'a str>,
) {
    fn target_names<'a>(expr: &'a ast::Expr, shadowed: &[&'a str], out: &mut HashSet<&'a str>) {
        match &expr.kind {
            ast::ExprKind::Name(name) if !shadowed.contains(&name.as_str()) => {
                out.insert(name.as_str());
            }
            ast::ExprKind::Tuple(items) => {
                for item in items {
                    target_names(item, shadowed, out);
                }
            }
            _ => {}
        }
    }
    let mark = shadowed.len();
    for stmt in &block.stmts {
        match &stmt.kind {
            ast::StmtKind::Assign { target, value } => {
                value_names(value, shadowed, out);
                target_names(target, shadowed, out);
            }
            // RFC-0011 §4.6 #2: a valid `x op= rhs` on a narrowed `T | None`
            // local can only write a non-`None` `T` back (never `None`), and
            // narrowed `Result` write-back is rejected, so loops safely retain
            // `NotNone` across compound assignments.
            ast::StmtKind::AugAssign { .. } => {}
            // RFC-0015 §4.6 #6: the initializer sees the names before the
            // pattern binds them.
            ast::StmtKind::Let { pattern, value, .. } => {
                if let Some(value) = value {
                    value_names(value, shadowed, out);
                }
                shadowed.extend(pattern.elems().iter().map(|e| e.name.as_str()));
            }
            ast::StmtKind::Return(Some(value)) => value_names(value, shadowed, out),
            ast::StmtKind::If {
                then, elifs, else_, ..
            } => branch_names(then, elifs, else_.as_ref(), shadowed, out),
            ast::StmtKind::While { body, .. } => assigned_names(body, shadowed, out),
            ast::StmtKind::For { var, body, .. } => {
                shadowed.push(var.as_str());
                assigned_names(body, shadowed, out);
                shadowed.pop();
            }
            ast::StmtKind::Match { arms, .. } => arm_names(arms, shadowed, out),
            ast::StmtKind::Reflect(reflect) => reflect_stmt_names(reflect, shadowed, out),
            _ => {}
        }
    }
    if let Some(tail) = &block.tail {
        value_names(tail, shadowed, out);
    }
    shadowed.truncate(mark);
}

/// The names the branches of an `if` assign, for [`assigned_names`].
fn branch_names<'a>(
    then: &'a ast::Block,
    elifs: &'a [ast::ElifBranch],
    else_: Option<&'a ast::Block>,
    shadowed: &mut Vec<&'a str>,
    out: &mut HashSet<&'a str>,
) {
    assigned_names(then, shadowed, out);
    for elif in elifs {
        assigned_names(&elif.body, shadowed, out);
    }
    if let Some(else_) = else_ {
        assigned_names(else_, shadowed, out);
    }
}

/// The names the arms of a `match` assign, for [`assigned_names`]: an arm
/// body sees its pattern's bindings (RFC-0008 §4.4 #4).
fn arm_names<'a>(
    arms: &'a [ast::MatchArm],
    shadowed: &mut Vec<&'a str>,
    out: &mut HashSet<&'a str>,
) {
    for arm in arms {
        let arm_mark = shadowed.len();
        pattern_names(&arm.pattern, shadowed);
        assigned_names(&arm.body, shadowed, out);
        shadowed.truncate(arm_mark);
    }
}

/// The names a value assigns, for [`assigned_names`]: only an `if` or a
/// `match` expression, the whole value of its statement, holds statements
/// (RFC-0015 §4.6 #1, #6).
fn value_names<'a>(value: &'a ast::Expr, shadowed: &mut Vec<&'a str>, out: &mut HashSet<&'a str>) {
    match &value.kind {
        ast::ExprKind::If {
            then, elifs, else_, ..
        } => branch_names(then, elifs, else_.as_deref(), shadowed, out),
        ast::ExprKind::Match { arms, .. } => arm_names(arms, shadowed, out),
        ast::ExprKind::Reflect(reflect) => reflect_expr_names(reflect, shadowed, out),
        _ => {}
    }
}

/// The names a compile-time reflection statement assigns, for
/// [`assigned_names`]: in every arm, branch and body, whichever ones an
/// instance takes or unrolls (RFC-0016 §4.6 #4). Descriptors and type
/// binders are no runtime locals, so they shadow nothing.
fn reflect_stmt_names<'a>(
    stmt: &'a ast::ReflectStmt,
    shadowed: &mut Vec<&'a str>,
    out: &mut HashSet<&'a str>,
) {
    match stmt {
        ast::ReflectStmt::ConstMatch(dispatch) => dispatch_names(dispatch, shadowed, out),
        ast::ReflectStmt::ConstIf(chain) => {
            branch_names(
                &chain.then,
                &chain.elifs,
                chain.else_.as_ref(),
                shadowed,
                out,
            );
        }
        ast::ReflectStmt::ConstFor(unrolled) => assigned_names(&unrolled.body, shadowed, out),
    }
}

/// The names a compile-time reflection value assigns, as
/// [`reflect_stmt_names`]; a meta-primitive holds no block.
fn reflect_expr_names<'a>(
    expr: &'a ast::ReflectExpr,
    shadowed: &mut Vec<&'a str>,
    out: &mut HashSet<&'a str>,
) {
    match expr {
        ast::ReflectExpr::ConstMatch(dispatch) => dispatch_names(dispatch, shadowed, out),
        ast::ReflectExpr::ConstIf(chain) => {
            branch_names(
                &chain.then,
                &chain.elifs,
                chain.else_.as_ref(),
                shadowed,
                out,
            );
        }
        ast::ReflectExpr::ConstBuild(build) => {
            if let Some(fields) = &build.fields {
                assigned_names(&fields.body, shadowed, out);
            }
        }
        ast::ReflectExpr::Meta(_) => {}
    }
}

/// The names the arms of a `const match T`, or the body of a `const match x
/// as v(payload)`, assign.
fn dispatch_names<'a>(
    dispatch: &'a ast::ConstMatch,
    shadowed: &mut Vec<&'a str>,
    out: &mut HashSet<&'a str>,
) {
    match &dispatch.kind {
        ast::ConstMatchKind::Type { arms, .. } => {
            for arm in arms {
                assigned_names(&arm.body, shadowed, out);
            }
        }
        ast::ConstMatchKind::Variant { body, .. } => assigned_names(body, shadowed, out),
    }
}

/// Adds the names `pattern` binds to `out`.
fn pattern_names<'a>(pattern: &'a ast::Pattern, out: &mut Vec<&'a str>) {
    match &pattern.kind {
        ast::PatternKind::Binding { name, .. } => out.push(name.as_str()),
        ast::PatternKind::Result { inner, .. } => pattern_names(inner, out),
        ast::PatternKind::Tuple(items) | ast::PatternKind::Or(items) => {
            for item in items {
                pattern_names(item, out);
            }
        }
        ast::PatternKind::Variant { args, .. } => match args {
            ast::VariantPatArgs::Unit => {}
            ast::VariantPatArgs::Tuple(items) => {
                for item in items {
                    pattern_names(item, out);
                }
            }
            ast::VariantPatArgs::Named { fields, .. } => {
                for (_, item) in fields {
                    pattern_names(item, out);
                }
            }
        },
        ast::PatternKind::Wildcard
        | ast::PatternKind::Int(_)
        | ast::PatternKind::Bool(_)
        | ast::PatternKind::Str(_)
        | ast::PatternKind::None
        | ast::PatternKind::Error => {}
    }
}
