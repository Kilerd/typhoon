//! The rows a query meets. Rows are grouped by the positions in a value
//! their patterns constrain, and a query meets only the rows that agree
//! with it wherever both constrain a position, at any depth. Arms that
//! differ in a literal or a variant somewhere never meet, so a `match` of
//! a literal per arm, of a tuple with a literal per arm, or of a
//! `T | None` with a literal per alternative, costs a little work per arm.
//!
//! Nor does a query meet a row that names an `int` or `str` literal where
//! the query allows any value: a value the query matches can hold, there,
//! a literal no pattern names, and that value escapes the row. So `_`
//! after a thousand literal arms is asked about none of them.
//!
//! The rows of a group are found by their constructors at the positions a
//! query shares with it, in a view of the group by those positions. A
//! view costs a word per row and position to build, so a group is scanned
//! instead until the scans for the same positions have cost as much: a
//! query that shares many positions with a group, and is the only one to
//! share those, costs no view.

use std::cmp::Ordering;

use super::budget::{Budget, Paid, PaidMap};
use super::{Checked, Ctor, CtorId, ListId, PatId, Shape, Usefulness, WILD};

/// A position in a value: the value itself, or a field of the constructor
/// at a position.
pub(super) type PosId = usize;

/// The position of the value itself.
pub(super) const ROOT: PosId = 0;

/// Rows of one column, grouped by the positions their patterns constrain.
pub(crate) struct RowIndex {
    groups: Paid<Group>,
    group_ids: PaidMap<Paid<PosId>, usize>,
    /// Every row, in the order added, each once.
    pub(super) all: Paid<ListId>,
    /// The rows in `all`.
    members: PaidMap<ListId, ()>,
}

/// The rows of a group by their constructors at some of its positions.
type View = PaidMap<Paid<CtorId>, Paid<ListId>>;

/// What a pattern constrains, outside its `|`s.
pub(super) struct Constraints {
    /// The positions it names a constructor at, sorted.
    positions: Paid<PosId>,
    /// The constructor at each.
    ctors: Paid<CtorId>,
    /// The positions of its `|`s, sorted.
    ors: Paid<PosId>,
}

/// The lists the index reuses from one query to the next, so that their
/// room is paid for once.
pub(super) struct Scratch {
    /// The positions a pattern names a constructor at, and the constructor.
    found: Paid<(PosId, CtorId)>,
    /// The constructors being walked: the position of each, it, its fields
    /// not walked yet and the index of the next one.
    stack: Paid<(PosId, CtorId, ListId, usize)>,
    /// The positions, by index, a query shares with a group.
    at: Paid<usize>,
    /// The constructors the query names at them.
    key: Paid<CtorId>,
}

impl Scratch {
    pub(super) fn new(budget: &Budget) -> Scratch {
        Scratch {
            found: budget.list(),
            stack: budget.list(),
            at: budget.list(),
            key: budget.list(),
        }
    }
}

/// The rows whose patterns constrain the same positions.
struct Group {
    /// Sorted.
    positions: Paid<PosId>,
    /// The indices of the positions that hold an `int` or `str`.
    literals: Paid<usize>,
    /// Each row, with its constructor at each position.
    rows: Paid<(Paid<CtorId>, ListId)>,
    /// For some of the positions, by index, the rows by their constructors
    /// there.
    views: PaidMap<Paid<usize>, View>,
    /// For the positions, by index, that have no view yet, the work the
    /// scans for them took.
    scans: PaidMap<Paid<usize>, usize>,
}

impl RowIndex {
    pub(super) fn new(budget: &Budget) -> RowIndex {
        RowIndex {
            groups: budget.list(),
            group_ids: budget.map(),
            all: budget.list(),
            members: budget.map(),
        }
    }
}

impl Usefulness {
    /// An index of no rows yet.
    pub(crate) fn row_index(&self) -> RowIndex {
        RowIndex::new(&self.budget)
    }

