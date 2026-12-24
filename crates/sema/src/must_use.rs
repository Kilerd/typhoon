//! Expression statements (RFC-0002 §4.3 #3) and the must-use rule for
//! `Result` values (RFC-0004 §4.5).
//!
//! Must-use is judged on a statement's type before substitution: a type
//! parameter never triggers it. Non-generic code and the definition-time
//! check of a generic item (type parameters opaque) judge every statement;
//! an instance with concrete type arguments judges only the statements its
//! template's definition-time pass could not type, which
//! [`Checker::check_template_must_use`] records.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use crate::check::{Checker, Flow};
use crate::generics::bind;
use crate::hir;
use crate::types::{Nominal, Type, TypeId};

/// The must-use rule's view of generic code.
#[derive(Default)]
pub(crate) struct MustUse {
    /// Statements of template bodies whose type the definition-time pass
    /// could not determine; every instance judges them with its own types.
    recheck: HashSet<Span>,
    /// Statements and tails already reported: a body checked more than once
    /// (a template, a trait default) reports each one once.
    pub(crate) reported: HashSet<Span>,
    /// Set during the definition-time pass over template bodies.
    pub(crate) in_pass: bool,
    /// Statements `e;` whose `` unused `Result` value `` the definition-time
    /// pass replaced with the "remove this `;`" fix of the block around them
    /// (RFC-0015 §4.9 #4), which the instances do not report again.
    pub(crate) replaced: HashSet<Span>,
    /// The diagnostics of the running definition-time pass that outlive it
    /// ([`Checker::error_kept`]).
    kept: Vec<Diagnostic>,
    /// The instances the running definition-time pass made without the type or
    /// the default of some field, see [`Checker::complete_instance`].
    pub(crate) cut: HashSet<Nominal>,
    /// The instance whose fields that pass is resolving, and for each it made
    /// for a field the one that has the field.
    pub(crate) maker: Option<Nominal>,
    pub(crate) made_by: HashMap<Nominal, Nominal>,
    /// How deep the instance is nested that [`Checker::complete_instance`]
    /// completes, itself included.
    pub(crate) depth: usize,
    /// The templates that pass takes out of use until the type it is making is
    /// done, see [`Checker::refuse_template`].
    pub(crate) refused: Vec<String>,
    /// The templates whose instances hold others without end.
    pub(crate) endless: HashSet<String>,
    /// The types [`Checker::complete_type`] has been through in that pass,
    /// each of them once however many others hold it.
    pub(crate) walked: HashSet<TypeId>,
    /// The instances [`Checker::fields_known`] has completed in that pass, and
    /// whether it is completing one.
    pub(crate) for_traits: HashSet<Nominal>,
    pub(crate) deciding: bool,
}

impl MustUse {
    /// Marks the expression statement at `span` to be judged at concrete
    /// instantiation (RFC-0016 §4.11 #3).
    pub(crate) fn add_recheck(&mut self, span: Span) {
        self.recheck.insert(span);
    }

    /// Whether nothing of a definition-time pass is left.
    #[cfg(test)]
    pub(crate) fn is_settled(&self) -> bool {
        self.kept.is_empty()
            && self.cut.is_empty()
            && self.maker.is_none()
            && self.made_by.is_empty()
            && self.depth == 0
            && self.refused.is_empty()
            && self.endless.is_empty()
            && self.walked.is_empty()
            && self.for_traits.is_empty()
            && !self.deciding
    }

    /// Forgets what the definition-time pass noted about the types it made.
    fn forget_types(&mut self) {
        self.cut.clear();
        self.made_by.clear();
        self.endless.clear();
        self.walked.clear();
        self.for_traits.clear();
    }
}

/// What an expression statement reports for a value that may not be dropped.
pub(crate) enum Unused {
    /// `` unused `Result` value ``, which the definition-time pass keeps.
    MustUse(Diagnostic),
    /// `value is not used`.
    Value(Diagnostic),
}

/// A checked expression statement.
pub(crate) struct ExprStmt {
    /// What it lowers to.
    pub(crate) stmt: Option<hir::Stmt>,
    pub(crate) flow: Flow,
    /// The type of its expression.
    pub(crate) ty: TypeId,
    /// What it reports for a value that may not be dropped, not yet
    /// reported.
    pub(crate) unused: Option<Unused>,
}

