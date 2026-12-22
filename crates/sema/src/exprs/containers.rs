//! List and tuple literals checked against an expected type, field access,
//! and indexing.

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use crate::check::{Checker, a_type};
use crate::hir;
use crate::types::{Nominal, StructId, Type, TypeId};

impl Checker<'_> {
    // -- literals with an expected type ------------------------------------

    /// `[a, b]`: the element type comes from the elements, or from the
    /// annotation when the literal is empty (DESIGN §4.4).
    pub(super) fn check_list_literal(
        &mut self,
        items: &[ast::Expr],
        expected: Option<TypeId>,
        span: Span,
    ) -> hir::Expr {
        let hint = expected.and_then(|ty| self.types.as_list(ty));
        if items.is_empty() {
            let Some(elem) = hint else {
                self.error(
                    Diagnostic::error("cannot infer the element type of an empty list")
                        .with_label(span, "this literal has no elements to infer from")
                        .with_help("annotate the variable, e.g. `xs: list<int> = []`")
                        .with_note(
                            "inference is local, so an empty container needs an annotation, \
                             see DESIGN.md section 4.4",
                        ),
                );
                return self.error_expr(span);
            };
            let ty = self.types.list_of(elem);
            return hir::Expr {
                kind: hir::ExprKind::ListNew {
                    elem,
                    items: Vec::new(),
                },
                ty,
                span,
            };
        }

        // The annotation wins when there is one, so
        // `xs: list<Node | None> = [n]` widens instead of failing. Otherwise
        // the first element that has a type decides, and that type is then the
        // hint for the elements after it — which is what makes the inner `[]`
        // of `[[1], []]` inferable.
        let mut running = hint;
        let mut checked = Vec::with_capacity(items.len());
        for item in items {
            let value = self.check_expr_hint(item, running);
            if running.is_none() && value.ty != TypeId::ERROR {
                running = Some(value.ty);
            }
            checked.push(value);
        }
        let Some(elem) = running else {
            return self.error_expr(span);
        };
        if elem == TypeId::UNIT {
            self.error(
                Diagnostic::error("a list element cannot have type `None`")
                    .with_label(span, "these expressions produce no value"),
            );
            return self.error_expr(span);
        }
        let mut ok = true;
        let mut lowered = Vec::with_capacity(checked.len());
        for value in checked {
            if !self.assignable(elem, value.ty) {
                let (e, f) = (self.types.name(elem), self.types.name(value.ty));
                self.error(
                    Diagnostic::error(format!("mismatched types: expected `{e}`, found `{f}`"))
                        .with_label(value.span, format!("expected `{e}`, found `{f}`"))
                        .with_note("every element of a list literal must have the same type"),
                );
                ok = false;
                continue;
            }
            lowered.push(self.coerce(value, elem));
        }
        if !ok {
            return self.error_expr(span);
        }
        let ty = self.types.list_of(elem);
        hir::Expr {
            kind: hir::ExprKind::ListNew {
                elem,
                items: lowered,
            },
            ty,
            span,
        }
    }

    /// `(a, b)`: a value aggregate (DESIGN §4.2). M2 has no unit tuple.
    pub(super) fn check_tuple_literal(
        &mut self,
        items: &[ast::Expr],
        expected: Option<TypeId>,
        span: Span,
    ) -> hir::Expr {
        if items.is_empty() {
            self.error(
                Diagnostic::error("the empty tuple `()` has no type")
                    .with_label(span, "a tuple needs at least one member")
                    .with_help("use `None` for the absence of a value"),
            );
            return self.error_expr(span);
        }
        let hint: Option<Vec<TypeId>> = expected
            .and_then(|ty| self.types.as_tuple(ty))
            .filter(|members| members.len() == items.len())
            .map(<[TypeId]>::to_vec);
        let mut members = Vec::with_capacity(items.len());
        let mut lowered = Vec::with_capacity(items.len());
        for (index, item) in items.iter().enumerate() {
            let want = hint.as_ref().map(|h| h[index]);
            let value = self.check_expr_hint(item, want);
            if value.ty == TypeId::ERROR {
                return self.error_expr(span);
            }
            if value.ty == TypeId::UNIT {
                self.error(
                    Diagnostic::error("a tuple member cannot have type `None`")
                        .with_label(value.span, "this expression produces no value"),
                );
                return self.error_expr(span);
            }
            let value = match want {
                Some(want) if self.assignable(want, value.ty) => self.coerce(value, want),
                _ => value,
            };
            members.push(value.ty);
            lowered.push(value);
        }
        let ty = self.types.tuple_of(&members);
        hir::Expr {
            kind: hir::ExprKind::TupleNew(lowered),
            ty,
            span,
        }
    }

    // -- fields and indexing ------------------------------------------------

    /// Resolves `obj.name` to the class and field index it reads, reporting
    /// what went wrong otherwise.
    pub(crate) fn resolve_field(
        &mut self,
        obj: &hir::Expr,
        name: &ast::Ident,
    ) -> Option<(StructId, u32)> {
        match self.types.get(obj.ty) {
            Type::Error => None,
            Type::Struct(class) => match self.visible_field(class, name) {
                Some(index) => Some((class, index)),
                None => {
                    let class_name = self.types.class(class).name.clone();
                    let known = self.field_list(class);
                    let mut diag = Diagnostic::error(format!(
                        "`{class_name}` has no field `{}`",
                        name.as_str()
                    ))
                    .with_label(name.span, "unknown field");
                    if self
                        .methods
                        .contains_key(&(Nominal::Struct(class), name.name.clone()))
                        || self.is_generic_method(Nominal::Struct(class), name.as_str())
                    {
                        diag = diag.with_help(format!("`{}` is a method; call it", name.as_str()));
                    } else if !known.is_empty() {
                        diag = diag.with_help(format!("`{class_name}` has {known}"));
                    }
                    self.error(diag);
                    None
                }
            },
            Type::Enum(id) => {
                self.enum_member_on_value(id, name);
                None
            }
            Type::Optional(_) => {
                self.require_narrowed(obj.span, obj.ty);
                None
            }
            _ => {
                let found = self.types.name(obj.ty);
                self.error(
                    Diagnostic::error(format!("`{found}` has no field `{}`", name.as_str()))
                        .with_label(name.span, format!("this is {}", a_type(&found)))
                        .with_help("only struct instances have fields"),
                );
                None
            }
        }
    }

    /// `x`, `x and y`: the fields of a class, for a diagnostic.
    pub(crate) fn field_list(&self, class: StructId) -> String {
        describe_fields(
            self.types
                .class(class)
                .fields
                .iter()
                .map(|f| f.name.as_str()),
        )
    }

    pub(super) fn check_attribute(
        &mut self,
        base: &ast::Expr,
        attr: &ast::Ident,
        span: Span,
    ) -> hir::Expr {
        if let Some(expr) = self.check_descriptor_attr(base, attr, span) {
            return expr;
        }
        if let Some(err) = self.extern_fn_as_value(base, attr, span) {
            return err;
        }
        // RFC-0008 §4.3 #1: `Color.Red`.
        if let Some(id) = self.enum_named_by(base) {
            return self.check_variant_value(id, attr, span);
        }
        let obj = self.check_expr(base);
        let obj = match self.check_pure_enum_property(obj, attr, span) {
            Ok(prop) => return prop,
            Err(obj) => obj,
        };
        let Some((class, field)) = self.resolve_field(&obj, attr) else {
            return self.error_expr(span);
        };
        let ty = self.types.class(class).fields[field as usize].ty;
        hir::Expr {
            kind: hir::ExprKind::GetField {
                obj: Box::new(obj),
                class,
                field,
            },
            ty,
            span,
        }
    }

    /// `xs[i]` and `t[k]`. `str` has no positional indexing in M2
    /// (DESIGN §9 item 5 is still open).
    pub(super) fn check_index(
        &mut self,
        base: &ast::Expr,
        index: &ast::Expr,
        span: Span,
    ) -> hir::Expr {
        let value = self.check_expr(base);
        match self.types.get(value.ty) {
            Type::Error => {
                self.check_expr(index);
                self.error_expr(span)
            }
            Type::List(elem) => {
                let idx = self.check_expr(index);
                if idx.ty != TypeId::ERROR && idx.ty != TypeId::INT {
                    let found = self.types.name(idx.ty);
                    self.error(
                        Diagnostic::error(format!(
                            "a list index must be an `int`, found `{found}`"
                        ))
                        .with_label(idx.span, format!("this is {}", a_type(&found))),
                    );
                    return self.error_expr(span);
                }
                hir::Expr {
                    kind: hir::ExprKind::ListGet {
                        list: Box::new(value),
                        index: Box::new(idx),
                    },
                    ty: elem,
                    span,
                }
            }
            Type::Tuple(members) => {
                let arity = self.types.tuple_members(members).len();
                let member_tys = self.types.tuple_members(members).to_vec();
                let Some(constant) = constant_index(index) else {
                    self.check_expr(index);
                    self.error(
                        Diagnostic::error("a tuple index must be a constant")
                            .with_label(index.span, "expected an integer literal")
                            .with_help(
                                "a tuple's members may have different types, so the index \
                                 has to be known at compile time",
                            ),
                    );
                    return self.error_expr(span);
                };
                let resolved = if constant < 0 {
                    constant + arity as i64
                } else {
                    constant
                };
                if resolved < 0 || resolved >= arity as i64 {
                    let name = self.types.name(value.ty);
                    self.error(
                        Diagnostic::error(format!(
                            "tuple index {constant} is out of range for `{name}`"
                        ))
                        .with_label(index.span, format!("this tuple has {arity} member(s)")),
                    );
                    return self.error_expr(span);
                }
                hir::Expr {
                    kind: hir::ExprKind::TupleGet {
                        tuple: Box::new(value),
                        index: resolved as u32,
                    },
                    ty: member_tys[resolved as usize],
                    span,
                }
            }
            Type::Dict(key, value_ty) => self.check_dict_index(value, key, value_ty, index, span),
            Type::Set(_) => {
                self.check_expr(index);
                let found = self.types.name(value.ty);
                self.error(
                    Diagnostic::error(format!("`{found}` cannot be indexed"))
                        .with_label(base.span, format!("this is {}", a_type(&found)))
                        .with_help("test membership with `x in s`"),
                );
                self.error_expr(span)
            }
            Type::Bytes => self.check_bytes_index(value, index, span),
            Type::Str => {
                self.check_expr(index);
                self.error(
                    Diagnostic::error(
                        "indexing a str by position is not supported yet; \
                         iterate over it or use find/split",
                    )
                    .with_label(span, "`str` has no positional indexing")
                    .with_help("to read bytes, use `s.encode()[i]`")
                    .with_note(
                        "indexing UTF-8 by code point is O(n), so the semantics are \
                         still open, see DESIGN.md section 9 item 5",
                    ),
                );
                self.error_expr(span)
            }
            Type::Optional(_) => {
                self.check_expr(index);
                self.require_narrowed(value.span, value.ty);
                self.error_expr(span)
            }
            _ => {
                self.check_expr(index);
                let found = self.types.name(value.ty);
                self.error(
                    Diagnostic::error(format!("`{found}` cannot be indexed"))
                        .with_label(base.span, format!("this is {}", a_type(&found)))
                        .with_help("only `list<T>` and `tuple<...>` support `[...]`"),
                );
                self.error_expr(span)
            }
        }
    }
}

/// The constant integer a tuple index must be, when the expression is one.
///
/// A tuple's members may have different types, so the index has to be known at
/// compile time (DESIGN §4.2). A leading `-` counts from the end.
fn constant_index(expr: &ast::Expr) -> Option<i64> {
    match &expr.kind {
        ast::ExprKind::Int(v) => Some(*v),
        ast::ExprKind::Unary {
            op: ast::UnaryOp::Neg,
            expr,
            ..
        } => match expr.kind {
            ast::ExprKind::Int(v) => Some(v.wrapping_neg()),
            _ => None,
        },
        _ => None,
    }
}

/// `one field, `x``, `the fields `x`, `y``: field names for a diagnostic;
/// empty when there are none.
pub(crate) fn describe_fields<'n>(names: impl Iterator<Item = &'n str>) -> String {
    let names: Vec<String> = names.map(|n| format!("`{n}`")).collect();
    match names.len() {
        0 => String::new(),
        1 => format!("one field, {}", names[0]),
        _ => format!("the fields {}", names.join(", ")),
    }
}
