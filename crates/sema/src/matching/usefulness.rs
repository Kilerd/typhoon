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
//! small value. A sub-problem is solved once per query, and the search
//! keeps its own stack: a `|` in each of many columns, which splits every
//! column into sub-problems that are all the same, costs one step per
//! column, and neither a wide tuple nor a long `match` deepens the call
//! stack. A query only meets the arms that agree with it wherever both
//! constrain a value ([`RowIndex`]).
//!
//! However it is done, deciding exhaustiveness can take time exponential
//! in the number of columns. So the checks of one `match` pay for every
//! step they take and every word of memory they allocate out of one
//! budget, and past [`MAX_WORK`] they give up rather than guess (RFC-0008
//! §4.4 #3).

mod budget;
mod index;
mod witnesses;

use std::hash::Hash;

use super::patterns::{Ctor, Pat, PatKind};
use crate::hir;
use crate::types::{FieldInfo, Type, TypeId, TypeTable, VariantShape};

use self::budget::{Budget, Paid, PaidMap};
pub(crate) use self::budget::{Checked, MAX_WORK};
#[cfg(test)]
use self::budget::{TooComplex, Usage};
pub(super) use self::budget::{text_words, words_of};
pub(crate) use self::index::RowIndex;

/// An interned pattern; patterns of the same shape share one.
pub(crate) type PatId = usize;
/// An interned list: a row of patterns, the alternatives of a `|`, or the
/// types of the columns of a row.
pub(crate) type ListId = usize;
/// An interned constructor.
pub(crate) type CtorId = usize;

/// The wildcard, which every catch-all pattern interns to.
const WILD: PatId = 0;
/// The empty list.
const NIL: ListId = 0;

/// The shape of an interned pattern.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Shape {
    Wild,
    /// A constructor and the list of its field patterns.
    Ctor(CtorId, ListId),
    /// The list of its alternatives, none of them an `Or`.
    Or(ListId),
}

/// A missing value found by [`Usefulness::witnesses`]: a constructor, which
/// [`Usefulness::ctor_of`] gives, or a wildcard standing for any value.
pub(crate) enum Witness {
    /// Any value.
    Wild,
    /// A constructor, with a witness per field.
    Ctor(CtorId, Paid<Witness>),
}

/// The finitely many constructors of a type, in the order witnesses list
/// them: enum variants by tag, `False` before `True`, `None` before the
/// present state, `Ok` before `Err`.
#[derive(Clone, Copy)]
enum Domain {
    /// The variants of an enum with this many.
    Variants(usize),
    Bool,
    Unit,
    Optional,
    Result,
    Tuple,
}

impl Domain {
    fn len(self) -> usize {
        match self {
            Domain::Variants(count) => count,
            Domain::Bool | Domain::Optional | Domain::Result => 2,
            Domain::Unit | Domain::Tuple => 1,
        }
    }

    /// The constructor `index` in domain order.
    fn nth(self, index: usize) -> Option<Ctor> {
        if index >= self.len() {
            return None;
        }
        Some(match self {
            Domain::Variants(_) => Ctor::Variant(u32::try_from(index).ok()?),
            Domain::Bool => Ctor::Bool(index == 1),
            Domain::Unit => Ctor::None,
            Domain::Optional if index == 0 => Ctor::None,
            Domain::Optional => Ctor::Present,
            Domain::Result if index == 0 => Ctor::Result(hir::Variant::Ok),
            Domain::Result => Ctor::Result(hir::Variant::Err),
            Domain::Tuple => Ctor::Tuple,
        })
    }
}

