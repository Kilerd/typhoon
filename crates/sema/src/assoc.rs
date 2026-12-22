//! Types in expressions (RFC-0001 §4.5.2, §4.5.3): associated function
//! calls — `Point.origin()`, `Stack.empty()` with its type arguments
//! inferred, `Stack<int>.empty()` — and, inside an `impl` block, `Self(...)`
//! and `Self.origin()`.
//!
//! A struct name, and `Self`, name a type. A type can be called, which runs
//! its generated keyword constructor (DESIGN §3.8), and can have an
//! associated function called on it, but it is not a value: `x = Point` is
//! an error.

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use crate::check::{Checker, ConstValue};
use crate::exprs::describe_fields;
use crate::generics::{Site, Slot};
use crate::hir;
use crate::structs::Method;
use crate::types::{EnumId, Nominal, StructId, Type, TypeId};

/// What the type named in front of an associated call stands for.
enum Target {
    /// One struct: a non-generic one, an explicit instance, or `Self`.
    Struct(StructId),
    /// An enum, an explicit generic enum instance, or `Self` standing for one (RFC-0008 §4.3 #1).
    Enum(EnumId),
    /// A generic struct whose type arguments the call infers.
    Template,
    /// A generic enum whose type arguments the call infers.
    EnumTemplate,
    /// Nothing more to check: an error was reported, or `Self` is still
    /// unknown because a generic template is being validated.
    Error,
}

