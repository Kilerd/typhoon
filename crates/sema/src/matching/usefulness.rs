//! Maranget's usefulness algorithm (RFC-0008 §4.4 #3): one pattern matrix
//! answers exhaustiveness, reachability, the narrowing of a binding at a
//! `T | None` position, and the missing patterns a diagnostic lists.
//!
//! A row is a vector of patterns, one per column; each column has a type,
//! which gives the constructors that can occur in it. `useful(P, q)` holds
//! when some value matches `q` but no row of `P`.

use typhoon_diag::{FileId, Span};

use super::patterns::{Ctor, Pat, PatKind};
use crate::types::{Type, TypeId, TypeTable};

/// The wildcard that specialization fills new columns with.
pub(crate) static WILD: Pat = Pat {
    kind: PatKind::Wild,
    span: Span {
        file: FileId::DUMMY,
        start: 0,
        end: 0,
    },
};

/// One row of a pattern matrix.
pub(crate) type Row<'p> = Vec<&'p Pat>;

/// A missing value found by [`Matrix::witnesses`]: a constructor, or a
/// wildcard standing for any value.
#[derive(Debug, Clone)]
pub(crate) enum Witness {
    /// Any value.
    Wild,
    /// A constructor, with a witness per field.
    Ctor(Ctor, Vec<Witness>),
}

/// The constructors a type's values are told apart by.
enum Domain {
    /// Finitely many, in the order witnesses list them: enum variants by
    /// tag, `False` before `True`, `None` before the present state, `Ok`
    /// before `Err`.
    Finite(Vec<Ctor>),
    /// Infinitely many (`int`, `str`), or none a pattern names (`float`, a
    /// struct, a list): only a wildcard covers every value.
    Infinite,
}

/// The usefulness algorithm over the types of one program.
pub(crate) struct Matrix<'t> {
    pub(crate) types: &'t TypeTable,
}

