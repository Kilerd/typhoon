//! The derived `__eq__`, `__lt__`, `__hash__` and `__repr__` of an enum
//! (RFC-0008 §4.6 #2): ordinary HIR that switches on the tag and reads the
//! payload fields with [`hir::ExprKind::EnumField`].

use typhoon_diag::Span;

use super::build::{HASH_SEED, and, boolean, expr, int, int_cmp, local, mix, ret, when};
use crate::check::Checker;
use crate::hir;
use crate::traits::{Builtin, SynthKind};
use crate::types::{EnumBacking, EnumId, Type, TypeId, VariantShape};

/// `self` and `other`, the parameters of a derived method.
const THIS: hir::LocalId = hir::LocalId(0);
const OTHER: hir::LocalId = hir::LocalId(1);

/// The enum a derived method is synthesized for.
#[derive(Clone, Copy)]
struct Subject {
    id: EnumId,
    /// The type of its values.
    ty: TypeId,
    span: Span,
}

impl Subject {
    /// The tag of the value in `of`, as an `int`.
    fn tag(self, of: hir::LocalId) -> hir::Expr {
        expr(
            hir::ExprKind::EnumTag(Box::new(local(of, self.ty, self.span))),
            TypeId::INT,
            self.span,
        )
    }

    /// Field `index` of variant `variant` of the value in `of`.
    fn field(self, of: hir::LocalId, variant: usize, index: usize, ty: TypeId) -> hir::Expr {
        expr(
            hir::ExprKind::EnumField {
                value: Box::new(local(of, self.ty, self.span)),
                enum_id: self.id,
                variant_idx: variant as u32,
                field_idx: index as u32,
            },
            ty,
            self.span,
        )
    }
}

