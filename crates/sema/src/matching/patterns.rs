//! Checking the patterns of a `match` (RFC-0008 §4.4 #2): each pattern
//! against the type at its position, into a [`Pat`] that the usefulness
//! matrix and the lowering read.
//!
//! A pattern that fails to check is reported once and becomes a wildcard;
//! its bindings are still bound, with the error type, so that the arm body
//! adds no diagnostic of its own. The arm is marked failed, and a `match`
//! with a failed arm skips the exhaustiveness and reachability checks.
//!
//! What a pattern takes beyond its own source is paid for out of the
//! budget of the `match`'s checks (RFC-0008 §4.4 #3): the wildcards of the
//! fields a named pattern leaves out, before they are made; a search of a
//! variant's fields, before it runs; and the diagnostics, after they are
//! made, by the memory they take. Those made while a pattern is checked
//! are paid for when the check of it, or of its next sub-pattern, returns,
//! so the ones held unpaid at once belong to the patterns that enclose the
//! one being checked, each at most as large as the declarations it quotes
//! and the source it names.

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use super::analysis::diagnostic_words;
use super::usefulness::{Checked, Usefulness, words_of};
use crate::check::Checker;
use crate::exprs::describe_fields;
use crate::hir;
use crate::modules::UNRESOLVED;
use crate::types::{EnumId, EnumKind, FieldInfo, Nominal, Type, TypeId, VariantShape};

/// A checked pattern.
#[derive(Debug, Clone)]
pub(crate) struct Pat {
    pub(crate) kind: PatKind,
    pub(crate) span: Span,
}

/// What a [`Pat`] matches.
#[derive(Debug, Clone)]
pub(crate) enum PatKind {
    /// `_`, or a pattern that failed to check: anything, binding nothing.
    Wild,
    /// `x` or `mut x`: anything, bound to the arm's binding of that index.
    Bind(usize),
    /// A constructor, with one sub-pattern per field.
    Ctor(Ctor, Vec<Pat>),
    /// `p1 | p2 | ...`; no alternative is itself an `Or`.
    Or(Vec<Pat>),
}

/// The constructors a pattern can test for (RFC-0008 §4.4 #3).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum Ctor {
    /// The variant of an enum with this tag; one field per payload field.
    Variant(u32),
    /// `True` or `False`.
    Bool(bool),
    /// The absent state of a `T | None`, or the unit value `None`.
    None,
    /// The present state of a `T | None`; one field, the `T`.
    Present,
    /// `Ok(p)` or `Err(p)`; one field, the payload.
    Result(hir::Variant),
    /// A tuple; one field per member.
    Tuple,
    /// An `int` literal.
    Int(i64),
    /// A `str` literal.
    Str(String),
}

impl Pat {
    /// A wildcard at `span`.
    pub(crate) fn wild(span: Span) -> Pat {
        Pat {
            kind: PatKind::Wild,
            span,
        }
    }

    /// `ctor(fields...)` at `span`.
    pub(crate) fn ctor(ctor: Ctor, fields: Vec<Pat>, span: Span) -> Pat {
        Pat {
            kind: PatKind::Ctor(ctor, fields),
            span,
        }
    }

    /// Whether the pattern matches anything: `_` or a bare binding.
    pub(crate) fn is_catch_all(&self) -> bool {
        matches!(self.kind, PatKind::Wild | PatKind::Bind(_))
    }
}

/// A name an arm's pattern binds.
#[derive(Debug, Clone)]
pub(crate) struct PatBinding {
    pub(crate) name: ast::Ident,
    pub(crate) mutable: bool,
    /// The type at its position; the error type for a rejected binding,
    /// which is bound only to keep its uses quiet.
    pub(crate) ty: TypeId,
}

/// The checked pattern of one arm and the names it binds, indexed by
/// [`PatKind::Bind`].
pub(crate) struct ArmPattern {
    pub(crate) pat: Pat,
    pub(crate) bindings: Vec<PatBinding>,
    /// Whether a mistake was reported in the pattern.
    pub(crate) failed: bool,
}

