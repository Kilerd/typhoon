//! Type-pattern resolution, validation, subsumption, and matching for
//! `const match T` (RFC-0016 §4.4, §4.14 #8–#11).

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use crate::check::Checker;
use crate::types::{EnumKind, StructId, StructPath, Type, TypeId};

/// A validated type pattern for one arm of `const match T`.
pub(super) enum ResolvedTypePat {
    Wildcard,
    Struct,
    Union,
    Enum,
    Tuple,
    List(ResolvedPatArg),
    Set(ResolvedPatArg),
    Dict(ResolvedPatArg, ResolvedPatArg),
    Result(ResolvedPatArg, ResolvedPatArg),
    Optional(ResolvedPatArg),
    /// A concrete type that does not depend on any type parameter or
    /// descriptor projection.
    Concrete(TypeId),
    /// A concrete type whose AST mentions a type parameter or descriptor
    /// projection; matched by `ty` at instantiation time, but compared by
    /// source key `key` for instance-independent subsumption.
    Dependent {
        ty: TypeId,
        key: String,
    },
    Error,
}

/// One pattern argument inside a constructor pattern (`list<P>`, `P | None`,
/// `dict<P1, P2>`, `Result<P1, P2>`).
pub(super) enum ResolvedPatArg {
    Wildcard,
    Binder(String),
    Concrete(TypeId),
    Dependent { ty: TypeId, key: String },
    Error,
}

/// The opaque type parameters that a pattern has so far, each with the types
/// that an instance may have for all its places in the pattern.
#[derive(Default)]
struct ParamTypes(Vec<(StructId, Vec<TypeId>)>);

impl ParamTypes {
    /// Leaves only `types` to `param`, and returns whether there is one.
    fn narrow(&mut self, param: StructId, types: &[TypeId]) -> bool {
        match self.0.iter_mut().find(|(known, _)| *known == param) {
            Some((_, left)) => {
                left.retain(|ty| types.contains(ty));
                !left.is_empty()
            }
            None => {
                self.0.push((param, types.to_vec()));
                true
            }
        }
    }
}