/// The field types of a constructor, read where the type table keeps them.
#[derive(Clone, Copy)]
pub(crate) enum Fields<'t> {
    None,
    One(TypeId),
    Types(&'t [TypeId]),
    Named(&'t [FieldInfo]),
}

impl Fields<'_> {
    pub(crate) fn len(self) -> usize {
        match self {
            Fields::None => 0,
            Fields::One(_) => 1,
            Fields::Types(types) => types.len(),
            Fields::Named(fields) => fields.len(),
        }
    }

    pub(crate) fn get(self, index: usize) -> Option<TypeId> {
        match self {
            Fields::None => None,
            Fields::One(ty) => (index == 0).then_some(ty),
            Fields::Types(types) => types.get(index).copied(),
            Fields::Named(fields) => fields.get(index).map(|field| field.ty),
        }
    }

    /// The field types in order.
    pub(crate) fn iter(self) -> impl DoubleEndedIterator<Item = TypeId> + ExactSizeIterator {
        (0..self.len()).map(move |index| self.get(index).unwrap_or(TypeId::ERROR))
    }
}

/// Interned lists: equal lists share one id, and so do their equal rests.
struct Lists<T> {
    /// The cell of id `i + 1`: its head, its rest and its length.
    cells: Paid<(T, ListId, usize)>,
    ids: PaidMap<(T, ListId), ListId>,
}

impl<T: Copy + Eq + Hash> Lists<T> {
    fn new(budget: &Budget) -> Self {
        Lists {
            cells: budget.list(),
            ids: budget.map(),
        }
    }

    fn cons(&mut self, budget: &mut Budget, head: T, rest: ListId) -> Checked<ListId> {
        if let Some(&id) = self.ids.get(&(head, rest)) {
            return Ok(id);
        }
        let len = self.len(rest) + 1;
        self.cells.add(budget, (head, rest, len))?;
        let id = self.cells.len();
        self.ids.put(budget, (head, rest), id)?;
        Ok(id)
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

    /// `items` followed by the list `rest`.
    fn prepend<I>(&mut self, budget: &mut Budget, items: I, rest: ListId) -> Checked<ListId>
    where
        I: IntoIterator<Item = T>,
        I::IntoIter: DoubleEndedIterator,
    {
        let mut list = rest;
        for item in items.into_iter().rev() {
            list = self.cons(budget, item, list)?;
        }
        Ok(list)
    }

    /// The items of `list` followed by the list `rest`.
    fn concat(&mut self, budget: &mut Budget, list: ListId, rest: ListId) -> Checked<ListId> {
        if rest == NIL {
            return Ok(list);
        }
        let mut items = budget.list();
        let mut at = list;
        while let Some((head, next)) = self.split(at) {
            items.add(budget, head)?;
            at = next;
        }
        let mut out = rest;
        while let Some(head) = items.pop() {
            out = self.cons(budget, head, out)?;
        }
        Ok(out)
    }

    /// `list` with its item `index` replaced by `item`.
    fn replace(
        &mut self,
        budget: &mut Budget,
        list: ListId,
        index: usize,
        item: T,
    ) -> Checked<ListId> {
        let mut before = budget.list();
        let mut at = list;
        while before.len() < index {
            let Some((head, next)) = self.split(at) else {
                break;
            };
            before.add(budget, head)?;
            at = next;
        }
        let after = self.split(at).map_or(NIL, |(_, next)| next);
        let mut out = self.cons(budget, item, after)?;
        while let Some(head) = before.pop() {
            out = self.cons(budget, head, out)?;
        }
        Ok(out)
    }

    /// Whether `list` holds `item`.
    fn holds(&self, list: ListId, item: T) -> bool {
        let mut at = list;
        while let Some((head, next)) = self.split(at) {
            if head == item {
                return true;
            }
            at = next;
        }
        false
    }
}

/// The alternatives of a pattern, one at a time: a pattern that is no `|`
/// is its own one.
struct Alternatives {
    first: Option<PatId>,
    rest: ListId,
}

/// One sub-problem: whether some value of the column types `tys` matches
/// `query` and no row of `rows`.
#[derive(PartialEq, Eq, Hash)]
struct Problem {
    /// Sorted, without duplicates.
    rows: Paid<ListId>,
    query: ListId,
    tys: ListId,
}

impl Problem {
    fn new(mut rows: Paid<ListId>, query: ListId, tys: ListId) -> Problem {
        rows.sort_unstable();
        rows.dedup();
        Problem { rows, query, tys }
    }
}

/// The rows of one constructor's values, specialized: each row that can
/// match one, with its fields in place of the first column.
struct Specialized {
    rows: Paid<ListId>,
    /// The field types, then the columns after the first.
    tys: ListId,
    arity: usize,
}

/// What one step of the search makes of a sub-problem.
enum Step {
    Solved(bool),
    /// The sub-problem holds when any of these does.
    Split(Paid<Problem>),
}

/// A move of the search over sub-problems.
enum Visit {
    Enter(Problem),
    Leave(bool),
}

/// Counts of what the search did, which the tests bound.
#[derive(Default)]
pub(crate) struct Stats {
    /// The sub-problems the search took a step on.
    pub(crate) steps: usize,
    /// The most rows one specialization took.
    pub(crate) widest: usize,
    /// The frames the search for missing values opened.
    pub(crate) frames: usize,
    /// The most rows the remembered answers held at once.
    pub(crate) peak_remembered: usize,
}

/// The usefulness algorithm over the arms of one `match`.
pub(crate) struct Usefulness {
    /// What the checks may still spend: everything below is paid for out of
    /// it.
    budget: Budget,
    shapes: Paid<Shape>,
    shape_ids: PaidMap<Shape, PatId>,
    ctors: Paid<Ctor>,
    ctor_ids: PaidMap<Ctor, CtorId>,
    rows: Lists<PatId>,
    cols: Lists<TypeId>,
    /// `wilds[n]` is the row of `n` wildcards.
    wilds: Paid<ListId>,
    /// The positions in a value: a field of a constructor at a position.
    positions: PaidMap<(index::PosId, CtorId, usize), index::PosId>,
    /// The position each position is a field at; the value's own is its
    /// own.
    parents: Paid<index::PosId>,
    /// The answer to each sub-problem the current query split.
    solved: PaidMap<Problem, bool>,
    /// How many rows the answers in `solved` hold.
    remembered: usize,
    /// The arms so far, as rows of the subject's column.
    arms: RowIndex,
    /// The constraints last found, and the pattern they are of.
    last: Option<(PatId, index::Constraints)>,
    /// The lists the index reuses from one query to the next.
    scratch: index::Scratch,
    pub(crate) stats: Stats,
}

impl Usefulness {
    pub(crate) fn new() -> Checked<Usefulness> {
        Usefulness::with_limit(MAX_WORK)
    }

