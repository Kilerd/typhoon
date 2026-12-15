//! Maranget's usefulness algorithm (RFC-0008 §4.4 #3): one pattern matrix
//! answers exhaustiveness, reachability, the narrowing of a binding at a
//! `T | None` position, and the missing patterns a diagnostic lists.
//!
//! A row is a list of patterns, one per column; each column has a type,
//! which gives the constructors that can occur in it. A query asks whether
//! some value of the column types matches the query row and no row of the
//! matrix.
//!
//! Patterns are interned by shape, every catch-all as the one wildcard, and
//! rows as lists that share their rests, so each sub-problem of a query is a
//! small value. A sub-problem is solved once per `match`, and the search
//! keeps its own stack: a `|` in each of many columns, which splits every
//! column into sub-problems that are all the same, costs one step per
//! column, and neither a wide tuple nor a long `match` deepens the call
//! stack.

mod witnesses;

use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::rc::Rc;

use super::patterns::{Ctor, Pat, PatKind};
use crate::hir;
use crate::types::{Type, TypeId, TypeTable};

/// An interned pattern; patterns of the same shape share one.
pub(crate) type PatId = usize;
/// An interned list: a row of patterns, or the types of its columns.
pub(crate) type ListId = usize;
/// An interned constructor.
pub(crate) type CtorId = usize;

/// The wildcard, which every catch-all pattern interns to.
const WILD: PatId = 0;
/// The empty list.
const NIL: ListId = 0;

/// The shape of an interned pattern.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Shape {
    Wild,
    /// A constructor and the list of its field patterns.
    Ctor(CtorId, ListId),
    /// Alternatives, none of them an `Or`.
    Or(Vec<PatId>),
}

/// What a pattern tests at its top.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Head {
    /// Nothing: it matches anything.
    Any,
    Ctor(CtorId),
    /// One of several alternatives.
    Or,
}

/// A missing value found by [`Usefulness::witnesses`]: a constructor, or a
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

/// Interned lists: equal lists share one id, and so do their equal rests.
struct Lists<T> {
    /// The cell of id `i + 1`: its head, its rest and its length.
    cells: Vec<(T, ListId, usize)>,
    ids: HashMap<(T, ListId), ListId>,
}

impl<T: Copy + Eq + Hash> Lists<T> {
    fn new() -> Self {
        Lists {
            cells: Vec::new(),
            ids: HashMap::new(),
        }
    }

    fn cons(&mut self, head: T, rest: ListId) -> ListId {
        if let Some(&id) = self.ids.get(&(head, rest)) {
            return id;
        }
        let len = self.len(rest) + 1;
        self.cells.push((head, rest, len));
        let id = self.cells.len();
        self.ids.insert((head, rest), id);
        id
    }

    /// The head and the rest of `list`; `None` for the empty list.
    fn split(&self, list: ListId) -> Option<(T, ListId)> {
        let index = list.checked_sub(1)?;
        self.cells.get(index).map(|&(head, rest, _)| (head, rest))
    }

    fn len(&self, list: ListId) -> usize {
        list.checked_sub(1)
            .and_then(|index| self.cells.get(index))
            .map_or(0, |cell| cell.2)
    }

    fn items(&self, mut list: ListId) -> Vec<T> {
        let mut out = Vec::with_capacity(self.len(list));
        while let Some((head, rest)) = self.split(list) {
            out.push(head);
            list = rest;
        }
        out
    }

    /// `items` followed by the list `rest`.
    fn prepend(&mut self, items: &[T], rest: ListId) -> ListId {
        items
            .iter()
            .rev()
            .fold(rest, |list, &item| self.cons(item, list))
    }
}

/// Rows of one column, indexed by the constructor at their top: a query
/// that starts with a constructor only meets the rows that can cover it.
#[derive(Default)]
pub(crate) struct RowIndex {
    by_ctor: HashMap<CtorId, Vec<ListId>>,
    /// The rows that match anything at their top.
    loose: Vec<ListId>,
    all: Vec<ListId>,
}

impl RowIndex {
    /// Adds `row`, whose top is `head`.
    pub(crate) fn add(&mut self, head: Head, row: ListId) {
        match head {
            Head::Ctor(ctor) => self.by_ctor.entry(ctor).or_default().push(row),
            Head::Any | Head::Or => self.loose.push(row),
        }
        self.all.push(row);
    }

    /// The rows that can match a value whose top `head` tests for.
    pub(crate) fn candidates(&self, head: Head) -> Vec<ListId> {
        match head {
            Head::Ctor(ctor) => {
                let named = self.by_ctor.get(&ctor).map_or(&[][..], Vec::as_slice);
                named.iter().chain(&self.loose).copied().collect()
            }
            Head::Any | Head::Or => self.all.clone(),
        }
    }
}

