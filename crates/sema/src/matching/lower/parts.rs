//! The parts of a `match` subject (RFC-0008 §4.8 #2): the subject itself,
//! and each field of a constructor at a part.
//!
//! The wasm backend copies a value into fresh locals each time it reads a
//! field of it or tests which constructor built it, and keeps those locals
//! to the end of the function. Read arm by arm, a part every arm tests
//! would take locals in proportion to the arms, and the parts of a deeply
//! nested pattern, in proportion to the square of its depth. So a part, or
//! the tag that tells its constructors apart, that is read more than once
//! is read once, into a hidden local, before the arms. It is read there
//! under the test of each constructor on the way to it, as the arms read
//! it, so never where it holds no value.

use std::collections::{HashMap, HashSet};

use super::super::patterns::{Ctor, Pat, PatKind};
use super::ArmLowering;
use crate::check::Checker;
use crate::hir;
use crate::protocols::build::{expr, int, int_cmp, local, not};
use crate::types::TypeId;

/// A part, by index: the subject first, and a field after the part it is
/// a field of.
pub(super) type PartId = usize;

/// The subject.
pub(super) const SUBJECT: PartId = 0;

/// A part, and how the arms read it.
struct Part {
    ty: TypeId,
    /// Its fields that are read: the constructor, the index and the part,
    /// in the order first read.
    fields: Vec<(Ctor, usize, PartId)>,
    /// How many times the arms read its value: for a literal, for a
    /// binding, or for a field.
    reads: usize,
    /// How many times the arms test which constructor built it.
    tests: usize,
    /// Its value as the arms read it: a hidden local, or the read of a
    /// field of the part it belongs to.
    value: hir::Expr,
    /// The hidden local holding its tag, when that is read before the arms.
    tag: Option<hir::Expr>,
}

/// The parts the arms of a `match` read.
pub(super) struct Parts {
    parts: Vec<Part>,
    ids: HashMap<(PartId, Ctor, usize), PartId>,
}

/// What is read before the arms at a part.
#[derive(Clone, Copy, Default)]
struct Hoist {
    /// Its value.
    value: bool,
    /// Its tag.
    tag: bool,
    /// Its value, its tag, or something below it.
    any: bool,
    /// How many times its value is read, once that is decided below it.
    reads: usize,
}

/// Per-`match` counters for hoisted `match.tag` locals of each type so two
/// hoisted tags within the same `match` never alias while sequential `match`es
/// at the same depth reuse the same slots.
#[derive(Default)]
struct TagSlots {
    int: usize,
    bool_: usize,
}

impl TagSlots {
    fn next(&mut self, ty: TypeId) -> usize {
        let counter = if ty == TypeId::INT {
            &mut self.int
        } else {
            &mut self.bool_
        };
        let slot = *counter;
        *counter += 1;
        slot
    }
}

/// How the constructors of a type are told apart.
enum Tag {
    /// By the tag of an enum.
    Variant,
    /// Whether a `Result` is `Ok`.
    Result,
    /// Whether a `T | None` is present.
    Optional,
}

impl Parts {
    /// The value of the part `at`, as the arms read it.
    pub(super) fn value(&self, at: PartId) -> &hir::Expr {
        &self.parts[at].value
    }

    pub(super) fn ty(&self, at: PartId) -> TypeId {
        self.parts[at].ty
    }
}