    /// The algorithm with a limit of `limit` rather than [`MAX_WORK`].
    pub(crate) fn with_limit(limit: usize) -> Checked<Usefulness> {
        let budget = Budget::new(limit);
        let mut usefulness = Usefulness {
            shapes: budget.list(),
            shape_ids: budget.map(),
            ctors: budget.list(),
            ctor_ids: budget.map(),
            rows: Lists::new(&budget),
            cols: Lists::new(&budget),
            wilds: budget.list(),
            positions: budget.map(),
            parents: budget.list(),
            solved: budget.map(),
            remembered: 0,
            arms: RowIndex::new(&budget),
            last: None,
            scratch: index::Scratch::new(&budget),
            stats: Stats::default(),
            budget,
        };
        usefulness.wilds.add(&mut usefulness.budget, NIL)?;
        usefulness
            .parents
            .add(&mut usefulness.budget, index::ROOT)?;
        usefulness.shape(Shape::Wild)?;
        Ok(usefulness)
    }

    /// The work counted so far.
    #[cfg(test)]
    pub(crate) fn spent(&self) -> usize {
        self.budget.spent()
    }

    /// The memory paid for so far.
    #[cfg(test)]
    pub(crate) fn usage(&self) -> Usage {
        self.budget.usage()
    }

    /// Counts `amount` of work done for the checks of the `match` outside
    /// the search: the fields a pattern leaves out, and the diagnostics.
    pub(super) fn charge(&mut self, amount: usize) -> Checked<()> {
        self.budget.charge(amount)
    }

