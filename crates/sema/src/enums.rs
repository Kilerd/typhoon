//! `enum` declarations (RFC-0008 §4.2, §4.3): their names and variants,
//! collected with the structs, and the construction of their values.
//!
//! The variants and payload types are resolved during item collection;
//! [`TypeTable::freeze_layouts`](crate::types::TypeTable::freeze_layouts)
//! then fixes every enum's tier before any function body is checked.

mod builtins;
mod construct;

pub(crate) use builtins::{
    PURE_ENUM_BUILTINS, is_pure_enum_assoc, is_pure_enum_builtin_trait, is_pure_enum_property,
    is_pure_enum_reserved,
};

use std::collections::HashMap;
use std::rc::Rc;

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use crate::check::{Checker, ConstValue};
use crate::structs::TypeDef;
use crate::types::{
    EnumBacking, EnumId, FieldInfo, Nominal, StructPath, TypeId, VariantInfo, VariantShape,
};

/// A declared enum.
pub(crate) struct EnumEntry {
    pub(crate) id: EnumId,
    pub(crate) name_span: Span,
}

/// Every enum of the program by key (RFC-0008 §4.2 #1).
#[derive(Default)]
pub(crate) struct Enums {
    pub(crate) by_key: HashMap<String, EnumEntry>,
}