impl Checker<'_> {
    /// The parts of `subject` that the tests of `arms` (all but the last)
    /// and their bindings read, and how often.
    pub(super) fn count_parts(&self, subject: &hir::Expr, arms: &[ArmLowering]) -> Parts {
        let mut parts = Parts {
            parts: vec![Part {
                ty: subject.ty,
                fields: Vec::new(),
                reads: 0,
                tests: 0,
                value: subject.clone(),
                tag: None,
            }],
            ids: HashMap::new(),
        };
        let last = arms.len().saturating_sub(1);
        for (index, arm) in arms.iter().enumerate() {
            if index != last {
                self.count_test(&mut parts, &arm.pat, SUBJECT);
            }
            self.count_binds(&mut parts, &arm.pat, SUBJECT);
        }
        parts
    }

    /// The statements that read, before the arms, every part and tag read
    /// more than once.
    pub(super) fn hoist_parts(&mut self, parts: &mut Parts) -> Vec<hir::Stmt> {
        let plan = self.plan(parts);
        let mut stmts = Vec::new();
        let mut tag_slots = TagSlots::default();
        self.hoist(parts, &plan, SUBJECT, &mut tag_slots, &mut stmts);
        stmts
    }

    /// The part that is field `index`, of type `ty`, of the `ctor` at `at`.
    pub(super) fn field_part(
        &self,
        parts: &mut Parts,
        at: PartId,
        ctor: &Ctor,
        index: usize,
        ty: TypeId,
    ) -> PartId {
        let key = (at, ctor.clone(), index);
        if let Some(&id) = parts.ids.get(&key) {
            return id;
        }
        let id = parts.parts.len();
        let value = self.ctor_field(ctor, parts.value(at), index, ty);
        parts.parts.push(Part {
            ty,
            fields: Vec::new(),
            reads: 0,
            tests: 0,
            value,
            tag: None,
        });
        parts.parts[at].fields.push((ctor.clone(), index, id));
        parts.ids.insert(key, id);
        id
    }

    /// The test that the part `at` was built by `ctor`: on its tag, when
    /// that was read before the arms. `None` when its type has no other
    /// constructor.
    pub(super) fn part_test(&self, parts: &Parts, ctor: &Ctor, at: PartId) -> Option<hir::Expr> {
        let Some(tag) = &parts.parts[at].tag else {
            return self.ctor_test(ctor, parts.value(at));
        };
        let tag = tag.clone();
        match ctor {
            Ctor::Variant(n) => {
                let span = tag.span;
                Some(int_cmp(hir::CmpOp::Eq, tag, int(i64::from(*n), span)))
            }
            Ctor::Result(hir::Variant::Ok) | Ctor::Present => Some(tag),
            Ctor::Result(hir::Variant::Err) | Ctor::None => Some(not(tag)),
            // Told apart by their values, which have no tag.
            Ctor::Bool(_) | Ctor::Int(_) | Ctor::Str(_) | Ctor::Tuple => {
                self.ctor_test(ctor, parts.value(at))
            }
        }
    }

    fn count_test(&self, parts: &mut Parts, pat: &Pat, at: PartId) {
        let ty = parts.ty(at);
        match &pat.kind {
            PatKind::Wild | PatKind::Bind(_) => {}
            PatKind::Or(alternatives) => {
                // A `|` with an alternative that tests nothing is no test.
                if alternatives.iter().all(|alt| self.tests_anything(alt, ty)) {
                    for alt in alternatives {
                        self.count_test(parts, alt, at);
                    }
                }
            }
            PatKind::Ctor(ctor, fields) => {
                match ctor {
                    Ctor::Bool(_) | Ctor::Int(_) | Ctor::Str(_) => parts.parts[at].reads += 1,
                    Ctor::Variant(_) | Ctor::Result(_) | Ctor::None | Ctor::Present => {
                        if self.tag(ty).is_some() {
                            parts.parts[at].tests += 1;
                        }
                    }
                    Ctor::Tuple => {}
                }
                let field_tys = self.ctor_field_types(ctor, ty);
                for (index, (field, &field_ty)) in fields.iter().zip(&field_tys).enumerate() {
                    if self.tests_anything(field, field_ty) {
                        let part = self.field_part(parts, at, ctor, index, field_ty);
                        self.count_test(parts, field, part);
                    }
                }
            }
        }
    }

    fn count_binds(&self, parts: &mut Parts, pat: &Pat, at: PartId) {
        match &pat.kind {
            PatKind::Bind(_) => parts.parts[at].reads += 1,
            PatKind::Ctor(ctor, fields) => {
                let field_tys = self.ctor_field_types(ctor, parts.ty(at));
                for (index, (field, &field_ty)) in fields.iter().zip(&field_tys).enumerate() {
                    if matches!(field.kind, PatKind::Bind(_) | PatKind::Ctor(..)) {
                        let part = self.field_part(parts, at, ctor, index, field_ty);
                        self.count_binds(parts, field, part);
                    }
                }
            }
            // A `|` binds nothing.
            PatKind::Wild | PatKind::Or(_) => {}
        }
    }

    /// Whether `pat` tests anything about a value of type `ty`.
    fn tests_anything(&self, pat: &Pat, ty: TypeId) -> bool {
        match &pat.kind {
            PatKind::Wild | PatKind::Bind(_) => false,
            PatKind::Or(alternatives) => {
                alternatives.iter().all(|alt| self.tests_anything(alt, ty))
            }
            PatKind::Ctor(ctor, fields) => {
                let own = match ctor {
                    Ctor::Bool(_) | Ctor::Int(_) | Ctor::Str(_) => true,
                    Ctor::Variant(_) | Ctor::Result(_) | Ctor::None | Ctor::Present => {
                        self.tag(ty).is_some()
                    }
                    Ctor::Tuple => false,
                };
                let field_tys = self.ctor_field_types(ctor, ty);
                own || fields
                    .iter()
                    .zip(field_tys)
                    .any(|(field, field_ty)| self.tests_anything(field, field_ty))
            }
        }
    }

    /// How the constructors of `ty` are told apart; `None` when it has one,
    /// or is told apart by value.
    fn tag(&self, ty: TypeId) -> Option<Tag> {
        // An enum that may be `None` is first a `T | None`.
        if self.types.as_optional(ty).is_some() {
            return Some(Tag::Optional);
        }
        if self.types.as_result(ty).is_some() {
            return Some(Tag::Result);
        }
        let id = self.types.enum_of(ty)?;
        (self.types.enum_info(id).variants.len() > 1).then_some(Tag::Variant)
    }

    /// The tag of `value`: what [`Checker::part_test`] tests.
    fn tag_of(&self, value: &hir::Expr) -> Option<hir::Expr> {
        let span = value.span;
        let boxed = Box::new(value.clone());
        let kind = match self.tag(value.ty)? {
            Tag::Variant => {
                return Some(expr(hir::ExprKind::EnumTag(boxed), TypeId::INT, span));
            }
            Tag::Result => hir::ExprKind::IsVariant {
                value: boxed,
                variant: hir::Variant::Ok,
                negated: false,
            },
            Tag::Optional => hir::ExprKind::IsNone {
                value: boxed,
                negated: true,
            },
        };
        Some(expr(kind, TypeId::BOOL, span))
    }

    /// What to read before the arms: a value or a tag read more than once,
    /// counting, for a part, one read for each field and the tag read
    /// before the arms, and one test for each constructor whose fields are
    /// read before the arms. Fields come after their parts, so they are
    /// decided first.
    fn plan(&self, parts: &Parts) -> Vec<Hoist> {
        let mut plan = vec![Hoist::default(); parts.parts.len()];
        for at in (0..parts.parts.len()).rev() {
            let part = &parts.parts[at];
            let mut reads = part.reads;
            let mut guards = HashSet::new();
            for (ctor, _, field) in &part.fields {
                let below = plan[*field];
                reads += if below.value { 1 } else { below.reads };
                if below.any {
                    guards.insert(ctor);
                }
            }
            let tagged = self.tag(part.ty).is_some();
            let tests = part.tests + if tagged { guards.len() } else { 0 };
            let tag = tagged && tests >= 2;
            reads += if tag { 1 } else { tests };
            let value = at != SUBJECT && reads >= 2;
            plan[at] = Hoist {
                value,
                tag,
                any: value || tag || !guards.is_empty(),
                reads,
            };
        }
        plan
    }

    /// Reads, into `out`, what `plan` reads before the arms at `at` and
    /// below, and sets the value each part below `at` is read as.
    fn hoist(
        &mut self,
        parts: &mut Parts,
        plan: &[Hoist],
        at: PartId,
        tag_slots: &mut TagSlots,
        out: &mut Vec<hir::Stmt>,
    ) {
        let span = parts.value(at).span;
        if plan[at].tag
            && let Some(tag) = self.tag_of(parts.value(at))
        {
            let ty = tag.ty;
            let slot = tag_slots.next(ty);
            let id = self.match_tag_local(ty, slot, span);
            out.push(hir::Stmt::Assign {
                local: id,
                value: tag,
            });
            parts.parts[at].tag = Some(local(id, ty, span));
        }
        // The fields of one constructor are read under one test of it.
        let mut groups: Vec<(Ctor, Vec<(usize, PartId)>)> = Vec::new();
        let mut group_of = HashMap::new();
        for (ctor, index, field) in &parts.parts[at].fields {
            let group = *group_of.entry(ctor).or_insert_with(|| {
                groups.push((ctor.clone(), Vec::new()));
                groups.len() - 1
            });
            groups[group].1.push((*index, *field));
        }
        for (ctor, fields) in groups {
            let mut stmts = Vec::new();
            for (index, field) in fields {
                let ty = parts.ty(field);
                let read = self.ctor_field(&ctor, parts.value(at), index, ty);
                parts.parts[field].value = if plan[field].value {
                    let id = self.declare_match_local("match.part", ty, span);
                    stmts.push(hir::Stmt::Assign {
                        local: id,
                        value: read,
                    });
                    local(id, ty, span)
                } else {
                    read
                };
                self.hoist(parts, plan, field, tag_slots, &mut stmts);
            }
            if stmts.is_empty() {
                continue;
            }
            match self.part_test(parts, &ctor, at) {
                Some(cond) => out.push(hir::Stmt::If {
                    cond,
                    then: hir::Block { stmts },
                    else_: None,
                }),
                None => out.extend(stmts),
            }
        }
    }
}