    /// Gives up when `amount` of work is more than what is left, and counts
    /// nothing otherwise.
    pub(super) fn afford(&mut self, amount: usize) -> Checked<()> {
        self.budget.afford(amount)
    }

    /// The bytes of text that what is left of the budget pays for.
    pub(super) fn left_bytes(&self) -> usize {
        self.budget.left_bytes()
    }

    /// The constructor `id` stands for.
    pub(crate) fn ctor_of(&self, id: CtorId) -> Option<&Ctor> {
        self.ctors.get(id)
    }

    /// The id of `pat`.
    pub(crate) fn intern(&mut self, pat: &Pat) -> Checked<PatId> {
        match &pat.kind {
            PatKind::Wild | PatKind::Bind(_) => Ok(WILD),
            PatKind::Ctor(ctor, fields) => {
                let ids = self.intern_all(fields)?;
                self.ctor_pat(ctor, &ids)
            }
            PatKind::Or(alternatives) => {
                let ids = self.intern_all(alternatives)?;
                let list = self
                    .rows
                    .prepend(&mut self.budget, ids.iter().copied(), NIL)?;
                self.shape(Shape::Or(list))
            }
        }
    }

    fn intern_all(&mut self, pats: &[Pat]) -> Checked<Paid<PatId>> {
        let mut ids = self.budget.list();
        for pat in pats {
            let id = self.intern(pat)?;
            ids.add(&mut self.budget, id)?;
        }
        Ok(ids)
    }

    /// The id of `ctor(fields...)`.
    pub(crate) fn ctor_pat(&mut self, ctor: &Ctor, fields: &[PatId]) -> Checked<PatId> {
        let ctor = self.ctor(ctor)?;
        let fields = self
            .rows
            .prepend(&mut self.budget, fields.iter().copied(), NIL)?;
        self.shape(Shape::Ctor(ctor, fields))
    }

    /// The fields of `pat`, a constructor, or the alternatives of `pat`, a
    /// `|`, as a list [`Usefulness::split`] walks.
    pub(crate) fn parts(&self, pat: PatId) -> ListId {
        match self.shapes.get(pat) {
            Some(&Shape::Ctor(_, list) | &Shape::Or(list)) => list,
            Some(Shape::Wild) | None => NIL,
        }
    }

    /// The first pattern of `list` and the rest of it.
    pub(crate) fn split(&self, list: ListId) -> Option<(PatId, ListId)> {
        self.rows.split(list)
    }

    /// `pat`, a constructor, with its field `index` replaced by `field`;
    /// `pat` itself when it is no constructor.
    pub(crate) fn with_field(&mut self, pat: PatId, index: usize, field: PatId) -> Checked<PatId> {
        let Some(&Shape::Ctor(ctor, fields)) = self.shapes.get(pat) else {
            return Ok(pat);
        };
        self.budget.charge(1 + index)?;
        let fields = self.rows.replace(&mut self.budget, fields, index, field)?;
        self.shape(Shape::Ctor(ctor, fields))
    }

    fn alternatives(&self, pat: PatId) -> Alternatives {
        match self.shapes.get(pat) {
            Some(&Shape::Or(list)) => Alternatives {
                first: None,
                rest: list,
            },
            Some(Shape::Wild | Shape::Ctor(..)) | None => Alternatives {
                first: Some(pat),
                rest: NIL,
            },
        }
    }

    fn next(&self, alternatives: &mut Alternatives) -> Option<PatId> {
        if let Some(first) = alternatives.first.take() {
            return Some(first);
        }
        let (head, rest) = self.rows.split(alternatives.rest)?;
        alternatives.rest = rest;
        Some(head)
    }

    /// How many alternatives `pat` has.
    fn alternative_count(&self, pat: PatId) -> usize {
        match self.shapes.get(pat) {
            Some(&Shape::Or(list)) => self.rows.len(list),
            Some(Shape::Wild | Shape::Ctor(..)) | None => 1,
        }
    }