impl Checker<'_> {
    /// Checks `expr` when it calls a type or constructs a generic enum variant
    /// — `Self(...)`, `Point.origin()`, `Stack.empty()`, `Stack<int>.empty()`,
    /// `Opt<int>.Empty`, `Opt.Empty` — and `None` when it does not.
    pub(crate) fn check_struct_call(
        &mut self,
        expr: &ast::Expr,
        expected: Option<TypeId>,
    ) -> Option<hir::Expr> {
        match &expr.kind {
            ast::ExprKind::Call {
                callee,
                type_args: None,
                args,
            } if self.is_type_call(callee) => {
                Some(self.check_type_call(callee, args, expected, expr.span))
            }
            ast::ExprKind::AssocCall(call) => Some(self.check_assoc_call(
                call.target.last(),
                Some(&call.type_args),
                &call.method,
                &call.args,
                expected,
                expr.span,
            )),
            ast::ExprKind::AssocValue(val) => Some(self.check_assoc_value(
                val.target.last(),
                &val.type_args,
                &val.member,
                expr.span,
            )),
            _ if let Some((target, attr)) = self.generic_enum_attr(expr) => {
                Some(self.infer_enum_unit_variant(target, attr, expected, expr.span))
            }
            _ => None,
        }
    }

    /// Whether `callee` calls a type rather than a function or a method:
    /// `Self(...)`, or `Name.f(...)` where `Name` is a struct or `Self` and
    /// no local variable of that name hides it.
    fn is_type_call(&self, callee: &ast::Expr) -> bool {
        match &callee.kind {
            ast::ExprKind::Name(name) => name.as_str() == "Self" && self.names_type(name),
            ast::ExprKind::Attribute { base, .. } => match &base.kind {
                ast::ExprKind::Name(name) => self.names_type(name),
                _ => false,
            },
            _ => false,
        }
    }

    /// Whether the bare name `name` in an expression stands for a type.
    fn names_type(&self, name: &ast::Ident) -> bool {
        let key = self.key_of(name);
        !self.fn_state.scope.contains(name.as_str())
            && (name.as_str() == "Self"
                || self.classes.contains_key(&key)
                || self.enum_by_key(&key).is_some()
                || self.generics.has_class(&key)
                || self.generics.has_enum(&key))
    }

    /// `Self(...)` or `Name.f(...)`, once [`Checker::is_type_call`] said so.
    fn check_type_call(
        &mut self,
        callee: &ast::Expr,
        args: &[ast::Arg],
        expected: Option<TypeId>,
        span: Span,
    ) -> hir::Expr {
        match &callee.kind {
            ast::ExprKind::Name(name) => match self.self_target(name) {
                Target::Struct(class) => self.check_construct(class, name.span, args, span),
                Target::Enum(id) => {
                    let enum_name = self.types.nominal_name(Nominal::Enum(id));
                    let info = self.types.enum_info(id);
                    let kind = info.kind_noun();
                    let article = info.kind_article();
                    let help = match info.kind {
                        crate::types::EnumKind::Union => {
                            "construct a variant such as `Self.Name(...)`"
                        }
                        crate::types::EnumKind::Pure => "access a member such as `Self.Name`",
                    };
                    self.error(
                        Diagnostic::error(format!("{kind} `{enum_name}` cannot be called"))
                            .with_label(name.span, format!("`Self` is {article} here"))
                            .with_help(help),
                    );
                    self.discard_call(args, span)
                }
                Target::Template | Target::EnumTemplate | Target::Error => {
                    self.discard_call(args, span)
                }
            },
            ast::ExprKind::Attribute { base, attr } => match &base.kind {
                ast::ExprKind::Name(target) => {
                    self.check_assoc_call(target, None, attr, args, expected, span)
                }
                _ => self.discard_call(args, span),
            },
            _ => self.discard_call(args, span),
        }
    }

    /// `Name.f(args)`, `Name<T>.f(args)` or `Self.f(args)`: a call of the
    /// associated function `f` of a struct. `type_args` is `Some` for the
    /// explicitly instantiated form.
    fn check_assoc_call(
        &mut self,
        target: &ast::Ident,
        type_args: Option<&[ast::TypeExpr]>,
        method: &ast::Ident,
        args: &[ast::Arg],
        expected: Option<TypeId>,
        span: Span,
    ) -> hir::Expr {
        match self.assoc_target(target, type_args) {
            Target::Struct(class) => self.call_assoc(Nominal::Struct(class), method, args, span),
            Target::Enum(id) => self.check_enum_call(id, method, args, span),
            Target::Template => self.infer_assoc_call(target, method, args, expected, span),
            Target::EnumTemplate => {
                self.infer_enum_assoc_call(target, method, args, expected, span)
            }
            Target::Error => self.discard_call(args, span),
        }
    }

    /// `Name<T>.Variant` without `()`: explicit generic unit variant
    /// (RFC-0008 §4.1 #2).
    fn check_assoc_value(
        &mut self,
        target: &ast::Ident,
        type_args: &[ast::TypeExpr],
        member: &ast::Ident,
        span: Span,
    ) -> hir::Expr {
        match self.assoc_target(target, Some(type_args)) {
            Target::Enum(id) => self.check_variant_value(id, member, span),
            Target::Struct(class) => {
                let struct_name = self.types.struct_name(class);
                let name = member.as_str();
                let mut diag = Diagnostic::error(format!(
                    "`{struct_name}` is a struct, not a union or enum, and has no variant `{name}`"
                ))
                .with_label(member.span, "not a union variant");
                if self.is_generic_method(Nominal::Struct(class), name) {
                    diag = diag.with_help(format!("`{name}` is a function; call it with `()`"));
                }
                self.error(diag);
                self.error_expr(span)
            }
            Target::Template | Target::EnumTemplate | Target::Error => self.error_expr(span),
        }
    }

    /// The error value of a call that cannot be checked, after checking its
    /// arguments for their own mistakes.
    pub(crate) fn discard_call(&mut self, args: &[ast::Arg], span: Span) -> hir::Expr {
        for arg in args {
            self.check_expr(&arg.value);
        }
        self.error_expr(span)
    }

    /// The `error_expr` for a struct or `Self` used as a value, after
    /// reporting it; `None` when `name` does not name a type.
    pub(crate) fn type_as_value(&mut self, name: &ast::Ident) -> Option<hir::Expr> {
        let text = name.as_str();
        let key = self.key_of(name);
        if let Some(kind) = crate::stdlib::lookup_type(&key) {
            self.error(
                Diagnostic::error(format!(
                    "`{}` is a type, not a value",
                    kind.qualified_name()
                ))
                .with_label(name.span, "a type cannot be used as a value"),
            );
            return Some(self.error_expr(name.span));
        }
        let what = if text == "Self" && self.type_param("Self").is_some() {
            "`Self`".to_string()
        } else if self.classes.contains_key(&key) || self.has_template(name) {
            format!("struct `{text}`")
        } else if self.enum_by_key(&key).is_some() || self.generics.has_enum(&key) {
            // RFC-0008 §4.3 #1, RFC-0018 §4.3 #2.
            let enum_id = self.enum_by_key(&key);
            let kind = enum_id
                .map(|id| self.types.enum_info(id).kind)
                .unwrap_or(crate::types::EnumKind::Union);
            let kind_noun = crate::types::enum_kind_noun(kind);
            let first = enum_id
                .and_then(|id| self.types.enum_info(id).variants.first())
                .map(|v| v.name.as_str())
                .or_else(|| {
                    self.generics
                        .enums
                        .get(&key)
                        .and_then(|t| t.decl.variants.first())
                        .map(|v| v.name.as_str())
                })
                .unwrap_or("Name");
            let help = match kind {
                crate::types::EnumKind::Union => {
                    format!("construct a variant such as `{text}.{first}`")
                }
                crate::types::EnumKind::Pure => {
                    format!("access a member such as `{text}.{first}`")
                }
            };
            self.error(
                Diagnostic::error(format!("{kind_noun} `{text}` is a type, not a value"))
                    .with_label(name.span, "a type cannot be used as a value")
                    .with_help(help),
            );
            return Some(self.error_expr(name.span));
        } else {
            return None;
        };
        self.error(
            Diagnostic::error(format!("{what} is a type, not a value"))
                .with_label(name.span, "a type cannot be used as a value")
                .with_help(format!(
                    "construct one with `{text}(...)`, or call an associated function with \
                     `{text}.name(...)`"
                )),
        );
        Some(self.error_expr(name.span))
    }

    /// What the target of an associated call stands for.
    fn assoc_target(&mut self, target: &ast::Ident, type_args: Option<&[ast::TypeExpr]>) -> Target {
        let text = target.as_str();
        let written = type_args
            .and_then(|args| args.first().zip(args.last()))
            .map(|(first, last)| first.span.merge(last.span));
        if text == "Self" {
            if let Some(span) = written {
                self.error(
                    Diagnostic::error("`Self` takes no type arguments")
                        .with_label(span, "unexpected type arguments")
                        .with_help("`Self` is already the instance the `impl` block is for"),
                );
                return Target::Error;
            }
            return self.self_target(target);
        }
        if let Some(id) = self.enum_by_key(&self.key_of(target)) {
            if let Some(span) = written {
                self.error(
                    Diagnostic::error(format!(
                        "`{text}` takes no type arguments; it is not generic"
                    ))
                    .with_label(span, "unexpected type arguments")
                    .with_help(format!("write `{text}.name(...)`")),
                );
                return Target::Error;
            }
            return Target::Enum(id);
        }
        if let Some(class) = self.classes.get(&self.key_of(target)).map(|c| c.id) {
            if let Some(span) = written {
                self.error(
                    Diagnostic::error(format!(
                        "`{text}` takes no type arguments; it is not generic"
                    ))
                    .with_label(span, "unexpected type arguments")
                    .with_help(format!("write `{text}.name(...)`")),
                );
                return Target::Error;
            }
            return Target::Struct(class);
        }
        if self.has_template(target) || self.has_enum_template(target) {
            let is_enum = self.has_enum_template(target);
            let Some(written_args) = type_args else {
                return if is_enum {
                    Target::EnumTemplate
                } else {
                    Target::Template
                };
            };
            let resolved: Vec<TypeId> = written_args.iter().map(|t| self.resolve_type(t)).collect();
            let at = written.map_or(target.span, |span| target.span.merge(span));
            let ty = if is_enum {
                self.resolve_generic_enum(target, &resolved, at)
            } else {
                self.resolve_generic_class(target, &resolved, at)
            };
            return match self.types.get(ty) {
                Type::Struct(class) => Target::Struct(class),
                Type::Enum(id) => Target::Enum(id),
                _ => Target::Error,
            };
        }
        if !self.poisoned.contains(&self.key_of(target)) {
            // Only `Name<T>.f()` gets here: the parser made it an associated
            // call whatever `Name` is.
            self.error(
                Diagnostic::error(format!("cannot find struct `{text}` in this scope"))
                    .with_label(target.span, "not a struct of this file"),
            );
        }
        Target::Error
    }

    /// What `Self` stands for in an expression: the struct of the enclosing
    /// `impl` block. Reports `Self` outside one, and inside a trait's default
    /// method, where it is opaque (RFC-0001 §4.5.2).
    fn self_target(&mut self, name: &ast::Ident) -> Target {
        let Some(ty) = self.type_param("Self") else {
            self.error(
                Diagnostic::error("`Self` is only available inside an `impl` block")
                    .with_label(name.span, "not inside an `impl` block")
                    .with_note("`Self` names the struct an `impl` block is for"),
            );
            return Target::Error;
        };
        match self.types.get(ty) {
            Type::Struct(class) if self.is_opaque(class) => {
                self.error(
                    Diagnostic::error("`Self` cannot be constructed or called in a trait")
                        .with_label(name.span, "`Self` is whatever type implements the trait")
                        .with_help("call a method of the trait on `self` instead")
                        .with_note("see DESIGN.md section 3.11"),
                );
                Target::Error
            }
            Type::Struct(class) => Target::Struct(class),
            Type::Enum(id) => Target::Enum(id),
            // A generic template under validation: `Self` is still unknown.
            _ => Target::Error,
        }
    }

    /// Calls the associated function `method` of `class`.
    pub(crate) fn call_assoc(
        &mut self,
        class: Nominal,
        method: &ast::Ident,
        args: &[ast::Arg],
        span: Span,
    ) -> hir::Expr {
        // The functions of a generic struct or enum are instantiated on first call.
        let func = self.class_method(class, method.as_str(), method.span);
        let generic = self.is_generic_method(class, method.as_str());
        match func {
            Some(func) if self.sigs[func.index()].has_receiver => {
                let struct_name = self.types.nominal_name(class);
                self.method_on_type(&struct_name, method, args);
                self.discard_call(args, span)
            }
            Some(func) => self.check_user_call(func, method.span, args, span, None),
            // It exists but could not be instantiated; that was reported.
            None if generic => self.discard_call(args, span),
            None => {
                let struct_name = self.types.nominal_name(class);
                let is_field = match class {
                    Nominal::Struct(id) => self.types.field_index(id, method.as_str()).is_some(),
                    Nominal::Enum(_) => false,
                };
                self.no_assoc_fn(&struct_name, method, is_field);
                self.discard_call(args, span)
            }
        }
    }

    /// `Stack.empty()` or `Opt.empty()` on a generic struct or enum: the type
    /// arguments come from the arguments and the expected type, as for a
    /// generic function (DESIGN §4.4), `Self` in the signature standing for
    /// the instance inferred.
    pub(crate) fn infer_assoc_call(
        &mut self,
        target: &ast::Ident,
        method: &ast::Ident,
        args: &[ast::Arg],
        expected: Option<TypeId>,
        span: Span,
    ) -> hir::Expr {
        let key = self.key_of(target);
        let name = key.as_str();
        let Some(found) = self.template_assoc_fn(name, method, args) else {
            return self.discard_call(args, span);
        };
        // `Self` is `Name<A1, ..., An>` in the `impl` block's own names.
        let self_ty = ast::TypeExpr::new(
            ast::TypeExprKind::Named {
                name: target.clone().into(),
                args: found.params.iter().map(param_type).collect(),
            },
            target.span,
        );
        let param_tys: Vec<Option<ast::TypeExpr>> = found
            .decl
            .params
            .iter()
            .map(|p| p.ty.as_ref().map(|ty| replace_self(ty, &self_ty)))
            .collect();
        let ret = found.decl.ret.as_ref().map(|ty| replace_self(ty, &self_ty));
        let slots: Vec<Slot<'_>> = found
            .decl
            .params
            .iter()
            .zip(&param_tys)
            .map(|(p, ty)| Slot {
                name: p.name.as_str(),
                ty: ty.as_ref(),
            })
            .collect();
        let display = format!("{name}.{}", method.as_str());
        let site = Site {
            display: &display,
            callee_span: method.span,
            span,
            ctor: false,
            assoc: Some((name, method.as_str())),
        };
        let inferred = self.infer_call(
            &site,
            &found.params,
            &slots,
            ret.as_ref(),
            None,
            args,
            expected,
        );
        let Some((bindings, checked)) = inferred else {
            return self.error_expr(span);
        };
        let Some(func) = self.assoc_instance(name, bindings, method, span) else {
            return self.error_expr(span);
        };
        let sig = &self.sigs[func.index()];
        let ret = sig.ret;
        let params: Vec<(String, TypeId, Span, Option<ConstValue>)> = sig
            .params
            .iter()
            .map(|p| (p.name.clone(), p.ty, p.span, p.default.clone()))
            .collect();
        let Some((args, eval_order)) = self.finish_args(&site, &params, checked) else {
            return self.error_expr(span);
        };
        hir::Expr {
            kind: hir::ExprKind::Call {
                func,
                args,
                eval_order,
            },
            ty: ret,
            span,
        }
    }

    /// The associated function `method` of the generic struct or enum `name`,
    /// or `None` after reporting why there is none to call.
    fn template_assoc_fn(
        &mut self,
        name: &str,
        method: &ast::Ident,
        args: &[ast::Arg],
    ) -> Option<Method> {
        let poisoned = self
            .generics
            .classes
            .get(name)
            .map(|t| t.poisoned)
            .or_else(|| self.generics.enums.get(name).map(|t| t.poisoned))?;
        if poisoned {
            return None;
        }
        let Some(found) = self.template_method(name, method.as_str()) else {
            let is_field = self
                .generics
                .classes
                .get(name)
                .is_some_and(|t| t.decl.fields.iter().any(|f| f.name.name == method.name));
            self.no_assoc_fn(name, method, is_field);
            return None;
        };
        if found.decl.is_method() {
            self.method_on_type(name, method, args);
            return None;
        }
        Some(found)
    }

    /// The associated function `method` of the instance of the generic
    /// struct or enum `name` at `bindings`.
    fn assoc_instance(
        &mut self,
        name: &str,
        bindings: Vec<TypeId>,
        method: &ast::Ident,
        span: Span,
    ) -> Option<hir::FuncId> {
        let ty = if self.generics.has_enum(name) {
            self.instantiate_enum(name, bindings, span)
        } else {
            self.instantiate_class(name, bindings, span)
        };
        let nominal = self.types.nominal_of(ty)?;
        self.instantiate_method(nominal, method)
    }

    /// Reports an associated function called on an instance, `p.origin()`
    /// (RFC-0001 §4.5.3), and returns the error value of the call.
    pub(crate) fn assoc_on_instance(
        &mut self,
        class: Nominal,
        method: &ast::Ident,
        args: &[ast::Arg],
        span: Span,
    ) -> hir::Expr {
        let struct_name = self.types.nominal_name(class);
        let name = method.as_str();
        self.error(
            Diagnostic::error(format!(
                "`{name}` is an associated function of `{struct_name}`, not a method"
            ))
            .with_label(method.span, "called on an instance")
            .with_help(format!("call it on the type: `{struct_name}.{name}(...)`")),
        );
        self.discard_call(args, span)
    }

    /// Reports a method called on a type, `Point.dist(p)` (RFC-0001 §4.5.3);
    /// the help names the instance when the first argument is a plain name.
    fn method_on_type(&mut self, struct_name: &str, method: &ast::Ident, args: &[ast::Arg]) {
        let name = method.as_str();
        let help = match args.first().map(|a| (&a.name, &a.value.kind)) {
            Some((None, ast::ExprKind::Name(receiver))) => {
                let rest = if args.len() > 1 { "..." } else { "" };
                format!("call `{}.{name}({rest})` on an instance", receiver.as_str())
            }
            _ => format!("call it on a `{struct_name}` value: `value.{name}(...)`"),
        };
        self.error(
            Diagnostic::error(format!(
                "`{name}` is a method of `{struct_name}`, not an associated function"
            ))
            .with_label(method.span, "needs an instance")
            .with_help(help),
        );
    }

    /// Reports `Name.f()` where `Name` has no associated function `f`.
    fn no_assoc_fn(&mut self, struct_name: &str, method: &ast::Ident, is_field: bool) {
        let name = method.as_str();
        let mut diag = Diagnostic::error(format!(
            "`{struct_name}` has no associated function `{name}`"
        ))
        .with_label(method.span, "unknown associated function");
        if is_field {
            diag = diag.with_help(format!("`{name}` is a field; read it from an instance"));
        }
        self.error(diag);
    }

    /// `C(field=value, …)`: the generated keyword constructor (DESIGN §3.8).
    pub(crate) fn check_construct(
        &mut self,
        class: StructId,
        callee_span: Span,
        args: &[ast::Arg],
        span: Span,
    ) -> hir::Expr {
        let class_name = self.types.struct_name(class);
        let fields: Vec<(String, TypeId)> = self
            .types
            .class(class)
            .fields
            .iter()
            .map(|f| (f.name.clone(), f.ty))
            .collect();
        let defaults = self
            .classes
            .get(&self.types.struct_key(class))
            .map(|c| c.defaults.clone())
            .unwrap_or_default();
        let Some((fields, eval_order)) =
            self.keyword_fields(&class_name, &fields, &defaults, callee_span, args, span)
        else {
            return self.error_expr(span);
        };
        let ty = self.types.class_ty(class);
        hir::Expr {
            kind: hir::ExprKind::New {
                class,
                fields,
                eval_order,
            },
            ty,
            span,
        }
    }

    /// The keyword arguments of a constructor of `class_name` matched to its
    /// `fields`, the missing ones taken from `defaults`: one value per field
    /// in declaration order, and the evaluation order. `None` after
    /// reporting a mistake.
    pub(crate) fn keyword_fields(
        &mut self,
        class_name: &str,
        fields: &[(String, TypeId)],
        defaults: &[Option<ConstValue>],
        callee_span: Span,
        args: &[ast::Arg],
        span: Span,
    ) -> Option<(Vec<hir::Expr>, Vec<u32>)> {
        let mut slots: Vec<Option<hir::Expr>> = (0..fields.len()).map(|_| None).collect();
        let mut eval_order: Vec<u32> = Vec::with_capacity(args.len());
        let mut ok = true;
        for arg in args {
            let Some(name) = &arg.name else {
                self.check_expr(&arg.value);
                self.error(
                    Diagnostic::error(format!(
                        "the constructor of `{class_name}` only takes keyword arguments"
                    ))
                    .with_label(arg.span, "name the field, e.g. `x=1`")
                    .with_note("the generated constructor is keyword-only, see DESIGN.md 3.8"),
                );
                ok = false;
                continue;
            };
            let Some(index) = fields.iter().position(|f| f.0 == name.name) else {
                self.check_expr(&arg.value);
                let known = describe_fields(fields.iter().map(|f| f.0.as_str()));
                let mut diag =
                    Diagnostic::error(format!("`{class_name}` has no field `{}`", name.as_str()))
                        .with_label(name.span, "unknown field")
                        .with_secondary(callee_span, format!("`{class_name}` constructed here"));
                if !known.is_empty() {
                    diag = diag.with_help(format!("`{class_name}` has {known}"));
                }
                self.error(diag);
                ok = false;
                continue;
            };
            if slots[index].is_some() {
                self.check_expr(&arg.value);
                self.error(
                    Diagnostic::error(format!("field `{}` specified twice", name.as_str()))
                        .with_label(name.span, "already supplied"),
                );
                ok = false;
                continue;
            }
            let want = fields[index].1;
            let value = self.check_expr_hint(&arg.value, Some(want));
            if !self.assignable(want, value.ty) {
                self.mismatch(value.span, want, value.ty);
                ok = false;
                continue;
            }
            slots[index] = Some(self.coerce(value, want));
            eval_order.push(index as u32);
        }
        let filled = self.fill_defaults(fields, defaults, callee_span, &mut slots);
        if !ok {
            return None;
        }
        if let Err(missing) = filled {
            self.missing_fields(class_name, &missing, span);
            return None;
        }
        let values = slots.into_iter().collect::<Option<Vec<_>>>()?;
        Some((values, eval_order))
    }

    /// Fills the fields no argument supplied with their constant defaults,
    /// returning the names of those that have none.
    fn fill_defaults(
        &mut self,
        fields: &[(String, TypeId)],
        defaults: &[Option<ConstValue>],
        callee_span: Span,
        slots: &mut [Option<hir::Expr>],
    ) -> Result<(), Vec<String>> {
        let mut missing = Vec::new();
        for (index, slot) in slots.iter_mut().enumerate() {
            if slot.is_some() {
                continue;
            }
            match defaults.get(index).and_then(|d| d.clone()) {
                Some(default) => {
                    let expr = default.to_expr(callee_span);
                    *slot = Some(self.coerce(expr, fields[index].1));
                }
                None => missing.push(fields[index].0.clone()),
            }
        }
        if missing.is_empty() {
            Ok(())
        } else {
            Err(missing)
        }
    }

    /// Reports the fields of `class_name` a constructor left out.
    pub(crate) fn missing_fields(&mut self, class_name: &str, missing: &[String], span: Span) {
        let list = missing
            .iter()
            .map(|m| format!("`{m}`"))
            .collect::<Vec<_>>()
            .join(", ");
        self.error(
            Diagnostic::error(format!(
                "missing field{} {list} in the constructor of `{class_name}`",
                if missing.len() == 1 { "" } else { "s" }
            ))
            .with_label(span, "every field without a default must be supplied")
            .with_help("write `{class_name}(field=value, …)`".replace("{class_name}", class_name)),
        );
    }
}

/// The type expression naming a type parameter, `T`.
fn param_type(param: &ast::GenericParam) -> ast::TypeExpr {
    ast::TypeExpr::new(
        ast::TypeExprKind::Named {
            name: param.name.clone().into(),
            args: Vec::new(),
        },
        param.name.span,
    )
}

/// `ty` with every `Self` replaced by `with`.
fn replace_self(ty: &ast::TypeExpr, with: &ast::TypeExpr) -> ast::TypeExpr {
    let kind = match &ty.kind {
        ast::TypeExprKind::Named { name, args } if name.is("Self") && args.is_empty() => {
            with.kind.clone()
        }
        ast::TypeExprKind::Named { name, args } => ast::TypeExprKind::Named {
            name: name.clone(),
            args: args.iter().map(|arg| replace_self(arg, with)).collect(),
        },
        ast::TypeExprKind::Union(members) => {
            ast::TypeExprKind::Union(members.iter().map(|m| replace_self(m, with)).collect())
        }
        other => other.clone(),
    };
    ast::TypeExpr::new(kind, ty.span)
}

#[cfg(test)]
mod tests;