impl Checker<'_> {
    /// Resolves and validates every arm pattern of `const match T`, checking
    /// impossible optionals, binder shadowing, duplicate binders, and cached
    /// instance-independent pairwise subsumption (RFC-0016 §4.4 #2–#3,
    /// §4.14 #9–#11).
    pub(super) fn resolve_type_patterns(
        &mut self,
        keyword: Span,
        arms: &[ast::ConstMatchArm],
    ) -> Vec<ResolvedTypePat> {
        let mut resolved = Vec::with_capacity(arms.len());
        for arm in arms {
            let mut seen_binders: Vec<(String, Span)> = Vec::new();
            let pat = self.resolve_type_pat(&arm.pattern, &mut seen_binders);
            resolved.push(pat);
        }
        if !self.generics.must_use.in_pass
            && self.generics.reflect.checked_subsumption.insert(keyword)
        {
            self.check_type_pat_subsumption(arms, &resolved);
        }
        resolved
    }

    /// Runs pairwise subsumption checks across `arms` and `resolved`.
    pub(super) fn check_type_pat_subsumption(
        &mut self,
        arms: &[ast::ConstMatchArm],
        resolved: &[ResolvedTypePat],
    ) {
        for j in 0..resolved.len() {
            for i in 0..j {
                if self.type_pat_subsumes(&resolved[i], &resolved[j]) {
                    self.error(
                        Diagnostic::error("unreachable `const match` arm")
                            .with_label(arms[j].pattern.span, "this pattern is never matched")
                            .with_secondary(
                                arms[i].pattern.span,
                                "already covered by this pattern",
                            ),
                    );
                    break;
                }
            }
        }
    }

    fn resolve_type_pat(
        &mut self,
        pat: &ast::TypePattern,
        seen: &mut Vec<(String, Span)>,
    ) -> ResolvedTypePat {
        match &pat.kind {
            ast::TypePatternKind::Wildcard => ResolvedTypePat::Wildcard,
            ast::TypePatternKind::Struct => ResolvedTypePat::Struct,
            ast::TypePatternKind::Union => ResolvedTypePat::Union,
            ast::TypePatternKind::Enum => ResolvedTypePat::Enum,
            ast::TypePatternKind::Tuple => ResolvedTypePat::Tuple,
            ast::TypePatternKind::List(inner) => {
                ResolvedTypePat::List(self.resolve_pat_arg(inner, seen))
            }
            ast::TypePatternKind::Set(inner) => {
                ResolvedTypePat::Set(self.resolve_pat_arg(inner, seen))
            }
            ast::TypePatternKind::Dict(k, v) => {
                ResolvedTypePat::Dict(self.resolve_pat_arg(k, seen), self.resolve_pat_arg(v, seen))
            }
            ast::TypePatternKind::Result(o, e) => ResolvedTypePat::Result(
                self.resolve_pat_arg(o, seen),
                self.resolve_pat_arg(e, seen),
            ),
            ast::TypePatternKind::Optional(inner) => {
                self.resolve_optional_pat(inner, pat.span, seen)
            }
            ast::TypePatternKind::Type(ty_expr) => self.resolve_concrete_pat(ty_expr, pat.span),
            ast::TypePatternKind::Binder(ident) => {
                let expr = ast::TypeExpr::new(
                    ast::TypeExprKind::Named {
                        name: ident.clone().into(),
                        args: Vec::new(),
                    },
                    ident.span,
                );
                self.resolve_concrete_pat(&expr, ident.span)
            }
            ast::TypePatternKind::Error => ResolvedTypePat::Error,
        }
    }

    fn resolve_concrete_pat(&mut self, ty_expr: &ast::TypeExpr, span: Span) -> ResolvedTypePat {
        if has_nested_optional_union(ty_expr) {
            self.report_invalid_optional_pattern(span, &brief_type_expr(ty_expr));
            return ResolvedTypePat::Error;
        }
        let dependent = self.type_expr_is_dependent(ty_expr);
        let ty = self.resolve_type(ty_expr);
        if ty == TypeId::ERROR {
            ResolvedTypePat::Error
        } else if dependent {
            ResolvedTypePat::Dependent {
                ty,
                key: brief_type_expr(ty_expr),
            }
        } else {
            ResolvedTypePat::Concrete(ty)
        }
    }

    fn resolve_optional_pat(
        &mut self,
        inner: &ast::TypePattern,
        pat_span: Span,
        seen: &mut Vec<(String, Span)>,
    ) -> ResolvedTypePat {
        if let ast::TypePatternKind::Type(ty_expr) = &inner.kind
            && is_none_or_optional_ast(ty_expr)
        {
            self.report_invalid_optional_pattern(
                pat_span,
                &format!("{} | None", brief_type_expr(ty_expr)),
            );
            return ResolvedTypePat::Error;
        }
        let arg = self.resolve_pat_arg(inner, seen);
        if let ResolvedPatArg::Concrete(ty) | ResolvedPatArg::Dependent { ty, .. } = arg
            && (ty == TypeId::UNIT || self.types.as_optional(ty).is_some())
        {
            let inner_name = self.types.name(ty);
            self.report_invalid_optional_pattern(pat_span, &format!("{inner_name} | None"));
            return ResolvedTypePat::Error;
        }
        ResolvedTypePat::Optional(arg)
    }

    /// Reports §4.14 #9 for an impossible optional type pattern (`None | None`,
    /// `(U | None) | None`, or nested optional type).
    pub(super) fn report_invalid_optional_pattern(&mut self, span: Span, text: &str) {
        self.error(
            Diagnostic::error(format!("invalid optional type pattern `{text}`")).with_label(
                span,
                "an optional type never wraps `None` or another optional",
            ),
        );
    }

    fn resolve_pat_arg(
        &mut self,
        arg: &ast::TypePattern,
        seen: &mut Vec<(String, Span)>,
    ) -> ResolvedPatArg {
        match &arg.kind {
            ast::TypePatternKind::Wildcard => ResolvedPatArg::Wildcard,
            ast::TypePatternKind::Binder(ident) => self.validate_type_binder(ident, seen),
            ast::TypePatternKind::Type(ty_expr) => {
                if has_nested_optional_union(ty_expr) {
                    self.report_invalid_optional_pattern(arg.span, &brief_type_expr(ty_expr));
                    return ResolvedPatArg::Error;
                }
                let dependent = self.type_expr_is_dependent(ty_expr);
                let ty = self.resolve_type(ty_expr);
                if ty == TypeId::ERROR {
                    ResolvedPatArg::Error
                } else if dependent {
                    ResolvedPatArg::Dependent {
                        ty,
                        key: brief_type_expr(ty_expr),
                    }
                } else {
                    ResolvedPatArg::Concrete(ty)
                }
            }
            ast::TypePatternKind::Error => ResolvedPatArg::Error,
            _ => ResolvedPatArg::Error,
        }
    }

    /// Validates a constructor-pattern type binder against duplicate bindings
    /// (§4.14 #11) and visible-type / outer-parameter shadowing (§4.14 #10).
    fn validate_type_binder(
        &mut self,
        ident: &ast::Ident,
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
        if self.names_visible_type(ident) {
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

    /// Whether `ty_expr` mentions an active type parameter or descriptor
    /// projection (`f.Type`).
    fn type_expr_is_dependent(&self, ty_expr: &ast::TypeExpr) -> bool {
        match &ty_expr.kind {
            ast::TypeExprKind::None | ast::TypeExprKind::Error => false,
            ast::TypeExprKind::Union(members) => {
                members.iter().any(|m| self.type_expr_is_dependent(m))
            }
            ast::TypeExprKind::Named { name, args } => {
                let head_dep = match name.segments.as_slice() {
                    [ident] => self.type_param(ident.as_str()).is_some(),
                    [desc, _] => self.fn_state.reflect.bindings.contains(desc.as_str()),
                    _ => false,
                };
                head_dep || args.iter().any(|a| self.type_expr_is_dependent(a))
            }
        }
    }

    /// Whether `earlier` statically subsumes `later` (RFC-0016 §4.4 #3).
    fn type_pat_subsumes(&self, earlier: &ResolvedTypePat, later: &ResolvedTypePat) -> bool {
        use ResolvedTypePat as P;
        if matches!(earlier, P::Error) || matches!(later, P::Error) {
            return false;
        }
        match (earlier, later) {
            (P::Wildcard, _) => true,
            (P::Dependent { key: a, .. }, P::Dependent { key: b, .. }) => a == b,
            (P::Dependent { .. }, _) | (_, P::Dependent { .. }) => false,
            (P::Struct, P::Struct)
            | (P::Union, P::Union)
            | (P::Enum, P::Enum)
            | (P::Tuple, P::Tuple) => true,
            (P::Struct, P::Concrete(ty)) => {
                matches!(self.types.get(*ty), Type::Struct(sid) if !self.is_opaque(sid))
            }
            (P::Union, P::Concrete(ty)) => self.is_enum_kind(*ty, EnumKind::Union),
            (P::Enum, P::Concrete(ty)) => self.is_enum_kind(*ty, EnumKind::Pure),
            (P::Tuple, P::Concrete(ty)) => matches!(self.types.get(*ty), Type::Tuple(_)),
            (P::List(a), P::List(b))
            | (P::Set(a), P::Set(b))
            | (P::Optional(a), P::Optional(b)) => arg_subsumes(a, b),
            (P::Dict(k1, v1), P::Dict(k2, v2)) | (P::Result(k1, v1), P::Result(k2, v2)) => {
                arg_subsumes(k1, k2) && arg_subsumes(v1, v2)
            }
            (P::List(a), P::Concrete(ty)) => self
                .types
                .as_list(*ty)
                .is_some_and(|e| arg_subsumes_ty(a, e)),
            (P::Set(a), P::Concrete(ty)) => self
                .types
                .as_set(*ty)
                .is_some_and(|e| arg_subsumes_ty(a, e)),
            (P::Optional(a), P::Concrete(ty)) => self
                .types
                .as_optional(*ty)
                .is_some_and(|inner| arg_subsumes_ty(a, inner)),
            (P::Dict(k, v), P::Concrete(ty)) => self
                .types
                .as_dict(*ty)
                .is_some_and(|(kt, vt)| arg_subsumes_ty(k, kt) && arg_subsumes_ty(v, vt)),
            (P::Result(o, e), P::Concrete(ty)) => self
                .types
                .as_result(*ty)
                .is_some_and(|(ot, et)| arg_subsumes_ty(o, ot) && arg_subsumes_ty(e, et)),
            (P::Concrete(a), P::Concrete(b)) => a == b && *a != TypeId::ERROR,
            (P::Concrete(t), P::List(ResolvedPatArg::Concrete(e))) => {
                self.types.as_list(*t) == Some(*e)
            }
            (P::Concrete(t), P::Set(ResolvedPatArg::Concrete(e))) => {
                self.types.as_set(*t) == Some(*e)
            }
            (P::Concrete(t), P::Optional(ResolvedPatArg::Concrete(inner))) => {
                self.types.as_optional(*t) == Some(*inner)
            }
            (P::Concrete(t), P::Dict(ResolvedPatArg::Concrete(k), ResolvedPatArg::Concrete(v))) => {
                self.types.as_dict(*t) == Some((*k, *v))
            }
            (
                P::Concrete(t),
                P::Result(ResolvedPatArg::Concrete(o), ResolvedPatArg::Concrete(e)),
            ) => self.types.as_result(*t) == Some((*o, *e)),
            _ => false,
        }
    }

    /// Whether, in the definition-time check of a template, which of the arms
    /// `resolved` is taken for `subject` depends on its type parameters: they
    /// are in `subject`, or in the first pattern that an instance may match
    /// (RFC-0016 §4.11 #2).
    pub(super) fn arm_depends_on_param(
        &mut self,
        resolved: &[ResolvedTypePat],
        subject: TypeId,
    ) -> bool {
        if !self.generics.validating {
            return false;
        }
        let depends = self.depends_on_param(subject);
        if depends || subject == TypeId::ERROR {
            return depends;
        }
        for pat in resolved {
            if self.match_type_pat(pat, subject).is_some() {
                return false;
            }
            if self.may_match(pat, subject) {
                return true;
            }
        }
        false
    }

    /// Whether `pat` may match the type `subject` in some instance.
    fn may_match(&mut self, pat: &ResolvedTypePat, subject: TypeId) -> bool {
        let mut args = ParamTypes::default();
        let mut same = |pattern, ty| self.may_become(pattern, ty, &mut args);
        self.match_type_pat_by(pat, subject, &mut same).is_some()
            && args
                .0
                .iter()
                .all(|(param, types)| types.iter().any(|&ty| self.may_be_arg(*param, ty)))
    }

    /// Whether an instance may have the type `ty` for the opaque type
    /// parameter `param`. One that breaks a bound, or `None`, is refused.
    fn may_be_arg(&mut self, param: StructId, ty: TypeId) -> bool {
        let bounds = self.traits.opaque.get(&param).cloned().unwrap_or_default();
        ty != TypeId::UNIT && bounds.into_iter().all(|id| self.satisfies(ty, id))
    }

    /// Whether the type `pattern` may be the type `subject` in some instance:
    /// an opaque type parameter in `pattern` may stand for any type that it
    /// may still have in `args`, and `subject` has none in it.
    fn may_become(&self, pattern: TypeId, subject: TypeId, args: &mut ParamTypes) -> bool {
        if same_type(pattern, subject) {
            return true;
        }
        let mut all = |patterns: &[TypeId], subjects: &[TypeId]| {
            patterns.len() == subjects.len()
                && patterns
                    .iter()
                    .zip(subjects)
                    .all(|(&p, &s)| self.may_become(p, s, args))
        };
        let mut of_path = |p: &StructPath, s: &StructPath| {
            p.module == s.module && p.base == s.base && all(&p.args, &s.args)
        };
        match (self.types.get(pattern), self.types.get(subject)) {
            (Type::Error, _) => self.depends_on_param(pattern),
            (Type::Struct(p), _) if self.is_opaque(p) => args.narrow(p, &[subject]),
            (Type::Struct(p), Type::Struct(s)) => {
                of_path(&self.types.class(p).path, &self.types.class(s).path)
            }
            (Type::Enum(p), Type::Enum(s)) => {
                of_path(&self.types.enum_info(p).path, &self.types.enum_info(s).path)
            }
            (Type::Tuple(p), Type::Tuple(s)) => {
                all(self.types.tuple_members(p), self.types.tuple_members(s))
            }
            (Type::Optional(p), Type::Optional(s)) => match self.types.get(p) {
                // `T | None` is `T` for a `T` that has a `None` already.
                Type::Struct(param) if self.is_opaque(param) => args.narrow(param, &[s, subject]),
                _ => self.may_become(p, s, args),
            },
            (Type::List(p), Type::List(s)) | (Type::Set(p), Type::Set(s)) => {
                self.may_become(p, s, args)
            }
            (Type::Dict(p1, p2), Type::Dict(s1, s2))
            | (Type::Result(p1, p2), Type::Result(s1, s2)) => all(&[p1, p2], &[s1, s2]),
            _ => false,
        }
    }

    /// Matches a concrete `subject` against `pat`, returning any introduced
    /// type-pattern bindings when it matches.
    pub(super) fn match_type_pat(
        &self,
        pat: &ResolvedTypePat,
        subject: TypeId,
    ) -> Option<Vec<(String, TypeId)>> {
        self.match_type_pat_by(pat, subject, &mut same_type)
    }

    /// [`Checker::match_type_pat`], where `same` tells whether a type written
    /// in `pat` is the one it stands for.
    fn match_type_pat_by(
        &self,
        pat: &ResolvedTypePat,
        subject: TypeId,
        same: &mut dyn FnMut(TypeId, TypeId) -> bool,
    ) -> Option<Vec<(String, TypeId)>> {
        let mut out = Vec::new();
        let matched = match pat {
            ResolvedTypePat::Wildcard => true,
            ResolvedTypePat::Struct => {
                matches!(self.types.get(subject), Type::Struct(sid) if !self.is_opaque(sid))
            }
            ResolvedTypePat::Union => self.is_enum_kind(subject, EnumKind::Union),
            ResolvedTypePat::Enum => self.is_enum_kind(subject, EnumKind::Pure),
            ResolvedTypePat::Tuple => matches!(self.types.get(subject), Type::Tuple(_)),
            ResolvedTypePat::List(arg) => self
                .types
                .as_list(subject)
                .is_some_and(|e| match_pat_arg(arg, e, same, &mut out)),
            ResolvedTypePat::Set(arg) => self
                .types
                .as_set(subject)
                .is_some_and(|e| match_pat_arg(arg, e, same, &mut out)),
            ResolvedTypePat::Optional(arg) => self
                .types
                .as_optional(subject)
                .is_some_and(|inner| match_pat_arg(arg, inner, same, &mut out)),
            ResolvedTypePat::Dict(k, v) => self.types.as_dict(subject).is_some_and(|(kt, vt)| {
                match_pat_arg(k, kt, same, &mut out) && match_pat_arg(v, vt, same, &mut out)
            }),
            ResolvedTypePat::Result(o, e) => {
                self.types.as_result(subject).is_some_and(|(ot, et)| {
                    match_pat_arg(o, ot, same, &mut out) && match_pat_arg(e, et, same, &mut out)
                })
            }
            ResolvedTypePat::Concrete(ty) | ResolvedTypePat::Dependent { ty, .. } => {
                same(*ty, subject)
            }
            ResolvedTypePat::Error => same(TypeId::ERROR, subject),
        };
        matched.then_some(out)
    }

    /// Whether `ty` is a `Type::Enum` whose declaration kind is `kind`.
    fn is_enum_kind(&self, ty: TypeId, kind: EnumKind) -> bool {
        matches!(self.types.get(ty), Type::Enum(id) if self.types.enum_info(id).kind == kind)
    }
}

/// Whether `ty_expr` is syntactically `None` or an optional-pipe type
/// containing `None` (used to reject `None | None` and `(U | None) | None`
/// before resolution).
pub(super) fn is_none_or_optional_ast(ty_expr: &ast::TypeExpr) -> bool {
    match &ty_expr.kind {
        ast::TypeExprKind::None => true,
        ast::TypeExprKind::Union(members) => members.iter().any(is_none_or_optional_ast),
        _ => false,
    }
}

/// Whether `ty_expr` is syntactically an invalid nested optional type such as
/// `None | None`, `int | None | None`, or `(int | None) | None`.
pub(super) fn has_nested_optional_union(ty_expr: &ast::TypeExpr) -> bool {
    match &ty_expr.kind {
        ast::TypeExprKind::Union(members) => {
            let mut none_parts = 0usize;
            for member in members {
                if is_none_or_optional_ast(member) {
                    none_parts += 1;
                }
                if has_nested_optional_union(member) {
                    return true;
                }
            }
            none_parts >= 2
        }
        ast::TypeExprKind::Named { args, .. } => args.iter().any(has_nested_optional_union),
        ast::TypeExprKind::None | ast::TypeExprKind::Error => false,
    }
}

/// Renders a written [`ast::TypeExpr`] concisely for diagnostics and dependent
/// subsumption keys.
pub(super) fn brief_type_expr(ty_expr: &ast::TypeExpr) -> String {
    match &ty_expr.kind {
        ast::TypeExprKind::None => "None".to_string(),
        ast::TypeExprKind::Error => "{unknown}".to_string(),
        ast::TypeExprKind::Named { name, args } => {
            let base = name.to_string();
            if args.is_empty() {
                base
            } else {
                let inner: Vec<String> = args.iter().map(brief_type_expr).collect();
                format!("{base}<{}>", inner.join(", "))
            }
        }
        ast::TypeExprKind::Union(members) => {
            let parts: Vec<String> = members
                .iter()
                .map(|m| match m.kind {
                    ast::TypeExprKind::Union(_) => format!("({})", brief_type_expr(m)),
                    _ => brief_type_expr(m),
                })
                .collect();
            parts.join(" | ")
        }
    }
}

fn arg_subsumes(earlier: &ResolvedPatArg, later: &ResolvedPatArg) -> bool {
    match (earlier, later) {
        (_, ResolvedPatArg::Error) | (ResolvedPatArg::Error, _) => false,
        (ResolvedPatArg::Wildcard | ResolvedPatArg::Binder(_), _) => true,
        (ResolvedPatArg::Concrete(a), ResolvedPatArg::Concrete(b)) => a == b && *a != TypeId::ERROR,
        (ResolvedPatArg::Dependent { key: a, .. }, ResolvedPatArg::Dependent { key: b, .. }) => {
            a == b
        }
        (ResolvedPatArg::Concrete(_) | ResolvedPatArg::Dependent { .. }, _) => false,
    }
}

fn arg_subsumes_ty(earlier: &ResolvedPatArg, ty: TypeId) -> bool {
    if ty == TypeId::ERROR {
        return false;
    }
    match earlier {
        ResolvedPatArg::Wildcard | ResolvedPatArg::Binder(_) => true,
        ResolvedPatArg::Concrete(a) => *a == ty,
        ResolvedPatArg::Dependent { .. } | ResolvedPatArg::Error => false,
    }
}

/// Whether two types are the same. One with a mistake in it is the same as
/// no other.
fn same_type(a: TypeId, b: TypeId) -> bool {
    a == b && b != TypeId::ERROR
}

fn match_pat_arg(
    arg: &ResolvedPatArg,
    ty: TypeId,
    same: &mut dyn FnMut(TypeId, TypeId) -> bool,
    out: &mut Vec<(String, TypeId)>,
) -> bool {
    match arg {
        ResolvedPatArg::Wildcard => true,
        ResolvedPatArg::Binder(name) => {
            out.push((name.clone(), ty));
            true
        }
        ResolvedPatArg::Concrete(expected) | ResolvedPatArg::Dependent { ty: expected, .. } => {
            same(*expected, ty)
        }
        ResolvedPatArg::Error => same(TypeId::ERROR, ty),
    }
}
