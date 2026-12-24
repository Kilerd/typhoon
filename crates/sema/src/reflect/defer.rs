//! Definition-time deferral for opaque-dependent reflection constructs
//! (RFC-0016 §4.11):
//!
//! * detects whether a [`TypeId`] contains an opaque definition-check type
//!   parameter;
//! * registers all expression statements inside deferred reflection subtrees
//!   in `must_use.recheck` so unused `Result` values are still caught at
//!   concrete instantiation;
//! * under `#[cfg(test)]`, records deferred and entered `is_std` reflection
//!   arms/branches for the mechanical 100% coverage gate (§4.11 #4).

use typhoon_ast as ast;
use typhoon_diag::Span;

use crate::check::Checker;
use crate::types::{Type, TypeId};

impl Checker<'_> {
    /// Whether `ty` is or recursively contains an opaque definition-check type
    /// parameter.
    pub(crate) fn contains_opaque_param(&self, ty: TypeId) -> bool {
        match self.types.get(ty) {
            Type::Struct(id) => {
                self.is_opaque(id)
                    || self
                        .types
                        .class(id)
                        .path
                        .args
                        .iter()
                        .any(|&arg| self.contains_opaque_param(arg))
            }
            Type::Enum(id) => self
                .types
                .enum_info(id)
                .path
                .args
                .iter()
                .any(|&arg| self.contains_opaque_param(arg)),
            Type::List(elem) | Type::Set(elem) | Type::Optional(elem) => {
                self.contains_opaque_param(elem)
            }
            Type::Dict(k, v) | Type::Result(k, v) => {
                self.contains_opaque_param(k) || self.contains_opaque_param(v)
            }
            Type::Tuple(tid) => self
                .types
                .tuple_members(tid)
                .iter()
                .any(|&m| self.contains_opaque_param(m)),
            Type::Error
            | Type::Unit
            | Type::Int
            | Type::Float
            | Type::Bool
            | Type::Str
            | Type::Bytes
            | Type::Opaque(_)
            | Type::CPtr => false,
        }
    }

    /// Whether the definition-time check of a template cannot tell what `ty`
    /// is in its instances: there is an opaque type parameter in it; or it is
    /// an error in the must-use pass over a template without bounds, which
    /// drops errors, as an instance may not have it.
    pub(super) fn depends_on_param(&self, ty: TypeId) -> bool {
        self.generics.validating
            && (self.contains_opaque_param(ty)
                || ty == TypeId::ERROR && self.generics.must_use.in_pass)
    }

    /// Marks the current definition-time check as having deferred a reflection
    /// construct, running immediate static pre-checks on nested reflection
    /// constructs (§4.11 #2.1), registering `must_use.recheck` spans (§4.11
    /// #3), and (under `#[cfg(test)]`) recording `is_std` deferred branch
    /// spans (§4.11 #4) for `block`.
    pub(super) fn defer_block_with(
        &mut self,
        block: &ast::Block,
        descs: &[&ast::Ident],
        binders: &[String],
        in_value: bool,
    ) {
        self.fn_state.reflect.saw_deferred_const = true;
        self.register_deferred_must_use_block(block);
        if self.generics.validating && !self.generics.must_use.in_pass {
            self.precheck_deferred_block(block, descs, binders, in_value);
        }
        #[cfg(test)]
        self.record_std_deferred_in_block(block);
    }

    /// Registers every expression statement inside `block` (and nested blocks)
    /// into `must_use.recheck` so concrete instantiations still check them for
    /// unused `Result` values (RFC-0016 §4.11 #3).
    fn register_deferred_must_use_block(&mut self, block: &ast::Block) {
        for stmt in &block.stmts {
            self.register_deferred_must_use_stmt(stmt);
        }
        if let Some(tail) = &block.tail {
            self.register_deferred_must_use_expr(tail);
        }
    }

    fn register_deferred_must_use_stmt(&mut self, stmt: &ast::Stmt) {
        match &stmt.kind {
            ast::StmtKind::Expr(expr) => {
                self.generics.must_use.add_recheck(expr.span);
                self.register_deferred_must_use_expr(expr);
            }
            ast::StmtKind::Let { value: Some(e), .. }
            | ast::StmtKind::Assign { value: e, .. }
            | ast::StmtKind::Return(Some(e)) => self.register_deferred_must_use_expr(e),
            ast::StmtKind::If {
                then, elifs, else_, ..
            } => {
                self.register_deferred_must_use_block(then);
                for elif in elifs {
                    self.register_deferred_must_use_block(&elif.body);
                }
                if let Some(else_) = else_ {
                    self.register_deferred_must_use_block(else_);
                }
            }
            ast::StmtKind::While { body, .. } | ast::StmtKind::For { body, .. } => {
                self.register_deferred_must_use_block(body);
            }
            ast::StmtKind::Match { arms, .. } => {
                for arm in arms {
                    self.register_deferred_must_use_block(&arm.body);
                }
            }
            ast::StmtKind::Reflect(reflect) => match reflect.as_ref() {
                ast::ReflectStmt::ConstMatch(dispatch) => {
                    self.register_deferred_must_use_const_match(dispatch);
                }
                ast::ReflectStmt::ConstIf(chain) => {
                    self.register_deferred_must_use_const_if(chain);
                }
                ast::ReflectStmt::ConstFor(unrolled) => {
                    self.register_deferred_must_use_block(&unrolled.body);
                }
            },
            _ => {}
        }
    }

    fn register_deferred_must_use_expr(&mut self, expr: &ast::Expr) {
        match &expr.kind {
            ast::ExprKind::If {
                then, elifs, else_, ..
            } => {
                self.register_deferred_must_use_block(then);
                for elif in elifs {
                    self.register_deferred_must_use_block(&elif.body);
                }
                if let Some(else_) = else_ {
                    self.register_deferred_must_use_block(else_);
                }
            }
            ast::ExprKind::Match { arms, .. } => {
                for arm in arms {
                    self.register_deferred_must_use_block(&arm.body);
                }
            }
            ast::ExprKind::Reflect(reflect) => match reflect.as_ref() {
                ast::ReflectExpr::ConstMatch(dispatch) => {
                    self.register_deferred_must_use_const_match(dispatch);
                }
                ast::ReflectExpr::ConstIf(chain) => {
                    self.register_deferred_must_use_const_if(chain);
                }
                ast::ReflectExpr::ConstBuild(build) => {
                    if let Some(fields) = &build.fields {
                        self.register_deferred_must_use_block(&fields.body);
                    }
                }
                ast::ReflectExpr::Meta(_) => {}
            },
            _ => {}
        }
    }

    fn register_deferred_must_use_const_match(&mut self, dispatch: &ast::ConstMatch) {
        match &dispatch.kind {
            ast::ConstMatchKind::Type { arms, .. } => {
                for arm in arms {
                    self.register_deferred_must_use_block(&arm.body);
                }
            }
            ast::ConstMatchKind::Variant { body, .. } => {
                self.register_deferred_must_use_block(body);
            }
        }
    }

    fn register_deferred_must_use_const_if(&mut self, chain: &ast::ConstIf) {
        self.register_deferred_must_use_block(&chain.then);
        for elif in &chain.elifs {
            self.register_deferred_must_use_block(&elif.body);
        }
        if let Some(else_) = &chain.else_ {
            self.register_deferred_must_use_block(else_);
        }
    }

    /// Records a deferred `is_std` reflection branch span under `#[cfg(test)]`.
    #[cfg(test)]
    pub(super) fn record_std_deferred_arm(&mut self, span: Span) {
        if !span.is_dummy() && self.modules.get(self.module_of(span)).is_std {
            self.generics.reflect.std_deferred_arms.insert(span);
        }
    }

    /// Records an entered concrete `is_std` reflection branch span under
    /// `#[cfg(test)]`.
    #[cfg(test)]
    pub(super) fn record_std_entered_arm(&mut self, span: Span) {
        if !self.generics.validating
            && !span.is_dummy()
            && self.modules.get(self.module_of(span)).is_std
        {
            self.generics.reflect.std_entered_arms.insert(span);
        }
    }

    /// No-op in non-test builds.
    #[cfg(not(test))]
    pub(super) fn record_std_deferred_arm(&mut self, _span: Span) {}

    /// No-op in non-test builds.
    #[cfg(not(test))]
    pub(super) fn record_std_entered_arm(&mut self, _span: Span) {}

    #[cfg(test)]
    fn record_std_deferred_in_block(&mut self, block: &ast::Block) {
        if block.span.is_dummy() || !self.modules.get(self.module_of(block.span)).is_std {
            return;
        }
        for stmt in &block.stmts {
            self.record_std_deferred_in_stmt(stmt);
        }
        if let Some(tail) = &block.tail {
            self.record_std_deferred_in_expr(tail);
        }
    }

    #[cfg(test)]
    fn record_std_deferred_in_stmt(&mut self, stmt: &ast::Stmt) {
        match &stmt.kind {
            ast::StmtKind::Let { value: Some(e), .. }
            | ast::StmtKind::Assign { value: e, .. }
            | ast::StmtKind::Return(Some(e))
            | ast::StmtKind::Expr(e) => self.record_std_deferred_in_expr(e),
            ast::StmtKind::If {
                then, elifs, else_, ..
            } => {
                self.record_std_deferred_in_block(then);
                for elif in elifs {
                    self.record_std_deferred_in_block(&elif.body);
                }
                if let Some(else_) = else_ {
                    self.record_std_deferred_in_block(else_);
                }
            }
            ast::StmtKind::While { body, .. } | ast::StmtKind::For { body, .. } => {
                self.record_std_deferred_in_block(body);
            }
            ast::StmtKind::Match { arms, .. } => {
                for arm in arms {
                    self.record_std_deferred_in_block(&arm.body);
                }
            }
            ast::StmtKind::Reflect(reflect) => match reflect.as_ref() {
                ast::ReflectStmt::ConstMatch(dispatch) => {
                    self.record_std_deferred_in_const_match(dispatch);
                }
                ast::ReflectStmt::ConstIf(chain) => {
                    self.record_std_deferred_in_const_if(chain);
                }
                ast::ReflectStmt::ConstFor(unrolled) => {
                    self.record_std_deferred_arm(unrolled.body.span);
                    self.record_std_deferred_in_block(&unrolled.body);
                }
            },
            _ => {}
        }
    }

    #[cfg(test)]
    fn record_std_deferred_in_expr(&mut self, expr: &ast::Expr) {
        match &expr.kind {
            ast::ExprKind::If {
                then, elifs, else_, ..
            } => {
                self.record_std_deferred_in_block(then);
                for elif in elifs {
                    self.record_std_deferred_in_block(&elif.body);
                }
                if let Some(else_) = else_ {
                    self.record_std_deferred_in_block(else_);
                }
            }
            ast::ExprKind::Match { arms, .. } => {
                for arm in arms {
                    self.record_std_deferred_in_block(&arm.body);
                }
            }
            ast::ExprKind::Reflect(reflect) => match reflect.as_ref() {
                ast::ReflectExpr::ConstMatch(dispatch) => {
                    self.record_std_deferred_in_const_match(dispatch);
                }
                ast::ReflectExpr::ConstIf(chain) => {
                    self.record_std_deferred_in_const_if(chain);
                }
                ast::ReflectExpr::ConstBuild(build) => {
                    if let Some(fields) = &build.fields {
                        self.record_std_deferred_arm(fields.body.span);
                        self.record_std_deferred_in_block(&fields.body);
                    }
                }
                ast::ReflectExpr::Meta(_) => {}
            },
            _ => {}
        }
    }

    #[cfg(test)]
    fn record_std_deferred_in_const_match(&mut self, dispatch: &ast::ConstMatch) {
        match &dispatch.kind {
            ast::ConstMatchKind::Type { arms, .. } => {
                for arm in arms {
                    self.record_std_deferred_arm(arm.body.span);
                    self.record_std_deferred_in_block(&arm.body);
                }
            }
            ast::ConstMatchKind::Variant { body, .. } => {
                self.record_std_deferred_arm(body.span);
                self.record_std_deferred_in_block(body);
            }
        }
    }

    #[cfg(test)]
    fn record_std_deferred_in_const_if(&mut self, chain: &ast::ConstIf) {
        self.record_std_deferred_arm(chain.then.span);
        self.record_std_deferred_in_block(&chain.then);
        for elif in &chain.elifs {
            self.record_std_deferred_arm(elif.body.span);
            self.record_std_deferred_in_block(&elif.body);
        }
        if let Some(else_) = &chain.else_ {
            self.record_std_deferred_arm(else_.span);
            self.record_std_deferred_in_block(else_);
        }
    }
}
