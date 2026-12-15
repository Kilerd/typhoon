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

use std::cmp::Ordering;
use std::collections::HashMap;
use std::rc::Rc;

use super::{Checked, Ctor, CtorId, ListId, PatId, Shape, Usefulness, WILD};

/// A position in a value: the value itself, or a field of the constructor
/// at a position.
pub(super) type PosId = usize;

/// The position of the value itself.
const ROOT: PosId = 0;

/// Rows of one column, grouped by the positions their patterns constrain.
#[derive(Default)]
pub(crate) struct RowIndex {
    groups: Vec<Group>,
    group_ids: HashMap<Rc<[PosId]>, usize>,
    /// Every row, in the order added.
    pub(super) all: Vec<ListId>,
}

/// The rows of a group by their constructors at some of its positions.
type View = HashMap<Vec<CtorId>, Vec<ListId>>;

/// What a pattern constrains, outside its `|`s.
struct Constraints {
    /// The positions it names a constructor at, sorted.
    positions: Rc<[PosId]>,
    /// The constructor at each.
    ctors: Vec<CtorId>,
    /// The positions of its `|`s, sorted.
    ors: Vec<PosId>,
}

/// The rows whose patterns constrain the same positions.
struct Group {
    /// Sorted.
    positions: Rc<[PosId]>,
    /// The indices of the positions that hold an `int` or `str`.
    literals: Vec<usize>,
    /// Each row, with its constructor at each position.
    rows: Vec<(Vec<CtorId>, ListId)>,
    /// For some of the positions, by index, the rows by their constructors
    /// there.
    views: HashMap<Rc<[usize]>, View>,
}

impl Usefulness {
    /// Adds the row holding `pat` to `index`.
    pub(crate) fn index_row(&mut self, index: &mut RowIndex, pat: PatId) -> Checked<()> {
        let Constraints {
            positions, ctors, ..
        } = self.constraints(pat)?;
        let row = self.row(pat);
        let next = index.groups.len();
        let at = *index.group_ids.entry(Rc::clone(&positions)).or_insert(next);
        if at == next {
            let literals = (0..ctors.len())
                .filter(|&i| matches!(self.ctors[ctors[i]], Ctor::Int(_) | Ctor::Str(_)))
                .collect();
            index.groups.push(Group {
                positions,
                literals,
                rows: Vec::new(),
                views: HashMap::new(),
            });
        }
        let Some(group) = index.groups.get_mut(at) else {
            return Ok(());
        };
        self.charge(1 + group.views.len() * ctors.len())?;
        for (indices, view) in &mut group.views {
            let key = indices.iter().map(|&i| ctors[i]).collect();
            view.entry(key).or_default().push(row);
        }
        group.rows.push((ctors, row));
        index.all.push(row);
        Ok(())
    }

    /// The rows of `index` that can match a value `pat` matches and that
    /// can keep it from being useful.
    pub(crate) fn candidates(&mut self, index: &mut RowIndex, pat: PatId) -> Checked<Vec<ListId>> {
        let query = self.constraints(pat)?;
        let Constraints {
            positions, ctors, ..
        } = &query;
        let mut out = Vec::new();
        for group in &mut index.groups {
            self.charge(1 + group.positions.len() + positions.len())?;
            if group
                .literals
                .iter()
                .any(|&i| self.free(&query, group.positions[i]))
            {
                continue;
            }
            let mut at = Vec::new();
            let mut key = Vec::new();
            let (mut i, mut j) = (0, 0);
            while let (Some(mine), Some(theirs)) = (group.positions.get(i), positions.get(j)) {
                match mine.cmp(theirs) {
                    Ordering::Less => i += 1,
                    Ordering::Greater => j += 1,
                    Ordering::Equal => {
                        at.push(i);
                        key.push(ctors[j]);
                        i += 1;
                        j += 1;
                    }
                }
            }
            if at.is_empty() {
                out.extend(group.rows.iter().map(|&(_, row)| row));
                continue;
            }
            if !group.views.contains_key(at.as_slice()) {
                self.charge(group.rows.len())?;
                let mut view = View::new();
                for (row_ctors, row) in &group.rows {
                    let row_key = at.iter().map(|&i| row_ctors[i]).collect();
                    view.entry(row_key).or_default().push(*row);
                }
                group.views.insert(at.as_slice().into(), view);
            }
            let found = group
                .views
                .get(at.as_slice())
                .and_then(|view| view.get(&key));
            out.extend(found.into_iter().flatten());
        }
        Ok(out)
    }

    /// What `pat` constrains. What a `|` allows is left to the search:
    /// only its position is kept.
    fn constraints(&mut self, pat: PatId) -> Checked<Constraints> {
        let mut found = Vec::new();
        let mut ors = Vec::new();
        let mut stack = vec![(ROOT, pat)];
        while let Some((at, pat)) = stack.pop() {
            match self.shapes[pat] {
                Shape::Ctor(ctor, fields) => {
                    found.push((at, ctor));
                    let items = self.rows.items(fields);
                    self.charge(1 + items.len())?;
                    for (field, &item) in items.iter().enumerate() {
                        if item != WILD {
                            stack.push((self.position(at, ctor, field), item));
                        }
                    }
                }
                Shape::Or(_) => ors.push(at),
                Shape::Wild => {}
            }
        }
        found.sort_unstable();
        ors.sort_unstable();
        Ok(Constraints {
            positions: found.iter().map(|&(at, _)| at).collect(),
            ctors: found.into_iter().map(|(_, ctor)| ctor).collect(),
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
    fn position(&mut self, parent: PosId, ctor: CtorId, field: usize) -> PosId {
        if let Some(&at) = self.positions.get(&(parent, ctor, field)) {
            return at;
        }
        let at = self.parents.len();
        self.parents.push(parent);
        self.positions.insert((parent, ctor, field), at);
        at
    }
}