/// One sub-problem: whether some value of the column types `tys` matches
/// `query` and no row of `rows`.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Problem {
    /// Sorted, without duplicates.
    rows: Rc<[ListId]>,
    query: ListId,
    tys: ListId,
}

impl Problem {
    fn new(mut rows: Vec<ListId>, query: ListId, tys: ListId) -> Problem {
        rows.sort_unstable();
        rows.dedup();
        Problem {
            rows: rows.into(),
            query,
            tys,
        }
    }
}

/// The rows of one constructor's values, specialized: each row that can
/// match one, with its fields in place of the first column.
struct Specialized {
    rows: Vec<ListId>,
    /// The field types, then the columns after the first.
    tys: ListId,
    arity: usize,
}

/// What one step of the search makes of a sub-problem.
enum Step {
    Solved(bool),
    /// The sub-problem holds when any of these does.
    Split(Vec<Problem>),
}

/// A move of the search over sub-problems.
enum Visit {
    Enter(Problem),
    Leave(bool),
}

/// The usefulness algorithm over the arms of one `match`.
pub(crate) struct Usefulness {
    shapes: Vec<Shape>,
    shape_ids: HashMap<Shape, PatId>,
    ctors: Vec<Ctor>,
    ctor_ids: HashMap<Ctor, CtorId>,
    rows: Lists<PatId>,
    cols: Lists<TypeId>,
    /// `wilds[n]` is the row of `n` wildcards.
    wilds: Vec<ListId>,
    /// The answer to each sub-problem the search split.
    solved: HashMap<Problem, bool>,
    /// The arms so far, as rows of the subject's column.
    arms: RowIndex,
    /// How many sub-problems the search has taken a step on.
    pub(crate) steps: usize,
}

impl Usefulness {
    pub(crate) fn new() -> Usefulness {
        let mut usefulness = Usefulness {
            shapes: Vec::new(),
            shape_ids: HashMap::new(),
            ctors: Vec::new(),
            ctor_ids: HashMap::new(),
            rows: Lists::new(),
            cols: Lists::new(),
            wilds: vec![NIL],
            solved: HashMap::new(),
            arms: RowIndex::default(),
            steps: 0,
        };
        usefulness.shape(Shape::Wild);
        usefulness
    }

    /// The id of `pat`.
    pub(crate) fn intern(&mut self, pat: &Pat) -> PatId {
        match &pat.kind {
            PatKind::Wild | PatKind::Bind(_) => WILD,
            PatKind::Ctor(ctor, fields) => {
                let ids: Vec<PatId> = fields.iter().map(|f| self.intern(f)).collect();
                self.ctor_pat(ctor, &ids)
            }
            PatKind::Or(alternatives) => {
                let ids = alternatives.iter().map(|a| self.intern(a)).collect();
                self.shape(Shape::Or(ids))
            }
        }
    }

    /// The id of `ctor(fields...)`.
    pub(crate) fn ctor_pat(&mut self, ctor: &Ctor, fields: &[PatId]) -> PatId {
        let ctor = self.ctor(ctor);
        let fields = self.rows.prepend(fields, NIL);
        self.shape(Shape::Ctor(ctor, fields))
    }

    /// What `pat` tests at its top.
    pub(crate) fn head(&self, pat: PatId) -> Head {
        match &self.shapes[pat] {
            Shape::Wild => Head::Any,
            Shape::Ctor(ctor, _) => Head::Ctor(*ctor),
            Shape::Or(_) => Head::Or,
        }
    }

    /// The alternatives of `pat`, or `pat` itself when it is no `Or`.
    pub(crate) fn alternatives(&self, pat: PatId) -> Vec<PatId> {
        match &self.shapes[pat] {
            Shape::Or(alternatives) => alternatives.clone(),
            Shape::Wild | Shape::Ctor(..) => vec![pat],
        }
    }

    /// The row of the subject's column holding `pat`.
    pub(crate) fn row(&mut self, pat: PatId) -> ListId {
        self.rows.cons(pat, NIL)
    }

    /// Adds the arm `pat` after the arms so far.
    pub(crate) fn add_arm(&mut self, pat: PatId) {
        for alternative in self.alternatives(pat) {
            let row = self.row(alternative);
            let head = self.head(alternative);
            self.arms.add(head, row);
        }
    }

    /// Whether some value of the subject type `ty` matches `query` and none
    /// of the arms so far, nor any of the rows `extra`.
    pub(crate) fn useful(
        &mut self,
        types: &TypeTable,
        query: PatId,
        ty: TypeId,
        extra: &[ListId],
    ) -> bool {
        let tys = self.cols.cons(ty, NIL);
        for alternative in self.alternatives(query) {
            let mut rows = self.arms.candidates(self.head(alternative));
            rows.extend_from_slice(extra);
            let query = self.row(alternative);
            if self.solve(types, Problem::new(rows, query, tys)) {
                return true;
            }
        }
        false
    }

