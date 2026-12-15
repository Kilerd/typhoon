//! What the usefulness matrix says about the arms of one `match`
//! (RFC-0008 §4.4 #2–#3): unreachable arms and `|` alternatives, the type
//! of a binding at a `T | None` position, and the missing patterns of a
//! non-exhaustive `match`.

use typhoon_diag::{Diagnostic, Span};

use super::patterns::{ArmPattern, Ctor, Pat, PatKind};
use super::usefulness::{Matrix, Row, Witness};
use crate::check::Checker;
use crate::types::{Type, TypeId, VariantShape};

/// How many missing patterns a diagnostic lists before `, and more`.
const LISTED_WITNESSES: usize = 3;

/// One alternative of a `|` inside an arm's pattern, as a query against
/// the rows before it.
struct Alternative {
    span: Span,
    /// The arm's pattern with the `|` (and every `|` around it) narrowed
    /// to this alternative.
    query: Pat,
    /// The arm's pattern narrowed to each earlier alternative of those
    /// `|`s, left to right.
    before: Vec<Pat>,
}

impl Checker<'_> {
    /// Reports arm `index` when no value reaches it, or else each `|`
    /// alternative in it that no value reaches; whether anything was
    /// reported.
    pub(crate) fn report_unreachable(
        &mut self,
        arms: &[ArmPattern],
        index: usize,
        ty: TypeId,
    ) -> bool {
        let matrix = Matrix { types: &self.types };
        let earlier: Vec<Row<'_>> = arms[..index].iter().map(|a| vec![&a.pat]).collect();
        let arm = &arms[index].pat;
        if !matrix.useful(&earlier, &[arm], &[ty]) {
            let diag = self.unreachable_arm(arms, index, ty);
            self.error(diag);
            return true;
        }
        let mut alternatives = Alternatives::default();
        alternatives.visit(arm, &|p| p, &[]);
        let mut reported: Vec<Span> = Vec::new();
        for alt in &alternatives.found {
            if reported
                .iter()
                .any(|r| r.start <= alt.span.start && alt.span.end <= r.end)
            {
                continue;
            }
            let mut rows = earlier.clone();
            rows.extend(alt.before.iter().map(|p| vec![p]));
            if !matrix.useful(&rows, &[&alt.query], &[ty]) {
                reported.push(alt.span);
            }
        }
        for &span in &reported {
            self.error(Diagnostic::error("unreachable pattern in `|`").with_label(
                span,
                "this pattern is already covered by an earlier pattern",
            ));
        }
        !reported.is_empty()
    }

    /// The diagnostic of arm `index`, which no value reaches: when an
    /// earlier arm is a catch-all, it is labelled, and a catch-all binding
    /// named like a variant of the subject's enum gets a hint.
    fn unreachable_arm(&self, arms: &[ArmPattern], index: usize, ty: TypeId) -> Diagnostic {
        let mut diag = Diagnostic::error("unreachable match arm").with_label(
            arms[index].pat.span,
            "this pattern is already covered by earlier arms",
        );
        let Some(catch_all) = arms[..index].iter().find(|a| a.pat.is_catch_all()) else {
            return diag;
        };
        diag = diag.with_secondary(
            catch_all.pat.span,
            "this earlier arm already covers all values",
        );
        let PatKind::Bind(binding) = catch_all.pat.kind else {
            return diag;
        };
        let name = catch_all.bindings[binding].name.as_str();
        let id = match self.types.get(ty) {
            Type::Enum(id) => Some(id),
            Type::Optional(inner) => self.types.enum_of(inner),
            _ => None,
        };
        let Some(id) = id.filter(|&id| self.types.variant_index(id, name).is_some()) else {
            return diag;
        };
        let enum_name = self.enum_display(id);
        diag.with_help(format!(
            "the earlier arm binds a variable named `{name}` instead of matching a variant; \
             did you mean `{enum_name}.{name}`?"
        ))
    }

    /// The type of each binding of arm `index`: the `T` of a binding at a
    /// `T | None` position where `None` cannot reach the arm, its position's
    /// type otherwise (RFC-0008 §4.4 #2).
    pub(crate) fn binding_types(
        &self,
        arms: &[ArmPattern],
        index: usize,
        ty: TypeId,
    ) -> Vec<TypeId> {
        let matrix = Matrix { types: &self.types };
        let earlier: Vec<Row<'_>> = arms[..index].iter().map(|a| vec![&a.pat]).collect();
        let arm = &arms[index];
        let analyzed = !arms[..=index].iter().any(|a| a.failed);
        (0..arm.bindings.len())
            .map(|binding| {
                let declared = arm.bindings[binding].ty;
                let Some(inner) = self.types.as_optional(declared) else {
                    return declared;
                };
                let none = Pat::ctor(Ctor::None, Vec::new(), arm.pat.span);
                let query = replace_binding(&arm.pat, binding, &none);
                if analyzed && !matrix.useful(&earlier, &[&query], &[ty]) {
                    inner
                } else {
                    declared
                }
            })
            .collect()
    }

    /// Reports a `match` whose arms leave some value of `ty` unmatched,
    /// listing what is missing; whether it was reported.
    pub(crate) fn report_non_exhaustive(
        &mut self,
        arms: &[ArmPattern],
        ty: TypeId,
        at: Span,
    ) -> bool {
        let matrix = Matrix { types: &self.types };
        let rows: Vec<Row<'_>> = arms.iter().map(|a| vec![&a.pat]).collect();
        let wild = Pat::wild(at);
        if !matrix.useful(&rows, &[&wild], &[ty]) {
            return false;
        }
        let found = matrix.witnesses(&rows, &[ty], LISTED_WITNESSES + 1);
        let shown: Vec<String> = found
            .iter()
            .take(LISTED_WITNESSES)
            .map(|w| format!("`{}`", self.render_witness(&w[0], ty)))
            .collect();
        let label = match found.len() {
            1 => format!("missing pattern: {}", shown[0]),
            n if n > LISTED_WITNESSES => {
                format!("missing patterns: {}, and more", shown.join(", "))
            }
            _ => format!("missing patterns: {}", shown.join(", ")),
        };
        self.error(
            Diagnostic::error("non-exhaustive match")
                .with_label(at, label)
                .with_help("add arms for the missing cases, or add a `_ => { ... }` arm"),
        );
        true
    }

    /// A missing value of type `ty` as a pattern reads.
    fn render_witness(&self, w: &Witness, ty: TypeId) -> String {
        let Witness::Ctor(ctor, fields) = w else {
            return "_".to_string();
        };
        let matrix = Matrix { types: &self.types };
        let field_tys = matrix.fields(ctor, ty);
        let field = |i: usize| self.render_witness(&fields[i], field_tys[i]);
        match ctor {
            Ctor::Variant(tag) => self.render_variant(ty, *tag, fields),
            Ctor::Bool(true) => "True".to_string(),
            Ctor::Bool(false) => "False".to_string(),
            Ctor::None => "None".to_string(),
            // There is no `Some`: a present value reads as itself.
            Ctor::Present => field(0),
            Ctor::Result(variant) => format!("{variant}({})", field(0)),
            Ctor::Tuple if fields.len() == 1 => format!("({},)", field(0)),
            Ctor::Tuple => {
                let items: Vec<String> = (0..fields.len()).map(field).collect();
                format!("({})", items.join(", "))
            }
            Ctor::Int(value) => value.to_string(),
            Ctor::Str(value) => quote(value),
        }
    }

    /// `E.V`, `E.V(a, _)`, `E.V(..)` or `E.V(f=p, ..)`.
    fn render_variant(&self, ty: TypeId, tag: u32, fields: &[Witness]) -> String {
        let Some(id) = self.types.enum_of(ty) else {
            return "_".to_string();
        };
        let info = self.types.enum_info(id);
        let variant = &info.variants[tag as usize];
        let path = format!("{}.{}", self.enum_display(id), variant.name);
        let field_tys = variant.shape.field_types();
        let field = |i: usize| self.render_witness(&fields[i], field_tys[i]);
        match &variant.shape {
            VariantShape::Unit => path,
            VariantShape::Tuple(_) => {
                let items: Vec<String> = (0..fields.len()).map(field).collect();
                format!("{path}({})", items.join(", "))
            }
            VariantShape::Named(named) => {
                let listed: Vec<String> = (0..fields.len())
                    .filter(|&i| matches!(fields[i], Witness::Ctor(..)))
                    .map(|i| format!("{}={}", named[i].name, field(i)))
                    .collect();
                match listed.len() {
                    0 => format!("{path}(..)"),
                    n if n == fields.len() => format!("{path}({})", listed.join(", ")),
                    _ => format!("{path}({}, ..)", listed.join(", ")),
                }
            }
        }
    }
}

