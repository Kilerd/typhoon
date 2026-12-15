//! Decision trees (RFC-0008 §4.8 #2): the arms of a `match` compiled into
//! tests that each look at one part of the subject once, an enum tag or an
//! `int` through one `Stmt::Switch`.
//!
//! The tree is built over *occurrences*, the parts of the subject a test or
//! a binding reads: the subject itself, and the fields of a constructor a
//! test has established, which the emitted code stores into hidden locals
//! at the start of that case ([`emit`]).
//!
//! Building is bounded three ways, and a tree that would pass any bound is
//! dropped for the arm-by-arm lowering: [`MAX_DECISION_NODES`] bounds what
//! the tree emits, [`MAX_DECISION_DEPTH`] how deep it nests, and
//! [`MAX_DECISION_WORK`] the rows building it copies. Building has no side
//! effect, so dropping a tree costs only the work done on it.

mod emit;

use std::collections::HashMap;

use typhoon_diag::{FileId, Span};

use super::lower::ArmLowering;
use super::patterns::{Ctor, Pat, PatKind};
use super::usefulness::{ctor_count, ctor_fields};
use crate::types::{TypeId, TypeTable};

/// The most nodes the tree of one `match` may have: its tests and leaves,
/// the statements its cases and leaves emit to read a field or store a
/// binding, the comparisons of a `str` test, and the entries of an enum
/// test's jump table that no case takes. A `match` whose tree would have
/// more is lowered arm by arm.
pub(crate) const MAX_DECISION_NODES: usize = 4096;

/// The most tests on one path through a tree. Each nests the code below it
/// one level deeper, and the arm-by-arm lowering nests no deeper than the
/// patterns, so a deeper tree is not built.
const MAX_DECISION_DEPTH: usize = 32;

/// The most pattern slots building one tree may copy into the rows of the
/// matrices below its root.
const MAX_DECISION_WORK: usize = 1 << 20;

/// The pattern of a field that no pattern names.
static WILD: Pat = Pat {
    kind: PatKind::Wild,
    span: Span {
        file: FileId::DUMMY,
        start: 0,
        end: 0,
    },
};

/// One part of the subject, by its index in [`Tree::occurrences`]; the
/// subject is `0`.
type Occ = usize;

/// A decision tree and the parts of the subject it reads.
pub(crate) struct Tree {
    root: Node,
    /// The type of each occurrence.
    occurrences: Vec<TypeId>,
    /// The number of leaves that reach each arm.
    leaves: Vec<usize>,
}

enum Node {
    /// Arm `arm` matches; each of its bindings takes the value of an
    /// occurrence.
    Leaf {
        arm: usize,
        binds: Vec<(usize, Occ)>,
    },
    /// Which constructor built the occurrence `at`.
    Test {
        at: Occ,
        cases: Vec<Case>,
        /// Every other value; `None` when the cases cover them all.
        default: Option<Box<Node>>,
    },
}

/// One constructor of a [`Node::Test`].
struct Case {
    ctor: Ctor,
    /// The fields the rest of the tree reads: the field index and the
    /// occurrence that holds it.
    fields: Vec<(usize, Occ)>,
    then: Node,
}

/// One row of the matrix a tree is built from: what is left of an arm's
/// pattern, one pattern per occurrence, and what it has bound so far.
#[derive(Clone)]
struct Row<'p> {
    pats: Vec<&'p Pat>,
    arm: usize,
    binds: Vec<(usize, Occ)>,
}

/// A row of the matrix of one constructor: the fields its head names,
/// `None` when the head was a catch-all and every field is a wildcard, and
/// the rest of the row.
type Specialized<'p> = (Option<&'p [Pat]>, Row<'p>);

/// The rows of a column split by their head: those of each constructor, in
/// the order the constructors first appear, and those of the default.
struct Split<'p> {
    cases: Vec<(&'p Ctor, Vec<Specialized<'p>>)>,
    default: Vec<Row<'p>>,
}

/// Builds one tree.
struct Builder<'t> {
    types: &'t TypeTable,
    occurrences: Vec<TypeId>,
    leaves: Vec<usize>,
    nodes: usize,
    work: usize,
}

