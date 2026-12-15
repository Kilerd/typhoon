//! The missing values of a non-exhaustive `match` (RFC-0008 §4.4 #3),
//! found depth-first with constructors in domain order. The search keeps
//! its own stack, one frame per column, and enters only the sub-problems
//! the usefulness search says have a missing value, so the work follows
//! the witnesses it finds rather than every way of covering the rest.
//!
//! A witness is built only as it is listed: a constructor no row names
//! gets its fields when a row starting with it is, and the rows below it
//! are moved up rather than copied, except where another constructor no
//! row names starts rows with them too.

use super::budget::Paid;
use super::{
    Checked, CtorId, ListId, NIL, Problem, Specialized, Usefulness, Witness, ctor_fields, domain,
};
use crate::matching::patterns::Ctor;
use crate::types::{TypeId, TypeTable};

/// What a frame does with one constructor of its column.
enum Task {
    /// Searches the values built by a constructor some row names: the rows
    /// that can match one.
    Covered(CtorId, Specialized),
    /// Lists the values no row names, which start with this constructor,
    /// or with any value when `None`.
    Missing(Option<CtorId>),
}

/// What a frame waits on the frame above it for.
enum Waiting {
    /// The fields of a constructor with this many fields.
    Fields(CtorId, usize),
    /// The rest of the values that start with a constructor no row names.
    Rest(Option<CtorId>),
}

/// Witness rows, each kept last column first.
type Rows = Paid<Paid<Witness>>;

/// One column being searched: the witnesses of `rows` over that column,
/// of type `ty`, then the columns `rest`.
struct Frame {
    rows: Paid<ListId>,
    ty: TypeId,
    rest: ListId,
    /// The tasks left, the next one last.
    tasks: Paid<Task>,
    /// How many of `tasks` are [`Task::Missing`].
    missing: usize,
    waiting: Option<Waiting>,
    /// The witness rows found.
    out: Rows,
    limit: usize,
    /// The witness rows of the rows that match anything in this column,
    /// over the columns after it.
    defaults: Option<Rows>,
}

/// A search started on some rows: answered at once, or a frame to run.
enum Opened {
    Found(Rows),
    Frame(Frame),
}

impl Usefulness {
    /// Up to `limit` values of the subject type `ty` that no arm so far
    /// matches. Every constructor of an incomplete finite column that no
    /// row names is its own witness; the values of an `int` or `str` column
    /// that no row names make one wildcard witness.
    pub(crate) fn witnesses(
        &mut self,
        types: &TypeTable,
        ty: TypeId,
        limit: usize,
    ) -> Checked<Paid<Witness>> {
        let tys = self.cols.cons(&mut self.budget, ty, NIL)?;
        let rows = self.arms.all.copy(&mut self.budget)?;
        let found = self.search(types, rows, tys, limit);
        self.forget();
        let mut found = found?;
        found.reverse();
        let mut out = self.budget.list();
        while let Some(mut row) = found.pop() {
            if let Some(witness) = row.pop() {
                out.add(&mut self.budget, witness)?;
            }
        }
        Ok(out)
    }