/// The alternatives of every `|` in one arm's pattern, left to right.
#[derive(Default)]
struct Alternatives {
    found: Vec<Alternative>,
}

impl Alternatives {
    /// Adds every alternative of every `|` in `node`, which `wrap` puts back
    /// into the arm's whole pattern; `earlier` holds the arm's pattern
    /// narrowed to the alternatives before the ones `node` sits in.
    fn visit(&mut self, node: &Pat, wrap: &dyn Fn(Pat) -> Pat, earlier: &[Pat]) {
        match &node.kind {
            PatKind::Or(alternatives) => {
                for (index, alt) in alternatives.iter().enumerate() {
                    let mut before = earlier.to_vec();
                    if index > 0 {
                        let prefix = PatKind::Or(alternatives[..index].to_vec());
                        before.push(wrap(Pat {
                            kind: prefix,
                            span: node.span,
                        }));
                    }
                    self.found.push(Alternative {
                        span: alt.span,
                        query: wrap(alt.clone()),
                        before: before.clone(),
                    });
                    self.visit(alt, wrap, &before);
                }
            }
            PatKind::Ctor(ctor, fields) => {
                for index in 0..fields.len() {
                    let inner = |p: Pat| {
                        let mut fields = fields.clone();
                        fields[index] = p;
                        wrap(Pat::ctor(ctor.clone(), fields, node.span))
                    };
                    self.visit(&fields[index], &inner, earlier);
                }
            }
            PatKind::Wild | PatKind::Bind(_) => {}
        }
    }
}

/// `pat` with the binding `binding` replaced by `with`.
fn replace_binding(pat: &Pat, binding: usize, with: &Pat) -> Pat {
    match &pat.kind {
        PatKind::Bind(b) if *b == binding => with.clone(),
        PatKind::Ctor(ctor, fields) => Pat::ctor(
            ctor.clone(),
            fields
                .iter()
                .map(|f| replace_binding(f, binding, with))
                .collect(),
            pat.span,
        ),
        // A `|` binds nothing.
        PatKind::Or(_) | PatKind::Wild | PatKind::Bind(_) => pat.clone(),
    }
}

/// A `str` literal as written in source.
fn quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}