impl Tree {
    /// The tree of `arms` on a subject of type `ty`, or `None` when it would
    /// pass one of the bounds of building it.
    pub(crate) fn build(types: &TypeTable, arms: &[ArmLowering], ty: TypeId) -> Option<Tree> {
        // Every arm of a checked `match` is reachable, so each takes a leaf.
        if arms.len() >= MAX_DECISION_NODES {
            return None;
        }
        let mut builder = Builder {
            types,
            occurrences: vec![ty],
            leaves: vec![0; arms.len()],
            nodes: 0,
            work: 0,
        };
        let rows = arms
            .iter()
            .enumerate()
            .map(|(arm, a)| Row {
                pats: vec![&a.pat],
                arm,
                binds: Vec::new(),
            })
            .collect();
        let root = builder.node(&[0], rows, 0)?;
        Some(Tree {
            root,
            occurrences: builder.occurrences,
            leaves: builder.leaves,
        })
    }
}

impl<'t> Builder<'t> {
    /// Counts `count` more nodes; `None` past [`MAX_DECISION_NODES`].
    fn add_nodes(&mut self, count: usize) -> Option<()> {
        self.nodes = self.nodes.saturating_add(count);
        (self.nodes <= MAX_DECISION_NODES).then_some(())
    }

    /// Counts `slots` more pattern slots copied; `None` past
    /// [`MAX_DECISION_WORK`].
    fn add_work(&mut self, slots: usize) -> Option<()> {
        self.work = self.work.saturating_add(slots);
        (self.work <= MAX_DECISION_WORK).then_some(())
    }