    /// Adds the row holding `pat` to `index`, unless it holds it already.
    pub(crate) fn index_row(&mut self, index: &mut RowIndex, pat: PatId) -> Checked<()> {
        let row = self.row(pat)?;
        if index.members.contains_key(&row) {
            return Ok(());
        }
        let Constraints {
            positions, ctors, ..
        } = self.constraints_of(pat)?;
        let at = match index.group_ids.get(&positions[..]) {
            Some(&at) => at,
            None => {
                let mut literals = self.budget.list();
                for (i, &ctor) in ctors.iter().enumerate() {
                    if matches!(self.ctors.get(ctor), Some(Ctor::Int(_) | Ctor::Str(_))) {
                        literals.add(&mut self.budget, i)?;
                    }
                }
                let key = positions.copy(&mut self.budget)?;
                let at = index.groups.len();
                index.group_ids.put(&mut self.budget, key, at)?;
                let group = Group {
                    positions,
                    literals,
                    rows: self.budget.list(),
                    views: self.budget.map(),
                    scans: self.budget.map(),
                };
                index.groups.add(&mut self.budget, group)?;
                at
            }
        };
        let Some(group) = index.groups.get_mut(at) else {
            return Ok(());
        };
        self.budget.charge(1)?;
        for (indices, view) in group.views.iter_mut() {
            let key = self.key(&ctors, indices)?;
            self.file(view, key, row)?;
        }
        group.rows.add(&mut self.budget, (ctors, row))?;
        index.all.add(&mut self.budget, row)?;
        index.members.put(&mut self.budget, row, ())?;
        Ok(())
    }

    /// Adds to `out` the rows of `index` that can match a value the
    /// pattern constraining `query` matches, and that can keep it from
    /// being useful.
    pub(super) fn candidates(
        &mut self,
        index: &mut RowIndex,
        query: &Constraints,
        out: &mut Paid<ListId>,
    ) -> Checked<()> {
        let mut scratch = std::mem::replace(&mut self.scratch, Scratch::new(&self.budget));
        let (at, key) = (&mut scratch.at, &mut scratch.key);
        for group in index.groups.iter_mut() {
            self.budget
                .charge(1 + group.positions.len() + query.positions.len())?;
            if group.literals.iter().any(|&i| {
                group
                    .positions
                    .get(i)
                    .is_some_and(|&position| self.free(query, position))
            }) {
                continue;
            }
            at.truncate(0);
            key.truncate(0);
            let (mut i, mut j) = (0, 0);
            while let (Some(mine), Some(theirs)) = (group.positions.get(i), query.positions.get(j))
            {
                match mine.cmp(theirs) {
                    Ordering::Less => i += 1,
                    Ordering::Greater => j += 1,
                    Ordering::Equal => {
                        at.add(&mut self.budget, i)?;
                        let ctor = query.ctors.get(j).copied().unwrap_or(WILD);
                        key.add(&mut self.budget, ctor)?;
                        i += 1;
                        j += 1;
                    }
                }
            }
            if at.is_empty() {
                out.add_all(&mut self.budget, group.rows.iter().map(|&(_, row)| row))?;
            } else {
                self.meet(group, at, key, out)?;
            }
        }
        self.scratch = scratch;
        Ok(())
    }

    /// Adds to `out` the rows of `group` whose constructors at its
    /// positions `at`, by index, are `key`: out of the view by `at`, which
    /// is built once the scans for `at` have cost as much as it does.
    fn meet(
        &mut self,
        group: &mut Group,
        at: &Paid<usize>,
        key: &[CtorId],
        out: &mut Paid<ListId>,
    ) -> Checked<()> {
        if !group.views.contains_key(&at[..]) {
            let view_cost = group.rows.len().saturating_mul(1 + at.len());
            let scanned = group.scans.get(&at[..]).copied().unwrap_or(0);
            if scanned < view_cost {
                let cost = self.scan(group, at, key, out)?;
                let total = scanned.saturating_add(cost);
                match group.scans.get_mut(&at[..]) {
                    Some(cost) => *cost = total,
                    None => {
                        let positions = at.copy(&mut self.budget)?;
                        group.scans.put(&mut self.budget, positions, total)?;
                    }
                }
                return Ok(());
            }
            let mut view = self.budget.map();
            for (ctors, row) in group.rows.iter() {
                let row_key = self.key(ctors, at)?;
                self.file(&mut view, row_key, *row)?;
            }
            let positions = at.copy(&mut self.budget)?;
            group.views.put(&mut self.budget, positions, view)?;
        }
        if let Some(rows) = group.views.get(&at[..]).and_then(|view| view.get(key)) {
            out.add_all(&mut self.budget, rows.iter().copied())?;
        }
        Ok(())
    }

