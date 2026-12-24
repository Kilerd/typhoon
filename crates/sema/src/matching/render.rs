//! How a missing pattern reads in a diagnostic (RFC-0008 §4.4 #3).
//!
//! A value with many fields can repeat a long name in each, so the text is
//! measured, no further than the budget of the `match` pays for, before any
//! of it is made.

use std::collections::HashMap;

use super::patterns::Ctor;
use super::usefulness::{CtorId, Fields, Usefulness, Witness, ctor_fields};
use crate::types::{TypeId, TypeTable, VariantShape};

/// The missing values `witnesses` of type `ty` as patterns read, each in
/// backquotes: a text of `size` bytes, as [`measure`] counts them.
pub(super) fn render(
    types: &TypeTable,
    usefulness: &Usefulness,
    witnesses: &[Witness],
    ty: TypeId,
    size: usize,
) -> String {
    let out = String::with_capacity(size);
    let mut writer = Writer::new(types, usefulness, Some(out), usize::MAX);
    writer.list(witnesses, ty);
    writer.out.unwrap_or_default()
}

/// The bytes [`render`] makes, or, when they are more than `most`, those up
/// to the end of the piece that goes past it: a name, one character of a
/// literal, or a literal that was counted before. Nothing after that piece
/// is read, and no text is made.
pub(super) fn measure(
    types: &TypeTable,
    usefulness: &Usefulness,
    witnesses: &[Witness],
    ty: TypeId,
    most: usize,
) -> usize {
    let mut writer = Writer::new(types, usefulness, None, most);
    writer.list(witnesses, ty);
    writer.size
}

/// Writes patterns to `out`, or only counts their bytes when there is none.
struct Writer<'a> {
    types: &'a TypeTable,
    usefulness: &'a Usefulness,
    out: Option<String>,
    /// The bytes so far; past `most`, no more is written.
    size: usize,
    most: usize,
    /// The bytes of each `str` literal counted to its end, so that one that
    /// is repeated is read once.
    literals: HashMap<CtorId, usize>,
}