/// The state of checking one arm's pattern.
struct PatCx<'u> {
    /// The checks of the `match`, out of whose budget the pattern pays.
    usefulness: &'u mut Usefulness,
    /// Whether the budget had room for everything paid so far; once it has
    /// run out, nothing more is checked.
    status: Checked<()>,
    /// How many of the checker's diagnostics are paid for.
    paid: usize,
    bindings: Vec<PatBinding>,
    failed: bool,
    /// Inside a `|` pattern, where bindings are rejected.
    in_or: bool,
    /// Whether the binding in the current outermost `|` was reported.
    or_reported: bool,
}

impl PatCx<'_> {
    /// Counts `amount` of work; whether the budget had room for it.
    fn charge(&mut self, amount: usize) -> bool {
        if self.status.is_ok() {
            self.status = self.usefulness.charge(amount);
        }
        self.status.is_ok()
    }
}

impl Checker<'_> {
    /// Checks the pattern of one arm against the subject type `ty`, paying
    /// out of the budget of `usefulness`, the checks of its `match`.
    pub(crate) fn check_arm_pattern(
        &mut self,
        pattern: &ast::Pattern,
        ty: TypeId,
        usefulness: &mut Usefulness,
    ) -> Checked<ArmPattern> {
        let mut cx = PatCx {
            usefulness,
            status: Ok(()),
            paid: self.diags.len(),
            bindings: Vec::new(),
            failed: false,
            in_or: false,
            or_reported: false,
        };
        let pat = self.check_pattern(&mut cx, pattern, ty);
        cx.status?;
        Ok(ArmPattern {
            pat,
            bindings: cx.bindings,
            failed: cx.failed || ty == TypeId::ERROR,
        })
    }

    /// Checks `pattern` against `ty`, then pays for the diagnostics checking
    /// it made. Once the budget has run out, a pattern is a wildcard.
    fn check_pattern(&mut self, cx: &mut PatCx, pattern: &ast::Pattern, ty: TypeId) -> Pat {
        if cx.status.is_err() {
            return Pat::wild(pattern.span);
        }
        let pat = self.pattern_of(cx, pattern, ty);
        let made = self.diags.as_slice().get(cx.paid..).unwrap_or_default();
        let words = made.iter().map(diagnostic_words).sum();
        cx.paid = self.diags.len();
        cx.charge(words);
        pat
    }

    fn pattern_of(&mut self, cx: &mut PatCx, pattern: &ast::Pattern, ty: TypeId) -> Pat {
        let span = pattern.span;
        match &pattern.kind {
            ast::PatternKind::Wildcard => Pat::wild(span),
            ast::PatternKind::Binding { name, mutable } => {
                self.binding_pattern(cx, name, *mutable, ty)
            }
            ast::PatternKind::Int(value) => {
                self.literal_pattern(cx, Ctor::Int(*value), TypeId::INT, ty, span)
            }
            ast::PatternKind::Bool(value) => {
                self.literal_pattern(cx, Ctor::Bool(*value), TypeId::BOOL, ty, span)
            }
            ast::PatternKind::Str(value) => {
                self.literal_pattern(cx, Ctor::Str(value.clone()), TypeId::STR, ty, span)
            }
            ast::PatternKind::None => self.none_pattern(cx, ty, span),
            ast::PatternKind::Result { variant, inner } => {
                self.result_pattern(cx, *variant, inner, ty, span)
            }
            ast::PatternKind::Tuple(items) => self.tuple_pattern(cx, items, ty, span),
            ast::PatternKind::Variant {
                type_path,
                variant,
                args,
            } => self.variant_pattern(cx, type_path, variant, args, ty, span),
            ast::PatternKind::Or(alternatives) => self.or_pattern(cx, alternatives, ty, span),
            // The parser has reported it.
            ast::PatternKind::Error => {
                cx.failed = true;
                Pat::wild(span)
            }
        }
    }

    /// `x` / `mut x`: binds the value at its position (RFC-0008 §4.4 #2).
    fn binding_pattern(
        &mut self,
        cx: &mut PatCx,
        name: &ast::Ident,
        mutable: bool,
        ty: TypeId,
    ) -> Pat {
        let span = name.span;
        let text = name.as_str();
        let rejected = if cx.in_or {
            if !cx.or_reported {
                cx.or_reported = true;
                self.error(
                    Diagnostic::error("bindings are not supported in `|` patterns")
                        .with_label(span, "a binding inside `|`")
                        .with_help("split into separate arms, or replace the binding with `_`"),
                );
            }
            true
        } else if let Some(first) = cx.bindings.iter().find(|b| b.name.name == text) {
            let first = first.name.span;
            self.error(
                Diagnostic::error(format!(
                    "identifier `{text}` is bound more than once in the same pattern"
                ))
                .with_label(span, "bound again here")
                .with_secondary(first, "first bound here"),
            );
            cx.failed = true;
            return Pat::wild(span);
        } else if self.shadows_const(name) {
            true
        } else if ty == TypeId::UNIT {
            self.error(
                Diagnostic::error(format!("cannot declare `{text}` with type `None`"))
                    .with_label(span, "this payload is `None`")
                    .with_help("use `_` or `None` to ignore a unit payload"),
            );
            true
        } else {
            false
        };
        cx.failed |= rejected;
        cx.bindings.push(PatBinding {
            name: name.clone(),
            mutable,
            ty: if rejected { TypeId::ERROR } else { ty },
        });
        if rejected {
            return Pat::wild(span);
        }
        Pat {
            kind: PatKind::Bind(cx.bindings.len() - 1),
            span,
        }
    }

    /// Reports a binding that would shadow a visible constant: no local of
    /// that name is in scope, and the module namespace holds a `const` of it
    /// (RFC-0008 §4.4 #2).
    fn shadows_const(&mut self, name: &ast::Ident) -> bool {
        let text = name.as_str();
        if self.fn_state.scope.contains(text) || !self.consts.contains_key(&self.key_of(name)) {
            return false;
        }
        self.error(
            Diagnostic::error(format!(
                "pattern binding `{text}` shadows constant `{text}`"
            ))
            .with_label(name.span, "this binds a new variable")
            .with_help(
                "constants cannot be matched by name in patterns; match a literal, compare \
                 with `==` inside an arm, or rename the binding",
            ),
        );
        true
    }

    /// An `int`, `bool` or `str` literal, whose type is `lit_ty`.
    fn literal_pattern(
        &mut self,
        cx: &mut PatCx,
        ctor: Ctor,
        lit_ty: TypeId,
        ty: TypeId,
        span: Span,
    ) -> Pat {
        let (inner, optional) = self.present_layer(ty);
        if inner != lit_ty {
            let found = format!("`{}`", self.types.name(lit_ty));
            self.pattern_mismatch(cx, span, ty, &found);
            return Pat::wild(span);
        }
        wrap_present(Pat::ctor(ctor, Vec::new(), span), optional)
    }

    /// `None`: the absent state of a `T | None`, or the unit value.
    fn none_pattern(&mut self, cx: &mut PatCx, ty: TypeId, span: Span) -> Pat {
        if ty == TypeId::UNIT || self.types.as_optional(ty).is_some() {
            return Pat::ctor(Ctor::None, Vec::new(), span);
        }
        self.pattern_mismatch(cx, span, ty, "`None`");
        Pat::wild(span)
    }

    /// `Ok(p)` / `Err(p)`.
    fn result_pattern(
        &mut self,
        cx: &mut PatCx,
        variant: hir::Variant,
        inner: &ast::Pattern,
        ty: TypeId,
        span: Span,
    ) -> Pat {
        let (outer, optional) = self.present_layer(ty);
        let Some((ok, err)) = self.types.as_result(outer) else {
            self.pattern_mismatch(cx, span, ty, &format!("`{variant}(...)`"));
            self.check_pattern(cx, inner, TypeId::ERROR);
            return Pat::wild(span);
        };
        let payload = match variant {
            hir::Variant::Ok => ok,
            hir::Variant::Err => err,
        };
        let inner = self.check_pattern(cx, inner, payload);
        wrap_present(
            Pat::ctor(Ctor::Result(variant), vec![inner], span),
            optional,
        )
    }

    /// `(p1, ..., pn)` and the 1-tuple `(p,)`.
    fn tuple_pattern(
        &mut self,
        cx: &mut PatCx,
        items: &[ast::Pattern],
        ty: TypeId,
        span: Span,
    ) -> Pat {
        let (outer, optional) = self.present_layer(ty);
        let members = match self.types.as_tuple(outer) {
            Some(members) if members.len() == items.len() => members.to_vec(),
            _ => {
                let n = items.len();
                let found = format!("a tuple of {n} member{}", if n == 1 { "" } else { "s" });
                self.pattern_mismatch(cx, span, ty, &found);
                self.check_failed_patterns(cx, items);
                return Pat::wild(span);
            }
        };
        let fields = items
            .iter()
            .zip(members)
            .map(|(item, member)| self.check_pattern(cx, item, member))
            .collect();
        wrap_present(Pat::ctor(Ctor::Tuple, fields, span), optional)
    }

    /// `p1 | p2 | ...`, whose alternatives bind nothing.
    fn or_pattern(
        &mut self,
        cx: &mut PatCx,
        alternatives: &[ast::Pattern],
        ty: TypeId,
        span: Span,
    ) -> Pat {
        let outermost = !cx.in_or;
        if outermost {
            cx.in_or = true;
            cx.or_reported = false;
        }
        let mut alts = Vec::with_capacity(alternatives.len());
        for alternative in alternatives {
            match self.check_pattern(cx, alternative, ty) {
                // `(a | b) | c` is `a | b | c`.
                Pat {
                    kind: PatKind::Or(inner),
                    ..
                } => alts.extend(inner),
                pat => alts.push(pat),
            }
        }
        if outermost {
            cx.in_or = false;
        }
        Pat {
            kind: PatKind::Or(alts),
            span,
        }
    }

    /// `E.V`, `E.V(...)`, `Self.V(...)` or `mod.E.V(...)`.
    fn variant_pattern(
        &mut self,
        cx: &mut PatCx,
        type_path: &ast::Path,
        variant: &ast::Ident,
        args: &ast::VariantPatArgs,
        ty: TypeId,
        span: Span,
    ) -> Pat {
        let (outer, optional) = self.present_layer(ty);
        let Some(id) = self.pattern_enum(cx, type_path, outer, ty, span) else {
            cx.failed = true;
            self.check_failed_args(cx, args);
            return Pat::wild(span);
        };
        let enum_ty = self.types.enum_ty(id);
        if outer != enum_ty {
            let found = format!("`{}`", self.types.name(enum_ty));
            self.pattern_mismatch(cx, span, ty, &found);
            self.check_failed_args(cx, args);
            return Pat::wild(span);
        }
        self.complete_instance(Nominal::Enum(id));
        let Some(tag) = self.types.variant_index(id, variant.as_str()) else {
            self.no_variant(id, variant);
            cx.failed = true;
            self.check_failed_args(cx, args);
            return Pat::wild(span);
        };
        let Some(fields) = self.variant_fields(cx, id, tag, variant, args, span) else {
            cx.failed = true;
            return Pat::wild(span);
        };
        wrap_present(Pat::ctor(Ctor::Variant(tag), fields, span), optional)
    }

    /// The enum the type path of a variant pattern names: `E`, `mod.E`
    /// (which the qualify pass made a key), `Self`, or a generic enum whose
    /// type arguments come from the scrutinee `outer` (RFC-0008 §4.2 #2).
    fn pattern_enum(
        &mut self,
        cx: &mut PatCx,
        type_path: &ast::Path,
        outer: TypeId,
        ty: TypeId,
        span: Span,
    ) -> Option<EnumId> {
        let name = type_path.as_ident()?;
        let text = name.as_str();
        if text == UNRESOLVED {
            return None;
        }
        let param = self.type_param(text);
        match param.map(|t| self.types.get(t)) {
            Some(Type::Enum(id)) => return Some(id),
            Some(_) => {}
            None => {
                let key = self.key_of(name);
                if let Some(id) = self.enum_by_key(&key) {
                    return Some(id);
                }
                if let Some(template) = self.generics.enums.get(&key) {
                    if template.poisoned || outer == TypeId::ERROR {
                        return None;
                    }
                    if let Type::Enum(id) = self.types.get(outer)
                        && self
                            .generics
                            .origins
                            .get(&Nominal::Enum(id))
                            .is_some_and(|(origin, _)| origin == &key)
                    {
                        return Some(id);
                    }
                    let shown = self.display_item(&key, type_path.span());
                    self.pattern_mismatch(cx, span, ty, &format!("`{shown}`"));
                    return None;
                }
                if self.poisoned.contains(&key) {
                    return None;
                }
            }
        }
        let shown = type_path.text();
        let label = match param {
            Some(_) if text != "Self" => "a type parameter, not a union or enum",
            Some(_) | None => "not a union or enum",
        };
        self.error(
            Diagnostic::error(format!("cannot find union or enum `{shown}`"))
                .with_label(type_path.span(), label)
                .with_help(
                    "a variant or member pattern is written `Union.Variant` or `Enum.Member`",
                ),
        );
        None
    }

    /// The sub-patterns of variant `tag` of `id`, one per payload field in
    /// declaration order; `None` after reporting a mismatch with its shape.
    fn variant_fields(
        &mut self,
        cx: &mut PatCx,
        id: EnumId,
        tag: u32,
        variant: &ast::Ident,
        args: &ast::VariantPatArgs,
        span: Span,
    ) -> Option<Vec<Pat>> {
        // A name can be long, so the path is made for an error only.
        let path = || self.variant_path(id, variant);
        let diag = match (self.variant_shape(id, tag), args) {
            (VariantShape::Unit, ast::VariantPatArgs::Unit) => return Some(Vec::new()),
            (VariantShape::Tuple(types), ast::VariantPatArgs::Tuple(items)) => {
                if types.len() == items.len() {
                    let types = types.clone();
                    return Some(self.check_patterns(cx, items, &types));
                }
                wrong_count(&path(), types.len(), items.len(), span)
            }
            (
                VariantShape::Named(_),
                ast::VariantPatArgs::Named {
                    fields: written,
                    rest,
                },
            ) => {
                return self.named_fields(cx, (id, tag), variant, (written, *rest), span);
            }
            (
                VariantShape::Unit,
                ast::VariantPatArgs::Tuple(_) | ast::VariantPatArgs::Named { .. },
            ) => no_payload(&path(), self.types.enum_info(id).kind, span),
            (VariantShape::Tuple(_), ast::VariantPatArgs::Named { fields, .. }) => {
                named_for_tuple(&path(), fields.is_empty(), span)
            }
            (VariantShape::Named(_), ast::VariantPatArgs::Tuple(_)) => {
                positional_for_named(&path(), span)
            }
            (VariantShape::Tuple(types), ast::VariantPatArgs::Unit) => {
                payload_ignored(&path(), &vec!["_"; types.len()].join(", "), span)
            }
            (VariantShape::Named(_), ast::VariantPatArgs::Unit) => {
                payload_ignored(&path(), "..", span)
            }
        };
        self.error(diag);
        self.check_failed_args(cx, args);
        None
    }

    /// `V(name=p, ...)` and `V(name=p, ..)`, of the named variant `tag` of
    /// `id`, written `variant`. The fields the pattern leaves out become
    /// wildcards, paid for before they are made; the names of those it
    /// misses are listed only when that is an error, without `..`.
    fn named_fields(
        &mut self,
        cx: &mut PatCx,
        (id, tag): (EnumId, u32),
        variant: &ast::Ident,
        (written, rest): (&[(ast::Ident, ast::Pattern)], bool),
        span: Span,
    ) -> Option<Vec<Pat>> {
        let count = self.named_shape(id, tag).len();
        let slot = words_of::<Option<Pat>>() + words_of::<Pat>();
        if !cx.charge(count.saturating_mul(slot)) {
            return None;
        }
        let mut slots: Vec<Option<Pat>> = vec![None; count];
        let mut ok = true;
        let mut next = 0;
        for (name, pattern) in written {
            let diag = match self.field_index(cx, (id, tag), name.as_str(), next) {
                Some((index, ty)) if slots[index].is_none() => {
                    next = index + 1;
                    slots[index] = Some(self.check_pattern(cx, pattern, ty));
                    continue;
                }
                Some(_) => Diagnostic::error(format!("field `{}` specified twice", name.as_str()))
                    .with_label(name.span, "already matched"),
                None if cx.status.is_err() => return None,
                None => {
                    let path = self.variant_path(id, variant);
                    let fields = self.named_shape(id, tag).iter();
                    let known = describe_fields(fields.map(|f| f.name.as_str()));
                    Diagnostic::error(format!("`{path}` has no field `{}`", name.as_str()))
                        .with_label(name.span, "unknown field")
                        .with_help(format!("`{path}` has {known}"))
                }
            };
            self.error(diag);
            self.check_pattern(cx, pattern, TypeId::ERROR);
            ok = false;
        }
        if ok && !rest {
            let missing: Vec<String> = self
                .named_shape(id, tag)
                .iter()
                .zip(&slots)
                .filter(|(_, slot)| slot.is_none())
                .map(|(f, _)| format!("`{}`", f.name))
                .collect();
            if !missing.is_empty() {
                let path = self.variant_path(id, variant);
                self.error(
                    Diagnostic::error(format!(
                        "pattern for `{path}` is missing field{}: {}",
                        if missing.len() == 1 { "" } else { "s" },
                        missing.join(", ")
                    ))
                    .with_label(span, "these fields are not matched")
                    .with_help("list the remaining fields or add `, ..` to ignore them"),
                );
                ok = false;
            }
        }
        ok.then(|| {
            slots
                .into_iter()
                .map(|slot| slot.unwrap_or_else(|| Pat::wild(span)))
                .collect()
        })
    }

    /// The position and type of the field `name` of the named variant
    /// `tag` of `id`. The field at `next` is tried first, as fields are
    /// mostly written in order; a search of them all is paid for.
    fn field_index(
        &self,
        cx: &mut PatCx,
        (id, tag): (EnumId, u32),
        name: &str,
        next: usize,
    ) -> Option<(usize, TypeId)> {
        let fields = self.named_shape(id, tag);
        if let Some(field) = fields.get(next).filter(|f| f.name == name) {
            return Some((next, field.ty));
        }
        if !cx.charge(fields.len()) {
            return None;
        }
        fields
            .iter()
            .enumerate()
            .find(|(_, f)| f.name == name)
            .map(|(index, f)| (index, f.ty))
    }

    /// The payload shape of variant `tag` of `id`.
    fn variant_shape(&self, id: EnumId, tag: u32) -> &VariantShape {
        &self.types.enum_info(id).variants[tag as usize].shape
    }

    /// The fields of variant `tag` of `id`, when it is a named variant.
    fn named_shape(&self, id: EnumId, tag: u32) -> &[FieldInfo] {
        match self.variant_shape(id, tag) {
            VariantShape::Named(fields) => fields,
            VariantShape::Unit | VariantShape::Tuple(_) => &[],
        }
    }

    /// Checks `items` against the field types `types`, pairwise.
    fn check_patterns(
        &mut self,
        cx: &mut PatCx,
        items: &[ast::Pattern],
        types: &[TypeId],
    ) -> Vec<Pat> {
        items
            .iter()
            .zip(types)
            .map(|(item, &ty)| self.check_pattern(cx, item, ty))
            .collect()
    }

    /// Binds the names in the sub-patterns of a pattern that failed, with
    /// the error type.
    fn check_failed_patterns(&mut self, cx: &mut PatCx, items: &[ast::Pattern]) {
        for item in items {
            self.check_pattern(cx, item, TypeId::ERROR);
        }
    }

    /// [`Checker::check_failed_patterns`] over the arguments of a variant
    /// pattern.
    fn check_failed_args(&mut self, cx: &mut PatCx, args: &ast::VariantPatArgs) {
        match args {
            ast::VariantPatArgs::Unit => {}
            ast::VariantPatArgs::Tuple(items) => self.check_failed_patterns(cx, items),
            ast::VariantPatArgs::Named { fields, .. } => {
                for (_, pattern) in fields {
                    self.check_pattern(cx, pattern, TypeId::ERROR);
                }
            }
        }
    }

    /// The type a non-wildcard pattern at a position of type `ty` is checked
    /// against: the `T` of a `T | None`, whose present state it matches, or
    /// `ty` itself; and whether it was the former.
    fn present_layer(&self, ty: TypeId) -> (TypeId, bool) {
        match self.types.as_optional(ty) {
            Some(inner) => (inner, true),
            None => (ty, false),
        }
    }

    /// Reports a pattern that cannot match a value of type `expected`; the
    /// pattern is described by `found`. Silent on the error type.
    fn pattern_mismatch(&mut self, cx: &mut PatCx, span: Span, expected: TypeId, found: &str) {
        cx.failed = true;
        if expected == TypeId::ERROR {
            return;
        }
        let expected = self.types.name(expected);
        self.error(
            Diagnostic::error(format!(
                "mismatched types: expected `{expected}`, found {found}"
            ))
            .with_label(span, format!("expected `{expected}`, found {found}"))
            .with_note("a pattern must match the type of the value at its position"),
        );
    }

    /// The name of the enum `id` as patterns and witnesses spell it here.
    pub(crate) fn enum_display(&self, id: EnumId) -> String {
        self.types.enum_pattern_name(id)
    }
}