    /// The row of the subject's column holding `pat`.
    fn row(&mut self, pat: PatId) -> Checked<ListId> {
        self.rows.cons(&mut self.budget, pat, NIL)
    }

    /// Adds the arm `pat` after the arms so far.
    pub(crate) fn add_arm(&mut self, pat: PatId) -> Checked<()> {
        let mut arms = std::mem::replace(&mut self.arms, RowIndex::new(&self.budget));
        let added = self.index_alternatives(&mut arms, pat);
        self.arms = arms;
        added
    }

    fn index_alternatives(&mut self, arms: &mut RowIndex, pat: PatId) -> Checked<()> {
        let mut alternatives = self.alternatives(pat);
        while let Some(alternative) = self.next(&mut alternatives) {
            self.index_row(arms, alternative)?;
        }
        Ok(())
    }

    /// Whether some value of the subject type `ty` matches `query` and none
    /// of the arms so far, nor any of the rows of `extra`.
    pub(crate) fn useful(
        &mut self,
        types: &TypeTable,
        query: PatId,
        ty: TypeId,
        extra: &mut [RowIndex],
    ) -> Checked<bool> {
        let mut arms = std::mem::replace(&mut self.arms, RowIndex::new(&self.budget));
        let found = self.useful_against(types, query, ty, &mut arms, extra);
        self.arms = arms;
        self.forget();
        found
    }

    /// Whether any arm so far can match a value `pat` matches: when none
    /// can, `pat` and every pattern it holds, with any of its wildcards
    /// replaced, match what no arm does.
    pub(crate) fn meets_any(&mut self, pat: PatId) -> Checked<bool> {
        let mut arms = std::mem::replace(&mut self.arms, RowIndex::new(&self.budget));
        let found = self.meets(&mut arms, pat);
        self.arms = arms;
        found
    }

