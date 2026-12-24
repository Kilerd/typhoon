//! Immediate static pre-check of nested reflection constructs inside deferred
//! definition-time reflection bodies (RFC-0016 §4.11 #2.1).
//!
//! When an outer reflection construct is deferred during definition-time
//! checking (`validating == true` on `is_std` or bounded generics), this walk
//! still enforces static structural invariants on nested constructs right away:
//!
//! * impossible optional patterns (`None | None`, `(U | None) | None`,
//!   `list<(int | None) | None>`) (§4.14 #9);
//! * duplicate type pattern binders (`dict<K, K>`) (§4.14 #11);
//! * type pattern binder shadowing visible types or outer binders (§4.14 #10);
//! * instance-independent pairwise subsumption on nested `const match T` arms
//!   (§4.14 #9, cached by `keyword` span);
//! * value-position `const if` missing `else` (§4.14 #12);
//! * nested descriptor shadowing outer descriptors, locals, visible types or
//!   outer type pattern binders, and inner `let`/pattern bindings shadowing
//!   active descriptors (§4.14 #7).

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use super::descriptors::{hides_descriptor_diag, hides_local_diag, hides_type_diag};
use super::patterns::{
    ResolvedPatArg, ResolvedTypePat, brief_type_expr, has_nested_optional_union,
    is_none_or_optional_ast,
};
use crate::check::Checker;
use crate::types::TypeId;

/// Lexical stacks of enclosing descriptors, type-pattern binders and locals
/// during deferred static pre-checking.
#[derive(Default)]
struct PrecheckEnv {
    descriptors: Vec<(String, Span)>,
    type_binders: Vec<String>,
    locals: Vec<(String, Span)>,
}

impl PrecheckEnv {
    fn find_desc(&self, name: &str) -> Option<Span> {
        innermost(&self.descriptors, name)
    }

    fn find_local(&self, name: &str) -> Option<Span> {
        innermost(&self.locals, name)
    }

    fn has_binder(&self, name: &str) -> bool {
        self.type_binders.iter().any(|b| b == name)
    }
}

/// Where the last of `names` called `name` is bound.
fn innermost(names: &[(String, Span)], name: &str) -> Option<Span> {
    names.iter().rev().find(|(n, _)| n == name).map(|(_, s)| *s)
}