impl Checker<'_> {
    /// The body of the derived `builtin` method of the enum `id`, whose
    /// values have type `ty`: `self` is local 0 and `other` local 1.
    pub(super) fn derived_enum_body(
        &mut self,
        builtin: Builtin,
        id: EnumId,
        ty: TypeId,
        span: Span,
    ) -> Vec<hir::Stmt> {
        let subject = Subject { id, ty, span };
        let variants: Vec<Vec<TypeId>> = self
            .types
            .enum_info(id)
            .variants
            .iter()
            .map(|v| v.shape.field_types())
            .collect();
        match builtin {
            Builtin::Eq => self.enum_eq_body(subject, &variants),
            Builtin::Ord => self.enum_ord_body(subject, &variants),
            Builtin::Hash => self.enum_hash_body(subject, &variants),
            Builtin::Repr => self.enum_repr_body(subject, variants.len()),
            // Not derivable: `@derive` rejects these before any body is built.
            Builtin::Add
            | Builtin::Sub
            | Builtin::Mul
            | Builtin::Div
            | Builtin::FloorDiv
            | Builtin::Mod
            | Builtin::Neg => Vec::new(),
        }
    }

    /// Same tag, then the fields in order; unit variants are equal.
    fn enum_eq_body(&mut self, subject: Subject, variants: &[Vec<TypeId>]) -> Vec<hir::Stmt> {
        let span = subject.span;
        let mut cases = Vec::new();
        for (v, fields) in variants.iter().enumerate() {
            let mut acc: Option<hir::Expr> = None;
            for (i, &f) in fields.iter().enumerate() {
                self.ensure_eq(f, span);
                let (a, b) = (subject.field(THIS, v, i, f), subject.field(OTHER, v, i, f));
                let eq = self.eq_values(a, b, span);
                acc = Some(match acc {
                    Some(prev) => and(prev, eq),
                    None => eq,
                });
            }
            if let Some(acc) = acc {
                cases.push((v as i64, vec![ret(acc)]));
            }
        }
        let differ = int_cmp(hir::CmpOp::Ne, subject.tag(THIS), subject.tag(OTHER));
        vec![
            when(differ, vec![ret(boolean(false, span))]),
            switch(subject.tag(THIS), cases, vec![ret(boolean(true, span))]),
        ]
    }

    /// Declaration order first, then the fields lexicographically.
    fn enum_ord_body(&mut self, subject: Subject, variants: &[Vec<TypeId>]) -> Vec<hir::Stmt> {
        let span = subject.span;
        let mut cases = Vec::new();
        for (v, fields) in variants.iter().enumerate() {
            if fields.is_empty() {
                continue;
            }
            let pairs = fields
                .iter()
                .enumerate()
                .map(|(i, &f)| {
                    self.ensure_ord(f, span);
                    (subject.field(THIS, v, i, f), subject.field(OTHER, v, i, f))
                })
                .collect();
            cases.push((v as i64, self.lexicographic(hir::CmpOp::Lt, pairs, span)));
        }
        let differ = int_cmp(hir::CmpOp::Ne, subject.tag(THIS), subject.tag(OTHER));
        let before = int_cmp(hir::CmpOp::Lt, subject.tag(THIS), subject.tag(OTHER));
        vec![
            when(differ, vec![ret(before)]),
            switch(subject.tag(THIS), cases, vec![ret(boolean(false, span))]),
        ]
    }

    /// The tag, then every field, folded into the FNV-1a mixer.
    fn enum_hash_body(&mut self, subject: Subject, variants: &[Vec<TypeId>]) -> Vec<hir::Stmt> {
        let span = subject.span;
        let mut cases = Vec::new();
        for (v, fields) in variants.iter().enumerate() {
            if fields.is_empty() {
                continue;
            }
            let mut acc = mix(int(HASH_SEED, span), subject.tag(THIS));
            for (i, &f) in fields.iter().enumerate() {
                self.ensure_hash(f, span);
                let value = self.hash_value(subject.field(THIS, v, i, f), span);
                acc = mix(acc, value);
            }
            cases.push((v as i64, vec![ret(acc)]));
        }
        let unit = mix(int(HASH_SEED, span), subject.tag(THIS));
        vec![switch(subject.tag(THIS), cases, vec![ret(unit)])]
    }

    /// `Color.Red`, `Token.Int(42)`, `Expr.Bin(op=..., lhs=...)`.
    fn enum_repr_body(&mut self, subject: Subject, variants: usize) -> Vec<hir::Stmt> {
        let cases = (0..variants)
            .map(|v| (v as i64, vec![ret(self.variant_repr(subject, v))]))
            .collect();
        let empty = expr(hir::ExprKind::Str(String::new()), TypeId::STR, subject.span);
        vec![switch(subject.tag(THIS), cases, vec![ret(empty)])]
    }

    /// The derived `__repr__` text of variant `v` of `self`: construction
    /// syntax with the bare enum name (RFC-0008 §4.6 #2).
    fn variant_repr(&mut self, subject: Subject, v: usize) -> hir::Expr {
        let span = subject.span;
        let info = self.types.enum_info(subject.id);
        let Some(variant) = info.variants.get(v) else {
            return expr(hir::ExprKind::Str(String::new()), TypeId::STR, span);
        };
        let mut text = format!("{}.{}", info.name, variant.name);
        let fields: Vec<(Option<String>, TypeId)> = match &variant.shape {
            VariantShape::Unit => {
                return expr(hir::ExprKind::Str(text), TypeId::STR, span);
            }
            VariantShape::Tuple(types) => types.iter().map(|t| (None, *t)).collect(),
            VariantShape::Named(fields) => fields
                .iter()
                .map(|f| (Some(f.name.clone()), f.ty))
                .collect(),
        };
        text.push('(');
        let mut parts = Vec::with_capacity(fields.len() * 2 + 1);
        for (i, (name, field_ty)) in fields.into_iter().enumerate() {
            if i > 0 {
                text.push_str(", ");
            }
            if let Some(name) = name {
                text.push_str(&name);
                text.push('=');
            }
            parts.push(hir::FStringPart::Literal(std::mem::take(&mut text)));
            self.ensure_repr(field_ty, span);
            let value = self.repr_value(subject.field(THIS, v, i, field_ty), span);
            parts.push(hir::FStringPart::Value {
                expr: value,
                spec: hir::FormatSpec::Display,
            });
        }
        text.push(')');
        parts.push(hir::FStringPart::Literal(text));
        expr(hir::ExprKind::FString(parts), TypeId::STR, span)
    }

    /// Extracts the [`EnumId`] of a pure `enum` helper's target type.
    fn pure_enum_id(&self, ty: TypeId) -> EnumId {
        match self.types.get(ty) {
            Type::Enum(id) => id,
            _ => unreachable!("pure enum helpers are only synthesized for `Type::Enum`"),
        }
    }

    /// Signature `(label, params, ret)` for pure `enum` lazy built-in helpers.
    pub(super) fn pure_enum_synth_sig(
        &mut self,
        kind: SynthKind,
        ty: TypeId,
    ) -> (&'static str, Vec<(&'static str, TypeId)>, TypeId) {
        match kind {
            SynthKind::EnumName => ("enum_name", vec![("self", ty)], TypeId::STR),
            SynthKind::EnumValue => (
                "enum_value",
                vec![("self", ty)],
                self.pure_enum_backing_ty(ty),
            ),
            SynthKind::EnumValues => ("enum_values", Vec::new(), self.types.list_of(ty)),
            SynthKind::EnumFromName => (
                "enum_from_name",
                vec![("name", TypeId::STR)],
                self.types.optional_of(ty),
            ),
            SynthKind::EnumFromValue => (
                "enum_from_value",
                vec![("value", self.pure_enum_backing_ty(ty))],
                self.types.optional_of(ty),
            ),
            _ => unreachable!("only pure enum built-in kinds use `pure_enum_synth_sig`"),
        }
    }

    /// The backing type (`int` or `str`) of a backed pure `enum`.
    pub(super) fn pure_enum_backing_ty(&self, ty: TypeId) -> TypeId {
        let id = self.pure_enum_id(ty);
        self.types
            .enum_info(id)
            .backing_type()
            .unwrap_or(TypeId::ERROR)
    }

    /// `(self: E) -> str`: `Stmt::Switch` on `EnumTag(self)` with cases `0..N-2`
    /// and `default` returning the last member's name (RFC-0018 §4.6 #2).
    pub(super) fn pure_enum_name_body(&self, ty: TypeId, span: Span) -> Vec<hir::Stmt> {
        let id = self.pure_enum_id(ty);
        let values = self
            .types
            .enum_info(id)
            .variants
            .iter()
            .map(|v| expr(hir::ExprKind::Str(v.name.clone()), TypeId::STR, span))
            .collect();
        let fallback = expr(hir::ExprKind::Str(String::new()), TypeId::STR, span);
        pure_enum_tag_switch_body(Subject { id, ty, span }, values, fallback)
    }

    /// `(self: E) -> B`: `Stmt::Switch` on `EnumTag(self)` with cases `0..N-2`
    /// and `default` returning the last member's backing value (RFC-0018 §4.6 #2).
    pub(super) fn pure_enum_value_body(&self, ty: TypeId, span: Span) -> Vec<hir::Stmt> {
        let id = self.pure_enum_id(ty);
        let subject = Subject { id, ty, span };
        match &self.types.enum_info(id).backing {
            Some(EnumBacking::Int(vals)) => {
                let values = vals
                    .iter()
                    .map(|&v| expr(hir::ExprKind::Int(v), TypeId::INT, span))
                    .collect();
                pure_enum_tag_switch_body(subject, values, int(0, span))
            }
            Some(EnumBacking::Str(vals)) => {
                let values = vals
                    .iter()
                    .map(|s| expr(hir::ExprKind::Str(s.clone()), TypeId::STR, span))
                    .collect();
                let fallback = expr(hir::ExprKind::Str(String::new()), TypeId::STR, span);
                pure_enum_tag_switch_body(subject, values, fallback)
            }
            None => Vec::new(),
        }
    }

    /// `() -> list<E>`: fresh `ListNew` of all members in declaration order
    /// (RFC-0018 §4.6 #2).
    pub(super) fn pure_enum_values_body(&mut self, ty: TypeId, span: Span) -> Vec<hir::Stmt> {
        let id = self.pure_enum_id(ty);
        let count = self.types.enum_info(id).variants.len();
        let list_ty = self.types.list_of(ty);
        let items = (0..count as u32)
            .map(|variant_idx| {
                expr(
                    hir::ExprKind::EnumCtor {
                        enum_id: id,
                        variant_idx,
                        args: Vec::new(),
                        eval_order: Vec::new(),
                    },
                    ty,
                    span,
                )
            })
            .collect();
        vec![ret(expr(
            hir::ExprKind::ListNew { elem: ty, items },
            list_ty,
            span,
        ))]
    }

    /// `(name: str) -> E | None`: flat sequential `N` `Stmt::If` statements
    /// (constant block nesting depth 1), ending with `return None`
    /// (RFC-0018 §4.6 #2).
    pub(super) fn pure_enum_from_name_body(&mut self, ty: TypeId, span: Span) -> Vec<hir::Stmt> {
        let id = self.pure_enum_id(ty);
        let names: Vec<String> = self
            .types
            .enum_info(id)
            .variants
            .iter()
            .map(|v| v.name.clone())
            .collect();
        self.pure_enum_str_lookup_body(id, ty, names, span)
    }

    /// `(value: B) -> E | None`: `Stmt::Switch` on `Local(0)` for `: int`,
    /// flat sequential `N` `Stmt::If` statements (depth 1) for `: str`
    /// (RFC-0018 §4.6 #2).
    pub(super) fn pure_enum_from_value_body(&mut self, ty: TypeId, span: Span) -> Vec<hir::Stmt> {
        let id = self.pure_enum_id(ty);
        match self.types.enum_info(id).backing.clone() {
            Some(EnumBacking::Int(vals)) => {
                let opt_ty = self.types.optional_of(ty);
                let cases = vals
                    .into_iter()
                    .enumerate()
                    .map(|(idx, val)| {
                        let ctor = expr(
                            hir::ExprKind::EnumCtor {
                                enum_id: id,
                                variant_idx: idx as u32,
                                args: Vec::new(),
                                eval_order: Vec::new(),
                            },
                            ty,
                            span,
                        );
                        let some = expr(hir::ExprKind::OptionalSome(Box::new(ctor)), opt_ty, span);
                        (val, vec![ret(some)])
                    })
                    .collect();
                let default = vec![ret(expr(hir::ExprKind::NoneRef, opt_ty, span))];
                vec![switch(local(THIS, TypeId::INT, span), cases, default)]
            }
            Some(EnumBacking::Str(vals)) => self.pure_enum_str_lookup_body(id, ty, vals, span),
            None => Vec::new(),
        }
    }

    /// Flat sequential `N` `Stmt::If` string equality checks (Wasm block depth
    /// 1), shared by `from_name` and `: str` `from_value` (RFC-0018 §4.6 #2).
    fn pure_enum_str_lookup_body(
        &mut self,
        id: EnumId,
        ty: TypeId,
        keys: Vec<String>,
        span: Span,
    ) -> Vec<hir::Stmt> {
        let opt_ty = self.types.optional_of(ty);
        let mut stmts = Vec::with_capacity(keys.len() + 1);
        for (idx, key) in keys.into_iter().enumerate() {
            let cond = expr(
                hir::ExprKind::StrCmp {
                    op: hir::CmpOp::Eq,
                    lhs: Box::new(local(THIS, TypeId::STR, span)),
                    rhs: Box::new(expr(hir::ExprKind::Str(key), TypeId::STR, span)),
                },
                TypeId::BOOL,
                span,
            );
            let ctor = expr(
                hir::ExprKind::EnumCtor {
                    enum_id: id,
                    variant_idx: idx as u32,
                    args: Vec::new(),
                    eval_order: Vec::new(),
                },
                ty,
                span,
            );
            let some = expr(hir::ExprKind::OptionalSome(Box::new(ctor)), opt_ty, span);
            stmts.push(when(cond, vec![ret(some)]));
        }
        stmts.push(ret(expr(hir::ExprKind::NoneRef, opt_ty, span)));
        stmts
    }
}

/// `Stmt::Switch` on `EnumTag(self)` returning `values[0..N-1]` in cases and
/// `values[N-1]` (or `fallback` if empty) in `default`.
fn pure_enum_tag_switch_body(
    subject: Subject,
    mut values: Vec<hir::Expr>,
    fallback: hir::Expr,
) -> Vec<hir::Stmt> {
    let Some(last) = values.pop() else {
        return vec![ret(fallback)];
    };
    let cases = values
        .into_iter()
        .enumerate()
        .map(|(i, val)| (i as i64, vec![ret(val)]))
        .collect();
    vec![switch(subject.tag(THIS), cases, vec![ret(last)])]
}

/// `switch scrutinee { cases } default`.
fn switch(
    scrutinee: hir::Expr,
    cases: Vec<(i64, Vec<hir::Stmt>)>,
    default: Vec<hir::Stmt>,
) -> hir::Stmt {
    hir::Stmt::Switch {
        scrutinee,
        cases: cases
            .into_iter()
            .map(|(value, stmts)| (value, hir::Block { stmts }))
            .collect(),
        default: hir::Block { stmts: default },
    }
}