    fn meets(&mut self, arms: &mut RowIndex, pat: PatId) -> Checked<bool> {
        let mut alternatives = self.alternatives(pat);
        while let Some(alternative) = self.next(&mut alternatives) {
            let constraints = self.constraints_of(alternative)?;
            let mut rows = self.budget.list();
            self.candidates(arms, &constraints, &mut rows)?;
            self.last = Some((alternative, constraints));
            if !rows.is_empty() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn useful_against(
        &mut self,
        types: &TypeTable,
        query: PatId,
        ty: TypeId,
        arms: &mut RowIndex,
        extra: &mut [RowIndex],
    ) -> Checked<bool> {
        let tys = self.cols.cons(&mut self.budget, ty, NIL)?;
        let mut alternatives = self.alternatives(query);
        while let Some(alternative) = self.next(&mut alternatives) {
            let constraints = self.constraints_of(alternative)?;
            let mut rows = self.budget.list();
            self.candidates(arms, &constraints, &mut rows)?;
            for index in extra.iter_mut() {
                self.candidates(index, &constraints, &mut rows)?;
            }
            self.last = Some((alternative, constraints));
            let query = self.row(alternative)?;
            if self.solve(types, Problem::new(rows, query, tys))? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Drops the answers of the query just made: a later query asks about
    /// other rows, and a large matrix is not kept for it.
    fn forget(&mut self) {
        self.solved = self.budget.map();
        self.remembered = 0;
    }

    fn remember(&mut self, problem: Problem, found: bool) -> Checked<()> {
        self.remembered += problem.rows.len();
        self.stats.peak_remembered = self.stats.peak_remembered.max(self.remembered);
        self.solved.put(&mut self.budget, problem, found)?;
        Ok(())
    }

    fn shape(&mut self, shape: Shape) -> Checked<PatId> {
        if let Some(&id) = self.shape_ids.get(&shape) {
            return Ok(id);
        }
        self.shapes.add(&mut self.budget, shape)?;
        let id = self.shapes.len() - 1;
        self.shape_ids.put(&mut self.budget, shape, id)?;
        Ok(id)
    }

    /// The id of `ctor`, copied into the two tables of constructors the
    /// first time it is met: a `str` literal's text is paid for, for each
    /// copy, before it is copied.
    fn ctor(&mut self, ctor: &Ctor) -> Checked<CtorId> {
        if let Some(&id) = self.ctor_ids.get(ctor) {
            return Ok(id);
        }
        if let Ctor::Str(text) = ctor {
            self.budget.charge(2 * text_words(text.len()))?;
        }
        self.ctors.add(&mut self.budget, ctor.clone())?;
        let id = self.ctors.len() - 1;
        self.ctor_ids.put(&mut self.budget, ctor.clone(), id)?;
        Ok(id)
    }

    /// The row of `n` wildcards followed by `rest`.
    fn wild_prefix(&mut self, n: usize, rest: ListId) -> Checked<ListId> {
        if rest != NIL {
            let mut list = rest;
            for _ in 0..n {
                list = self.rows.cons(&mut self.budget, WILD, list)?;
            }
            return Ok(list);
        }
        while self.wilds.len() <= n {
            let shorter = self.wilds.last().copied().unwrap_or(NIL);
            let longer = self.rows.cons(&mut self.budget, WILD, shorter)?;
            self.wilds.add(&mut self.budget, longer)?;
        }
        Ok(self.wilds.get(n).copied().unwrap_or(NIL))
    }

    /// Whether `root` holds: each sub-problem it splits into is searched in
    /// turn on an explicit stack, and its answer remembered.
    fn solve(&mut self, types: &TypeTable, root: Problem) -> Checked<bool> {
        let mut stack: Paid<(Problem, Paid<Problem>)> = self.budget.list();
        let mut visit = Visit::Enter(root);
        loop {
            visit = match visit {
                Visit::Enter(problem) => match self.solved.get(&problem) {
                    Some(&known) => Visit::Leave(known),
                    None => {
                        self.stats.steps += 1;
                        self.budget.charge(1 + problem.rows.len())?;
                        match self.step(types, &problem)? {
                            Step::Solved(found) => Visit::Leave(found),
                            Step::Split(mut parts) => {
                                parts.reverse();
                                match parts.pop() {
                                    Some(first) => {
                                        stack.add(&mut self.budget, (problem, parts))?;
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
                        return Ok(found);
                    };
                    match parts.pop().filter(|_| !found) {
                        Some(next) => Visit::Enter(next),
                        None => {
                            if let Some((problem, _)) = stack.pop() {
                                self.remember(problem, found)?;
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
    fn step(&mut self, types: &TypeTable, problem: &Problem) -> Checked<Step> {
        let Some((head, rest)) = self.rows.split(problem.query) else {
            return Ok(Step::Solved(problem.rows.is_empty()));
        };
        if problem.rows.is_empty() {
            return Ok(Step::Solved(true));
        }
        let wild = self.wild_prefix(self.rows.len(problem.query), NIL)?;
        if problem.rows.binary_search(&wild).is_ok() {
            return Ok(Step::Solved(false));
        }
        let Some((ty, tys)) = self.cols.split(problem.tys) else {
            return Ok(Step::Solved(false));
        };
        let mut parts = self.budget.list();
        match self.shapes.get(head).copied() {
            Some(Shape::Or(alternatives)) => {
                let mut list = alternatives;
                while let Some((alternative, next)) = self.rows.split(list) {
                    list = next;
                    let query = self.rows.cons(&mut self.budget, alternative, rest)?;
                    let rows = problem.rows.copy(&mut self.budget)?;
                    let tys = problem.tys;
                    parts.add(&mut self.budget, Problem { rows, query, tys })?;
                }
            }
            Some(Shape::Ctor(ctor, fields)) => {
                let query = self.rows.concat(&mut self.budget, fields, rest)?;
                let mut below = self.specialize(types, &problem.rows, &[ctor], (ty, tys))?;
                while let Some(part) = below.pop() {
                    let part = Problem::new(part.rows, query, part.tys);
                    parts.add(&mut self.budget, part)?;
                }
            }
            Some(Shape::Wild) | None => match self.complete_heads(types, &problem.rows, ty)? {
                Some(ctors) => {
                    let mut below = self.specialize(types, &problem.rows, &ctors, (ty, tys))?;
                    below.reverse();
                    while let Some(part) = below.pop() {
                        let query = self.wild_prefix(part.arity, rest)?;
                        let part = Problem::new(part.rows, query, part.tys);
                        parts.add(&mut self.budget, part)?;
                    }
                }
                None => {
                    let rows = self.default_rows(&problem.rows)?;
                    parts.add(&mut self.budget, Problem::new(rows, rest, tys))?;
                }
            },
        }
        Ok(Step::Split(parts))
    }

    /// The rows of the values each of `ctors` builds in the first column, of
    /// type `col.0` before the columns `col.1`, in one pass over `rows`.
    fn specialize(
        &mut self,
        types: &TypeTable,
        rows: &[ListId],
        ctors: &[CtorId],
        col: (TypeId, ListId),
    ) -> Checked<Paid<Specialized>> {
        self.stats.widest = self.stats.widest.max(rows.len());
        let mut out: Paid<Specialized> = self.budget.list();
        // Each of `ctors` with its index in it, by constructor.
        let mut slots: Paid<(CtorId, usize)> = self.budget.list();
        for (slot, &ctor) in ctors.iter().enumerate() {
            let fields = self
                .ctors
                .get(ctor)
                .map_or(Fields::None, |ctor| ctor_fields(types, ctor, col.0));
            self.budget.charge(1 + fields.len())?;
            let tys = self.cols.prepend(&mut self.budget, fields.iter(), col.1)?;
            let rows = self.budget.list();
            let arity = fields.len();
            out.add(&mut self.budget, Specialized { rows, tys, arity })?;
            slots.add(&mut self.budget, (ctor, slot))?;
        }
        slots.sort_unstable();
        for &row in rows {
            let Some((head, rest)) = self.rows.split(row) else {
                continue;
            };
            let count = self.alternative_count(head);
            self.budget.charge(count)?;
            let mut alternatives = self.alternatives(head);
            while let Some(alternative) = self.next(&mut alternatives) {
                match self.shapes.get(alternative).copied() {
                    Some(Shape::Ctor(named, fields)) => {
                        let Ok(at) = slots.binary_search_by_key(&named, |&(ctor, _)| ctor) else {
                            continue;
                        };
                        let Some(&(_, slot)) = slots.get(at) else {
                            continue;
                        };
                        self.budget.charge(1 + self.rows.len(fields))?;
                        let row = self.rows.concat(&mut self.budget, fields, rest)?;
                        if let Some(part) = out.get_mut(slot) {
                            part.rows.add(&mut self.budget, row)?;
                        }
                    }
                    Some(Shape::Wild) => {
                        for part in out.iter_mut() {
                            self.budget.charge(1 + part.arity)?;
                            let row = self.wild_prefix(part.arity, rest)?;
                            part.rows.add(&mut self.budget, row)?;
                        }
                    }
                    // No alternative is itself an `Or`.
                    Some(Shape::Or(_)) | None => {}
                }
            }
        }
        Ok(out)
    }

    /// The constructors of `ty` in domain order when the first column of
    /// `rows` names every one of them; `None` otherwise.
    fn complete_heads(
        &mut self,
        types: &TypeTable,
        rows: &[ListId],
        ty: TypeId,
    ) -> Checked<Option<Paid<CtorId>>> {
        let Some(domain) = domain(types, ty) else {
            return Ok(None);
        };
        self.budget.charge(domain.len())?;
        let named = self.head_ctors(rows)?;
        if named.is_empty() || named.len() < domain.len() {
            return Ok(None);
        }
        let mut all = self.budget.list();
        for index in 0..domain.len() {
            let Some(ctor) = domain.nth(index) else {
                return Ok(None);
            };
            let id = self.ctor(&ctor)?;
            if named.binary_search(&id).is_err() {
                return Ok(None);
            }
            all.add(&mut self.budget, id)?;
        }
        Ok(Some(all))
    }

    /// The constructors at the head of `rows`, sorted, each once.
    fn head_ctors(&mut self, rows: &[ListId]) -> Checked<Paid<CtorId>> {
        let mut out = self.budget.list();
        for &row in rows {
            let Some((head, _)) = self.rows.split(row) else {
                continue;
            };
            let count = self.alternative_count(head);
            self.budget.charge(count)?;
            let mut alternatives = self.alternatives(head);
            while let Some(alternative) = self.next(&mut alternatives) {
                if let Some(&Shape::Ctor(ctor, _)) = self.shapes.get(alternative) {
                    out.add(&mut self.budget, ctor)?;
                }
            }
        }
        out.sort_unstable();
        out.dedup();
        Ok(out)
    }

    /// The rows whose first column matches anything, without it.
    fn default_rows(&mut self, rows: &[ListId]) -> Checked<Paid<ListId>> {
        let mut out = self.budget.list();
        for &row in rows {
            let Some((head, rest)) = self.rows.split(row) else {
                continue;
            };
            let any = match self.shapes.get(head).copied() {
                Some(Shape::Wild) => true,
                Some(Shape::Ctor(..)) | None => false,
                Some(Shape::Or(alternatives)) => {
                    self.budget.charge(self.rows.len(alternatives))?;
                    self.rows.holds(alternatives, WILD)
                }
            };
            if any {
                out.add(&mut self.budget, rest)?;
            }
        }
        Ok(out)
    }
}

/// The field types of `ctor` on a value of type `ty`.
pub(crate) fn ctor_fields<'t>(types: &'t TypeTable, ctor: &Ctor, ty: TypeId) -> Fields<'t> {
    match ctor {
        Ctor::Variant(tag) => {
            let variant = types
                .enum_of(ty)
                .and_then(|id| types.enum_info(id).variants.get(*tag as usize));
            match variant.map(|variant| &variant.shape) {
                Some(VariantShape::Tuple(fields)) => Fields::Types(fields),
                Some(VariantShape::Named(fields)) => Fields::Named(fields),
                Some(VariantShape::Unit) | None => Fields::None,
            }
        }
        Ctor::Present => types.as_optional(ty).map_or(Fields::None, Fields::One),
        Ctor::Result(variant) => match (types.as_result(ty), variant) {
            (Some((ok, _)), hir::Variant::Ok) => Fields::One(ok),
            (Some((_, err)), hir::Variant::Err) => Fields::One(err),
            (None, _) => Fields::None,
        },
        Ctor::Tuple => types.as_tuple(ty).map_or(Fields::None, Fields::Types),
        Ctor::Bool(_) | Ctor::None | Ctor::Int(_) | Ctor::Str(_) => Fields::None,
    }
}

/// How many constructors `ty` has, when finitely many (RFC-0008 §4.4 #3).
pub(crate) fn ctor_count(types: &TypeTable, ty: TypeId) -> Option<usize> {
    domain(types, ty).map(Domain::len)
}

/// The constructors of `ty` (RFC-0008 §4.4 #3): `None` when there are
/// infinitely many (`int`, `str`), or none a pattern names (`float`, a
/// struct, a list), so that only a wildcard covers every value.
fn domain(types: &TypeTable, ty: TypeId) -> Option<Domain> {
    Some(match types.get(ty) {
        Type::Enum(id) => Domain::Variants(types.enum_info(id).variants.len()),
        Type::Bool => Domain::Bool,
        Type::Unit => Domain::Unit,
        Type::Optional(_) => Domain::Optional,
        Type::Result(..) => Domain::Result,
        Type::Tuple(_) => Domain::Tuple,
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
        | Type::CPtr => return None,
    })
}

#[cfg(test)]
mod tests;