    fn shape(&mut self, shape: Shape) -> PatId {
        if let Some(&id) = self.shape_ids.get(&shape) {
            return id;
        }
        self.shapes.push(shape.clone());
        let id = self.shapes.len() - 1;
        self.shape_ids.insert(shape, id);
        id
    }

    fn ctor(&mut self, ctor: &Ctor) -> CtorId {
        if let Some(&id) = self.ctor_ids.get(ctor) {
            return id;
        }
        self.ctors.push(ctor.clone());
        let id = self.ctors.len() - 1;
        self.ctor_ids.insert(ctor.clone(), id);
        id
    }

    /// The row of `n` wildcards followed by `rest`.
    fn wild_prefix(&mut self, n: usize, rest: ListId) -> ListId {
        if rest != NIL {
            return (0..n).fold(rest, |list, _| self.rows.cons(WILD, list));
        }
        while self.wilds.len() <= n {
            let shorter = self.wilds.last().copied().unwrap_or(NIL);
            let longer = self.rows.cons(WILD, shorter);
            self.wilds.push(longer);
        }
        self.wilds[n]
    }

    /// Whether `root` holds: each sub-problem it splits into is searched in
    /// turn on an explicit stack, and its answer remembered.
    fn solve(&mut self, types: &TypeTable, root: Problem) -> bool {
        let mut stack: Vec<(Problem, Vec<Problem>)> = Vec::new();
        let mut visit = Visit::Enter(root);
        loop {
            visit = match visit {
                Visit::Enter(problem) => match self.solved.get(&problem) {
                    Some(&known) => Visit::Leave(known),
                    None => {
                        self.steps += 1;
                        match self.step(types, &problem) {
                            Step::Solved(found) => Visit::Leave(found),
                            Step::Split(mut parts) => {
                                parts.reverse();
                                match parts.pop() {
                                    Some(first) => {
                                        stack.push((problem, parts));
                                        Visit::Enter(first)
                                    }
                                    None => Visit::Leave(false),
                                }
                            }
                        }
                    }
                },
                Visit::Leave(found) => {
                    let Some((_, parts)) = stack.last_mut() else {
                        return found;
                    };
                    match parts.pop().filter(|_| !found) {
                        Some(next) => Visit::Enter(next),
                        None => {
                            if let Some((problem, _)) = stack.pop() {
                                self.solved.insert(problem, found);
                            }
                            Visit::Leave(found)
                        }
                    }
                }
            };
        }
    }

    /// One step of the search: the first column of `problem` decided, or
    /// split into the sub-problems that decide it. A row of wildcards
    /// matches every value, so nothing gets past it.
    fn step(&mut self, types: &TypeTable, problem: &Problem) -> Step {
        let Some((head, rest)) = self.rows.split(problem.query) else {
            return Step::Solved(problem.rows.is_empty());
        };
        if problem.rows.is_empty() {
            return Step::Solved(true);
        }
        let wild = self.wild_prefix(self.rows.len(problem.query), NIL);
        if problem.rows.binary_search(&wild).is_ok() {
            return Step::Solved(false);
        }
        let Some((ty, tys)) = self.cols.split(problem.tys) else {
            return Step::Solved(false);
        };
        let parts = match self.shapes[head].clone() {
            Shape::Or(alternatives) => alternatives
                .into_iter()
                .map(|alternative| Problem {
                    query: self.rows.cons(alternative, rest),
                    ..problem.clone()
                })
                .collect(),
            Shape::Ctor(ctor, fields) => {
                let fields = self.rows.items(fields);
                let query = self.rows.prepend(&fields, rest);
                self.specialize(types, &problem.rows, &[ctor], (ty, tys))
                    .into_iter()
                    .map(|part| Problem::new(part.rows, query, part.tys))
                    .collect()
            }
            Shape::Wild => match self.complete_heads(types, &problem.rows, ty) {
                Some(ctors) => self
                    .specialize(types, &problem.rows, &ctors, (ty, tys))
                    .into_iter()
                    .map(|part| {
                        let query = self.wild_prefix(part.arity, rest);
                        Problem::new(part.rows, query, part.tys)
                    })
                    .collect(),
                None => vec![Problem::new(self.default_rows(&problem.rows), rest, tys)],
            },
        };
        Step::Split(parts)
    }

