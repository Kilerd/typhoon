//! The missing values of a non-exhaustive `match` (RFC-0008 §4.4 #3),
//! found depth-first with constructors in domain order. The search keeps
//! its own stack, one frame per column, and enters only the sub-problems
//! the usefulness search says have a missing value, so the work follows
//! the witnesses it finds rather than every way of covering the rest.

use super::{
    Checked, CtorId, Domain, ListId, NIL, Problem, Specialized, Usefulness, Witness, ctor_fields,
    domain,
};
use crate::matching::patterns::Ctor;
use crate::types::{TypeId, TypeTable};

/// What a frame does with one constructor of its column.
enum Task {
    /// Searches the values built by a constructor some row names: the rows
    /// that can match one.
    Covered(CtorId, Specialized),
    /// Lists the values no row names, which start with this witness.
    Missing(Witness),
}

/// What a frame waits on the frame above it for.
enum Waiting {
    /// The fields of a constructor with this many fields.
    Fields(CtorId, usize),
    /// The rest of the values that start with a witness no row names.
    Rest(Witness),
}

/// One column being searched: the witnesses of `rows` over that column
/// then the columns `rest`.
struct Frame {
    rows: Vec<ListId>,
    rest: ListId,
    /// The tasks left, the next one last.
    tasks: Vec<Task>,
    waiting: Option<Waiting>,
    /// The witness rows found, each kept last column first.
    out: Vec<Vec<Witness>>,
    limit: usize,
    /// The witness rows of the rows that match anything in this column,
    /// over the columns after it.
    defaults: Option<Vec<Vec<Witness>>>,
}

/// A search started on some rows: answered at once, or a frame to run.
enum Opened {
    Found(Vec<Vec<Witness>>),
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
    ) -> Checked<Vec<Witness>> {
        let tys = self.cols.cons(ty, NIL);
        let rows = self.arms.all.clone();
        let found = self.search(types, rows, tys, limit);
        self.forget();
        Ok(found?.into_iter().filter_map(|mut row| row.pop()).collect())
    }

    /// Up to `limit` witness rows of `rows` over the columns `tys`, each
    /// kept last column first.
    fn search(
        &mut self,
        types: &TypeTable,
        rows: Vec<ListId>,
        tys: ListId,
        limit: usize,
    ) -> Checked<Vec<Vec<Witness>>> {
        let mut stack = match self.open(types, rows, tys, limit)? {
            Opened::Found(found) => return Ok(found),
            Opened::Frame(frame) => vec![frame],
        };
        let mut found: Option<Vec<Vec<Witness>>> = None;
        loop {
            let Some(frame) = stack.last_mut() else {
                return Ok(found.unwrap_or_default());
            };
            if let Some(below) = found.take() {
                self.absorb(frame, below);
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
                    if frame.defaults.is_some() {
                        emit_missing(frame, &head);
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
                Opened::Frame(above) => stack.push(above),
            }
        }
    }

    /// Starts the search of `rows` over the columns `tys`. Equal rows are
    /// kept once: alternatives that leave the same rest would otherwise
    /// double the rows at every column.
    fn open(
        &mut self,
        types: &TypeTable,
        mut rows: Vec<ListId>,
        tys: ListId,
        limit: usize,
    ) -> Checked<Opened> {
        rows.sort_unstable();
        rows.dedup();
        self.charge(1 + rows.len())?;
        let Some((ty, rest)) = self.cols.split(tys) else {
            return Ok(Opened::Found(if rows.is_empty() {
                vec![Vec::new()]
            } else {
                Vec::new()
            }));
        };
        let query = self.wild_prefix(self.cols.len(tys), NIL);
        if !self.solve(types, Problem::new(rows.clone(), query, tys))? {
            return Ok(Opened::Found(Vec::new()));
        }
        let mut tasks = self.tasks(types, &rows, (ty, rest))?;
        tasks.reverse();
        self.stats.frames += 1;
        Ok(Opened::Frame(Frame {
            rows,
            rest,
            tasks,
            waiting: None,
            out: Vec::new(),
            limit,
            defaults: None,
        }))
    }

    /// The tasks of the first column of `rows`, of type `col.0` before the
    /// columns `col.1`, in the order witnesses are listed: the domain's for
    /// a finite domain; else the literals the rows name, by value, then the
    /// values they do not.
    fn tasks(
        &mut self,
        types: &TypeTable,
        rows: &[ListId],
        col: (TypeId, ListId),
    ) -> Checked<Vec<Task>> {
        let named = self.head_ctors(rows)?;
        Ok(match domain(types, col.0) {
            Domain::Finite(_) if named.is_empty() => vec![Task::Missing(Witness::Wild)],
            Domain::Finite(all) => {
                self.charge(all.len())?;
                let ids: Vec<CtorId> = all.iter().map(|ctor| self.ctor(ctor)).collect();
                let covered: Vec<CtorId> = ids
                    .iter()
                    .copied()
                    .filter(|id| named.contains(id))
                    .collect();
                let mut below = self.specialize(types, rows, &covered, col)?.into_iter();
                let mut tasks = Vec::with_capacity(ids.len());
                for (ctor, id) in all.into_iter().zip(ids) {
                    let part = if named.contains(&id) {
                        below.next()
                    } else {
                        None
                    };
                    tasks.push(match part {
                        Some(part) => Task::Covered(id, part),
                        None => {
                            let arity = ctor_fields(types, &ctor, col.0).len();
                            Task::Missing(Witness::Ctor(ctor, vec![Witness::Wild; arity]))
                        }
                    });
                }
                tasks
            }
            Domain::Infinite => {
                let mut covered: Vec<CtorId> = named.into_iter().collect();
                covered.sort_by_key(|&id| literal_key(&self.ctors[id]));
                let below = self.specialize(types, rows, &covered, col)?;
                covered
                    .into_iter()
                    .zip(below)
                    .map(|(id, part)| Task::Covered(id, part))
                    .chain([Task::Missing(Witness::Wild)])
                    .collect()
            }
        })
    }

    /// Takes the witness rows `below`, found for the task `frame` waits on.
    fn absorb(&self, frame: &mut Frame, below: Vec<Vec<Witness>>) {
        match frame.waiting.take() {
            Some(Waiting::Fields(ctor, arity)) => {
                for mut row in below {
                    // The fields are the first columns, so the last ones kept.
                    let mut fields = row.split_off(row.len().saturating_sub(arity));
                    fields.reverse();
                    row.push(Witness::Ctor(self.ctors[ctor].clone(), fields));
                    frame.out.push(row);
                }
            }
            Some(Waiting::Rest(head)) => {
                frame.defaults = Some(below);
                emit_missing(frame, &head);
            }
            None => {}
        }
    }
}

/// Adds a witness row starting with `head` for each default row of `frame`,
/// up to its limit.
fn emit_missing(frame: &mut Frame, head: &Witness) {
    let Some(defaults) = &frame.defaults else {
        return;
    };
    for row in defaults {
        if frame.out.len() >= frame.limit {
            break;
        }
        let mut row = row.clone();
        row.push(head.clone());
        frame.out.push(row);
    }
}

/// The order the literals an `int` or `str` column names are listed in:
/// by value.
fn literal_key(ctor: &Ctor) -> (i64, &str) {
    match ctor {
        Ctor::Int(value) => (*value, ""),
        Ctor::Str(text) => (0, text.as_str()),
        Ctor::Variant(_)
        | Ctor::Bool(_)
        | Ctor::None
        | Ctor::Present
        | Ctor::Result(_)
        | Ctor::Tuple => (0, ""),
    }
}
