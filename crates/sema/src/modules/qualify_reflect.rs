//! Qualification of compile-time reflection constructs (RFC-0016 §4.2 #2,
//! §4.3 #4, §4.4 #2).
//!
//! Tracks active descriptor binders and `const match` type-pattern binders so
//! that `f.Type` is recognised as a descriptor type projection instead of an
//! imported module path `alias.Item`, while module-alias and `extern`-block
//! collisions are reported at the binding site. Untaken arms and branches are
//! still qualified (Option P1a).

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use super::Binding;
use super::qualify::Qualify;

/// Lexical reflection-scope stacks held on [`Qualify`] (RFC-0016 §4.2 #2,
/// §4.3 #4, §4.4 #2).
#[derive(Default)]
pub(super) struct QualifyReflect {
    /// Active compile-time descriptors (`f`, `m`, `v`, `payload`).
    descriptors: Vec<String>,
    /// Active `const match` type-pattern binders (`E`, `K`, `V`, `U`).
    type_binders: Vec<String>,
}

impl QualifyReflect {
    /// Clears both stacks at function boundaries.
    pub(super) fn clear(&mut self) {
        self.descriptors.clear();
        self.type_binders.clear();
    }
}

impl Qualify<'_, '_> {
    /// Whether `name` is an active compile-time descriptor in this lexical
    /// scope.
    pub(super) fn is_descriptor(&self, name: &str) -> bool {
        self.reflect.descriptors.iter().any(|d| d == name)
    }

    /// Whether `name` is an active `const match` type-pattern binder in this
    /// lexical scope.
    pub(super) fn is_type_binder(&self, name: &str) -> bool {
        self.reflect.type_binders.iter().any(|b| b == name)
    }

    /// Whether `path` is a two-segment descriptor type projection (`f.Type`).
    pub(super) fn is_descriptor_type_proj(&self, path: &ast::Path) -> bool {
        path.segments.len() == 2 && self.is_descriptor(path.segments[0].as_str())
    }

    /// Whether `ty` is a bare active descriptor identifier (e.g., `v` in
    /// `const build v for f { ... }` or `const build v {}`).
    fn is_bare_descriptor_type(&self, ty: &ast::TypeExpr) -> bool {
        matches!(
            &ty.kind,
            ast::TypeExprKind::Named { name, args }
                if args.is_empty() && name.as_ident().is_some_and(|id| self.is_descriptor(id.as_str()))
        )
    }

    /// Qualifies a reflection statement.
    pub(super) fn reflect_stmt(&mut self, stmt: &mut ast::ReflectStmt) {
        match stmt {
            ast::ReflectStmt::ConstMatch(dispatch) => self.qualify_const_match(dispatch),
            ast::ReflectStmt::ConstIf(chain) => self.qualify_const_if(chain),
            ast::ReflectStmt::ConstFor(unrolled) => self.qualify_const_for(unrolled),
        }
    }

    /// Qualifies a reflection expression.
    pub(super) fn reflect_expr(&mut self, expr: &mut ast::ReflectExpr, _span: Span) {
        match expr {
            ast::ReflectExpr::ConstMatch(dispatch) => self.qualify_const_match(dispatch),
            ast::ReflectExpr::ConstIf(chain) => self.qualify_const_if(chain),
            ast::ReflectExpr::ConstBuild(build) => self.qualify_const_build(build),
            ast::ReflectExpr::Meta(meta) => self.qualify_meta_expr(meta),
        }
    }

    fn qualify_const_match(&mut self, dispatch: &mut ast::ConstMatch) {
        match &mut dispatch.kind {
            ast::ConstMatchKind::Type { subject, arms } => {
                self.ty(subject);
                for arm in arms {
                    let binder_mark = self.reflect.type_binders.len();
                    let saved_shadowed = self.shadowed.clone();
                    let saved_locals = self.locals.clone();
                    self.qualify_type_pattern(&mut arm.pattern);
                    self.block(&mut arm.body);
                    self.locals = saved_locals;
                    self.shadowed = saved_shadowed;
                    self.reflect.type_binders.truncate(binder_mark);
                }
            }
            ast::ConstMatchKind::Variant {
                subject,
                variant,
                payload,
                body,
            } => {
                self.expr(subject);
                let desc_mark = self.reflect.descriptors.len();
                let saved_shadowed = self.shadowed.clone();
                let saved_locals = self.locals.clone();
                self.declare_descriptor(variant);
                self.declare_descriptor(payload);
                self.block(body);
                self.locals = saved_locals;
                self.shadowed = saved_shadowed;
                self.reflect.descriptors.truncate(desc_mark);
            }
        }
    }

    fn qualify_const_if(&mut self, chain: &mut ast::ConstIf) {
        self.expr(&mut chain.cond);
        self.block(&mut chain.then);
        for elif in &mut chain.elifs {
            self.expr(&mut elif.cond);
            self.block(&mut elif.body);
        }
        if let Some(else_) = &mut chain.else_ {
            self.block(else_);
        }
    }

