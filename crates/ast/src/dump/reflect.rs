//! Dumping of compile-time reflection (RFC-0016): `const match`, `const
//! if`, `const for`, `const build`, the `@` meta-primitives, and type
//! patterns.

use typhoon_diag::Span;

use super::Dumper;
use crate::nodes::{
    ConstBuild, ConstFor, ConstIf, ConstIter, ConstMatch, ConstMatchKind, MetaExpr, ReflectExpr,
    ReflectStmt, TypeExpr, TypePattern, TypePatternKind,
};

impl Dumper {
    /// A reflection statement spanning `span`.
    pub(super) fn reflect_stmt(&mut self, stmt: &ReflectStmt, span: Span) {
        match stmt {
            ReflectStmt::ConstMatch(dispatch) => self.const_match("", "ConstMatch", dispatch, span),
            ReflectStmt::ConstIf(chain) => self.const_if("", "ConstIf", chain, span),
            ReflectStmt::ConstFor(unrolled) => self.const_for(unrolled, span),
        }
    }

    /// A reflection expression spanning `span`, in the slot `label`.
    pub(super) fn reflect_expr(&mut self, label: &str, expr: &ReflectExpr, span: Span) {
        match expr {
            ReflectExpr::ConstMatch(dispatch) => {
                self.const_match(label, "ConstMatchExpr", dispatch, span);
            }
            ReflectExpr::ConstIf(chain) => self.const_if(label, "ConstIfExpr", chain, span),
            ReflectExpr::ConstBuild(build) => self.const_build(label, build, span),
            ReflectExpr::Meta(meta) => self.meta(label, meta, span),
        }
    }

    /// A `const match`, whose node `kind` names; a dispatch on a variant
    /// says so after it.
    fn const_match(&mut self, label: &str, kind: &str, dispatch: &ConstMatch, span: Span) {
        match &dispatch.kind {
            ConstMatchKind::Type { subject, arms } => {
                self.line(label, kind, span);
                self.nested(|d| {
                    d.line("keyword", "`const match`", dispatch.keyword);
                    d.ty("subject", subject);
                    for arm in arms {
                        d.line("arm", "ConstMatchArm", arm.span);
                        d.nested(|d| {
                            d.type_pattern("pattern", &arm.pattern);
                            d.block("body", &arm.body);
                        });
                    }
                });
            }
            ConstMatchKind::Variant {
                subject,
                variant,
                payload,
                body,
            } => {
                self.line(label, &format!("{kind} (variant)"), span);
                self.nested(|d| {
                    d.line("keyword", "`const match`", dispatch.keyword);
                    d.expr("subject", subject);
                    d.line("variant", &format!("`{}`", variant.name), variant.span);
                    d.line("payload", &format!("`{}`", payload.name), payload.span);
                    d.block("body", body);
                });
            }
        }
    }

    /// A `const if` chain, whose node `kind` names.
    fn const_if(&mut self, label: &str, kind: &str, chain: &ConstIf, span: Span) {
        self.line(label, kind, span);
        self.nested(|d| {
            d.line("keyword", "`const if`", chain.keyword);
            d.expr("cond", &chain.cond);
            d.block("then", &chain.then);
            d.elif_branches(&chain.elifs);
            if let Some(else_) = &chain.else_ {
                d.block("else", else_);
            }
        });
    }

    fn const_for(&mut self, unrolled: &ConstFor, span: Span) {
        self.line("", &format!("ConstFor `{}`", unrolled.var.name), span);
        self.nested(|d| {
            d.line("keyword", "`const for`", unrolled.keyword);
            let iter_span = unrolled.iter_span;
            match &unrolled.iter {
                ConstIter::Fields(ty) => d.iterable("Fields", ty, iter_span),
                ConstIter::TupleFields(ty) => d.iterable("TupleFields", ty, iter_span),
                ConstIter::Variants(ty) => d.iterable("Variants", ty, iter_span),
                ConstIter::VariantFields(variant) => {
                    let body = format!("VariantFields `{}`", variant.name);
                    d.line("iter", &body, iter_span);
                }
                ConstIter::Members(ty) => d.iterable("Members", ty, iter_span),
            }
            d.block("body", &unrolled.body);
        });
    }

    /// The `@fields(T)`-like iterable of a `const for`, named `kind`.
    fn iterable(&mut self, kind: &str, ty: &TypeExpr, span: Span) {
        self.line("iter", kind, span);
        self.nested(|d| d.ty("", ty));
    }

    fn const_build(&mut self, label: &str, build: &ConstBuild, span: Span) {
        self.line(label, "ConstBuild", span);
        self.nested(|d| {
            d.line("keyword", "`const build`", build.keyword);
            d.ty("target", &build.target);
            if let Some(fields) = &build.fields {
                d.line("for", &format!("`{}`", fields.var.name), fields.var.span);
                d.block("body", &fields.body);
            }
        });
    }

    fn meta(&mut self, label: &str, meta: &MetaExpr, span: Span) {
        match meta {
            MetaExpr::Field { target, desc } => {
                self.line(label, "Meta `@field`", span);
                self.nested(|d| {
                    d.expr("target", target);
                    d.line("desc", &format!("`{}`", desc.name), desc.span);
                });
            }
            MetaExpr::TypeName(ty) => {
                self.line(label, "Meta `@type_name`", span);
                self.nested(|d| d.ty("", ty));
            }
            MetaExpr::UnionTag(value) => {
                self.line(label, "Meta `@union_tag`", span);
                self.nested(|d| d.expr("", value));
            }
            MetaExpr::CompileError(message) => {
                self.line(label, "Meta `@compile_error`", span);
                self.nested(|d| d.expr("", message));
            }
        }
    }

    /// A type pattern; a concrete type prints as the type itself.
    fn type_pattern(&mut self, label: &str, pattern: &TypePattern) {
        let span = pattern.span;
        match &pattern.kind {
            TypePatternKind::Wildcard => self.line(label, "Wildcard", span),
            TypePatternKind::Struct => self.line(label, "Struct", span),
            TypePatternKind::Union => self.line(label, "Union", span),
            TypePatternKind::Enum => self.line(label, "Enum", span),
            TypePatternKind::Tuple => self.line(label, "Tuple", span),
            TypePatternKind::List(elem) => {
                self.type_patterns(label, "List", &[("", &**elem)], span)
            }
            TypePatternKind::Set(elem) => self.type_patterns(label, "Set", &[("", &**elem)], span),
            TypePatternKind::Dict(key, value) => {
                self.type_patterns(label, "Dict", &[("key", &**key), ("value", &**value)], span);
            }
            TypePatternKind::Result(ok, err) => {
                self.type_patterns(label, "Result", &[("ok", &**ok), ("err", &**err)], span);
            }
            TypePatternKind::Optional(inner) => {
                self.type_patterns(label, "Optional", &[("", &**inner)], span);
            }
            TypePatternKind::Binder(name) => {
                self.line(label, &format!("Binder `{}`", name.name), span);
            }
            TypePatternKind::Type(ty) => self.ty(label, ty),
            TypePatternKind::Error => self.line(label, "Error", span),
        }
    }

    /// A constructor type pattern named `kind`, with its argument patterns
    /// in their slots.
    fn type_patterns(
        &mut self,
        label: &str,
        kind: &str,
        args: &[(&str, &TypePattern)],
        span: Span,
    ) {
        self.line(label, kind, span);
        self.nested(|d| {
            for (slot, arg) in args {
                d.type_pattern(slot, arg);
            }
        });
    }
}
