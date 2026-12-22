//! Dumping of `enum` declarations, `match` statements and expressions, and
//! patterns (RFC-0008, RFC-0015 §4.7).

use typhoon_diag::Span;

use super::{Dumper, vis};
use crate::nodes::{
    EnumDecl, Expr, Ident, MatchArm, Path, Pattern, PatternKind, VariantDecl, VariantPatArgs,
    VariantPayload,
};

impl Dumper {
    pub(super) fn enum_decl(&mut self, decl: &EnumDecl) {
        let header = format!("{}EnumDecl `{}`", vis(decl.is_pub), decl.name.name);
        self.line("", &header, decl.span);
        self.nested(|d| {
            for t in &decl.derives {
                d.line("derive", &format!("`{}`", t.name), t.span);
            }
            d.generic_params(&decl.generics);
            if let Some(backing) = &decl.backing {
                d.ty("backing", backing);
            }
            for v in &decl.variants {
                d.variant_decl(v);
            }
        });
    }

    fn variant_decl(&mut self, decl: &VariantDecl) {
        let name = &decl.name.name;
        match &decl.payload {
            VariantPayload::Unit => {
                self.line("variant", &format!("`{name}`"), decl.span);
                if let Some(value) = &decl.value {
                    self.nested(|d| d.expr("value", value));
                }
            }
            VariantPayload::Tuple(fields) => {
                self.line("variant", &format!("`{name}` (tuple)"), decl.span);
                self.nested(|d| {
                    for ty in fields {
                        d.ty("field", ty);
                    }
                });
            }
            VariantPayload::Named(fields) => {
                self.line("variant", &format!("`{name}` (named)"), decl.span);
                self.nested(|d| {
                    for f in fields {
                        d.line("field", &format!("`{}`", f.name.name), f.span);
                        d.nested(|d| d.ty("type", &f.ty));
                    }
                });
            }
        }
    }

    /// A `match` statement or expression, whose node `kind` names; `parts`
    /// are its keyword, subject, and arms.
    pub(super) fn match_node(
        &mut self,
        label: &str,
        kind: &str,
        span: Span,
        (keyword, subject, arms): (Span, &Expr, &[MatchArm]),
    ) {
        self.line(label, kind, span);
        self.nested(|d| {
            d.line("keyword", "`match`", keyword);
            d.expr("subject", subject);
            for arm in arms {
                d.line("arm", "MatchArm", arm.span);
                d.nested(|d| {
                    d.pattern("pattern", &arm.pattern);
                    d.block("body", &arm.body);
                });
            }
        });
    }

    fn pattern(&mut self, label: &str, pattern: &Pattern) {
        let span = pattern.span;
        match &pattern.kind {
            PatternKind::Wildcard => self.line(label, "Wildcard", span),
            PatternKind::Binding { name, mutable } => {
                let mutable = if *mutable { "mut " } else { "" };
                self.line(label, &format!("Binding {mutable}`{}`", name.name), span);
            }
            PatternKind::Int(v) => self.line(label, &format!("Int {v}"), span),
            PatternKind::Bool(v) => {
                self.line(label, if *v { "Bool True" } else { "Bool False" }, span);
            }
            PatternKind::Str(v) => self.line(label, &format!("Str {v:?}"), span),
            PatternKind::None => self.line(label, "None", span),
            PatternKind::Result { variant, inner } => {
                self.line(label, &format!("Result {variant}"), span);
                self.nested(|d| d.pattern("", inner));
            }
            PatternKind::Tuple(items) => {
                self.line(label, "Tuple", span);
                self.nested(|d| {
                    for item in items {
                        d.pattern("", item);
                    }
                });
            }
            PatternKind::Variant {
                type_path,
                variant,
                args,
            } => self.variant_pattern(label, span, type_path, variant, args),
            PatternKind::Or(alternatives) => {
                self.line(label, "Or", span);
                self.nested(|d| {
                    for alternative in alternatives {
                        d.pattern("", alternative);
                    }
                });
            }
            PatternKind::Error => self.line(label, "Error", span),
        }
    }

    fn variant_pattern(
        &mut self,
        label: &str,
        span: Span,
        type_path: &Path,
        variant: &Ident,
        args: &VariantPatArgs,
    ) {
        let head = format!("Variant `{type_path}`.`{}`", variant.name);
        match args {
            VariantPatArgs::Unit => self.line(label, &head, span),
            VariantPatArgs::Tuple(items) => {
                self.line(label, &format!("{head} (tuple)"), span);
                self.nested(|d| {
                    for item in items {
                        d.pattern("", item);
                    }
                });
            }
            VariantPatArgs::Named { fields, rest } => {
                let rest = if *rest { ", .." } else { "" };
                self.line(label, &format!("{head} (named{rest})"), span);
                self.nested(|d| {
                    for (name, field) in fields {
                        d.pattern(&format!("`{}`", name.name), field);
                    }
                });
            }
        }
    }
}