/// The diagnostic of `items` positional patterns for a tuple variant of
/// `count` fields.
fn wrong_count(path: &str, count: usize, items: usize, span: Span) -> Diagnostic {
    Diagnostic::error(format!(
        "`{path}` has {count} field{}, but this pattern has {items}",
        if count == 1 { "" } else { "s" },
    ))
    .with_label(span, format!("expected {count} sub-pattern(s)"))
}

/// The diagnostic of `(...)` after a variant of a `kind` that carries
/// nothing.
fn no_payload(path: &str, kind: EnumKind, span: Span) -> Diagnostic {
    let (head, label) = match kind {
        EnumKind::Union => ("unit variant", "this variant carries nothing"),
        EnumKind::Pure => ("enum member", "this member carries nothing"),
    };
    Diagnostic::error(format!("{head} `{path}` has no payload"))
        .with_label(span, label)
        .with_help(format!("write `{path}` without `(...)`"))
}

/// The diagnostic of named patterns for a tuple variant, or of `..` alone
/// when `only_rest` is set.
fn named_for_tuple(path: &str, only_rest: bool, span: Span) -> Diagnostic {
    if only_rest {
        return Diagnostic::error(format!(
            "`..` cannot be used in a pattern for tuple variant `{path}`"
        ))
        .with_label(span, "`..` only ignores the fields of a named variant")
        .with_help("write `_` for each field");
    }
    Diagnostic::error(format!(
        "tuple variant `{path}` takes positional patterns only"
    ))
    .with_label(span, "remove the field names")
}

/// The diagnostic of positional patterns for a named variant.
fn positional_for_named(path: &str, span: Span) -> Diagnostic {
    Diagnostic::error(format!(
        "named variant `{path}` requires named field patterns"
    ))
    .with_label(span, "positional sub-patterns")
    .with_help(format!(
        "write `field=pattern` for each field, or `{path}(..)` to ignore them"
    ))
}

/// The diagnostic of a variant pattern without the payload its variant
/// carries; `fill` ignores that payload.
fn payload_ignored(path: &str, fill: &str, span: Span) -> Diagnostic {
    Diagnostic::error(format!("variant `{path}` carries a payload"))
        .with_label(span, "this pattern does not match its payload")
        .with_help(format!("write `{path}({fill})` to ignore it"))
}

/// `pat`, or the present state of a `T | None` holding it.
fn wrap_present(pat: Pat, optional: bool) -> Pat {
    if !optional {
        return pat;
    }
    let span = pat.span;
    Pat::ctor(Ctor::Present, vec![pat], span)
}