    /// The rows of the values each of `ctors` builds in the first column, of
    /// type `col.0` before the columns `col.1`, in one pass over `rows`.
    fn specialize(
        &mut self,
        types: &TypeTable,
        rows: &[ListId],
        ctors: &[CtorId],
        col: (TypeId, ListId),
    ) -> Vec<Specialized> {
        let mut out: Vec<Specialized> = ctors
            .iter()
            .map(|&ctor| {
                let field_tys = ctor_fields(types, &self.ctors[ctor], col.0);
                Specialized {
                    rows: Vec::new(),
                    tys: self.cols.prepend(&field_tys, col.1),
                    arity: field_tys.len(),
                }
            })
            .collect();
        let index: HashMap<CtorId, usize> =
            ctors.iter().enumerate().map(|(i, &c)| (c, i)).collect();
        for &row in rows {
            let Some((head, rest)) = self.rows.split(row) else {
                continue;
            };
            for alternative in self.alternatives(head) {
                match self.shapes[alternative] {
                    Shape::Ctor(named, fields) => {
                        let Some(&i) = index.get(&named) else {
                            continue;
                        };
                        let fields = self.rows.items(fields);
                        let row = self.rows.prepend(&fields, rest);
                        out[i].rows.push(row);
                    }
                    Shape::Wild => {
                        for part in &mut out {
                            let row = self.wild_prefix(part.arity, rest);
                            part.rows.push(row);
                        }
                    }
                    // No alternative is itself an `Or`.
                    Shape::Or(_) => {}
                }
            }
        }
        out
    }

    /// The constructors of `ty` in domain order when the first column of
    /// `rows` names every one of them; `None` otherwise.
    fn complete_heads(
        &mut self,
        types: &TypeTable,
        rows: &[ListId],
        ty: TypeId,
    ) -> Option<Vec<CtorId>> {
        let Domain::Finite(all) = domain(types, ty) else {
            return None;
        };
        let named = self.head_ctors(rows);
        let all: Vec<CtorId> = all.iter().map(|c| self.ctor(c)).collect();
        (!named.is_empty() && all.iter().all(|c| named.contains(c))).then_some(all)
    }

    /// The constructors at the head of `rows`.
    fn head_ctors(&self, rows: &[ListId]) -> HashSet<CtorId> {
        let mut out = HashSet::new();
        for &row in rows {
            let Some((head, _)) = self.rows.split(row) else {
                continue;
            };
            let alternatives = match &self.shapes[head] {
                Shape::Or(alternatives) => alternatives.as_slice(),
                Shape::Wild | Shape::Ctor(..) => std::slice::from_ref(&head),
            };
            for &alternative in alternatives {
                if let Shape::Ctor(ctor, _) = self.shapes[alternative] {
                    out.insert(ctor);
                }
            }
        }
        out
    }

    /// The rows whose first column matches anything, without it.
    fn default_rows(&self, rows: &[ListId]) -> Vec<ListId> {
        let mut out = Vec::new();
        for &row in rows {
            let Some((head, rest)) = self.rows.split(row) else {
                continue;
            };
            let any = match &self.shapes[head] {
                Shape::Wild => true,
                Shape::Ctor(..) => false,
                Shape::Or(alternatives) => alternatives.contains(&WILD),
            };
            if any {
                out.push(rest);
            }
        }
        out
    }
}

/// The field types of `ctor` on a value of type `ty`.
pub(crate) fn ctor_fields(types: &TypeTable, ctor: &Ctor, ty: TypeId) -> Vec<TypeId> {
    match ctor {
        Ctor::Variant(tag) => types
            .enum_of(ty)
            .and_then(|id| types.enum_info(id).variants.get(*tag as usize))
            .map(|variant| variant.shape.field_types())
            .unwrap_or_default(),
        Ctor::Present => types.as_optional(ty).into_iter().collect(),
        Ctor::Result(variant) => match (types.as_result(ty), variant) {
            (Some((ok, _)), hir::Variant::Ok) => vec![ok],
            (Some((_, err)), hir::Variant::Err) => vec![err],
            (None, _) => Vec::new(),
        },
        Ctor::Tuple => types
            .as_tuple(ty)
            .map(<[TypeId]>::to_vec)
            .unwrap_or_default(),
        Ctor::Bool(_) | Ctor::None | Ctor::Int(_) | Ctor::Str(_) => Vec::new(),
    }
}

/// The constructors of `ty` (RFC-0008 §4.4 #3).
fn domain(types: &TypeTable, ty: TypeId) -> Domain {
    let ctors = match types.get(ty) {
        Type::Enum(id) => {
            let n = types.enum_info(id).variants.len();
            (0..n)
                .filter_map(|tag| u32::try_from(tag).ok())
                .map(Ctor::Variant)
                .collect()
        }
        Type::Bool => vec![Ctor::Bool(false), Ctor::Bool(true)],
        Type::Unit => vec![Ctor::None],
        Type::Optional(_) => vec![Ctor::None, Ctor::Present],
        Type::Result(..) => vec![
            Ctor::Result(hir::Variant::Ok),
            Ctor::Result(hir::Variant::Err),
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

#[cfg(test)]
mod tests;
