//! What the usefulness matrix says about the arms of one `match`
//! (RFC-0008 §4.4 #2–#3): unreachable arms and `|` alternatives, the type
//! of a binding at a `T | None` position, and the missing patterns of a
//! non-exhaustive `match`.

use typhoon_diag::{Diagnostic, Label, Span};

use super::patterns::{ArmPattern, Ctor, Pat, PatKind};
use super::usefulness::{
    Checked, MAX_WORK, PatId, RowIndex, Usefulness, Witness, ctor_fields, text_words, words_of,
};
use crate::check::Checker;
use crate::types::{TypeId, TypeTable, VariantShape};

/// How many missing patterns a diagnostic lists before `, and more`.
const LISTED_WITNESSES: usize = 3;

/// The words `diag` takes: those of its text, and those of it and each of
/// its labels and footers, as allocated, which may be more than they hold.
/// The checks of a `match` pay for each diagnostic they make, so that the
/// many arms of one cannot repeat a long name in as many diagnostics as
/// they like.
pub(super) fn diagnostic_words(diag: &Diagnostic) -> usize {
    let labels = diag.labels.iter().map(|l| &l.message);
    let footers = diag.code.iter().chain(&diag.notes).chain(&diag.help);
    let text: usize = labels.chain(footers).map(|text| text.capacity()).sum();
    words_of::<Diagnostic>()
        + diag.labels.capacity() * words_of::<Label>()
        + (diag.notes.capacity() + diag.help.capacity()) * words_of::<String>()
        + text_words(diag.message.capacity() + text)
}