impl Checker<'_> {
    /// An expression statement: `panic(msg)`, or a call (possibly behind
    /// `?`) whose value is discarded, which must not be a `Result`.
    pub(crate) fn check_expr_stmt(&mut self, expr: &ast::Expr) -> (Option<hir::Stmt>, Flow) {
        let checked = self.check_expr_stmt_parts(expr);
        if let Some(unused) = checked.unused {
            self.error_unused(unused);
        }
        (checked.stmt, checked.flow)
    }

    /// Reports `unused`.
    pub(crate) fn error_unused(&mut self, unused: Unused) {
        match unused {
            Unused::MustUse(diag) => self.error_kept(diag),
            Unused::Value(diag) => self.error(diag),
        }
    }

    /// Reports `diag`, which is or replaces a must-use diagnostic, so that the
    /// definition-time pass keeps it. Which diagnostics those are is recorded
    /// here rather than read off their message, which `@compile_error` can
    /// spell too.
    pub(crate) fn error_kept(&mut self, diag: Diagnostic) {
        let before = self.diags.len();
        self.error(diag);
        if self.generics.must_use.in_pass {
            // Nothing for a repeat, which is not reported.
            let reported = &self.diags.as_slice()[before..];
            self.generics.must_use.kept.extend_from_slice(reported);
        }
    }

    /// [`Checker::check_expr_stmt`], with its `value is not used` or
    /// `` unused `Result` value `` returned instead of reported: the last
    /// statement of a block may get a diagnostic that replaces it
    /// (RFC-0015 §4.9 #4).
    pub(crate) fn check_expr_stmt_parts(&mut self, expr: &ast::Expr) -> ExprStmt {
        if let Some(msg) = self.compile_error_arg(expr) {
            self.check_compile_error(msg, expr.span);
            return ExprStmt {
                stmt: None,
                flow: Flow::Diverges,
                ty: TypeId::ERROR,
                unused: None,
            };
        }
        let diverging = if let Some(args) = self.builtin_panic_args(expr) {
            Some(self.check_panic(args, expr.span))
        } else {
            self.std_process_exit_args(expr)
                .map(|args| self.check_process_exit(args, expr.span))
        };
        let (stmt, flow) = match diverging {
            _ if matches!(expr.kind, ast::ExprKind::Error) => (None, Flow::Falls),
            Some(diverging) => diverging,
            None => {
                let value = self.check_expr(expr);
                let unused = if discardable(expr) {
                    self.must_use_diag(&value).map(Unused::MustUse)
                } else {
                    unused_value_diag(expr, value.ty).map(Unused::Value)
                };
                let ty = value.ty;
                let stmt = Some(hir::Stmt::Expr(value));
                return ExprStmt {
                    stmt,
                    flow: Flow::Falls,
                    ty,
                    unused,
                };
            }
        };
        ExprStmt {
            stmt,
            flow,
            ty: TypeId::ERROR,
            unused: None,
        }
    }

    /// The diagnostic of a discarded `Result` (RFC-0004 §4.5 #2), which is
    /// counted as reported. Only the top level counts: a
    /// `Result<T, E> | None` or a tuple holding a `Result` is not flagged.
    fn must_use_diag(&mut self, value: &hir::Expr) -> Option<Diagnostic> {
        let span = value.span;
        if value.ty == TypeId::ERROR {
            // A bounded template has no type for what comes of a construct
            // that its check puts off, either.
            let deferred = self.generics.validating && self.fn_state.reflect.saw_deferred_const;
            if self.generics.must_use.in_pass || deferred {
                self.generics.must_use.recheck.insert(span);
            }
            return None;
        }
        if self.types.as_result(value.ty).is_none()
            || !self.judges_must_use(span)
            || !self.generics.must_use.reported.insert(span)
        {
            return None;
        }
        Some(self.unused_result_diag(value))
    }

    /// `` unused `Result` value `` for `value`.
    pub(crate) fn unused_result_diag(&self, value: &hir::Expr) -> Diagnostic {
        let name = self.types.name(value.ty);
        Diagnostic::error("unused `Result` value")
            .with_label(
                value.span,
                format!("this `{name}` may hold an error that would be silently dropped"),
            )
            .with_help(
                "propagate it with `?`, handle it with `if r is Err { ... }`, assert it \
                 with `.expect(\"...\")`, or discard it deliberately with `let _ = ...`",
            )
    }

    /// Whether the body being checked judges the statement at `span`: it is
    /// not generic, or every type parameter is opaque (a definition-time
    /// check), or the statement is one its template could not type.
    fn judges_must_use(&self, span: Span) -> bool {
        if self.generics.stack.is_empty() || self.generics.must_use.recheck.contains(&span) {
            return true;
        }
        self.generics
            .env
            .iter()
            .filter(|(name, _)| name != "Self")
            .all(|(_, ty)| matches!(self.types.get(*ty), Type::Struct(class) if self.is_opaque(class)))
    }

    /// The definition-time must-use judgement of every template generic
    /// item, i.e. one without a bound (RFC-0004 §4.5 #3): its body is checked
    /// once with opaque type parameters, and every diagnostic but must-use
    /// is discarded. A bounded item gets the judgement from its ordinary
    /// definition check.
    pub(crate) fn check_template_must_use(&mut self) {
        for index in 0..self.generics.templates.len() {
            let template = &self.generics.templates[index];
            if template.class.is_some() || template.poisoned || has_bounds(&template.decl.generics)
            {
                continue;
            }
            let decl = Rc::clone(&template.decl);
            self.must_use_pass(|checker| {
                let args = checker.opaque_params(&decl.generics);
                let env = bind(&decl.generics, &args);
                checker.check_at_definition(&decl, None, env, decl.name.name.clone());
            });
        }
        for name in self.generics.class_order.clone() {
            let Some(template) = self.generics.classes.get(&name) else {
                continue;
            };
            if template.poisoned || has_bounds(&template.decl.generics) {
                continue;
            }
            let decl = Rc::clone(&template.decl);
            let methods = template.methods.clone();
            self.must_use_pass(|checker| {
                let args = checker.opaque_params(&decl.generics);
                let ty = checker.instantiate_class(&name, args.clone(), decl.name.span);
                let Type::Struct(class) = checker.types.get(ty) else {
                    return;
                };
                let class_name = checker.types.class(class).name.clone();
                for method in methods.iter().filter(|m| m.decl.generics.is_empty()) {
                    let mut env = bind(&method.params, &args);
                    env.push(("Self".to_string(), ty));
                    let display = format!("{class_name}.{}", method.decl.name.as_str());
                    checker.check_at_definition(
                        &method.decl,
                        Some(Nominal::Struct(class)),
                        env,
                        display,
                    );
                }
            });
        }
        for name in self.generics.enum_order.clone() {
            let Some(template) = self.generics.enums.get(&name) else {
                continue;
            };
            if template.poisoned
                || template.methods.is_empty()
                || has_bounds(&template.decl.generics)
            {
                continue;
            }
            let decl = Rc::clone(&template.decl);
            let methods = template.methods.clone();
            self.must_use_pass(|checker| {
                let args = checker.opaque_params(&decl.generics);
                let ty = checker.instantiate_enum(&name, args.clone(), decl.name.span);
                let Type::Enum(id) = checker.types.get(ty) else {
                    return;
                };
                let enum_name = checker.types.enum_info(id).name.clone();
                for method in methods.iter().filter(|m| m.decl.generics.is_empty()) {
                    let mut env = bind(&method.params, &args);
                    env.push(("Self".to_string(), ty));
                    let display = format!("{enum_name}.{}", method.decl.name.as_str());
                    checker.check_at_definition(
                        &method.decl,
                        Some(Nominal::Enum(id)),
                        env,
                        display,
                    );
                }
            });
        }
    }

    /// Runs `check` with every effect rolled back afterwards, except the
    /// must-use diagnostics it reports.
    pub(crate) fn must_use_pass(&mut self, check: impl FnOnce(&mut Self)) {
        let before = self.diags.len();
        // Everything that keeps a mistake from being reported twice: what the
        // pass drops is still to be reported by the instances.
        let reports = self.generics.report_state();
        let invisible = self.modules.reported.clone();
        let underived = self.traits.derive_failed.clone();
        let mark = self.mark();
        // The instances of the pass are none of the program's, so the limit
        // holds for them alone, however many the program has already.
        self.generics.count = 0;
        // What an instance lacks is filled in later, which changes its layout
        // and those of the types that hold it. So a type of the pass gets none
        // before all fields are known, and what is lowered here is dropped.
        self.types.defer_layouts();
        self.generics.must_use.in_pass = true;
        check(self);
        self.generics.must_use.in_pass = false;
        if cfg!(debug_assertions) {
            self.types.freeze_layouts();
            assert!(self.types.layouts_fit(), "a layout of a type since changed");
        }
        self.rollback(mark);
        self.diags.truncate(before);
        self.generics.restore_report_state(reports);
        self.modules.reported = invisible;
        self.traits.derive_failed = underived;
        self.generics.must_use.forget_types();
        for diag in std::mem::take(&mut self.generics.must_use.kept) {
            self.error(diag);
        }
    }
}