impl Matrix<'_> {
    /// Whether some value of the column types `tys` matches `q` and no row
    /// of `rows`.
    pub(crate) fn useful(&self, rows: &[Row<'_>], q: &[&Pat], tys: &[TypeId]) -> bool {
        let Some((&head, rest)) = q.split_first() else {
            return rows.is_empty();
        };
        let ty = tys[0];
        match &head.kind {
            PatKind::Or(alternatives) => alternatives.iter().any(|alt| {
                let q: Row<'_> = std::iter::once(alt).chain(rest.iter().copied()).collect();
                self.useful(rows, &q, tys)
            }),
            PatKind::Ctor(ctor, fields) => {
                let (rows, tys) = self.specialize(rows, ctor, ty, tys);
                let q: Row<'_> = fields.iter().chain(rest.iter().copied()).collect();
                self.useful(&rows, &q, &tys)
            }
            PatKind::Wild | PatKind::Bind(_) => match self.complete_heads(rows, ty) {
                Some(ctors) => ctors.iter().any(|ctor| {
                    let (rows, tys) = self.specialize(rows, ctor, ty, tys);
                    let arity = tys.len() + 1 - q.len();
                    let q: Row<'_> = std::iter::repeat_n(&WILD, arity)
                        .chain(rest.iter().copied())
                        .collect();
                    self.useful(&rows, &q, &tys)
                }),
                None => self.useful(&default_rows(rows), rest, &tys[1..]),
            },
        }
    }

    /// Up to `limit` value vectors of the column types `tys` that no row of
    /// `rows` matches, found depth-first with constructors in domain order.
    /// Every constructor of an incomplete finite column that no row names
    /// is its own witness; the values of an `int` or `str` column that no
    /// row names make one wildcard witness.
    pub(crate) fn witnesses(
        &self,
        rows: &[Row<'_>],
        tys: &[TypeId],
        limit: usize,
    ) -> Vec<Vec<Witness>> {
        let Some((&ty, rest)) = tys.split_first() else {
            return if rows.is_empty() {
                vec![Vec::new()]
            } else {
                Vec::new()
            };
        };
        let rows = expand_or_heads(rows);
        let heads = head_ctors(&rows);
        let mut out: Vec<Vec<Witness>> = Vec::new();
        // The witnesses below the rows with a wildcard head, shared by every
        // constructor no row names.
        let mut defaults: Option<Vec<Vec<Witness>>> = None;
        let mut missing = |this: &Self, out: &mut Vec<Vec<Witness>>, head: Witness| {
            let found =
                defaults.get_or_insert_with(|| this.witnesses(&default_rows(&rows), rest, limit));
            for w in found.iter() {
                if out.len() == limit {
                    break;
                }
                out.push(
                    std::iter::once(head.clone())
                        .chain(w.iter().cloned())
                        .collect(),
                );
            }
        };
        let ctors = match self.domain(ty) {
            Domain::Finite(_) if heads.is_empty() => {
                missing(self, &mut out, Witness::Wild);
                return out;
            }
            Domain::Finite(all) => all,
            Domain::Infinite => {
                let mut named = heads.clone();
                named.sort_by(literal_order);
                for ctor in &named {
                    self.covered(&rows, ctor, ty, tys, limit, &mut out);
                }
                if out.len() < limit {
                    missing(self, &mut out, Witness::Wild);
                }
                return out;
            }
        };
        for ctor in &ctors {
            if out.len() == limit {
                break;
            }
            if heads.contains(ctor) {
                self.covered(&rows, ctor, ty, tys, limit, &mut out);
            } else {
                let fields = vec![Witness::Wild; self.fields(ctor, ty).len()];
                missing(self, &mut out, Witness::Ctor(ctor.clone(), fields));
            }
        }
        out
    }

    /// Adds the witnesses that start with `ctor`, a constructor some row of
    /// the first column names.
    fn covered(
        &self,
        rows: &[Row<'_>],
        ctor: &Ctor,
        ty: TypeId,
        tys: &[TypeId],
        limit: usize,
        out: &mut Vec<Vec<Witness>>,
    ) {
        if out.len() == limit {
            return;
        }
        let arity = self.fields(ctor, ty).len();
        let (rows, tys) = self.specialize(rows, ctor, ty, tys);
        for w in self.witnesses(&rows, &tys, limit - out.len()) {
            let (fields, rest) = w.split_at(arity);
            let head = Witness::Ctor(ctor.clone(), fields.to_vec());
            out.push(std::iter::once(head).chain(rest.iter().cloned()).collect());
        }
    }

    /// The rows that can match a value built with `ctor`, its fields
    /// replacing the first column, and the column types to go with them.
    fn specialize<'p>(
        &self,
        rows: &[Row<'p>],
        ctor: &Ctor,
        ty: TypeId,
        tys: &[TypeId],
    ) -> (Vec<Row<'p>>, Vec<TypeId>) {
        let fields = self.fields(ctor, ty);
        let arity = fields.len();
        let mut out = Vec::new();
        for row in expand_or_heads(rows) {
            let rest = row[1..].iter().copied();
            match &row[0].kind {
                PatKind::Ctor(c, sub) if c == ctor => out.push(sub.iter().chain(rest).collect()),
                PatKind::Ctor(..) => {}
                PatKind::Wild | PatKind::Bind(_) => {
                    out.push(std::iter::repeat_n(&WILD, arity).chain(rest).collect());
                }
                // `expand_or_heads` leaves no `Or` at the head.
                PatKind::Or(_) => {}
            }
        }
        let tys = fields.into_iter().chain(tys[1..].iter().copied()).collect();
        (out, tys)
    }

    /// The constructors of the first column when its rows name every one of
    /// the type's finitely many constructors; `None` otherwise.
    fn complete_heads(&self, rows: &[Row<'_>], ty: TypeId) -> Option<Vec<Ctor>> {
        let Domain::Finite(all) = self.domain(ty) else {
            return None;
        };
        let heads = head_ctors(&expand_or_heads(rows));
        (!heads.is_empty() && all.iter().all(|c| heads.contains(c))).then_some(all)
    }

    /// Whether `heads` name every constructor of `ty`, which then has
    /// finitely many.
    pub(crate) fn covers(&self, heads: &[Ctor], ty: TypeId) -> bool {
        match self.domain(ty) {
            Domain::Finite(all) => all.iter().all(|c| heads.contains(c)),
            Domain::Infinite => false,
        }
    }

    /// The constructors of `ty` (RFC-0008 §4.4 #3).
    fn domain(&self, ty: TypeId) -> Domain {
        let ctors = match self.types.get(ty) {
            Type::Enum(id) => {
                let n = self.types.enum_info(id).variants.len() as u32;
                (0..n).map(Ctor::Variant).collect()
            }
            Type::Bool => vec![Ctor::Bool(false), Ctor::Bool(true)],
            Type::Unit => vec![Ctor::None],
            Type::Optional(_) => vec![Ctor::None, Ctor::Present],
            Type::Result(..) => vec![
                Ctor::Result(crate::hir::Variant::Ok),
                Ctor::Result(crate::hir::Variant::Err),
            ],
            Type::Tuple(_) => vec![Ctor::Tuple],
            Type::Error
            | Type::Int
            | Type::Float
            | Type::Str
            | Type::Bytes
            | Type::List(_)
            | Type::Struct(_)
            | Type::Dict(..)
            | Type::Set(_)
            | Type::Opaque(_)
            | Type::CPtr => return Domain::Infinite,
        };
        Domain::Finite(ctors)
    }

    /// The field types of `ctor` on a value of type `ty`.
    pub(crate) fn fields(&self, ctor: &Ctor, ty: TypeId) -> Vec<TypeId> {
        match (ctor, self.types.get(ty)) {
            (Ctor::Variant(tag), Type::Enum(id)) => self.types.enum_info(id).variants
                [*tag as usize]
                .shape
                .field_types(),
            (Ctor::Present, Type::Optional(inner)) => vec![inner],
            (Ctor::Result(crate::hir::Variant::Ok), Type::Result(ok, _)) => vec![ok],
            (Ctor::Result(crate::hir::Variant::Err), Type::Result(_, err)) => vec![err],
            (Ctor::Tuple, Type::Tuple(id)) => self.types.tuple_members(id).to_vec(),
            _ => Vec::new(),
        }
    }
}

/// The rows of `rows` with an `Or` at the head replaced by one row per
/// alternative.
fn expand_or_heads<'p>(rows: &[Row<'p>]) -> Vec<Row<'p>> {
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        push_expanded(row[0], &row[1..], &mut out);
    }
    out
}