impl<'a> Writer<'a> {
    fn new(
        types: &'a TypeTable,
        usefulness: &'a Usefulness,
        out: Option<String>,
        most: usize,
    ) -> Writer<'a> {
        Writer {
            types,
            usefulness,
            out,
            size: 0,
            most,
            literals: HashMap::new(),
        }
    }

    /// Whether the text is past `most`: nothing more is written.
    fn is_full(&self) -> bool {
        self.size > self.most
    }

    fn count(&mut self, bytes: usize) {
        self.size = self.size.saturating_add(bytes);
    }

    fn text(&mut self, text: &str) {
        if self.is_full() {
            return;
        }
        self.count(text.len());
        if let Some(out) = &mut self.out {
            out.push_str(text);
        }
    }

    fn list(&mut self, witnesses: &[Witness], ty: TypeId) {
        for (i, witness) in witnesses.iter().enumerate() {
            if self.is_full() {
                return;
            }
            if i > 0 {
                self.text(", ");
            }
            self.text("`");
            self.witness(witness, ty);
            self.text("`");
        }
    }

    /// A missing value of type `ty`.
    fn witness(&mut self, witness: &Witness, ty: TypeId) {
        if self.is_full() {
            return;
        }
        let Witness::Ctor(id, fields) = witness else {
            self.text("_");
            return;
        };
        let Some(ctor) = self.usefulness.ctor_of(*id) else {
            self.text("_");
            return;
        };
        let tys = ctor_fields(self.types, ctor, ty);
        match ctor {
            Ctor::Variant(tag) => self.variant(*tag, fields, tys, ty),
            Ctor::Bool(true) => self.text("True"),
            Ctor::Bool(false) => self.text("False"),
            Ctor::None => self.text("None"),
            // There is no `Some`: a present value reads as itself.
            Ctor::Present => self.field(fields, tys, 0),
            Ctor::Result(variant) => {
                self.text(variant.as_str());
                self.fields(fields, tys);
            }
            Ctor::Tuple if fields.len() == 1 => {
                self.text("(");
                self.field(fields, tys, 0);
                self.text(",)");
            }
            Ctor::Tuple => self.fields(fields, tys),
            Ctor::Int(value) => self.text(&value.to_string()),
            Ctor::Str(value) => self.literal(*id, value),
        }
    }

    /// The `str` literal `value`, which is the constructor `id`.
    fn literal(&mut self, id: CtorId, value: &str) {
        if let Some(out) = &mut self.out {
            quote(value, out);
            return;
        }
        if let Some(&size) = self.literals.get(&id) {
            self.count(size);
            return;
        }
        let before = self.size;
        self.count(2);
        for ch in value.chars() {
            if self.is_full() {
                return;
            }
            self.count(quoted_len(ch));
        }
        if !self.is_full() {
            self.literals.insert(id, self.size - before);
        }
    }

    /// `(a, b)` for `fields`, of the types `tys`.
    fn fields(&mut self, fields: &[Witness], tys: Fields<'_>) {
        self.text("(");
        for i in 0..fields.len() {
            if self.is_full() {
                return;
            }
            if i > 0 {
                self.text(", ");
            }
            self.field(fields, tys, i);
        }
        self.text(")");
    }

    fn field(&mut self, fields: &[Witness], tys: Fields<'_>, index: usize) {
        match (fields.get(index), tys.get(index)) {
            (Some(field), Some(ty)) => self.witness(field, ty),
            (None, _) | (_, None) => self.text("_"),
        }
    }

    /// `E.V`, `E.V(a, _)`, `E.V(..)` or `E.V(f=p, ..)`: a field of a named
    /// variant that may have any value is left out.
    fn variant(&mut self, tag: u32, fields: &[Witness], tys: Fields<'_>, ty: TypeId) {
        let types = self.types;
        let Some((id, variant)) = types.enum_of(ty).and_then(|id| {
            let variant = types.enum_info(id).variants.get(tag as usize)?;
            Some((id, variant))
        }) else {
            self.text("_");
            return;
        };
        let (module, base) = types.enum_pattern_path(id);
        if !module.is_empty() {
            self.text(module);
            self.text(".");
        }
        self.text(base);
        self.text(".");
        self.text(&variant.name);
        match &variant.shape {
            VariantShape::Unit => {}
            VariantShape::Tuple(_) => self.fields(fields, tys),
            VariantShape::Named(named) => {
                let mut listed = 0;
                self.text("(");
                for (i, field) in fields.iter().enumerate() {
                    if self.is_full() {
                        return;
                    }
                    let (Witness::Ctor(..), Some(info)) = (field, named.get(i)) else {
                        continue;
                    };
                    if listed > 0 {
                        self.text(", ");
                    }
                    self.text(&info.name);
                    self.text("=");
                    self.field(fields, tys, i);
                    listed += 1;
                }
                if listed == 0 {
                    self.text("..");
                } else if listed < fields.len() {
                    self.text(", ..");
                }
                self.text(")");
            }
        }
    }
}

/// Writes a `str` literal to `out` as in source, with the escapes the lexer
/// reads: `\0` and the other control characters escaped too.
fn quote(text: &str, out: &mut String) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '\0' => out.push_str("\\0"),
            c if c.is_control() => out.push_str(&format!("\\u{{{:x}}}", u32::from(c))),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// The bytes [`quote`] writes for `ch`.
fn quoted_len(ch: char) -> usize {
    match ch {
        '"' | '\\' | '\n' | '\t' | '\r' | '\0' => 2,
        // `\u{}` and one or two digits.
        '\0'..'\u{10}' => 5,
        c if c.is_control() => 6,
        c => c.len_utf8(),
    }
}

#[cfg(test)]
mod tests;