/// `value is not used` for an expression statement `expr` of type `ty`
/// that may not stand alone (RFC-0002 §4.3 #3, RFC-0015 §4.10 #16).
fn unused_value_diag(expr: &ast::Expr, ty: TypeId) -> Option<Diagnostic> {
    if ty == TypeId::ERROR {
        return None;
    }
    let mut diag = Diagnostic::error("value is not used")
        .with_label(expr.span, "this expression's value is discarded")
        .with_help("only a call, or `?` applied to a call, can stand alone as a statement");
    if let Some(keep) = keep_unused_help(expr, ty) {
        diag = diag.with_help(keep);
    }
    Some(diag)
}

/// Whether an expression may stand as a statement: a call, or `?` on one.
pub(crate) fn discardable(expr: &ast::Expr) -> bool {
    match &expr.kind {
        ast::ExprKind::Call { .. } | ast::ExprKind::AssocCall(_) => true,
        ast::ExprKind::Propagate(inner) => discardable(inner),
        _ => false,
    }
}

/// How to keep, or whether to drop, an expression statement of type `ty`
/// that may not stand alone (RFC-0015 §4.9 #1, §4.10 #16): a `None`-typed
/// value cannot be bound, even to `_`, and removing a `?` would drop its
/// error check.
fn keep_unused_help(expr: &ast::Expr, ty: TypeId) -> Option<&'static str> {
    if ty != TypeId::UNIT {
        Some("write `let _ = ...;` to evaluate it and discard the value")
    } else if contains(expr, &|e| matches!(e.kind, ast::ExprKind::Propagate(_))) {
        Some("check it explicitly, e.g. `if r is Err { ... }`")
    } else if contains(expr, &|e| {
        matches!(
            e.kind,
            ast::ExprKind::Call { .. } | ast::ExprKind::AssocCall(_)
        )
    }) {
        None
    } else {
        Some("remove it")
    }
}

