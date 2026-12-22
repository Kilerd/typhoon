//! Type-argument inference, substitution, unification, and instance naming.

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use super::{CheckedArg, Inferred, Site, Slot};
use crate::check::{Checker, ConstValue};
use crate::hir;
use crate::types::{Type, TypeId};

impl Checker<'_> {
    /// Matches the arguments of a generic call to its slots and infers the
    /// type arguments (DESIGN §4.4): first from the arguments, by first-order
    /// matching of each parameter type against the argument's type, then from
    /// the expected type. Arguments that need a type from their context to
    /// check at all — `[]`, `None`, another generic call — are checked last,
    /// with whatever has been inferred by then. Every argument is checked
    /// exactly once.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn infer_call(
        &mut self,
        site: &Site<'_>,
        params: &[ast::GenericParam],
        slots: &[Slot<'_>],
        ret: Option<&ast::TypeExpr>,
        explicit: Option<Vec<TypeId>>,
        args: &[ast::Arg],
        expected: Option<TypeId>,
    ) -> Option<Inferred> {
        let generics: Vec<&str> = params.iter().map(|p| p.name.as_str()).collect();
        let assigned = self.assign_slots(site, slots, args);
        let ok = assigned.iter().all(Option::is_some);

        let mut bindings: Vec<Option<TypeId>> = match explicit {
            Some(resolved) => resolved.into_iter().map(Some).collect(),
            None => vec![None; generics.len()],
        };
        // Which argument fixed each type parameter.
        let mut origin: Vec<Option<Span>> = vec![None; generics.len()];
        let mut checked: Vec<Option<hir::Expr>> = vec![None; args.len()];
        let mut deferred = Vec::new();
        for (index, arg) in args.iter().enumerate() {
            let Some(slot) = assigned[index] else {
                self.check_expr(&arg.value);
                continue;
            };
            let declared = slots[slot].ty;
            let hint = declared.and_then(|te| self.subst(te, &generics, &bindings));
            if hint.is_none() && self.needs_hint(&arg.value) {
                deferred.push(index);
                continue;
            }
            let value = self.check_expr_hint(&arg.value, hint);
            if hint.is_none()
                && let Some(te) = declared
            {
                self.unify_from(te, &value, &generics, &mut bindings, &mut origin);
            }
            checked[index] = Some(value);
        }

        // The expected type fills in what the arguments left open.
        if let (Some(expected), Some(ret)) = (expected, ret)
            && bindings.iter().any(Option::is_none)
        {
            self.unify(ret, expected, &generics, &mut bindings);
        }

        for index in deferred {
            let Some(slot) = assigned[index] else {
                continue;
            };
            let declared = slots[slot].ty;
            let value = self.check_deferred_arg(
                declared,
                &args[index].value,
                &generics,
                &mut bindings,
                &mut origin,
            );
            checked[index] = Some(value);
        }
        let had_error = checked.iter().flatten().any(|v| v.ty == TypeId::ERROR);

        if !ok {
            return None;
        }
        if let Some(missing) = bindings.iter().position(Option::is_none) {
            if !had_error {
                let param = generics[missing];
                self.error(
                    Diagnostic::error(format!(
                        "cannot infer the type argument `{param}` of `{}`",
                        site.display
                    ))
                    .with_label(site.span, format!("cannot infer `{param}` for this call"))
                    .with_help(site.explicit_args_help(generics.len()))
                    .with_note(
                        "type arguments are inferred from the arguments and from the \
                         expected type, see DESIGN.md section 4.4",
                    ),
                );
            }
            return None;
        }
        let bindings: Vec<TypeId> = bindings
            .into_iter()
            .map(|b| b.expect("all bound"))
            .collect();
        let checked = assigned
            .into_iter()
            .zip(checked)
            .filter_map(|(slot, value)| {
                let (slot, value) = (slot?, value?);
                let why = slots[slot].ty.and_then(|te| {
                    generics.iter().enumerate().find_map(|(i, g)| {
                        let at = origin[i]?;
                        (at != value.span && mentions(te, g)).then(|| {
                            let ty = self.types.name(bindings[i]);
                            (
                                at,
                                format!("`{g}` is inferred as `{ty}` from this argument"),
                            )
                        })
                    })
                });
                Some(CheckedArg { slot, value, why })
            })
            .collect();
        Some((bindings, checked))
    }

    /// An argument that waited for the other arguments: checked against its
    /// parameter type when that is now known. Otherwise an `Ok(...)` /
    /// `Err(...)` for a parameter `Result<T, E>` infers its own side from
    /// its payload (RFC-0004 §4.2 #2), and anything else infers what it can.
    pub(super) fn check_deferred_arg(
        &mut self,
        declared: Option<&ast::TypeExpr>,
        arg: &ast::Expr,
        generics: &[&str],
        bindings: &mut [Option<TypeId>],
        origin: &mut [Option<Span>],
    ) -> hir::Expr {
        let hint = declared.and_then(|te| self.subst(te, generics, bindings));
        if hint.is_none()
            && let Some(te) = declared
            && let Some(value) = self
                .deferred_result_ctor(te, arg, generics, bindings, origin)
                .or_else(|| self.deferred_enum_ctor(te, arg, generics, bindings, origin))
        {
            return value;
        }
        let value = self.check_expr_hint(arg, hint);
        if hint.is_none()
            && let Some(te) = declared
        {
            self.unify_from(te, &value, generics, bindings, origin);
        }
        value
    }

    /// [`Checker::unify`] for one argument, recording it as the origin of
    /// every type parameter it binds.
    pub(crate) fn unify_from(
        &mut self,
        te: &ast::TypeExpr,
        value: &hir::Expr,
        generics: &[&str],
        bindings: &mut [Option<TypeId>],
        origin: &mut [Option<Span>],
    ) {
        let before: Vec<bool> = bindings.iter().map(Option::is_some).collect();
        self.unify(te, value.ty, generics, bindings);
        for (index, was_bound) in before.into_iter().enumerate() {
            if !was_bound && bindings[index].is_some() {
                origin[index] = Some(value.span);
            }
        }
    }

    /// Matches each argument to the slot it fills, reporting surplus, unknown
    /// and repeated arguments. Unmatched arguments are `None`.
    fn assign_slots(
        &mut self,
        site: &Site<'_>,
        slots: &[Slot<'_>],
        args: &[ast::Arg],
    ) -> Vec<Option<usize>> {
        let display = site.display;
        let mut assigned = vec![None; args.len()];
        let mut filled = vec![false; slots.len()];
        let mut next = 0usize;
        for (index, arg) in args.iter().enumerate() {
            match &arg.name {
                None if site.ctor => {
                    self.error(
                        Diagnostic::error(format!(
                            "the constructor of `{display}` only takes keyword arguments"
                        ))
                        .with_label(arg.span, "name the field, e.g. `x=1`")
                        .with_note("the generated constructor is keyword-only, see DESIGN.md 3.8"),
                    );
                }
                None => {
                    if next >= slots.len() {
                        self.error(
                            Diagnostic::error(format!(
                                "`{display}` takes {} but {} {} supplied",
                                count(slots.len(), "argument"),
                                args.len(),
                                if args.len() == 1 { "was" } else { "were" }
                            ))
                            .with_label(arg.span, "unexpected argument")
                            .with_secondary(site.callee_span, format!("`{display}` declared here")),
                        );
                        continue;
                    }
                    assigned[index] = Some(next);
                    filled[next] = true;
                    next += 1;
                }
                Some(name) => match slots.iter().position(|s| s.name == name.as_str()) {
                    None => {
                        let diag = if site.ctor {
                            Diagnostic::error(format!(
                                "`{display}` has no field `{}`",
                                name.as_str()
                            ))
                            .with_label(name.span, "unknown field")
                            .with_secondary(
                                site.callee_span,
                                format!("`{display}` constructed here"),
                            )
                        } else {
                            Diagnostic::error(format!(
                                "`{display}` has no parameter named `{}`",
                                name.as_str()
                            ))
                            .with_label(name.span, "unknown keyword argument")
                            .with_secondary(site.callee_span, format!("`{display}` declared here"))
                        };
                        self.error(diag);
                    }
                    Some(slot) if filled[slot] => {
                        let what = if site.ctor { "field" } else { "argument" };
                        self.error(
                            Diagnostic::error(format!(
                                "{what} `{}` specified twice",
                                name.as_str()
                            ))
                            .with_label(name.span, "already supplied"),
                        );
                    }
                    Some(slot) => {
                        assigned[index] = Some(slot);
                        filled[slot] = true;
                    }
                },
            }
        }
        assigned
    }

    /// Checks already-checked arguments against the parameter types of the
    /// chosen instance, fills in defaults and reports missing arguments.
    /// Returns the arguments in parameter order and their evaluation order.
    pub(crate) fn finish_args(
        &mut self,
        site: &Site<'_>,
        params: &[(String, TypeId, Span, Option<ConstValue>)],
        checked: Vec<CheckedArg>,
    ) -> Option<(Vec<hir::Expr>, Vec<u32>)> {
        let mut slots: Vec<Option<hir::Expr>> = vec![None; params.len()];
        let mut eval_order = Vec::with_capacity(checked.len());
        let mut ok = true;
        for CheckedArg { slot, value, why } in checked {
            let want = params[slot].1;
            if !self.assignable(want, value.ty) {
                match why {
                    Some((at, note)) if want != TypeId::ERROR && value.ty != TypeId::ERROR => {
                        let (e, f) = (self.types.name(want), self.types.name(value.ty));
                        self.error(
                            Diagnostic::error(format!(
                                "mismatched types: expected `{e}`, found `{f}`"
                            ))
                            .with_label(value.span, format!("expected `{e}`, found `{f}`"))
                            .with_secondary(at, note),
                        );
                    }
                    _ => self.mismatch(value.span, want, value.ty),
                }
                ok = false;
                continue;
            }
            slots[slot] = Some(self.coerce(value, want));
            eval_order.push(slot as u32);
        }
        let mut missing = Vec::new();
        for (index, slot) in slots.iter_mut().enumerate() {
            if slot.is_some() {
                continue;
            }
            match params[index].3.clone() {
                Some(default) => {
                    let span = if site.ctor {
                        site.callee_span
                    } else {
                        params[index].2
                    };
                    let expr = default.to_expr(span);
                    *slot = Some(self.coerce(expr, params[index].1));
                }
                None => missing.push(format!("`{}`", params[index].0)),
            }
        }
        if !missing.is_empty() && ok {
            let display = site.display;
            let plural = if missing.len() == 1 { "" } else { "s" };
            let list = missing.join(", ");
            let diag = if site.ctor {
                Diagnostic::error(format!(
                    "missing field{plural} {list} in the constructor of `{display}`"
                ))
                .with_label(site.span, "every field without a default must be supplied")
                .with_help(format!("write `{display}(field=value, …)`"))
            } else {
                Diagnostic::error(format!(
                    "missing argument{plural} {list} in the call to `{display}`"
                ))
                .with_label(site.span, "call is missing arguments")
                .with_secondary(site.callee_span, format!("`{display}` declared here"))
            };
            self.error(diag);
            ok = false;
        }
        if !ok {
            return None;
        }
        Some((
            slots
                .into_iter()
                .map(|s| s.expect("filled above"))
                .collect(),
            eval_order,
        ))
    }

    /// Checks call arguments only for their own diagnostics, when the call
    /// itself has already been rejected.
    pub(super) fn check_args_plain(&mut self, args: &[ast::Arg]) {
        for arg in args {
            self.check_expr(&arg.value);
        }
    }

    /// Whether an argument can only be checked once its expected type is
    /// known, so inference should look at the other arguments first.
    pub(super) fn needs_hint(&self, expr: &ast::Expr) -> bool {
        if self.enum_ctor_needs_hint(expr) {
            return true;
        }
        match &expr.kind {
            ast::ExprKind::List(items) => {
                items.is_empty() || items.iter().all(|item| self.needs_hint(item))
            }
            ast::ExprKind::Tuple(items) => items.iter().any(|item| self.needs_hint(item)),
            ast::ExprKind::None | ast::ExprKind::ResultCtor { .. } => true,
            ast::ExprKind::Call {
                callee,
                type_args: None,
                ..
            } => self.is_generic_call(callee, false),
            _ => false,
        }
    }

    /// Instantiates a generic struct or enum template as a best-effort hint
    /// during [`Checker::subst`].
    fn subst_template(
        &mut self,
        key: &str,
        args: &[ast::TypeExpr],
        generics: &[&str],
        bindings: &[Option<TypeId>],
        span: Span,
    ) -> Option<TypeId> {
        let (params, is_enum) = if let Some(t) = self.generics.classes.get(key) {
            (t.decl.generics.clone(), false)
        } else {
            let t = self.generics.enums.get(key)?;
            (t.decl.generics.clone(), true)
        };
        if args.len() != params.len() {
            return None;
        }
        let mut targs = Vec::with_capacity(args.len());
        for arg in args {
            targs.push(self.subst(arg, generics, bindings)?);
        }
        if !self.bounds_hold(&params, &targs) {
            return None;
        }
        let ty = if is_enum {
            self.instantiate_enum(key, targs, span)
        } else {
            self.instantiate_class(key, targs, span)
        };
        (ty != TypeId::ERROR).then_some(ty)
    }

    /// The type a parameter type of a template denotes once the type
    /// parameters in `generics` are bound, or `None` when one of them is still
    /// unknown (or the type is one this best-effort hint does not cover). It
    /// reports nothing: it only provides expected types for arguments, and the
    /// instance's real signature is resolved later.
    pub(crate) fn subst(
        &mut self,
        te: &ast::TypeExpr,
        generics: &[&str],
        bindings: &[Option<TypeId>],
    ) -> Option<TypeId> {
        match &te.kind {
            ast::TypeExprKind::None => Some(TypeId::UNIT),
            ast::TypeExprKind::Error => None,
            ast::TypeExprKind::Union(members) => {
                let [a, b] = members.as_slice() else {
                    return None;
                };
                let inner = match (&a.kind, &b.kind) {
                    (ast::TypeExprKind::None, _) => b,
                    (_, ast::TypeExprKind::None) => a,
                    _ => return None,
                };
                let inner = self.subst(inner, generics, bindings)?;
                // Every `T` may be optional (DESIGN §3.10).
                (inner != TypeId::UNIT).then(|| self.types.optional_of(inner))
            }
            ast::TypeExprKind::Named { name, args } => {
                let (text, key) = (name.last().as_str(), self.key_of(name.last()));
                if let Some(index) = generics.iter().position(|g| *g == text) {
                    return if args.is_empty() {
                        bindings[index]
                    } else {
                        None
                    };
                }
                if let Some(id) = TypeId::builtin_named(text) {
                    return args.is_empty().then_some(id);
                }
                match text {
                    "list" if args.len() == 1 => {
                        let elem = self.subst(&args[0], generics, bindings)?;
                        (elem != TypeId::UNIT).then(|| self.types.list_of(elem))
                    }
                    "tuple" if !args.is_empty() => {
                        let mut members = Vec::with_capacity(args.len());
                        for arg in args {
                            let member = self.subst(arg, generics, bindings)?;
                            if member == TypeId::UNIT {
                                return None;
                            }
                            members.push(member);
                        }
                        Some(self.types.tuple_of(&members))
                    }
                    "dict" if args.len() == 2 => {
                        let key = self.subst(&args[0], generics, bindings)?;
                        let value = self.subst(&args[1], generics, bindings)?;
                        (self.is_key_type(key) && value != TypeId::UNIT)
                            .then(|| self.types.dict_of(key, value))
                    }
                    "set" if args.len() == 1 => {
                        let elem = self.subst(&args[0], generics, bindings)?;
                        self.is_key_type(elem).then(|| self.types.set_of(elem))
                    }
                    "Result" if args.len() == 2 => {
                        let ok = self.subst(&args[0], generics, bindings)?;
                        let err = self.subst(&args[1], generics, bindings)?;
                        Some(self.types.result_of(ok, err))
                    }
                    _ if self.generics.has_class(&key) || self.generics.has_enum(&key) => {
                        self.subst_template(&key, args, generics, bindings, te.span)
                    }
                    _ if args.is_empty() => {
                        self.nominal_by_key(&key).map(|n| self.types.nominal_ty(n))
                    }
                    _ => None,
                }
            }
        }
    }

    /// First-order matching of a parameter type against an argument type:
    /// binds every still-unbound type parameter the structure reaches.
    /// Mismatches are not reported here; the argument is checked against the
    /// instance's parameter type afterwards, which reports them precisely.
    fn unify(
        &mut self,
        te: &ast::TypeExpr,
        ty: TypeId,
        generics: &[&str],
        bindings: &mut [Option<TypeId>],
    ) {
        if ty == TypeId::ERROR {
            return;
        }
        match &te.kind {
            ast::TypeExprKind::Named { name, args } => {
                let (text, key) = (name.last().as_str(), self.key_of(name.last()));
                if let Some(index) = generics.iter().position(|g| *g == text) {
                    if args.is_empty() && bindings[index].is_none() {
                        bindings[index] = Some(ty);
                    }
                    return;
                }
                // A `list<int> | None` (an expected type, say) still says what
                // `list<T>` binds, the way the `| None` of a class instance does.
                let shape = self.types.as_optional(ty).unwrap_or(ty);
                match (text, self.types.get(shape)) {
                    ("list", Type::List(elem)) | ("set", Type::Set(elem)) if args.len() == 1 => {
                        self.unify(&args[0], elem, generics, bindings);
                    }
                    ("dict", Type::Dict(key, value)) | ("Result", Type::Result(key, value))
                        if args.len() == 2 =>
                    {
                        self.unify(&args[0], key, generics, bindings);
                        self.unify(&args[1], value, generics, bindings);
                    }
                    ("tuple", Type::Tuple(id)) => {
                        let members = self.types.tuple_members(id).to_vec();
                        if members.len() == args.len() {
                            for (arg, member) in args.iter().zip(members) {
                                self.unify(arg, member, generics, bindings);
                            }
                        }
                    }
                    // An instance of a generic struct or enum, or `| None` of one.
                    _ => {
                        let Some(nominal) = self.types.nominal_or_optional(ty) else {
                            return;
                        };
                        let Some((origin, targs)) = self.generics.origins.get(&nominal) else {
                            return;
                        };
                        if *origin == key && targs.len() == args.len() {
                            let targs = targs.clone();
                            for (arg, targ) in args.iter().zip(targs) {
                                self.unify(arg, targ, generics, bindings);
                            }
                        }
                    }
                }
            }
            // `X | None`: both a `T` and a `T | None` bind `X` to `T`; a bare
            // `None` says nothing about `X`.
            ast::TypeExprKind::Union(members) => {
                if ty == TypeId::UNIT {
                    return;
                }
                let inner = self.types.as_optional(ty).unwrap_or(ty);
                for member in members {
                    if !matches!(member.kind, ast::TypeExprKind::None) {
                        self.unify(member, inner, generics, bindings);
                    }
                }
            }
            ast::TypeExprKind::None | ast::TypeExprKind::Error => {}
        }
    }

    // -- names ------------------------------------------------------------------

    /// `Stack<int, str>` for the template `Stack`.
    pub(super) fn instance_name(&self, template: &str, args: &[TypeId]) -> String {
        format!("{template}<{}>", self.type_list(args))
    }

    /// `int, list<str>`.
    pub(super) fn type_list(&self, args: &[TypeId]) -> String {
        args.iter()
            .map(|t| self.types.qualified_name(*t))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// Whether the type expression `te` mentions the type parameter `name`.
pub(super) fn mentions(te: &ast::TypeExpr, name: &str) -> bool {
    match &te.kind {
        ast::TypeExprKind::Named { name: n, args } => {
            n.is(name) || args.iter().any(|a| mentions(a, name))
        }
        ast::TypeExprKind::Union(members) => members.iter().any(|m| mentions(m, name)),
        ast::TypeExprKind::None | ast::TypeExprKind::Error => false,
    }
}

/// `1 type argument`, `2 arguments`.
pub(super) fn count(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

/// Shortens an instance name for a diagnostic, since the names polymorphic
/// recursion produces grow without bound: `f<list<list<…>>>`, with the
/// brackets still balanced.
pub(super) fn shorten(name: &str) -> String {
    const LIMIT: usize = 48;
    if name.len() <= LIMIT {
        return name.to_string();
    }
    let mut end = LIMIT;
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    // Cut right after a `<` when there is one, rather than inside a name.
    if let Some(open) = name[..end].rfind('<') {
        end = open + 1;
    }
    let head = &name[..end];
    let open = head
        .matches('<')
        .count()
        .saturating_sub(head.matches('>').count());
    format!("{head}…{}", ">".repeat(open))
}
