//! Generic `enum` templates, monomorphization, and bidirectional variant
//! construction inference (RFC-0008 §4.2 #2–#3).

use std::collections::HashMap;
use std::rc::Rc;

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use super::infer::mentions;
use super::instantiate::has_all_payloads;
use super::{CheckedArg, EnumTemplate, Frame, bind, count, unknown_env};
use crate::check::Checker;
use crate::exprs::describe_fields;
use crate::hir;
use crate::structs::Method;
use crate::types::{Nominal, Type, TypeId};

/// What a generic enum's variant inference resolved before checking concrete
/// field types.
struct VariantInference {
    bindings: Vec<TypeId>,
    checked: Vec<CheckedArg>,
}

/// Call-site metadata for inferring a generic enum variant constructor.
struct VariantCall<'a> {
    key: &'a str,
    target_span: Span,
    method_span: Span,
    span: Span,
}

/// The variant being inferred for [`Checker::solve_variant_args`].
struct VariantSite<'a> {
    display: &'a str,
    variant: &'a ast::VariantDecl,
    params: &'a [ast::GenericParam],
    field_tys: &'a [&'a ast::TypeExpr],
    callee_span: Span,
    span: Span,
}

impl Checker<'_> {
    // -- collection & validation ----------------------------------------------

    /// Registers a generic enum template before any type is resolved.
    pub(crate) fn collect_generic_enum(&mut self, decl: &Rc<ast::EnumDecl>, methods: &[Method]) {
        let name = self.decl_key(&decl.name);
        if self.duplicate_name(&name, decl.name.span) {
            self.poisoned.insert(name);
            return;
        }
        let ok = self.check_generic_params(&decl.generics);
        self.generics.enum_order.push(name.clone());
        self.generics.enums.insert(
            name,
            EnumTemplate {
                decl: Rc::clone(decl),
                methods: methods.to_vec(),
                poisoned: !ok,
                instances: HashMap::new(),
            },
        );
    }

    /// Validates the variants and method signatures of every generic enum with
    /// its type parameters bound to "unknown", so mistakes independent of type
    /// arguments are reported once.
    pub(crate) fn validate_generic_enums(&mut self) {
        for name in self.generics.enum_order.clone() {
            let template = &self.generics.enums[&name];
            if template.poisoned {
                continue;
            }
            let decl = Rc::clone(&template.decl);
            let methods = template.methods.clone();
            let before = self.generics.errors;
            self.display_from(decl.name.span);
            let env = unknown_env(&decl.generics);
            self.with_validation(env, |checker| {
                let _ = checker.resolve_enum_variants(&decl);
            });
            for method in &methods {
                if !method.decl.generics.is_empty() {
                    self.reject_generic_method(&method.decl);
                    continue;
                }
                let mut env = unknown_env(&method.params);
                env.push(("Self".to_string(), TypeId::ERROR));
                self.with_validation(env, |checker| checker.validate_signature(&method.decl));
            }
            if self.generics.errors != before
                && let Some(template) = self.generics.enums.get_mut(&name)
            {
                template.poisoned = true;
            }
        }
    }

    // -- instantiation --------------------------------------------------------

    /// Resolves `Name<args>` for a generic enum, instantiating it.
    pub(crate) fn resolve_generic_enum(
        &mut self,
        name: &ast::Ident,
        args: &[TypeId],
        span: Span,
    ) -> TypeId {
        let key = self.key_of(name);
        let Some(template) = self.generics.enums.get(&key) else {
            return TypeId::ERROR;
        };
        if template.poisoned {
            return TypeId::ERROR;
        }
        let wanted: Vec<String> = template
            .decl
            .generics
            .iter()
            .map(|g| g.name.name.clone())
            .collect();
        if args.len() != wanted.len() {
            self.error(
                Diagnostic::error(format!(
                    "`{}` takes {} but {} {} supplied",
                    name.as_str(),
                    count(wanted.len(), "type argument"),
                    args.len(),
                    if args.len() == 1 { "was" } else { "were" }
                ))
                .with_label(span, "wrong number of type arguments")
                .with_help(format!(
                    "write `{}<{}>`",
                    name.as_str(),
                    wanted.join(", ")
                )),
            );
            return TypeId::ERROR;
        }
        self.instantiate_enum(&key, args.to_vec(), span)
    }

    /// The instance of the generic enum `template` for `args`, created on
    /// first use. During collection it stays unfrozen until `freeze_layouts`;
    /// afterwards the outermost instantiation freezes the new batch and updates
    /// any newly created structs' `has_pointers` before returning
    /// (RFC-0008 §4.2 #3).
    pub(crate) fn instantiate_enum(
        &mut self,
        template: &str,
        args: Vec<TypeId>,
        at: Span,
    ) -> TypeId {
        if args.contains(&TypeId::ERROR) {
            return TypeId::ERROR;
        }
        let Some(entry) = self.generics.enums.get(template) else {
            return TypeId::ERROR;
        };
        if entry.poisoned {
            return TypeId::ERROR;
        }
        if let Some(id) = entry.instances.get(&args).copied() {
            return self.types.enum_ty(id);
        }
        let decl = Rc::clone(&entry.decl);
        let what = self.instance_name(template, &args);
        if !self.check_type_args(&what, &args, at)
            || !self.check_type_bounds(&what, &decl.generics, &args, at)
        {
            return TypeId::ERROR;
        }
        if self.is_too_long(template, &what) || !self.within_limits(&what, at) {
            self.refuse_template(template);
            return TypeId::ERROR;
        }

        // Register the instance before resolving its variants so recursive
        // payloads (`Tree<T>`, `A -> Pair<A>`) find it.
        self.types.begin_instantiation();
        let (id, ty) = self.types.declare_enum(self.instance_path(template, &args));
        self.generics.count += 1;
        if let Some(entry) = self.generics.enums.get_mut(template) {
            entry.instances.insert(args.clone(), id);
        }
        self.generics
            .origins
            .insert(Nominal::Enum(id), (template.to_string(), args.clone()));

        let env = bind(&decl.generics, &args);
        let saved_env = std::mem::replace(&mut self.generics.env, env);
        self.generics.stack.push(Frame { what, at });
        let maker = self.enter_instance(Nominal::Enum(id));
        let variants = self.resolve_enum_variants(&decl);
        self.generics.must_use.maker = maker;
        self.queue_conformance(Nominal::Enum(id), template);
        self.generics.stack.pop();
        self.generics.env = saved_env;

        self.note_cut(Nominal::Enum(id), has_all_payloads(&variants));
        self.types.set_variants(id, variants);
        self.end_instantiation();
        ty
    }

    // -- bidirectional variant construction -----------------------------------

    /// `E.V` on a generic enum without explicit type arguments: resolves a unit
    /// variant from `expected` (RFC-0008 §4.2 #2).
    pub(crate) fn infer_enum_unit_variant(
        &mut self,
        target: &ast::Ident,
        variant: &ast::Ident,
        expected: Option<TypeId>,
        span: Span,
    ) -> hir::Expr {
        let key = self.key_of(target);
        let Some(template) = self.generics.enums.get(&key) else {
            return self.error_expr(span);
        };
        if template.poisoned {
            return self.error_expr(span);
        }
        let decl = Rc::clone(&template.decl);
        let display = self.display_item(&key, target.span);
        let Some(v_idx) = decl
            .variants
            .iter()
            .position(|v| v.name.name == variant.name)
        else {
            self.unknown_template_variant(&key, &display, &decl, variant);
            return self.error_expr(span);
        };
        if !matches!(decl.variants[v_idx].payload, ast::VariantPayload::Unit) {
            let path = format!("{display}.{}", variant.as_str());
            self.error(
                Diagnostic::error(format!("variant `{path}` requires arguments"))
                    .with_label(span, "this variant carries a payload")
                    .with_help(format!("call it as `{path}(...)`")),
            );
            return self.error_expr(span);
        }
        if expected == Some(TypeId::ERROR) {
            return self.error_expr(span);
        }
        let Some(targs) = expected.and_then(|ty| self.enum_instance_args_of(&key, ty)) else {
            let bindings = vec![None; decl.generics.len()];
            self.report_cannot_infer_variant(
                &display,
                variant.as_str(),
                &decl.generics,
                &bindings,
                false,
                span,
            );
            return self.error_expr(span);
        };
        let ty = self.instantiate_enum(&key, targs, span);
        match self.types.get(ty) {
            Type::Enum(id) => self.enum_ctor(id, v_idx as u32, Vec::new(), Vec::new(), span),
            _ => self.error_expr(span),
        }
    }

    /// `E.V(args)` or `E.f(args)` on a generic enum without explicit type
    /// arguments.
    pub(crate) fn infer_enum_assoc_call(
        &mut self,
        target: &ast::Ident,
        method: &ast::Ident,
        args: &[ast::Arg],
        expected: Option<TypeId>,
        span: Span,
    ) -> hir::Expr {
        let key = self.key_of(target);
        let Some(template) = self.generics.enums.get(&key) else {
            return self.discard_call(args, span);
        };
        if template.poisoned {
            return self.discard_call(args, span);
        }
        let decl = Rc::clone(&template.decl);
        let Some(v_idx) = decl
            .variants
            .iter()
            .position(|v| v.name.name == method.name)
        else {
            return self.infer_assoc_call(target, method, args, expected, span);
        };
        if expected == Some(TypeId::ERROR) {
            return self.discard_call(args, span);
        }
        if let Some(targs) = expected.and_then(|ty| self.enum_instance_args_of(&key, ty)) {
            let ty = self.instantiate_enum(&key, targs, span);
            return match self.types.get(ty) {
                Type::Enum(id) => self.check_enum_call(id, method, args, span),
                _ => self.discard_call(args, span),
            };
        }
        let call = VariantCall {
            key: &key,
            target_span: target.span,
            method_span: method.span,
            span,
        };
        let initial = vec![None; decl.generics.len()];
        self.infer_variant_call(&call, &decl, v_idx, args, &initial)
    }

    /// A generic enum variant constructor `E.V(args)` passed where the
    /// declared parameter or field type is `E<A, B>` (or `E<A, B> | None`)
    /// with only part of its type arguments known yet (RFC-0008 §4.2 #2):
    /// substitutes the known arguments as initial bindings for
    /// [`Checker::solve_variant_args`] and unifies the resolved instance back
    /// into the enclosing call's `bindings`.
    pub(super) fn deferred_enum_ctor(
        &mut self,
        declared: &ast::TypeExpr,
        arg: &ast::Expr,
        generics: &[&str],
        bindings: &mut [Option<TypeId>],
        origin: &mut [Option<Span>],
    ) -> Option<hir::Expr> {
        let ast::ExprKind::Call {
            callee,
            type_args: None,
            args,
        } = &arg.kind
        else {
            return None;
        };
        let ast::ExprKind::Attribute { base, attr: method } = &callee.kind else {
            return None;
        };
        let ast::ExprKind::Name(target) = &base.kind else {
            return None;
        };
        if self.fn_state.scope.contains(target.as_str()) {
            return None;
        }
        let key = self.key_of(target);
        let template = self.generics.enums.get(&key)?;
        if template.poisoned {
            return None;
        }
        let decl = Rc::clone(&template.decl);
        let v_idx = decl
            .variants
            .iter()
            .position(|v| v.name.name == method.name)?;
        let (decl_name, decl_args) = named_type_parts(declared)?;
        if self.key_of(decl_name.last()) != key || decl_args.len() != decl.generics.len() {
            return None;
        }
        let initial: Vec<Option<TypeId>> = decl_args
            .iter()
            .map(|te| self.subst(te, generics, bindings))
            .collect();
        let call = VariantCall {
            key: &key,
            target_span: target.span,
            method_span: method.span,
            span: arg.span,
        };
        let value = self.infer_variant_call(&call, &decl, v_idx, args, &initial);
        self.unify_from(declared, &value, generics, bindings, origin);
        Some(value)
    }

    /// Infers the type arguments of `E.V(args)` from its payload arguments
    /// (seeded with any already-known `initial` bindings) when `expected` did
    /// not already fix a complete instance of `E`.
    fn infer_variant_call(
        &mut self,
        call: &VariantCall<'_>,
        decl: &ast::EnumDecl,
        v_idx: usize,
        args: &[ast::Arg],
        initial: &[Option<TypeId>],
    ) -> hir::Expr {
        let display = self.display_item(call.key, call.target_span);
        let variant = &decl.variants[v_idx];
        let path = format!("{display}.{}", variant.name.as_str());
        let Some(inferred) = (match &variant.payload {
            ast::VariantPayload::Unit => {
                self.error(
                    Diagnostic::error(format!("unit variant `{path}` takes no arguments"))
                        .with_label(call.span, "called with `()`")
                        .with_help(format!("write `{path}` without `()`")),
                );
                return self.discard_call(args, call.span);
            }
            ast::VariantPayload::Tuple(types) => {
                let field_tys: Vec<&ast::TypeExpr> = types.iter().collect();
                let site = VariantSite {
                    display: &display,
                    variant,
                    params: &decl.generics,
                    field_tys: &field_tys,
                    callee_span: call.method_span,
                    span: call.span,
                };
                self.infer_tuple_variant(&site, args, initial)
            }
            ast::VariantPayload::Named(fields) => {
                let field_tys: Vec<&ast::TypeExpr> = fields.iter().map(|f| &f.ty).collect();
                let site = VariantSite {
                    display: &display,
                    variant,
                    params: &decl.generics,
                    field_tys: &field_tys,
                    callee_span: call.method_span,
                    span: call.span,
                };
                self.infer_named_variant(&site, fields, args, initial)
            }
        }) else {
            return self.error_expr(call.span);
        };
        let ty = self.instantiate_enum(call.key, inferred.bindings, call.span);
        let Type::Enum(id) = self.types.get(ty) else {
            return self.error_expr(call.span);
        };
        self.complete_instance(Nominal::Enum(id));
        let field_tys = self.types.enum_info(id).variants[v_idx].shape.field_types();
        let Some((values, eval_order)) = self.finish_variant_args(&field_tys, inferred.checked)
        else {
            return self.error_expr(call.span);
        };
        self.enum_ctor(id, v_idx as u32, values, eval_order, call.span)
    }

    /// Infers type arguments for a positional tuple variant `E.V(a, b)`.
    fn infer_tuple_variant(
        &mut self,
        site: &VariantSite<'_>,
        args: &[ast::Arg],
        initial: &[Option<TypeId>],
    ) -> Option<VariantInference> {
        let path = format!("{}.{}", site.display, site.variant.name.as_str());
        if let Some(arg) = args.iter().find(|a| a.name.is_some()) {
            self.error(
                Diagnostic::error(format!(
                    "tuple variant `{path}` takes positional arguments only"
                ))
                .with_label(arg.span, "remove the field name"),
            );
            self.check_args_plain(args);
            return None;
        }
        if args.len() != site.field_tys.len() {
            let at = args
                .get(site.field_tys.len())
                .map_or(site.callee_span, |a| a.span);
            self.error(
                Diagnostic::error(format!(
                    "`{path}` takes {} argument{} but {} {} supplied",
                    site.field_tys.len(),
                    if site.field_tys.len() == 1 { "" } else { "s" },
                    args.len(),
                    if args.len() == 1 { "was" } else { "were" }
                ))
                .with_label(
                    at,
                    format!("`{path}` has {} field(s)", site.field_tys.len()),
                ),
            );
            self.check_args_plain(args);
            return None;
        }
        let assigned: Vec<Option<usize>> = (0..args.len()).map(Some).collect();
        self.solve_variant_args(site, &assigned, args, initial)
    }

    /// Infers type arguments for a named-field variant `E.V(x=1, y=2)`.
    fn infer_named_variant(
        &mut self,
        site: &VariantSite<'_>,
        fields: &[ast::VariantField],
        args: &[ast::Arg],
        initial: &[Option<TypeId>],
    ) -> Option<VariantInference> {
        let path = format!("{}.{}", site.display, site.variant.name.as_str());
        if let Some(arg) = args.iter().find(|a| a.name.is_none()) {
            self.error(
                Diagnostic::error(format!("named variant `{path}` requires keyword arguments"))
                    .with_label(arg.span, "name the field, e.g. `x=1`"),
            );
            self.check_args_plain(args);
            return None;
        }
        let mut assigned = vec![None; args.len()];
        let mut filled = vec![false; fields.len()];
        let mut ok = true;
        for (idx, arg) in args.iter().enumerate() {
            let Some(name) = &arg.name else { continue };
            match fields.iter().position(|f| f.name.name == name.name) {
                None => {
                    let known = describe_fields(fields.iter().map(|f| f.name.as_str()));
                    let mut diag =
                        Diagnostic::error(format!("`{path}` has no field `{}`", name.as_str()))
                            .with_label(name.span, "unknown field");
                    if !known.is_empty() {
                        diag = diag.with_help(format!("`{path}` has {known}"));
                    }
                    self.error(diag);
                    ok = false;
                }
                Some(slot) if filled[slot] => {
                    self.error(
                        Diagnostic::error(format!("field `{}` specified twice", name.as_str()))
                            .with_label(name.span, "already supplied"),
                    );
                    ok = false;
                }
                Some(slot) => {
                    assigned[idx] = Some(slot);
                    filled[slot] = true;
                }
            }
        }
        let missing: Vec<String> = fields
            .iter()
            .zip(&filled)
            .filter(|(_, seen)| !**seen)
            .map(|(f, _)| f.name.name.clone())
            .collect();
        if !missing.is_empty() && ok {
            self.check_args_plain(args);
            self.missing_fields(&path, &missing, site.span);
            return None;
        }
        let solved = self.solve_variant_args(site, &assigned, args, initial);
        ok.then_some(solved).flatten()
    }

    /// Runs two-pass unification over a variant's payload arguments.
    fn solve_variant_args(
        &mut self,
        site: &VariantSite<'_>,
        assigned: &[Option<usize>],
        args: &[ast::Arg],
        initial: &[Option<TypeId>],
    ) -> Option<VariantInference> {
        let generics: Vec<&str> = site.params.iter().map(|p| p.name.as_str()).collect();
        let mut bindings: Vec<Option<TypeId>> = initial.to_vec();
        let mut origin: Vec<Option<Span>> = vec![None; generics.len()];
        let mut checked: Vec<Option<hir::Expr>> = vec![None; args.len()];
        let mut deferred = Vec::new();
        for (index, arg) in args.iter().enumerate() {
            let Some(slot) = assigned[index] else {
                self.check_expr(&arg.value);
                continue;
            };
            let declared = site.field_tys[slot];
            let hint = self.subst(declared, &generics, &bindings);
            if hint.is_none() && self.needs_hint(&arg.value) {
                deferred.push(index);
                continue;
            }
            let value = self.check_expr_hint(&arg.value, hint);
            if hint.is_none() {
                self.unify_from(declared, &value, &generics, &mut bindings, &mut origin);
            }
            checked[index] = Some(value);
        }
        for index in deferred {
            let Some(slot) = assigned[index] else {
                continue;
            };
            let value = self.check_deferred_arg(
                Some(site.field_tys[slot]),
                &args[index].value,
                &generics,
                &mut bindings,
                &mut origin,
            );
            checked[index] = Some(value);
        }
        let had_error = checked.iter().flatten().any(|v| v.ty == TypeId::ERROR);
        if bindings.iter().any(Option::is_none) {
            if !had_error && assigned.iter().all(Option::is_some) {
                self.report_cannot_infer_variant(
                    site.display,
                    site.variant.name.as_str(),
                    site.params,
                    &bindings,
                    true,
                    site.span,
                );
            }
            return None;
        }
        let concrete: Vec<TypeId> = bindings.into_iter().flatten().collect();
        let checked = self.pack_checked_args(
            site.field_tys,
            assigned,
            checked,
            &generics,
            &origin,
            &concrete,
        );
        Some(VariantInference {
            bindings: concrete,
            checked,
        })
    }

    /// Pairs each checked argument with the slot it fills and the inference
    /// origin note used on type mismatches.
    fn pack_checked_args(
        &self,
        field_tys: &[&ast::TypeExpr],
        assigned: &[Option<usize>],
        checked: Vec<Option<hir::Expr>>,
        generics: &[&str],
        origin: &[Option<Span>],
        concrete: &[TypeId],
    ) -> Vec<CheckedArg> {
        assigned
            .iter()
            .copied()
            .zip(checked)
            .filter_map(|(slot, value)| {
                let (slot, value) = (slot?, value?);
                let te = field_tys[slot];
                let why = generics.iter().enumerate().find_map(|(i, g)| {
                    let at = origin[i]?;
                    (at != value.span && mentions(te, g)).then(|| {
                        let ty = self.types.name(concrete[i]);
                        (
                            at,
                            format!("`{g}` is inferred as `{ty}` from this argument"),
                        )
                    })
                });
                Some(CheckedArg { slot, value, why })
            })
            .collect()
    }

    /// Coerces already-checked variant payload arguments against the concrete
    /// instantiated field types, preserving written evaluation order.
    fn finish_variant_args(
        &mut self,
        field_tys: &[TypeId],
        checked: Vec<CheckedArg>,
    ) -> Option<(Vec<hir::Expr>, Vec<u32>)> {
        let mut slots: Vec<Option<hir::Expr>> = vec![None; field_tys.len()];
        let mut eval_order = Vec::with_capacity(checked.len());
        let mut ok = true;
        for CheckedArg { slot, value, why } in checked {
            let want = field_tys[slot];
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
        if !ok {
            return None;
        }
        let values = slots.into_iter().collect::<Option<Vec<_>>>()?;
        Some((values, eval_order))
    }

    /// Reports ``cannot infer type argument `R` for `Either.Left` ``
    /// (RFC-0008 §4.2 #2).
    fn report_cannot_infer_variant(
        &mut self,
        display: &str,
        variant: &str,
        params: &[ast::GenericParam],
        bindings: &[Option<TypeId>],
        has_payload: bool,
        span: Span,
    ) {
        let Some(missing) = bindings.iter().position(Option::is_none) else {
            return;
        };
        let param = params[missing].name.as_str();
        let hint_args: Vec<String> = params
            .iter()
            .zip(bindings)
            .map(|(g, b)| match b {
                Some(ty) => self.types.name(*ty),
                None => g.name.name.clone(),
            })
            .collect();
        let suffix = if has_payload { "(...)" } else { "" };
        self.error(
            Diagnostic::error(format!(
                "cannot infer type argument `{param}` for `{display}.{variant}`"
            ))
            .with_label(span, format!("cannot infer `{param}` for this variant"))
            .with_help(format!(
                "annotate the type or write `{display}<{}>.{variant}{suffix}`",
                hint_args.join(", ")
            )),
        );
    }

    /// Reports `E.name` where `E` is a generic enum with no variant `name`.
    fn unknown_template_variant(
        &mut self,
        key: &str,
        display: &str,
        decl: &ast::EnumDecl,
        name: &ast::Ident,
    ) {
        let text = name.as_str();
        let mut diag = Diagnostic::error(format!("`{display}` has no variant `{text}`"))
            .with_label(name.span, "unknown variant");
        let is_method = self
            .generics
            .enums
            .get(key)
            .is_some_and(|t| t.methods.iter().any(|m| m.decl.name.as_str() == text));
        if is_method {
            diag = diag.with_help(format!("`{text}` is a function; call it"));
        } else {
            let names: Vec<String> = decl
                .variants
                .iter()
                .map(|v| format!("`{}`", v.name.as_str()))
                .collect();
            diag = diag.with_help(format!("`{display}` has {}", names.join(", ")));
        }
        self.error(diag);
    }

    // -- helpers for bidirectional inference & calls --------------------------

    /// The type arguments of `ty` when it is (possibly `| None` of) an
    /// instance of the generic enum `template`.
    pub(crate) fn enum_instance_args_of(&self, template: &str, ty: TypeId) -> Option<Vec<TypeId>> {
        let id = self.types.enum_of(ty)?;
        let (origin, args) = self.generics.origins.get(&Nominal::Enum(id))?;
        (origin == template).then(|| args.clone())
    }

    /// Reports `Either(args)` or `Either<int, str>(args)` on a generic enum.
    pub(crate) fn generic_enum_called(
        &mut self,
        key: &str,
        name: &ast::Ident,
        span: Span,
    ) -> hir::Expr {
        let display = self.display_item(key, name.span);
        let first = self
            .generics
            .enums
            .get(key)
            .and_then(|t| t.decl.variants.first())
            .map_or("Name", |v| v.name.as_str());
        self.error(
            Diagnostic::error(format!("union `{display}` cannot be called"))
                .with_label(name.span, "a union is a type, not a function")
                .with_help(format!("construct a variant such as `{display}.{first}`")),
        );
        self.error_expr(span)
    }

    /// Whether `expr` is an unannotated generic enum variant construction
    /// (`Either.Left(42)`, `Opt.Empty`) that needs an expected type to infer
    /// at least one type parameter (or has an argument that needs a hint).
    pub(crate) fn enum_ctor_needs_hint(&self, expr: &ast::Expr) -> bool {
        let (target, variant_name, args): (&ast::Ident, &str, &[ast::Arg]) = match &expr.kind {
            ast::ExprKind::Attribute { base, attr } => match &base.kind {
                ast::ExprKind::Name(name) => (name, attr.as_str(), &[]),
                _ => return false,
            },
            ast::ExprKind::Call {
                callee,
                type_args: None,
                args,
            } => match &callee.kind {
                ast::ExprKind::Attribute { base, attr } => match &base.kind {
                    ast::ExprKind::Name(name) => (name, attr.as_str(), args),
                    _ => return false,
                },
                _ => return false,
            },
            _ => return false,
        };
        if self.fn_state.scope.contains(target.as_str()) {
            return false;
        }
        let key = self.key_of(target);
        let Some(template) = self.generics.enums.get(&key) else {
            return false;
        };
        let Some(variant) = template
            .decl
            .variants
            .iter()
            .find(|v| v.name.as_str() == variant_name)
        else {
            return false;
        };
        let mentioned = |param: &str| match &variant.payload {
            ast::VariantPayload::Unit => false,
            ast::VariantPayload::Tuple(tys) => tys.iter().any(|t| mentions(t, param)),
            ast::VariantPayload::Named(fs) => fs.iter().any(|f| mentions(&f.ty, param)),
        };
        let missing_param = template
            .decl
            .generics
            .iter()
            .any(|g| !mentioned(g.name.as_str()));
        missing_param || args.iter().any(|a| self.needs_hint(&a.value))
    }

    /// Builds the `Site` + `Slot`s for an associated function call on a generic
    /// struct or enum template.
    pub(crate) fn template_method(&self, key: &str, name: &str) -> Option<Method> {
        self.generics
            .classes
            .get(key)
            .filter(|t| !t.poisoned)
            .map(|t| &t.methods)
            .or_else(|| {
                self.generics
                    .enums
                    .get(key)
                    .filter(|t| !t.poisoned)
                    .map(|t| &t.methods)
            })?
            .iter()
            .find(|m| m.decl.name.name == name && m.decl.generics.is_empty())
            .cloned()
    }

    /// Whether the generic struct or enum `template` declares a method named
    /// `name`.
    pub(crate) fn template_has_method(&self, template: &str, name: &str) -> bool {
        self.generics
            .classes
            .get(template)
            .is_some_and(|t| t.methods.iter().any(|m| m.decl.name.as_str() == name))
            || self
                .generics
                .enums
                .get(template)
                .is_some_and(|t| t.methods.iter().any(|m| m.decl.name.as_str() == name))
    }

    /// Whether `expr` is `E.V` (without `()`) targeting a generic enum
    /// template (not shadowed by a local).
    pub(crate) fn generic_enum_attr<'e>(
        &self,
        expr: &'e ast::Expr,
    ) -> Option<(&'e ast::Ident, &'e ast::Ident)> {
        let ast::ExprKind::Attribute { base, attr } = &expr.kind else {
            return None;
        };
        let ast::ExprKind::Name(name) = &base.kind else {
            return None;
        };
        if self.fn_state.scope.contains(name.as_str()) || !self.has_enum_template(name) {
            return None;
        }
        Some((name, attr))
    }
}

/// The path and type arguments of `te` when it is a named type (or `T | None`
/// of one).
fn named_type_parts(te: &ast::TypeExpr) -> Option<(&ast::Path, &[ast::TypeExpr])> {
    match &te.kind {
        ast::TypeExprKind::Named { name, args } => Some((name, args)),
        ast::TypeExprKind::Union(members) => {
            let [a, b] = members.as_slice() else {
                return None;
            };
            let inner = match (&a.kind, &b.kind) {
                (ast::TypeExprKind::None, _) => b,
                (_, ast::TypeExprKind::None) => a,
                _ => return None,
            };
            match &inner.kind {
                ast::TypeExprKind::Named { name, args } => Some((name, args)),
                _ => None,
            }
        }
        _ => None,
    }
}