    fn qualify_const_for(&mut self, unrolled: &mut ast::ConstFor) {
        match &mut unrolled.iter {
            ast::ConstIter::Fields(ty)
            | ast::ConstIter::TupleFields(ty)
            | ast::ConstIter::Variants(ty)
            | ast::ConstIter::Members(ty) => self.ty(ty),
            ast::ConstIter::VariantFields(_) => {}
        }
        let desc_mark = self.reflect.descriptors.len();
        let saved_shadowed = self.shadowed.clone();
        self.declare_descriptor(&unrolled.var);
        self.block(&mut unrolled.body);
        self.shadowed = saved_shadowed;
        self.reflect.descriptors.truncate(desc_mark);
    }

    fn qualify_const_build(&mut self, build: &mut ast::ConstBuild) {
        let Some(fields) = &mut build.fields else {
            return;
        };
        if !self.is_bare_descriptor_type(&build.target) {
            self.ty(&mut build.target);
        }
        let desc_mark = self.reflect.descriptors.len();
        let saved_shadowed = self.shadowed.clone();
        self.declare_descriptor(&fields.var);
        self.block(&mut fields.body);
        self.shadowed = saved_shadowed;
        self.reflect.descriptors.truncate(desc_mark);
    }

    fn qualify_meta_expr(&mut self, meta: &mut ast::MetaExpr) {
        match meta {
            ast::MetaExpr::Field { target, .. } | ast::MetaExpr::UnionTag(target) => {
                self.expr(target);
            }
            ast::MetaExpr::TypeName(ty) => self.ty(ty),
            ast::MetaExpr::CompileError(msg) => self.expr(msg),
        }
    }

    fn qualify_type_pattern(&mut self, pattern: &mut ast::TypePattern) {
        match &mut pattern.kind {
            ast::TypePatternKind::Binder(ident) => self.declare_type_binder(ident),
            ast::TypePatternKind::Type(ty) => self.ty(ty),
            ast::TypePatternKind::List(inner)
            | ast::TypePatternKind::Set(inner)
            | ast::TypePatternKind::Optional(inner) => self.qualify_type_pattern(inner),
            ast::TypePatternKind::Dict(a, b) | ast::TypePatternKind::Result(a, b) => {
                self.qualify_type_pattern(a);
                self.qualify_type_pattern(b);
            }
            ast::TypePatternKind::Wildcard
            | ast::TypePatternKind::Struct
            | ast::TypePatternKind::Union
            | ast::TypePatternKind::Enum
            | ast::TypePatternKind::Tuple
            | ast::TypePatternKind::Error => {}
        }
    }

    /// Declares a compile-time descriptor binder in the current scope,
    /// rejecting collisions with module aliases and `extern` blocks (§4.3 #4,
    /// §4.14 #7).
    fn declare_descriptor(&mut self, name: &ast::Ident) {
        let text = name.as_str();
        if text == "_" {
            return;
        }
        if let Some(Binding::Module { module, .. }) = self.alias(name) {
            let path = self.checker.modules.get(*module).path.clone();
            self.checker.error(
                Diagnostic::error(format!(
                    "compile-time descriptor `{text}` cannot share a name with imported module \
                     `{text}`"
                ))
                .with_label(
                    name.span,
                    format!("`{text}` is imported as module `{path}`"),
                )
                .with_help(
                    "rename the descriptor, or import the module under another name with `as`",
                ),
            );
            self.shadowed.insert(text.to_string());
        } else if let Some(block_name) = self.local_extern_block(name) {
            self.checker.error(
                Diagnostic::error(format!(
                    "compile-time descriptor `{text}` cannot share a name with extern block \
                     `{block_name}`"
                ))
                .with_label(name.span, format!("`{text}` names an extern block"))
                .with_help("pick another descriptor name"),
            );
            self.shadowed.insert(text.to_string());
        }
        self.reflect.descriptors.push(text.to_string());
    }

    /// Declares a `const match` type-pattern binder in the current arm scope,
    /// rejecting collisions with module aliases and `extern` blocks (§4.4 #2,
    /// §4.14 #10).
    fn declare_type_binder(&mut self, name: &ast::Ident) {
        let text = name.as_str();
        if let Some(Binding::Module { module, .. }) = self.alias(name) {
            let path = self.checker.modules.get(*module).path.clone();
            self.checker.error(
                Diagnostic::error(format!(
                    "type pattern binding `{text}` cannot share a name with imported module \
                     `{text}`"
                ))
                .with_label(
                    name.span,
                    format!("`{text}` is imported as module `{path}`"),
                )
                .with_help("rename the binding, or import the module under another name with `as`"),
            );
            self.shadowed.insert(text.to_string());
        } else if let Some(block_name) = self.local_extern_block(name) {
            self.checker.error(
                Diagnostic::error(format!(
                    "type pattern binding `{text}` cannot share a name with extern block \
                     `{block_name}`"
                ))
                .with_label(name.span, format!("`{text}` names an extern block"))
                .with_help("rename the binding"),
            );
            self.shadowed.insert(text.to_string());
        }
        self.reflect.type_binders.push(text.to_string());
    }
}