    /// Adds to `out` the rows of `group` whose constructors at its
    /// positions `at` are `key`, comparing each row until it differs; the
    /// work that took.
    fn scan(
        &mut self,
        group: &Group,
        at: &[usize],
        key: &[CtorId],
        out: &mut Paid<ListId>,
    ) -> Checked<usize> {
        let mut cost = 0usize;
        for (ctors, row) in group.rows.iter() {
            let same = at
                .iter()
                .zip(key)
                .take_while(|&(&i, want)| ctors.get(i) == Some(want))
                .count();
            self.budget.charge(1 + same)?;
            cost = cost.saturating_add(1 + same);
            if same == at.len() {
                out.add(&mut self.budget, *row)?;
            }
        }
        Ok(cost)
    }

    /// The constructors `ctors` of a row at its positions `at`, by index.
    fn key(&mut self, ctors: &[CtorId], at: &[usize]) -> Checked<Paid<CtorId>> {
        let key = at.iter().map(|&i| ctors.get(i).copied().unwrap_or(WILD));
        self.budget.list_of(key)
    }

    /// Files `row` in `view` under `key`.
    fn file(&mut self, view: &mut View, key: Paid<CtorId>, row: ListId) -> Checked<()> {
        match view.get_mut(&key[..]) {
            Some(rows) => rows.add(&mut self.budget, row),
            None => {
                let mut rows = self.budget.list();
                rows.add(&mut self.budget, row)?;
                view.put(&mut self.budget, key, rows)?;
                Ok(())
            }
        }
    }

    /// What `pat` constrains: the constraints last found, when they were
    /// `pat`'s, as a query and then its row ask for the same.
    pub(super) fn constraints_of(&mut self, pat: PatId) -> Checked<Constraints> {
        match self.last.take() {
            Some((cached, constraints)) if cached == pat => Ok(constraints),
            Some(_) | None => self.constraints(pat),
        }
    }

    /// What `pat` constrains. What a `|` allows is left to the search:
    /// only its position is kept.
    fn constraints(&mut self, pat: PatId) -> Checked<Constraints> {
        let mut scratch = std::mem::replace(&mut self.scratch, Scratch::new(&self.budget));
        let (found, stack) = (&mut scratch.found, &mut scratch.stack);
        found.truncate(0);
        stack.truncate(0);
        let mut ors: Paid<PosId> = self.budget.list();
        let mut next = Some((ROOT, pat));
        loop {
            if let Some((at, pat)) = next.take() {
                match self.shapes.get(pat).copied() {
                    Some(Shape::Ctor(ctor, fields)) => {
                        found.add(&mut self.budget, (at, ctor))?;
                        stack.add(&mut self.budget, (at, ctor, fields, 0))?;
                    }
                    Some(Shape::Or(_)) => ors.add(&mut self.budget, at)?,
                    Some(Shape::Wild) | None => {}
                }
            }
            let Some(top) = stack.last_mut() else {
                break;
            };
            let (at, ctor, fields, field) = *top;
            let Some((item, rest)) = self.rows.split(fields) else {
                stack.pop();
                continue;
            };
            *top = (at, ctor, rest, field + 1);
            self.budget.charge(1)?;
            if item != WILD {
                next = Some((self.position(at, ctor, field)?, item));
            }
        }
        found.sort_unstable();
        ors.sort_unstable();
        let positions = self.budget.list_of(found.iter().map(|&(at, _)| at))?;
        let ctors = self.budget.list_of(found.iter().map(|&(_, ctor)| ctor))?;
        self.scratch = scratch;
        Ok(Constraints {
            positions,
            ctors,
            ors,
        })
    }

    /// Whether `query` allows any value at `at`: it names no constructor
    /// there, and no `|` of it is there or around it.
    fn free(&self, query: &Constraints, at: PosId) -> bool {
        if query.positions.binary_search(&at).is_ok() {
            return false;
        }
        let mut at = at;
        loop {
            if query.ors.binary_search(&at).is_ok() {
                return false;
            }
            if at == ROOT {
                return true;
            }
            at = self.parents.get(at).copied().unwrap_or(ROOT);
        }
    }

    /// The position of field `field` of `ctor` at `parent`.
    fn position(&mut self, parent: PosId, ctor: CtorId, field: usize) -> Checked<PosId> {
        if let Some(&at) = self.positions.get(&(parent, ctor, field)) {
            return Ok(at);
        }
        let at = self.parents.len();
        self.parents.add(&mut self.budget, parent)?;
        self.positions
            .put(&mut self.budget, (parent, ctor, field), at)?;
        Ok(at)
    }
}