fn push_expanded<'p>(head: &'p Pat, rest: &[&'p Pat], out: &mut Vec<Row<'p>>) {
    match &head.kind {
        PatKind::Or(alternatives) => {
            for alt in alternatives {
                push_expanded(alt, rest, out);
            }
        }
        _ => out.push(std::iter::once(head).chain(rest.iter().copied()).collect()),
    }
}

/// The distinct constructors at the head of `rows`, which have no `Or`
/// there, in order of appearance.
fn head_ctors(rows: &[Row<'_>]) -> Vec<Ctor> {
    let mut out: Vec<Ctor> = Vec::new();
    for row in rows {
        if let PatKind::Ctor(ctor, _) = &row[0].kind
            && !out.contains(ctor)
        {
            out.push(ctor.clone());
        }
    }
    out
}

/// The rows with a wildcard head, without their first column.
fn default_rows<'p>(rows: &[Row<'p>]) -> Vec<Row<'p>> {
    expand_or_heads(rows)
        .into_iter()
        .filter(|row| matches!(row[0].kind, PatKind::Wild | PatKind::Bind(_)))
        .map(|row| row[1..].to_vec())
        .collect()
}

/// The order missing literals are listed in: by value.
fn literal_order(a: &Ctor, b: &Ctor) -> std::cmp::Ordering {
    match (a, b) {
        (Ctor::Int(x), Ctor::Int(y)) => x.cmp(y),
        (Ctor::Str(x), Ctor::Str(y)) => x.cmp(y),
        _ => std::cmp::Ordering::Equal,
    }
}