impl Checker<'_> {
    /// Finds, into `found`, `arm`, interned as `id`, when no value reaches
    /// it past the arms `usefulness` holds, the first catch-all among them
    /// being `catch_all`, or else each `|` alternative in it that no value
    /// reaches.
    pub(crate) fn find_unreachable(
        &self,
        usefulness: &mut Usefulness,
        catch_all: Option<&ArmPattern>,
        (arm, id): (&ArmPattern, PatId),
        ty: TypeId,
        found: &mut Vec<Diagnostic>,
    ) -> Checked<()> {
        if !usefulness.useful(&self.types, id, ty, &mut [])? {
            let diag = self.unreachable_arm(catch_all, arm, ty);
            usefulness.charge(diagnostic_words(&diag))?;
            found.push(diag);
            return Ok(());
        }
        if !has_or(&arm.pat) {
            return Ok(());
        }
        let mut walk = ArmWalk {
            usefulness,
            types: &self.types,
            ty,
            path: Vec::new(),
            levels: Vec::new(),
        };
        walk.alternatives(&arm.pat, id, found)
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
        let item_noun = self.types.enum_info(id).kind.item_noun();
        diag.with_help(format!(
            "the earlier arm binds a variable named `{name}` instead of matching a {item_noun}; \
             did you mean `{enum_name}.{name}`?"
        ))
    }

    /// The type of each binding of `arm`, interned as `root`: the `T` of a
    /// binding at a `T | None` position where `None` cannot reach the arm
    /// past the arms `usefulness` holds, its position's type otherwise
    /// (RFC-0008 §4.4 #2).
    pub(crate) fn binding_types(
        &self,
        usefulness: &mut Usefulness,
        (arm, root): (&ArmPattern, PatId),
        ty: TypeId,
    ) -> Checked<Vec<TypeId>> {
        let mut types: Vec<TypeId> = arm.bindings.iter().map(|binding| binding.ty).collect();
        // When no earlier arm can match what the arm matches, none can
        // match it with `None` at a binding either.
        if !types.iter().any(|&t| self.types.as_optional(t).is_some())
            || !usefulness.meets_any(root)?
        {
            return Ok(types);
        }
        let none = usefulness.ctor_pat(&Ctor::None, &[])?;
        let mut walk = ArmWalk {
            usefulness,
            types: &self.types,
            ty,
            path: Vec::new(),
            levels: Vec::new(),
        };
        walk.bindings(&arm.pat, root, none, &mut types)?;
        Ok(types)
    }

    /// The error of a `match` whose arms, which `usefulness` holds, leave
    /// some value of `ty` unmatched, listing what is missing.
    pub(crate) fn non_exhaustive(
        &self,
        usefulness: &mut Usefulness,
        ty: TypeId,
        at: Span,
    ) -> Checked<Option<Diagnostic>> {
        let wild = usefulness.intern(&Pat::wild(at))?;
        if !usefulness.useful(&self.types, wild, ty, &mut [])? {
            return Ok(None);
        }
        let found = usefulness.witnesses(&self.types, ty, LISTED_WITNESSES + 1)?;
        let shown: Vec<String> = found
            .iter()
            .take(LISTED_WITNESSES)
            .map(|w| format!("`{}`", self.render_witness(usefulness, w, ty)))
            .collect();
        let label = match found.len() {
            1 => format!("missing pattern: {}", shown.join(", ")),
            n if n > LISTED_WITNESSES => {
                format!("missing patterns: {}, and more", shown.join(", "))
            }
            _ => format!("missing patterns: {}", shown.join(", ")),
        };
        let diag = Diagnostic::error("non-exhaustive match")
            .with_label(at, label)
            .with_help("add arms for the missing cases, or add a `_ => { ... }` arm");
        usefulness.charge(diagnostic_words(&diag))?;
        Ok(Some(diag))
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
    fn render_witness(&self, usefulness: &Usefulness, w: &Witness, ty: TypeId) -> String {
        let Witness::Ctor(id, fields) = w else {
            return "_".to_string();
        };
        let Some(ctor) = usefulness.ctor_of(*id) else {
            return "_".to_string();
        };
        let field_tys = ctor_fields(&self.types, ctor, ty);
        let field = |i: usize| match (fields.get(i), field_tys.get(i)) {
            (Some(field), Some(ty)) => self.render_witness(usefulness, field, ty),
            (None, _) | (_, None) => "_".to_string(),
        };
        match ctor {
            Ctor::Variant(tag) => self.render_variant(usefulness, ty, *tag, fields),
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
    fn render_variant(
        &self,
        usefulness: &Usefulness,
        ty: TypeId,
        tag: u32,
        fields: &[Witness],
    ) -> String {
        let Some(id) = self.types.enum_of(ty) else {
            return "_".to_string();
        };
        let info = self.types.enum_info(id);
        let Some(variant) = info.variants.get(tag as usize) else {
            return "_".to_string();
        };
        let path = format!("{}.{}", self.enum_display(id), variant.name);
        let field_tys = ctor_fields(&self.types, &Ctor::Variant(tag), ty);
        let field = |i: usize| match (fields.get(i), field_tys.get(i)) {
            (Some(field), Some(ty)) => self.render_witness(usefulness, field, ty),
            (None, _) | (_, None) => "_".to_string(),
        };
        match &variant.shape {
            VariantShape::Unit => path,
            VariantShape::Tuple(_) => {
                let items: Vec<String> = (0..fields.len()).map(field).collect();
                format!("{path}({})", items.join(", "))
            }
            VariantShape::Named(named) => {
                let listed: Vec<String> = (0..fields.len())
                    .filter(|&i| matches!(fields.get(i), Some(Witness::Ctor(..))))
                    .filter_map(|i| Some(format!("{}={}", named.get(i)?.name, field(i))))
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

/// A walk down the pattern of one arm that asks the matrix about each
/// part it meets: of each `|` alternative, whether a value reaches it past
/// the earlier arms, the alternatives before it in its `|`, and those
/// before the alternatives around it; of each binding at a `T | None`
/// position, whether `None` reaches it. Each question is asked as the walk
/// meets it, of the arm's pattern with the part in place, built from the
/// interned parts of the arm, so a long `|` costs no copy of the
/// alternatives before each one.
struct ArmWalk<'a> {
    usefulness: &'a mut Usefulness,
    types: &'a TypeTable,
    ty: TypeId,
    /// The constructors from the top of the pattern down to the walk, each
    /// with the index of the field the walk is in. A `|` on the way stands
    /// for the alternative the walk is in.
    path: Vec<(PatId, usize)>,
    /// For each `|` the walk is in, outermost first: the arm's pattern
    /// narrowed to each of its alternatives before the walk's.
    levels: Vec<RowIndex>,
}

impl ArmWalk<'_> {
    /// Finds, into `found`, the alternatives of the `|`s in `pat`, interned
    /// as `id`, that no value reaches.
    fn alternatives(&mut self, pat: &Pat, id: PatId, found: &mut Vec<Diagnostic>) -> Checked<()> {
        match &pat.kind {
            PatKind::Or(alternatives) => self.alternatives_of_or(alternatives, id, found),
            PatKind::Ctor(_, fields) => {
                let mut items = self.usefulness.parts(id);
                for (index, field) in fields.iter().enumerate() {
                    let Some((item, next)) = self.usefulness.split(items) else {
                        break;
                    };
                    items = next;
                    if !has_or(field) {
                        continue;
                    }
                    self.path.push((id, index));
                    let walked = self.alternatives(field, item, found);
                    self.path.pop();
                    walked?;
                }
                Ok(())
            }
            PatKind::Wild | PatKind::Bind(_) => Ok(()),
        }
    }

    /// The alternatives of one `|`, interned as `id`: each against the
    /// earlier ones, here and in the `|`s around it, then the `|`s inside
    /// it.
    fn alternatives_of_or(
        &mut self,
        alternatives: &[Pat],
        id: PatId,
        found: &mut Vec<Diagnostic>,
    ) -> Checked<()> {
        let level = self.usefulness.row_index();
        self.levels.push(level);
        let mut items = self.usefulness.parts(id);
        for alternative in alternatives {
            let Some((item, next)) = self.usefulness.split(items) else {
                break;
            };
            items = next;
            let query = self.wrap(item)?;
            if self
                .usefulness
                .useful(self.types, query, self.ty, &mut self.levels)?
            {
                self.alternatives(alternative, item, found)?;
            } else {
                let diag = Diagnostic::error("unreachable pattern in `|`").with_label(
                    alternative.span,
                    "this pattern is already covered by an earlier pattern",
                );
                self.usefulness.charge(diagnostic_words(&diag))?;
                found.push(diag);
            }
            if let Some(level) = self.levels.last_mut() {
                self.usefulness.index_row(level, query)?;
            }
        }
        self.levels.pop();
        Ok(())
    }

    /// Narrows, in `types`, each binding in `pat`, interned as `id`, at a
    /// `T | None` position where the arm's pattern with `none` in its place
    /// matches nothing the earlier arms leave.
    fn bindings(&mut self, pat: &Pat, id: PatId, none: PatId, types: &mut [TypeId]) -> Checked<()> {
        match &pat.kind {
            PatKind::Bind(binding) => {
                let Some(slot) = types.get_mut(*binding) else {
                    return Ok(());
                };
                let Some(inner) = self.types.as_optional(*slot) else {
                    return Ok(());
                };
                let query = self.wrap(none)?;
                if !self
                    .usefulness
                    .useful(self.types, query, self.ty, &mut [])?
                {
                    *slot = inner;
                }
                Ok(())
            }
            PatKind::Ctor(_, fields) => {
                let mut items = self.usefulness.parts(id);
                for (index, field) in fields.iter().enumerate() {
                    let Some((item, next)) = self.usefulness.split(items) else {
                        break;
                    };
                    items = next;
                    self.path.push((id, index));
                    let walked = self.bindings(field, item, none, types);
                    self.path.pop();
                    walked?;
                }
                Ok(())
            }
            // A `|` binds nothing.
            PatKind::Or(_) | PatKind::Wild => Ok(()),
        }
    }

    /// The arm's pattern with `pat` where the walk is.
    fn wrap(&mut self, pat: PatId) -> Checked<PatId> {
        let mut pat = pat;
        for &(node, index) in self.path.iter().rev() {
            pat = self.usefulness.with_field(node, index, pat)?;
        }
        Ok(pat)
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