impl Checker<'_> {
    /// Runs static structural pre-checks over a deferred reflection body,
    /// seeded with any descriptor or type-pattern binders introduced by the
    /// enclosing deferred construct.
    pub(super) fn precheck_deferred_block(
        &mut self,
        block: &ast::Block,
        descs: &[&ast::Ident],
        binders: &[String],
        in_value: bool,
    ) {
        let mut env = PrecheckEnv::default();
        for ident in descs {
            if ident.as_str() != "_" {
                env.descriptors.push((ident.name.clone(), ident.span));
            }
        }
        env.type_binders.extend(binders.iter().cloned());
        self.precheck_block(block, &mut env, in_value);
    }

    fn precheck_block(&mut self, block: &ast::Block, env: &mut PrecheckEnv, in_value: bool) {
        let mark = env.locals.len();
        let last_idx = block.stmts.len().saturating_sub(1);
        for (idx, stmt) in block.stmts.iter().enumerate() {
            let open_value =
                in_value && block.tail.is_none() && idx == last_idx && block.has_value_tail();
            self.precheck_stmt(stmt, env, open_value);
        }
        if let Some(tail) = &block.tail {
            self.precheck_expr(tail, env, true);
        }
        env.locals.truncate(mark);
    }

    fn precheck_stmt(&mut self, stmt: &ast::Stmt, env: &mut PrecheckEnv, open_value: bool) {
        match &stmt.kind {
            ast::StmtKind::Let { pattern, value, .. } => {
                if let Some(val) = value {
                    self.precheck_expr(val, env, true);
                }
                for elem in pattern.elems() {
                    self.precheck_local_name(elem.name.as_str(), elem.name.span, env);
                }
            }
            ast::StmtKind::Assign { value, .. } | ast::StmtKind::Return(Some(value)) => {
                self.precheck_expr(value, env, true);
            }
            ast::StmtKind::Expr(expr) => self.precheck_expr(expr, env, false),
            ast::StmtKind::If {
                then, elifs, else_, ..
            } => self.precheck_if_blocks(then, elifs, else_.as_ref(), env, open_value),
            ast::StmtKind::While { body, .. } => self.precheck_block(body, env, false),
            ast::StmtKind::For { var, body, .. } => {
                let mark = env.locals.len();
                self.precheck_local_name(var.as_str(), var.span, env);
                self.precheck_block(body, env, false);
                env.locals.truncate(mark);
            }
            ast::StmtKind::Match { arms, .. } => self.precheck_match_arms(arms, env, open_value),
            ast::StmtKind::Reflect(reflect) => match reflect.as_ref() {
                ast::ReflectStmt::ConstMatch(dispatch) => {
                    self.precheck_const_match(dispatch, env, open_value);
                }
                ast::ReflectStmt::ConstIf(chain) => {
                    self.precheck_const_if(chain, stmt.span, env, open_value);
                }
                ast::ReflectStmt::ConstFor(unrolled) => self.precheck_const_for(unrolled, env),
            },
            _ => {}
        }
    }

    fn precheck_expr(&mut self, expr: &ast::Expr, env: &mut PrecheckEnv, in_value: bool) {
        match &expr.kind {
            ast::ExprKind::If {
                then, elifs, else_, ..
            } => self.precheck_if_blocks(then, elifs, else_.as_deref(), env, in_value),
            ast::ExprKind::Match { arms, .. } => self.precheck_match_arms(arms, env, in_value),
            ast::ExprKind::Reflect(reflect) => match reflect.as_ref() {
                ast::ReflectExpr::ConstMatch(dispatch) => {
                    self.precheck_const_match(dispatch, env, in_value);
                }
                ast::ReflectExpr::ConstIf(chain) => {
                    self.precheck_const_if(chain, expr.span, env, in_value);
                }
                ast::ReflectExpr::ConstBuild(build) => self.precheck_const_build(build, env),
                ast::ReflectExpr::Meta(_) => {}
            },
            _ => {}
        }
    }

    fn precheck_if_blocks(
        &mut self,
        then: &ast::Block,
        elifs: &[ast::ElifBranch],
        else_: Option<&ast::Block>,
        env: &mut PrecheckEnv,
        in_value: bool,
    ) {
        self.precheck_block(then, env, in_value);
        for elif in elifs {
            self.precheck_block(&elif.body, env, in_value);
        }
        if let Some(else_block) = else_ {
            self.precheck_block(else_block, env, in_value);
        }
    }

    fn precheck_match_arms(
        &mut self,
        arms: &[ast::MatchArm],
        env: &mut PrecheckEnv,
        in_value: bool,
    ) {
        for arm in arms {
            let mark = env.locals.len();
            self.precheck_pattern_names(&arm.pattern, env);
            self.precheck_block(&arm.body, env, in_value);
            env.locals.truncate(mark);
        }
    }

    fn precheck_const_if(
        &mut self,
        chain: &ast::ConstIf,
        span: Span,
        env: &mut PrecheckEnv,
        in_value: bool,
    ) {
        if in_value && chain.else_.is_none() {
            self.error(
                Diagnostic::error("a `const if` used as a value must have an `else` branch")
                    .with_label(span, "this `const if` has no `else`")
                    .with_help("add `else { ... }` with a value"),
            );
        }
        self.precheck_if_blocks(
            &chain.then,
            &chain.elifs,
            chain.else_.as_ref(),
            env,
            in_value,
        );
    }

    fn precheck_const_for(&mut self, unrolled: &ast::ConstFor, env: &mut PrecheckEnv) {
        self.precheck_descriptor_binder(&unrolled.var, env);
        let mark = env.descriptors.len();
        if unrolled.var.as_str() != "_" {
            env.descriptors
                .push((unrolled.var.name.clone(), unrolled.var.span));
        }
        self.precheck_block(&unrolled.body, env, false);
        env.descriptors.truncate(mark);
    }

    fn precheck_const_build(&mut self, build: &ast::ConstBuild, env: &mut PrecheckEnv) {
        let Some(fields) = &build.fields else {
            return;
        };
        self.precheck_descriptor_binder(&fields.var, env);
        let mark = env.descriptors.len();
        if fields.var.as_str() != "_" {
            env.descriptors
                .push((fields.var.name.clone(), fields.var.span));
        }
        self.precheck_block(&fields.body, env, true);
        env.descriptors.truncate(mark);
    }

    fn precheck_const_match(
        &mut self,
        dispatch: &ast::ConstMatch,
        env: &mut PrecheckEnv,
        in_value: bool,
    ) {
        let arms = match &dispatch.kind {
            ast::ConstMatchKind::Type { arms, .. } => arms,
            ast::ConstMatchKind::Variant {
                variant,
                payload,
                body,
                ..
            } => {
                self.precheck_descriptor_binder(variant, env);
                let mark = env.descriptors.len();
                if variant.as_str() != "_" {
                    env.descriptors.push((variant.name.clone(), variant.span));
                }
                self.precheck_descriptor_binder(payload, env);
                if payload.as_str() != "_" && payload.as_str() != variant.as_str() {
                    env.descriptors.push((payload.name.clone(), payload.span));
                }
                self.precheck_block(body, env, in_value);
                env.descriptors.truncate(mark);
                return;
            }
        };
        let mut resolved = Vec::with_capacity(arms.len());
        let mut arm_binders: Vec<Vec<String>> = Vec::with_capacity(arms.len());
        for arm in arms {
            let mut seen: Vec<(String, Span)> = Vec::new();
            let pat = self.precheck_type_pat(&arm.pattern, env, &mut seen);
            resolved.push(pat);
            arm_binders.push(seen.into_iter().map(|(n, _)| n).collect());
        }
        if self
            .generics
            .reflect
            .checked_subsumption
            .insert(dispatch.keyword)
        {
            self.check_type_pat_subsumption(arms, &resolved);
        }
        for (arm, binders) in arms.iter().zip(arm_binders) {
            let mark = env.type_binders.len();
            env.type_binders.extend(binders);
            self.precheck_block(&arm.body, env, in_value);
            env.type_binders.truncate(mark);
        }
    }

    fn precheck_type_pat(
        &mut self,
        pat: &ast::TypePattern,
        env: &PrecheckEnv,
        seen: &mut Vec<(String, Span)>,
    ) -> ResolvedTypePat {
        match &pat.kind {
            ast::TypePatternKind::Wildcard => ResolvedTypePat::Wildcard,
            ast::TypePatternKind::Struct => ResolvedTypePat::Struct,
            ast::TypePatternKind::Union => ResolvedTypePat::Union,
            ast::TypePatternKind::Enum => ResolvedTypePat::Enum,
            ast::TypePatternKind::Tuple => ResolvedTypePat::Tuple,
            ast::TypePatternKind::List(inner) => {
                ResolvedTypePat::List(self.precheck_pat_arg(inner, env, seen))
            }
            ast::TypePatternKind::Set(inner) => {
                ResolvedTypePat::Set(self.precheck_pat_arg(inner, env, seen))
            }
            ast::TypePatternKind::Dict(k, v) => ResolvedTypePat::Dict(
                self.precheck_pat_arg(k, env, seen),
                self.precheck_pat_arg(v, env, seen),
            ),
            ast::TypePatternKind::Result(o, e) => ResolvedTypePat::Result(
                self.precheck_pat_arg(o, env, seen),
                self.precheck_pat_arg(e, env, seen),
            ),
            ast::TypePatternKind::Optional(inner) => {
                if let ast::TypePatternKind::Type(ty_expr) = &inner.kind
                    && is_none_or_optional_ast(ty_expr)
                {
                    self.report_invalid_optional_pattern(
                        pat.span,
                        &format!("{} | None", brief_type_expr(ty_expr)),
                    );
                    return ResolvedTypePat::Error;
                }
                ResolvedTypePat::Optional(self.precheck_pat_arg(inner, env, seen))
            }
            ast::TypePatternKind::Type(ty_expr) => {
                self.precheck_concrete_pat(ty_expr, pat.span, env)
            }
            ast::TypePatternKind::Binder(_) | ast::TypePatternKind::Error => ResolvedTypePat::Error,
        }
    }

    fn precheck_concrete_pat(
        &mut self,
        ty_expr: &ast::TypeExpr,
        span: Span,
        env: &PrecheckEnv,
    ) -> ResolvedTypePat {
        if has_nested_optional_union(ty_expr) {
            self.report_invalid_optional_pattern(span, &brief_type_expr(ty_expr));
            return ResolvedTypePat::Error;
        }
        if self.precheck_ty_is_dependent(ty_expr, env) {
            return ResolvedTypePat::Dependent {
                ty: TypeId::ERROR,
                key: brief_type_expr(ty_expr),
            };
        }
        let ty = self.resolve_type(ty_expr);
        if ty == TypeId::ERROR {
            ResolvedTypePat::Error
        } else {
            ResolvedTypePat::Concrete(ty)
        }
    }

    fn precheck_pat_arg(
        &mut self,
        arg: &ast::TypePattern,
        env: &PrecheckEnv,
        seen: &mut Vec<(String, Span)>,
    ) -> ResolvedPatArg {
        match &arg.kind {
            ast::TypePatternKind::Wildcard => ResolvedPatArg::Wildcard,
            ast::TypePatternKind::Binder(ident) => self.precheck_type_binder(ident, env, seen),
            ast::TypePatternKind::Type(ty_expr) => {
                if has_nested_optional_union(ty_expr) {
                    self.report_invalid_optional_pattern(arg.span, &brief_type_expr(ty_expr));
                    return ResolvedPatArg::Error;
                }
                if self.precheck_ty_is_dependent(ty_expr, env) {
                    return ResolvedPatArg::Dependent {
                        ty: TypeId::ERROR,
                        key: brief_type_expr(ty_expr),
                    };
                }
                let ty = self.resolve_type(ty_expr);
                if ty == TypeId::ERROR {
                    ResolvedPatArg::Error
                } else {
                    ResolvedPatArg::Concrete(ty)
                }
            }
            _ => ResolvedPatArg::Error,
        }
    }

    fn precheck_type_binder(
        &mut self,
        ident: &ast::Ident,
        env: &PrecheckEnv,
        seen: &mut Vec<(String, Span)>,
    ) -> ResolvedPatArg {
        let name = ident.as_str();
        if let Some((_, first_span)) = seen.iter().find(|(n, _)| n == name) {
            self.error(
                Diagnostic::error(format!("duplicate type binding `{name}` in pattern"))
                    .with_label(ident.span, "bound again here")
                    .with_secondary(*first_span, "first bound here")
                    .with_help("use distinct names and compare them with `const if K == V`"),
            );
            return ResolvedPatArg::Error;
        }
        seen.push((name.to_string(), ident.span));
        if self.names_visible_type(ident) || env.has_binder(name) {
            self.error(
                Diagnostic::error(format!(
                    "type pattern binding `{name}` shadows type `{name}` in scope"
                ))
                .with_label(
                    ident.span,
                    format!("`{name}` already names a type in scope"),
                )
                .with_help(format!(
                    "rename the binding, or bind `Elem` and test `const if Elem == {name}`"
                )),
            );
            return ResolvedPatArg::Error;
        }
        ResolvedPatArg::Binder(name.to_string())
    }

    fn precheck_ty_is_dependent(&self, ty_expr: &ast::TypeExpr, env: &PrecheckEnv) -> bool {
        match &ty_expr.kind {
            ast::TypeExprKind::None | ast::TypeExprKind::Error => false,
            ast::TypeExprKind::Union(members) => members
                .iter()
                .any(|m| self.precheck_ty_is_dependent(m, env)),
            ast::TypeExprKind::Named { name, args } => {
                let head_dep = match name.segments.as_slice() {
                    [ident] => {
                        self.type_param(ident.as_str()).is_some() || env.has_binder(ident.as_str())
                    }
                    [desc, _] => {
                        self.fn_state.reflect.bindings.contains(desc.as_str())
                            || env.find_desc(desc.as_str()).is_some()
                    }
                    _ => false,
                };
                head_dep || args.iter().any(|a| self.precheck_ty_is_dependent(a, env))
            }
        }
    }

    fn precheck_descriptor_binder(&mut self, ident: &ast::Ident, env: &PrecheckEnv) {
        let name = ident.as_str();
        if name == "_" {
            return;
        }
        // What `env` has is not in the checker's scope yet. As in an instance,
        // a descriptor of that name is reported first, then the innermost
        // local, then a type.
        let outer_desc = self.fn_state.reflect.bindings.contains(name);
        if let Some(previous) = env.find_desc(name) {
            self.error(hides_descriptor_diag(ident, previous));
        } else if !outer_desc && let Some(previous) = env.find_local(name) {
            self.error(hides_local_diag(ident, previous));
        } else if !outer_desc && env.has_binder(name) && !self.fn_state.scope.contains(name) {
            self.error(hides_type_diag(ident));
        } else {
            self.validate_descriptor_binder(ident);
        }
    }

    /// Binds a local, and reports it when it hides a descriptor.
    fn precheck_local_name(&mut self, name: &str, span: Span, env: &mut PrecheckEnv) {
        env.locals.push((name.to_string(), span));
        if let Some(desc_span) = env.find_desc(name) {
            self.error(
                Diagnostic::error(format!(
                    "local variable `{name}` cannot shadow compile-time descriptor `{name}`"
                ))
                .with_label(
                    span,
                    format!("`{name}` is an active compile-time descriptor"),
                )
                .with_secondary(desc_span, "descriptor bound here")
                .with_help("pick a different variable name"),
            );
            return;
        }
        let _ = self.check_local_shadows_descriptor(name, span);
    }

    fn precheck_pattern_names(&mut self, pat: &ast::Pattern, env: &mut PrecheckEnv) {
        match &pat.kind {
            ast::PatternKind::Binding { name, .. } => {
                self.precheck_local_name(name.as_str(), name.span, env);
            }
            ast::PatternKind::Result { inner, .. } => self.precheck_pattern_names(inner, env),
            ast::PatternKind::Tuple(items) | ast::PatternKind::Or(items) => {
                for item in items {
                    self.precheck_pattern_names(item, env);
                }
            }
            ast::PatternKind::Variant { args, .. } => match args {
                ast::VariantPatArgs::Unit => {}
                ast::VariantPatArgs::Tuple(items) => {
                    for item in items {
                        self.precheck_pattern_names(item, env);
                    }
                }
                ast::VariantPatArgs::Named { fields, .. } => {
                    for (_, item) in fields {
                        self.precheck_pattern_names(item, env);
                    }
                }
            },
            _ => {}
        }
    }
}