    /// `row` copied, which is paid for.
    fn copy<'p>(&mut self, row: &Row<'p>) -> Option<Row<'p>> {
        self.add_work(1 + row.pats.len() + row.binds.len())?;
        Some(row.clone())
    }

    /// The tree for `rows`, whose columns are the occurrences `occs`, under
    /// `depth` tests.
    fn node<'p>(&mut self, occs: &[Occ], rows: Vec<Row<'p>>, depth: usize) -> Option<Node> {
        self.add_nodes(1)?;
        // The `match` is exhaustive, so some row is left: the first one
        // whose patterns all match anything is chosen.
        let first = rows.first()?;
        let Some(col) = first.pats.iter().position(|p| !p.is_catch_all()) else {
            return self.leaf(first, occs);
        };
        if depth >= MAX_DECISION_DEPTH {
            return None;
        }
        let rows = self.expand_or(rows, col)?;
        let at = occs[col];
        let ty = self.occurrences[at];
        let split = self.split(&rows, col, at)?;
        let complete = ctor_count(self.types, ty) == Some(split.cases.len());
        // Each case and the default take a node at least.
        let extra = test_size(ty, &split.cases);
        let least = split.cases.len() + usize::from(!complete) + extra;
        if self.nodes.saturating_add(least) > MAX_DECISION_NODES {
            return None;
        }
        self.add_nodes(extra)?;
        let rest: Vec<Occ> = occs.iter().copied().filter(|&o| o != at).collect();
        let mut cases = Vec::with_capacity(split.cases.len());
        for (ctor, rows) in split.cases {
            cases.push(self.case(ctor, rows, at, &rest, depth)?);
        }
        let default = if complete {
            None
        } else {
            Some(Box::new(self.node(&rest, split.default, depth + 1)?))
        };
        Some(Node::Test { at, cases, default })
    }

    /// The leaf of `row`, whose patterns all match anything.
    fn leaf(&mut self, row: &Row<'_>, occs: &[Occ]) -> Option<Node> {
        let mut binds = row.binds.clone();
        for (pat, &occ) in row.pats.iter().zip(occs) {
            if let PatKind::Bind(binding) = pat.kind {
                binds.push((binding, occ));
            }
        }
        // A leaf stores each binding of its arm.
        self.add_nodes(binds.len())?;
        self.leaves[row.arm] += 1;
        Some(Node::Leaf {
            arm: row.arm,
            binds,
        })
    }

    /// `rows` with each `|` in column `col` replaced by one row per
    /// alternative.
    fn expand_or<'p>(&mut self, rows: Vec<Row<'p>>, col: usize) -> Option<Vec<Row<'p>>> {
        if !rows
            .iter()
            .any(|row| matches!(row.pats[col].kind, PatKind::Or(_)))
        {
            return Some(rows);
        }
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let head: &'p Pat = row.pats[col];
            match &head.kind {
                PatKind::Or(alternatives) => {
                    for alt in alternatives {
                        let mut copy = self.copy(&row)?;
                        copy.pats[col] = alt;
                        out.push(copy);
                    }
                }
                PatKind::Wild | PatKind::Bind(_) | PatKind::Ctor(..) => out.push(row),
            }
        }
        Some(out)
    }

    /// The rows of column `col`, the occurrence `at`, split by their head:
    /// a row whose head is a constructor goes to that constructor's rows,
    /// and one whose head is a catch-all to every constructor's rows and to
    /// the default, each in the order of `rows`.
    fn split<'p>(&mut self, rows: &[Row<'p>], col: usize, at: Occ) -> Option<Split<'p>> {
        let mut index: HashMap<&'p Ctor, usize> = HashMap::new();
        let mut cases: Vec<(&'p Ctor, Vec<Specialized<'p>>)> = Vec::new();
        for row in rows {
            let head: &'p Pat = row.pats[col];
            if let PatKind::Ctor(ctor, _) = &head.kind
                && !index.contains_key(ctor)
            {
                index.insert(ctor, cases.len());
                cases.push((ctor, Vec::new()));
            }
        }
        if self.nodes.saturating_add(cases.len()) > MAX_DECISION_NODES {
            return None;
        }
        let mut default = Vec::new();
        for row in rows {
            let mut rest = self.copy(row)?;
            let head = rest.pats.remove(col);
            match &head.kind {
                PatKind::Ctor(ctor, fields) => {
                    let case = index.get(ctor).and_then(|&i| cases.get_mut(i))?;
                    case.1.push((Some(fields.as_slice()), rest));
                }
                PatKind::Wild | PatKind::Bind(_) => {
                    if let PatKind::Bind(binding) = head.kind {
                        rest.binds.push((binding, at));
                    }
                    for case in &mut cases {
                        let copy = self.copy(&rest)?;
                        case.1.push((None, copy));
                    }
                    default.push(rest);
                }
                // Expanded before the split.
                PatKind::Or(_) => return None,
            }
        }
        Some(Split { cases, default })
    }

    /// The case of `ctor` at the occurrence `at`, with the `rows` that can
    /// match a value it built; the fields they test or bind become new
    /// occurrences, before the rest of the columns, `rest`.
    fn case<'p>(
        &mut self,
        ctor: &Ctor,
        rows: Vec<Specialized<'p>>,
        at: Occ,
        rest: &[Occ],
        depth: usize,
    ) -> Option<Case> {
        let field_types = ctor_fields(self.types, ctor, self.occurrences[at]);
        let mut named = vec![false; field_types.len()];
        for fields in rows.iter().filter_map(|(fields, _)| *fields) {
            self.add_work(fields.len())?;
            for (slot, pat) in named.iter_mut().zip(fields) {
                *slot |= !matches!(pat.kind, PatKind::Wild);
            }
        }
        // A field no row tests or binds is never read, and neither is a
        // `None`, which has one value.
        let read: Vec<(usize, TypeId)> = (0..field_types.len())
            .filter_map(|i| field_types.get(i).map(|ty| (i, ty)))
            .filter(|&(i, ty)| named[i] && ty != TypeId::UNIT)
            .collect();
        self.add_nodes(read.len())?;
        let fields: Vec<(usize, Occ)> = read
            .iter()
            .map(|&(i, ty)| {
                self.occurrences.push(ty);
                (i, self.occurrences.len() - 1)
            })
            .collect();
        let mut sub_occs: Vec<Occ> = fields.iter().map(|&(_, occ)| occ).collect();
        sub_occs.extend_from_slice(rest);
        let mut sub_rows = Vec::with_capacity(rows.len());
        for (fields, row) in rows {
            self.add_work(read.len())?;
            let mut pats: Vec<&'p Pat> = read
                .iter()
                .map(|&(i, _)| fields.and_then(|f| f.get(i)).unwrap_or(&WILD))
                .collect();
            pats.extend_from_slice(&row.pats);
            sub_rows.push(Row { pats, ..row });
        }
        let then = self.node(&sub_occs, sub_rows, depth + 1)?;
        Some(Case {
            ctor: ctor.clone(),
            fields,
            then,
        })
    }
}

/// What a test of an occurrence of type `ty` emits besides its `cases`: a
/// `str` test compares the occurrence with each literal, and the jump table
/// of an enum test has an entry for every tag up to the largest a case
/// tests, which the default takes unless a case does.
fn test_size(ty: TypeId, cases: &[(&Ctor, Vec<Specialized<'_>>)]) -> usize {
    if ty == TypeId::STR {
        return cases.len();
    }
    let entries = cases
        .iter()
        .filter_map(|(ctor, _)| match ctor {
            Ctor::Variant(tag) => usize::try_from(*tag).ok().map(|t| t.saturating_add(1)),
            Ctor::Int(_)
            | Ctor::Bool(_)
            | Ctor::None
            | Ctor::Present
            | Ctor::Result(_)
            | Ctor::Tuple
            | Ctor::Str(_) => None,
        })
        .max()
        .unwrap_or(0);
    entries.saturating_sub(cases.len())
}