/// Whether `expr` or an expression inside it satisfies `pred`. The blocks
/// of an `if` are not looked into.
pub(crate) fn contains(expr: &ast::Expr, pred: &dyn Fn(&ast::Expr) -> bool) -> bool {
    use ast::ExprKind as K;
    let any = |items: &[ast::Expr]| items.iter().any(|e| contains(e, pred));
    let any_arg = |args: &[ast::Arg]| args.iter().any(|a| contains(&a.value, pred));
    let any_clause = |clauses: &[ast::CompClause]| {
        clauses.iter().any(|c| match c {
            ast::CompClause::For { iter: e, .. } | ast::CompClause::If { cond: e, .. } => {
                contains(e, pred)
            }
        })
    };
    if pred(expr) {
        return true;
    }
    match &expr.kind {
        K::Int(_)
        | K::Float(_)
        | K::Str(_)
        | K::Bytes(_)
        | K::Bool(_)
        | K::None
        | K::Name(_)
        | K::AssocValue(_)
        | K::Error => false,
        K::Reflect(reflect) => match reflect.as_ref() {
            ast::ReflectExpr::Meta(ast::MetaExpr::Field { target, .. })
            | ast::ReflectExpr::Meta(ast::MetaExpr::UnionTag(target))
            | ast::ReflectExpr::Meta(ast::MetaExpr::CompileError(target)) => contains(target, pred),
            _ => false,
        },
        K::FString(parts) => parts.iter().any(
            |part| matches!(part, ast::FStringPart::Expr { expr, .. } if contains(expr, pred)),
        ),
        K::Attribute { base: e, .. }
        | K::Unary { expr: e, .. }
        | K::Propagate(e)
        | K::ResultCtor { value: e, .. }
        | K::IsVariant { value: e, .. }
        | K::If { cond: e, .. }
        | K::Match { subject: e, .. } => contains(e, pred),
        K::Call { callee, args, .. } => contains(callee, pred) || any_arg(args),
        K::AssocCall(call) => any_arg(&call.args),
        K::Index { base, index } => contains(base, pred) || contains(index, pred),
        K::Slice { base, start, stop } => {
            contains(base, pred)
                || [start, stop]
                    .into_iter()
                    .flatten()
                    .any(|e| contains(e, pred))
        }
        K::Binary { lhs, rhs, .. } | K::BoolOp { lhs, rhs, .. } => {
            contains(lhs, pred) || contains(rhs, pred)
        }
        K::Compare { left, tail } => {
            contains(left, pred) || tail.iter().any(|t| contains(&t.rhs, pred))
        }
        K::List(items) | K::Set(items) | K::Tuple(items) => any(items),
        K::Dict(entries) => entries
            .iter()
            .any(|(k, v)| contains(k, pred) || contains(v, pred)),
        K::ListComp { elem, clauses } | K::SetComp { elem, clauses } => {
            contains(elem, pred) || any_clause(clauses)
        }
        K::DictComp {
            key,
            value,
            clauses,
        } => contains(key, pred) || contains(value, pred) || any_clause(clauses),
    }
}

/// Whether any type parameter has a bound.
fn has_bounds(params: &[ast::GenericParam]) -> bool {
    params.iter().any(|p| !p.bounds.is_empty())
}