    /// Up to `limit` witness rows of `rows` over the columns `tys`.
    fn search(
        &mut self,
        types: &TypeTable,
        rows: Paid<ListId>,
        tys: ListId,
        limit: usize,
    ) -> Checked<Rows> {
        let mut stack = self.budget.list();
        match self.open(types, rows, tys, limit)? {
            Opened::Found(found) => return Ok(found),
            Opened::Frame(frame) => stack.add(&mut self.budget, frame)?,
        }
        let mut found: Option<Rows> = None;
        loop {
            let Some(frame) = stack.last_mut() else {
                return Ok(found.unwrap_or_else(|| self.budget.list()));
            };
            if let Some(below) = found.take() {
                self.absorb(types, frame, below)?;
            }
            let task = if frame.out.len() < frame.limit {
                frame.tasks.pop()
            } else {
                None
            };
            let next = match task {
                None => {
                    found = stack.pop().map(|done| done.out);
                    continue;
                }
                Some(Task::Covered(ctor, below)) => {
                    frame.waiting = Some(Waiting::Fields(ctor, below.arity));
                    (below.rows, below.tys, frame.limit - frame.out.len())
                }
                Some(Task::Missing(head)) => {
                    frame.missing = frame.missing.saturating_sub(1);
                    if frame.defaults.is_some() {
                        self.emit_missing(types, frame, head)?;
                        continue;
                    }
                    // The values that start with `head` are needed only up
                    // to what the frame still lacks; a later missing head
                    // reuses them and needs fewer.
                    frame.waiting = Some(Waiting::Rest(head));
                    let rows = self.default_rows(&frame.rows)?;
                    (rows, frame.rest, frame.limit - frame.out.len())
                }
            };
            match self.open(types, next.0, next.1, next.2)? {
                Opened::Found(below) => found = Some(below),
                Opened::Frame(above) => stack.add(&mut self.budget, above)?,
            }
        }
    }

    /// Starts the search of `rows` over the columns `tys`. Equal rows are
    /// kept once: alternatives that leave the same rest would otherwise
    /// double the rows at every column.
    fn open(
        &mut self,
        types: &TypeTable,
        mut rows: Paid<ListId>,
        tys: ListId,
        limit: usize,
    ) -> Checked<Opened> {
        rows.sort_unstable();
        rows.dedup();
        self.budget.charge(1 + rows.len())?;
        let Some((ty, rest)) = self.cols.split(tys) else {
            let mut found = self.budget.list();
            if rows.is_empty() {
                let row = self.budget.list();
                found.add(&mut self.budget, row)?;
            }
            return Ok(Opened::Found(found));
        };
        let query = self.wild_prefix(self.cols.len(tys), NIL)?;
        let asked = rows.copy(&mut self.budget)?;
        if !self.solve(types, Problem::new(asked, query, tys))? {
            return Ok(Opened::Found(self.budget.list()));
        }
        let (mut tasks, missing) = self.tasks(types, &rows, (ty, rest))?;
        tasks.reverse();
        self.stats.frames += 1;
        Ok(Opened::Frame(Frame {
            rows,
            ty,
            rest,
            tasks,
            missing,
            waiting: None,
            out: self.budget.list(),
            limit,
            defaults: None,
        }))
    }

    /// The tasks of the first column of `rows`, of type `col.0` before the
    /// columns `col.1`, in the order witnesses are listed, and how many are
    /// missing constructors: the domain's order for a finite domain; else
    /// the literals the rows name, by value, then the values they do not.
    fn tasks(
        &mut self,
        types: &TypeTable,
        rows: &[ListId],
        col: (TypeId, ListId),
    ) -> Checked<(Paid<Task>, usize)> {
        let mut named = self.head_ctors(rows)?;
        let mut tasks = self.budget.list();
        let Some(domain) = domain(types, col.0) else {
            let ctors = &self.ctors;
            named.sort_unstable_by(|&a, &b| {
                literal_key(ctors.get(a)).cmp(&literal_key(ctors.get(b)))
            });
            let mut below = self.specialize(types, rows, &named, col)?;
            below.reverse();
            for &id in named.iter() {
                let Some(part) = below.pop() else {
                    break;
                };
                tasks.add(&mut self.budget, Task::Covered(id, part))?;
            }
            tasks.add(&mut self.budget, Task::Missing(None))?;
            return Ok((tasks, 1));
        };
        if named.is_empty() {
            tasks.add(&mut self.budget, Task::Missing(None))?;
            return Ok((tasks, 1));
        }
        self.budget.charge(domain.len())?;
        let mut ids = self.budget.list();
        for index in 0..domain.len() {
            let Some(ctor) = domain.nth(index) else {
                break;
            };
            let id = self.ctor(&ctor)?;
            ids.add(&mut self.budget, id)?;
        }
        let mut covered = self.budget.list();
        for &id in ids.iter() {
            if named.binary_search(&id).is_ok() {
                covered.add(&mut self.budget, id)?;
            }
        }
        let mut below = self.specialize(types, rows, &covered, col)?;
        below.reverse();
        let mut missing = 0;
        for &id in ids.iter() {
            let part = if named.binary_search(&id).is_ok() {
                below.pop()
            } else {
                None
            };
            let task = match part {
                Some(part) => Task::Covered(id, part),
                None => {
                    missing += 1;
                    Task::Missing(Some(id))
                }
            };
            tasks.add(&mut self.budget, task)?;
        }
        Ok((tasks, missing))
    }