impl Checker<'_> {
    /// Registers an enum name, before any type is resolved.
    pub(crate) fn collect_enum_name(&mut self, decl: &Rc<ast::EnumDecl>, def: &TypeDef) {
        if !decl.generics.is_empty() {
            self.collect_generic_enum(decl, &def.methods);
            return;
        }
        let key = self.decl_key(&decl.name);
        if self.duplicate_name(&key, decl.name.span) {
            self.poisoned.insert(key);
            return;
        }
        let module = self.modules.path_of_key(&key).to_string();
        let (id, _) = self.types.declare_enum(StructPath {
            module,
            base: decl.name.name.clone(),
            args: Vec::new(),
        });
        self.types.set_enum_kind(id, decl.kind);
        let entry = EnumEntry {
            id,
            name_span: decl.name.span,
        };
        self.enums.by_key.insert(key, entry);
    }

    /// Resolves the payload types of the variants of a non-generic enum, and
    /// validates optional `: int` / `: str` backing values on a pure `enum`.
    pub(crate) fn collect_enum_variants(&mut self, decl: &ast::EnumDecl) {
        let Some(id) = self.enum_by_key(&self.decl_key(&decl.name)) else {
            return;
        };
        self.display_from(decl.name.span);
        let variants = self.resolve_enum_variants(decl);
        self.types.set_variants(id, variants);
        if decl.kind == ast::EnumKind::Pure {
            self.resolve_pure_enum_backing(id, decl);
        }
    }

    /// Resolves the payload types of the variants of `decl` under the current
    /// type-parameter bindings, reporting a repeated variant or field and a
    /// `None` payload (RFC-0008 §4.2 #1).
    pub(crate) fn resolve_enum_variants(&mut self, decl: &ast::EnumDecl) -> Vec<VariantInfo> {
        let mut variants: Vec<VariantInfo> = Vec::with_capacity(decl.variants.len());
        for (index, variant) in decl.variants.iter().enumerate() {
            if let Some(first) = decl.variants[..index]
                .iter()
                .find(|v| v.name.name == variant.name.name)
            {
                let item_noun = decl.kind.item_noun();
                self.error(
                    Diagnostic::error(format!(
                        "the {item_noun} `{}` is declared twice",
                        variant.name.as_str()
                    ))
                    .with_label(variant.name.span, format!("duplicate {item_noun}"))
                    .with_secondary(first.name.span, "first declared here"),
                );
            }
            let shape = match &variant.payload {
                ast::VariantPayload::Unit => VariantShape::Unit,
                ast::VariantPayload::Tuple(types) => VariantShape::Tuple(
                    types.iter().map(|ty| self.payload_type(ty, None)).collect(),
                ),
                ast::VariantPayload::Named(fields) => {
                    VariantShape::Named(self.named_payload(fields))
                }
            };
            variants.push(VariantInfo {
                name: variant.name.name.clone(),
                shape,
            });
        }
        variants
    }

    /// Validates optional `: int` / `: str` backing type and explicit constant
    /// member values on a pure `enum` (RFC-0018 §4.4 #2, §4.8 #8–#12).
    fn resolve_pure_enum_backing(&mut self, id: EnumId, decl: &ast::EnumDecl) {
        let enum_name = decl.name.as_str();
        let Some(backing_expr) = &decl.backing else {
            for variant in &decl.variants {
                if let Some(value) = &variant.value {
                    self.error(
                        Diagnostic::error(format!(
                            "member `{}` cannot have a value without a backing type",
                            variant.name.as_str()
                        ))
                        .with_label(value.span, "unexpected member value")
                        .with_help(format!(
                            "declare a backing type such as `enum {enum_name}: int` or \
                             `enum {enum_name}: str`"
                        )),
                    );
                }
            }
            return;
        };
        let backing_ty = self.resolve_type(backing_expr);
        if backing_ty == TypeId::ERROR {
            self.types.set_enum_backing_invalid(id);
            return;
        }
        let backing = match backing_ty {
            TypeId::INT => self.eval_int_backing(decl),
            TypeId::STR => self.eval_str_backing(decl),
            _ => {
                let ty_name = self.types.name(backing_ty);
                self.error(
                    Diagnostic::error(format!(
                        "invalid backing type `{ty_name}` for enum `{enum_name}`"
                    ))
                    .with_label(backing_expr.span, "expected `int` or `str`")
                    .with_help("an `enum` backing type must be `int` or `str`"),
                );
                self.types.set_enum_backing_invalid(id);
                return;
            }
        };
        self.types.set_enum_backing(id, Some(backing));
    }

    /// Evaluates and checks uniqueness of `: int` backing values.
    fn eval_int_backing(&mut self, decl: &ast::EnumDecl) -> EnumBacking {
        let enum_name = decl.name.as_str();
        let mut values = Vec::with_capacity(decl.variants.len());
        let mut seen: HashMap<i64, (&str, Span)> = HashMap::with_capacity(decl.variants.len());
        for variant in &decl.variants {
            let Some(ConstValue::Int(v)) = self.eval_member_const(enum_name, TypeId::INT, variant)
            else {
                values.push(0);
                continue;
            };
            let span = variant.value.as_ref().map_or(variant.name.span, |e| e.span);
            if let Some(&(first_name, first_span)) = seen.get(&v) {
                self.report_dup_backing(enum_name, &v.to_string(), span, first_name, first_span);
            } else {
                seen.insert(v, (variant.name.as_str(), span));
            }
            values.push(v);
        }
        EnumBacking::Int(values)
    }

    /// Evaluates and checks uniqueness of `: str` backing values (quoting
    /// duplicate string values in diagnostics, RFC-0018 §4.8 #12).
    fn eval_str_backing(&mut self, decl: &ast::EnumDecl) -> EnumBacking {
        let enum_name = decl.name.as_str();
        let mut values = Vec::with_capacity(decl.variants.len());
        let mut seen: HashMap<String, (&str, Span)> = HashMap::with_capacity(decl.variants.len());
        for variant in &decl.variants {
            let Some(ConstValue::Str(s)) = self.eval_member_const(enum_name, TypeId::STR, variant)
            else {
                values.push(String::new());
                continue;
            };
            let span = variant.value.as_ref().map_or(variant.name.span, |e| e.span);
            if let Some(&(first_name, first_span)) = seen.get(&s) {
                self.report_dup_backing(enum_name, &format!("{s:?}"), span, first_name, first_span);
            } else {
                seen.insert(s.clone(), (variant.name.as_str(), span));
            }
            values.push(s);
        }
        EnumBacking::Str(values)
    }

    /// Evaluates one backed pure `enum` member's `= const_expr` initializer
    /// and verifies its type matches `want_ty` (RFC-0018 §4.8 #9, #11).
    fn eval_member_const(
        &mut self,
        enum_name: &str,
        want_ty: TypeId,
        variant: &ast::VariantDecl,
    ) -> Option<ConstValue> {
        let want_name = if want_ty == TypeId::INT { "int" } else { "str" };
        let Some(value_expr) = &variant.value else {
            self.error(
                Diagnostic::error(format!(
                    "enum `{enum_name}` has backing type `{want_name}`, so member `{}` must \
                     specify a value",
                    variant.name.as_str()
                ))
                .with_label(variant.name.span, "missing backing value")
                .with_help(format!("write `{} = <{want_name}>`", variant.name.as_str())),
            );
            return None;
        };
        let val = self.eval_const(value_expr)?;
        if val.ty() != want_ty {
            self.mismatch(value_expr.span, want_ty, val.ty());
            return None;
        }
        Some(val)
    }

    /// Reports a duplicate backing value on a pure `enum` (RFC-0018 §4.8 #12).
    fn report_dup_backing(
        &mut self,
        enum_name: &str,
        display_val: &str,
        span: Span,
        first_name: &str,
        first_span: Span,
    ) {
        self.error(
            Diagnostic::error(format!(
                "duplicate backing value `{display_val}` in enum `{enum_name}`"
            ))
            .with_label(span, "duplicate backing value")
            .with_secondary(first_span, format!("first used by `{first_name}` here")),
        );
    }

    /// The fields of a named variant, a repeated name reported and dropped.
    fn named_payload(&mut self, fields: &[ast::VariantField]) -> Vec<FieldInfo> {
        let mut out: Vec<FieldInfo> = Vec::with_capacity(fields.len());
        for (index, field) in fields.iter().enumerate() {
            let ty = self.payload_type(&field.ty, Some(&field.name));
            if let Some(first) = fields[..index]
                .iter()
                .find(|f| f.name.name == field.name.name)
            {
                self.error(
                    Diagnostic::error(format!(
                        "the field `{}` is declared twice",
                        field.name.as_str()
                    ))
                    .with_label(field.name.span, "duplicate field")
                    .with_secondary(first.name.span, "first declared here"),
                );
                continue;
            }
            out.push(FieldInfo {
                name: field.name.name.clone(),
                ty,
            });
        }
        out
    }

    /// The type of one payload field, `name` for a named one; `None` is not
    /// a value type.
    fn payload_type(&mut self, ty: &ast::TypeExpr, name: Option<&ast::Ident>) -> TypeId {
        let resolved = self.resolve_type(ty);
        if resolved != TypeId::UNIT {
            return resolved;
        }
        let message = match name {
            Some(name) => format!("the field `{}` cannot have type `None`", name.as_str()),
            None => "a payload field cannot have type `None`".to_string(),
        };
        self.error(
            Diagnostic::error(message)
                .with_label(ty.span, "`None` is not a value type")
                .with_help("use a unit variant instead"),
        );
        TypeId::ERROR
    }

    /// The enum declared under `key`.
    pub(crate) fn enum_by_key(&self, key: &str) -> Option<EnumId> {
        self.enums.by_key.get(key).map(|e| e.id)
    }

    /// The non-generic struct or enum declared under `key`.
    pub(crate) fn nominal_by_key(&self, key: &str) -> Option<Nominal> {
        match self.classes.get(key) {
            Some(entry) => Some(Nominal::Struct(entry.id)),
            None => self.enum_by_key(key).map(Nominal::Enum),
        }
    }
}
