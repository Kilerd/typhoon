//! What the usefulness matrix says about the arms of one `match`
//! (RFC-0008 §4.4 #2–#3): unreachable arms and `|` alternatives, the type
//! of a binding at a `T | None` position, and the missing patterns of a
//! non-exhaustive `match`.

use std::rc::Rc;

use typhoon_diag::{Diagnostic, Span};

use super::patterns::{ArmPattern, Ctor, Pat, PatKind};
use super::usefulness::{Checked, MAX_WORK, PatId, RowIndex, Usefulness, Witness, ctor_fields};
use crate::check::Checker;
use crate::types::{TypeId, TypeTable, VariantShape};

/// How many missing patterns a diagnostic lists before `, and more`.
const LISTED_WITNESSES: usize = 3;

impl Checker<'_> {
    /// Reports `arm` when no value reaches it past the arms `usefulness`
    /// holds, the first catch-all among them being `catch_all`, or else
    /// each `|` alternative in it that no value reaches; whether anything
    /// was reported.
    pub(crate) fn report_unreachable(
        &mut self,
        usefulness: &mut Usefulness,
        catch_all: Option<&ArmPattern>,
        arm: &ArmPattern,
        ty: TypeId,
    ) -> Checked<bool> {
        let id = usefulness.intern(&arm.pat);
        if !usefulness.useful(&self.types, id, ty, &mut [])? {
            let diag = self.unreachable_arm(catch_all, arm, ty);
            self.error(diag);
            return Ok(true);
        }
        if !has_or(&arm.pat) {
            return Ok(false);
        }
        let mut walk = AlternativeWalk {
            usefulness,
            types: &self.types,
            ty,
            path: Vec::new(),
            levels: Vec::new(),
            unreachable: Vec::new(),
        };
        walk.visit(&arm.pat)?;
        let reported = walk.unreachable;
        for &span in &reported {
            self.error(Diagnostic::error("unreachable pattern in `|`").with_label(
                span,
                "this pattern is already covered by an earlier pattern",
            ));
        }
        Ok(!reported.is_empty())
    }

    /// The diagnostic of `arm`, which no value reaches past the earlier
    /// arms: when one of them is a catch-all, the first, `catch_all`, is
    /// labelled, and a catch-all binding named like a variant of the
    /// subject's enum gets a hint.
    fn unreachable_arm(
        &self,
        catch_all: Option<&ArmPattern>,
        arm: &ArmPattern,
        ty: TypeId,
    ) -> Diagnostic {
        let mut diag = Diagnostic::error("unreachable match arm").with_label(
            arm.pat.span,
            "this pattern is already covered by earlier arms",
        );
        let Some(catch_all) = catch_all else {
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
        let Some(id) = self
            .types
            .enum_of(ty)
            .filter(|&id| self.types.variant_index(id, name).is_some())
        else {
            return diag;
        };
        let enum_name = self.enum_display(id);
        diag.with_help(format!(
            "the earlier arm binds a variable named `{name}` instead of matching a variant; \
             did you mean `{enum_name}.{name}`?"
        ))
    }

    /// The type of each binding of `arm`: the `T` of a binding at a
    /// `T | None` position where `None` cannot reach the arm past the arms
    /// `usefulness` holds, its position's type otherwise (RFC-0008 §4.4 #2).
    pub(crate) fn binding_types(
        &self,
        usefulness: &mut Usefulness,
        arm: &ArmPattern,
        ty: TypeId,
    ) -> Checked<Vec<TypeId>> {
        (0..arm.bindings.len())
            .map(|binding| {
                let declared = arm.bindings[binding].ty;
                let Some(inner) = self.types.as_optional(declared) else {
                    return Ok(declared);
                };
                let none = Pat::ctor(Ctor::None, Vec::new(), arm.pat.span);
                let query = usefulness.intern(&replace_binding(&arm.pat, binding, &none));
                Ok(if usefulness.useful(&self.types, query, ty, &mut [])? {
                    declared
                } else {
                    inner
                })
            })
            .collect()
    }

    /// Reports a `match` whose arms, which `usefulness` holds, leave some
    /// value of `ty` unmatched, listing what is missing; whether it was
    /// reported.
    pub(crate) fn report_non_exhaustive(
        &mut self,
        usefulness: &mut Usefulness,
        ty: TypeId,
        at: Span,
    ) -> Checked<bool> {
        let wild = usefulness.intern(&Pat::wild(at));
        if !usefulness.useful(&self.types, wild, ty, &mut [])? {
            return Ok(false);
        }
        let found = usefulness.witnesses(&self.types, ty, LISTED_WITNESSES + 1)?;
        let shown: Vec<String> = found
            .iter()
            .take(LISTED_WITNESSES)
            .map(|w| format!("`{}`", self.render_witness(w, ty)))
            .collect();
        let label = match found.len() {
            1 => format!("missing pattern: {}", shown.join(", ")),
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
        Ok(true)
    }

    /// Reports a `match` whose checks would take more than [`MAX_WORK`]:
    /// whether it is exhaustive, and whether its later arms are reachable,
    /// is not known, so nothing is guessed (RFC-0008 §4.4 #3).
    pub(crate) fn report_too_complex(&mut self, at: Span) {
        self.error(
            Diagnostic::error("this `match` is too complex to check")
                .with_label(
                    at,
                    format!("checking it would exceed the limit of {MAX_WORK} steps"),
                )
                .with_help("split it into smaller matches, or match on fewer fields at once"),
        );
    }

    /// A missing value of type `ty` as a pattern reads.
    fn render_witness(&self, w: &Witness, ty: TypeId) -> String {
        let Witness::Ctor(ctor, fields) = w else {
            return "_".to_string();
        };
        let field_tys = ctor_fields(&self.types, ctor, ty);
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
        let Some(variant) = info.variants.get(tag as usize) else {
            return "_".to_string();
        };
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

/// The walk over the `|`s of one arm's pattern, left to right, that asks of
/// each alternative whether a value reaches it past the earlier arms, the
/// alternatives before it in its `|`, and those before the alternatives
/// around it. Each question is asked as the walk meets it, against rows
/// that share the arm's interned parts, so a long `|` costs no copy of the
/// alternatives before each one.
struct AlternativeWalk<'a> {
    usefulness: &'a mut Usefulness,
    types: &'a TypeTable,
    ty: TypeId,
    /// The constructors from the top of the pattern down to the walk: each
    /// with its fields and the index of the field the walk is in. A `|` on
    /// the way stands for the alternative the walk is in.
    path: Vec<(Ctor, Rc<[PatId]>, usize)>,
    /// For each `|` the walk is in, outermost first: the arm's pattern
    /// narrowed to each of its alternatives before the walk's.
    levels: Vec<RowIndex>,
    unreachable: Vec<Span>,
}

impl AlternativeWalk<'_> {
    fn visit(&mut self, pat: &Pat) -> Checked<()> {
        match &pat.kind {
            PatKind::Or(alternatives) => self.visit_or(alternatives)?,
            PatKind::Ctor(ctor, fields) => {
                let ids: Rc<[PatId]> = fields.iter().map(|f| self.usefulness.intern(f)).collect();
                for (index, field) in fields.iter().enumerate() {
                    if !has_or(field) {
                        continue;
                    }
                    self.path.push((ctor.clone(), Rc::clone(&ids), index));
                    self.visit(field)?;
                    self.path.pop();
                }
            }
            PatKind::Wild | PatKind::Bind(_) => {}
        }
        Ok(())
    }

    /// The alternatives of one `|`: each against the earlier ones, here and
    /// in the `|`s around it, then the `|`s inside it.
    fn visit_or(&mut self, alternatives: &[Pat]) -> Checked<()> {
        self.levels.push(RowIndex::default());
        for alternative in alternatives {
            let id = self.usefulness.intern(alternative);
            let query = self.wrap(id);
            if self
                .usefulness
                .useful(self.types, query, self.ty, &mut self.levels)?
            {
                self.visit(alternative)?;
            } else {
                self.unreachable.push(alternative.span);
            }
            if let Some(level) = self.levels.last_mut() {
                self.usefulness.index_row(level, query)?;
            }
        }
        self.levels.pop();
        Ok(())
    }

    /// The arm's pattern with `pat` where the walk is.
    fn wrap(&mut self, pat: PatId) -> PatId {
        let mut pat = pat;
        for level in (0..self.path.len()).rev() {
            let (ctor, fields) = {
                let (ctor, ids, index) = &self.path[level];
                let mut fields = ids.to_vec();
                fields[*index] = pat;
                (ctor.clone(), fields)
            };
            pat = self.usefulness.ctor_pat(&ctor, &fields);
        }
        pat
    }
}

/// Whether `pat` holds a `|`.
fn has_or(pat: &Pat) -> bool {
    match &pat.kind {
        PatKind::Or(_) => true,
        PatKind::Ctor(_, fields) => fields.iter().any(has_or),
        PatKind::Wild | PatKind::Bind(_) => false,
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

/// A `str` literal as written in source, with the escapes the lexer reads:
/// `\0` and the other control characters escaped too.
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
            '\0' => out.push_str("\\0"),
            c if c.is_control() => out.push_str(&format!("\\u{{{:x}}}", u32::from(c))),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