    /// Takes the witness rows `below`, found for the task `frame` waits on.
    fn absorb(&mut self, types: &TypeTable, frame: &mut Frame, mut below: Rows) -> Checked<()> {
        match frame.waiting.take() {
            Some(Waiting::Fields(ctor, arity)) => {
                below.reverse();
                while let Some(mut row) = below.pop() {
                    // The fields are the first columns, so the last ones kept.
                    let mut fields = row.split_last(&mut self.budget, arity)?;
                    fields.reverse();
                    row.add(&mut self.budget, Witness::Ctor(ctor, fields))?;
                    frame.out.add(&mut self.budget, row)?;
                }
            }
            Some(Waiting::Rest(head)) => {
                frame.defaults = Some(below);
                self.emit_missing(types, frame, head)?;
            }
            None => {}
        }
        Ok(())
    }

    /// Adds a witness row starting with `head` for each default row of
    /// `frame`, up to its limit: the default rows themselves when no other
    /// missing constructor of the frame needs them, copies otherwise.
    fn emit_missing(
        &mut self,
        types: &TypeTable,
        frame: &mut Frame,
        head: Option<CtorId>,
    ) -> Checked<()> {
        let arity = head
            .and_then(|id| self.ctors.get(id))
            .map_or(0, |ctor| ctor_fields(types, ctor, frame.ty).len());
        let Some(defaults) = frame.defaults.as_mut() else {
            return Ok(());
        };
        if frame.missing == 0 {
            defaults.reverse();
        }
        let mut next = 0;
        while frame.out.len() < frame.limit {
            let row = if frame.missing == 0 {
                defaults.pop()
            } else {
                match defaults.get(next) {
                    Some(row) => Some(self.copy_row(row)?),
                    None => None,
                }
            };
            let Some(mut row) = row else {
                break;
            };
            next += 1;
            let witness = self.missing_witness(head, arity)?;
            row.add(&mut self.budget, witness)?;
            frame.out.add(&mut self.budget, row)?;
        }
        Ok(())
    }

    /// The witness of a value built by `head` with `arity` fields, any
    /// value in each, or of any value when `head` is `None`.
    fn missing_witness(&mut self, head: Option<CtorId>, arity: usize) -> Checked<Witness> {
        let Some(ctor) = head else {
            return Ok(Witness::Wild);
        };
        let fields = self.budget.list_of((0..arity).map(|_| Witness::Wild))?;
        Ok(Witness::Ctor(ctor, fields))
    }

    /// A copy of the witness row `row`, paid for as it is made.
    fn copy_row(&mut self, row: &[Witness]) -> Checked<Paid<Witness>> {
        let mut copy = self.budget.list();
        for witness in row {
            let witness = match witness {
                Witness::Wild => Witness::Wild,
                Witness::Ctor(ctor, fields) => Witness::Ctor(*ctor, self.copy_row(fields)?),
            };
            copy.add(&mut self.budget, witness)?;
        }
        Ok(copy)
    }
}

/// The order the literals an `int` or `str` column names are listed in:
/// by value.
fn literal_key(ctor: Option<&Ctor>) -> (i64, &str) {
    match ctor {
        Some(Ctor::Int(value)) => (*value, ""),
        Some(Ctor::Str(text)) => (0, text.as_str()),
        Some(
            Ctor::Variant(_)
            | Ctor::Bool(_)
            | Ctor::None
            | Ctor::Present
            | Ctor::Result(_)
            | Ctor::Tuple,
        )
        | None => (0, ""),
    }
}
