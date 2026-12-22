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

use crate::check::Checker;
use crate::structs::TypeDef;
use crate::types::{EnumId, FieldInfo, Nominal, StructPath, TypeId, VariantInfo, VariantShape};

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

    /// Resolves the payload types of the variants of a non-generic enum.
    pub(crate) fn collect_enum_variants(&mut self, decl: &ast::EnumDecl) {
        let Some(id) = self.enum_by_key(&self.decl_key(&decl.name)) else {
            return;
        };
        self.display_from(decl.name.span);
        let variants = self.resolve_enum_variants(decl);
        self.types.set_variants(id, variants);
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
        if decl.kind == ast::EnumKind::Pure && decl.backing.is_none() {
            for variant in &decl.variants {
                if let Some(value) = &variant.value {
                    self.error(
                        Diagnostic::error(format!(
                            "member `{}` cannot have a value without a backing type",
                            variant.name.as_str()
                        ))
                        .with_label(value.span, "unexpected member value")
                        .with_help("remove `= ...`"),
                    );
                }
            }
        }
        variants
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
