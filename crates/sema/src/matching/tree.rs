//! Decision trees (RFC-0008 §4.8 #2): the arms of a `match` compiled into
//! tests that each look at one part of the subject once, an enum tag or an
//! `int` through one `Stmt::Switch`.
//!
//! The tree is built over *occurrences*, the parts of the subject a test or
//! a binding reads: the subject itself, and the fields of a constructor a
//! test has established, which the emitted code stores into hidden locals
//! at the start of that case ([`emit`]). The same field of the same
//! constructor of the same occurrence is one occurrence on every path that
//! reads it, held by one local.
//!
//! Building is bounded, and a tree that would pass any bound is dropped for
//! the arm-by-arm lowering:
//! - [`MAX_DECISION_NODES`] bounds what the tree emits;
//! - [`MAX_COST_RATIO`] bounds it against what testing the arms one by one
//!   costs ([`linear_cost`]);
//! - [`MAX_DECISION_DEPTH`] bounds how deep it nests, with the trees in
//!   its arms;
//! - [`MAX_DECISION_WORK`] bounds the rows and text building it copies;
//! - [`MAX_TREE_SLOTS`] bounds the wasm locals the trees of one function
//!   take;
//! - [`MAX_FUNCTION_TREE_NODES`] bounds the superlinear excess nodes and
//!   wasm control blocks the trees of one function add past arm-by-arm
//!   lowering.
//!
//! Building has no side effect, so dropping a tree costs only the work done
//! on it.

mod emit;

use std::collections::HashMap;
use std::collections::hash_map::Entry;

use typhoon_diag::{FileId, Span};

use super::lower::ArmLowering;
use super::patterns::{Ctor, Pat, PatKind};
use super::usefulness::{ctor_count, ctor_fields};
use crate::types::{Type, TypeId, TypeTable};

/// The most nodes the tree of one `match` may have: its tests and leaves,
/// the statements its cases and leaves emit to read a field or store a
/// binding, the comparisons of a `str` test, and the entries of an enum
/// test's jump table that no case takes. A `match` whose tree would have
/// more is lowered arm by arm.
const MAX_DECISION_NODES: usize = 4096;

/// How many times the cost of testing its arms one by one ([`linear_cost`])
/// a tree may cost, counted as its nodes but for the jump-table entries.
const MAX_COST_RATIO: usize = 8;

/// The cost the tree of a `match` of more than one arm may reach, whatever
/// its arms cost one by one. A `match` of one arm is not tested arm by arm,
/// so its tree may cost only [`MAX_COST_RATIO`] times what storing that
/// arm's bindings does.
const MIN_COST_LIMIT: usize = 128;

/// The most tests on one path through a tree, less those the trees nested
/// in its arms add to a path. Tests on a path can nest the code below them
/// deeper than the arm-by-arm lowering, which nests no deeper than the
/// patterns, so a tree with more is not built.
pub(crate) const MAX_DECISION_DEPTH: usize = 32;

/// The most work building one tree may take: one unit for each pattern
/// slot copied into the rows of the matrices below its root, and two for
/// each word (8 bytes) of the text of each `str` literal pattern, which is
/// hashed and compared once to number it ([`Builder::number_literals`]),
/// and two more each time it is copied into the tree and its code.
const MAX_DECISION_WORK: usize = 1 << 20;

/// The most wasm locals the trees of one function may take, counted as
/// wasm lays a value out (one per scalar, a tuple member by member):
/// - the hidden local of each field they read;
/// - the hidden `match.case` of each `str` test, and `match.arm` of a tree
///   that several leaves reach an arm of;
/// - the `int` local the wasm backend holds the value of a `Stmt::Switch`
///   in, for each one that is not on an enum tag;
/// - the copy it makes of a value each time it tests or reads a part of
///   one that is not a tuple or a scalar.
///
/// Some of these count more than the backend takes: testing the tag of an
/// enum that holds no payload in place, testing a `T | None` held as a
/// pointer, and binding a tagged `T | None` that is not narrowed copy
/// nothing. The count only has to cover what the backend takes, which
/// `crates/codegen-wasm/tests/match_locals.rs` checks on every tree the
/// tests build. Past it, a `match` is lowered arm by arm.
pub(crate) const MAX_TREE_SLOTS: usize = 8192;

/// The most superlinear excess nodes and wasm control blocks the trees of one
/// function may add together past what their arms cost one by one
/// ([`linear_cost`] and [`linear_blocks`]). Each tree tracks both its node
/// count apart from jump-table holes (unchanged for the single-tree bounds)
/// and the wasm control blocks it opens—including the secondary
/// `Stmt::Switch` dispatch on `match.arm` for shared arms—and pays
/// `excess = max(tests - linear_cost, blocks - linear_blocks)` from the
/// function budget. Trees are checked in real time while building; past what
/// earlier trees left, a `match` is lowered arm by arm.
pub(crate) const MAX_FUNCTION_TREE_NODES: usize = MAX_DECISION_NODES;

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
    /// The wasm value slots the tree takes, toward [`MAX_TREE_SLOTS`].
    pub(crate) slots: usize,
    /// The superlinear excess (`max(node_excess, block_excess)`) it costs,
    /// toward [`MAX_FUNCTION_TREE_NODES`].
    pub(crate) nodes: usize,
    /// The most tests on one path through it.
    pub(crate) depth: usize,
}

/// What one tree may take of what the trees of its function have left.
pub(crate) struct Room {
    /// The wasm value slots, toward [`MAX_TREE_SLOTS`].
    pub(crate) slots: usize,
    /// The nodes, toward [`MAX_FUNCTION_TREE_NODES`].
    pub(crate) nodes: usize,
    /// The tests on one path, toward [`MAX_DECISION_DEPTH`].
    pub(crate) depth: usize,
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

/// A constructor as a key of the index of a split: a `str` literal by the
/// number its text was given, so that the index reads no text.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Key<'p> {
    Literal(u32),
    Ctor(&'p Ctor),
}

/// What building one tree has spent, each against its limit.
#[derive(Default)]
struct Spent {
    nodes: usize,
    /// The jump-table entries among `nodes`, which test nothing.
    holes: usize,
    /// The wasm control blocks (`block` / `if`) the emitted tree opens.
    blocks: usize,
    work: usize,
    slots: usize,
    /// The most tests on one path so far.
    depth: usize,
    /// Whether two leaves reach one arm, which takes `match.arm`.
    shared: bool,
}

/// The limits of one tree that depend on its `match` and its function.
struct Limits {
    /// The most `nodes - holes` may reach.
    cost: usize,
    /// What testing the arms one by one costs ([`linear_cost`]).
    linear: usize,
    /// The wasm control blocks the arms open one by one ([`linear_blocks`]).
    linear_blocks: usize,
    room: Room,
}

/// Builds one tree.
struct Builder<'t> {
    types: &'t TypeTable,
    occurrences: Vec<TypeId>,
    /// The occurrence of each field read so far, by the occurrence it is
    /// read from, its constructor, and its index.
    fields: HashMap<(Occ, Ctor, usize), Occ>,
    /// The wasm value slots of each type measured so far, as
    /// [`TypeTable::leaf_count`] caps them.
    widths: HashMap<TypeId, usize>,
    /// The number of the text of each `str` literal pattern of the arms,
    /// by the pattern's address: equal texts have one number.
    literals: HashMap<*const Pat, u32>,
    leaves: Vec<usize>,
    spent: Spent,
    limits: Limits,
}

impl Tree {
    /// The tree of `arms` on a subject of type `ty`, which may take what
    /// `room` leaves, or `None` when it would pass one of the bounds of
    /// building it.
    pub(crate) fn build(
        types: &TypeTable,
        arms: &[ArmLowering],
        ty: TypeId,
        room: Room,
    ) -> Option<Tree> {
        // Every arm of a checked `match` is reachable, so each takes a leaf.
        if arms.len() >= MAX_DECISION_NODES {
            return None;
        }
        let linear = linear_cost(types, arms, ty);
        let linear_blocks = linear_blocks(types, arms, ty);
        // One arm is entered untested, so a tree could only add tests to it.
        let least = if arms.len() > 1 { MIN_COST_LIMIT } else { 0 };
        let mut builder = Builder {
            types,
            occurrences: vec![ty],
            fields: HashMap::new(),
            widths: HashMap::new(),
            literals: HashMap::new(),
            leaves: vec![0; arms.len()],
            spent: Spent::default(),
            limits: Limits {
                cost: linear.saturating_mul(MAX_COST_RATIO).max(least),
                linear,
                linear_blocks,
                room,
            },
        };
        builder.number_literals(arms)?;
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
        let tests = builder.spent.nodes.saturating_sub(builder.spent.holes);
        let excess = tests
            .saturating_sub(linear)
            .max(builder.spent.blocks.saturating_sub(linear_blocks));
        Some(Tree {
            root,
            occurrences: builder.occurrences,
            leaves: builder.leaves,
            slots: builder.spent.slots,
            nodes: excess,
            depth: builder.spent.depth,
        })
    }
}

impl<'t> Builder<'t> {
    /// Whether `nodes` more nodes (`holes` of them jump-table entries) and
    /// `blocks` more wasm control blocks stay within [`MAX_DECISION_NODES`],
    /// the cost limit, and what earlier trees left of
    /// [`MAX_FUNCTION_TREE_NODES`].
    fn fits(&self, nodes: usize, holes: usize, blocks: usize) -> bool {
        let total = self.spent.nodes.saturating_add(nodes);
        let tests = total.saturating_sub(self.spent.holes.saturating_add(holes));
        let node_excess = tests.saturating_sub(self.limits.linear);
        let block_excess = self
            .spent
            .blocks
            .saturating_add(blocks)
            .saturating_sub(self.limits.linear_blocks);
        let excess = node_excess.max(block_excess);
        total <= MAX_DECISION_NODES && tests <= self.limits.cost && excess <= self.limits.room.nodes
    }

    /// Counts `count` more nodes, `holes` of them jump-table entries;
    /// `None` past [`MAX_DECISION_NODES`], the cost limit, or the room left.
    fn add_nodes(&mut self, count: usize, holes: usize) -> Option<()> {
        let fits = self.fits(count, holes, 0);
        self.spent.nodes = self.spent.nodes.saturating_add(count);
        self.spent.holes = self.spent.holes.saturating_add(holes);
        fits.then_some(())
    }

    /// Counts `count` more wasm control blocks; `None` past the excess room
    /// left in [`MAX_FUNCTION_TREE_NODES`].
    fn add_blocks(&mut self, count: usize) -> Option<()> {
        let fits = self.fits(0, 0, count);
        self.spent.blocks = self.spent.blocks.saturating_add(count);
        fits.then_some(())
    }

    /// Counts `units` more work; `None` past [`MAX_DECISION_WORK`].
    fn add_work(&mut self, units: usize) -> Option<()> {
        self.spent.work = self.spent.work.saturating_add(units);
        (self.spent.work <= MAX_DECISION_WORK).then_some(())
    }

    /// Counts `count` more wasm value slots; `None` past the tree's limit.
    fn add_slots(&mut self, count: usize) -> Option<()> {
        self.spent.slots = self.spent.slots.saturating_add(count);
        (self.spent.slots <= self.limits.room.slots).then_some(())
    }

    /// Numbers the text of each `str` literal pattern of `arms`, equal texts
    /// alike, for the index of a split to look up without reading the text.
    /// Each literal pattern is paid for at a fixed rate, whatever the hash
    /// map does: a unit for each word to hash its text, and one for each to
    /// compare it with an equal text numbered before it. The map has room
    /// for every literal from the start, so it never grows, which would hash
    /// each text in it again.
    fn number_literals(&mut self, arms: &[ArmLowering]) -> Option<()> {
        let mut found: Vec<(&Pat, &str)> = Vec::new();
        let mut stack: Vec<&Pat> = arms.iter().rev().map(|arm| &arm.pat).collect();
        while let Some(pat) = stack.pop() {
            match &pat.kind {
                PatKind::Wild | PatKind::Bind(_) => {}
                PatKind::Or(alternatives) => stack.extend(alternatives.iter().rev()),
                PatKind::Ctor(Ctor::Str(text), _) => found.push((pat, text.as_str())),
                PatKind::Ctor(_, fields) => stack.extend(fields.iter().rev()),
            }
        }
        let mut texts: HashMap<&str, u32> = HashMap::with_capacity(found.len());
        self.literals.reserve(found.len());
        for (pat, text) in found {
            self.add_work(2 * literal_words(text.len()))?;
            let next = u32::try_from(texts.len()).ok()?;
            let number = *texts.entry(text).or_insert(next);
            self.literals.insert(std::ptr::from_ref(pat), number);
        }
        Some(())
    }

    /// The key of the constructor `ctor` of the pattern `head` in the index
    /// of a split; `None` for a literal that was not numbered.
    fn key<'p>(&self, head: &'p Pat, ctor: &'p Ctor) -> Option<Key<'p>> {
        match ctor {
            Ctor::Str(_) => self
                .literals
                .get(&std::ptr::from_ref(head))
                .map(|&number| Key::Literal(number)),
            Ctor::Variant(_)
            | Ctor::Bool(_)
            | Ctor::None
            | Ctor::Present
            | Ctor::Result(_)
            | Ctor::Tuple
            | Ctor::Int(_) => Some(Key::Ctor(ctor)),
        }
    }

    /// `row` copied, which is paid for.
    fn copy<'p>(&mut self, row: &Row<'p>) -> Option<Row<'p>> {
        self.add_work(1 + row.pats.len() + row.binds.len())?;
        Some(row.clone())
    }

    /// The wasm value slots of a value of `ty`, or one past
    /// [`MAX_TREE_SLOTS`] for any more: a type that holds another twice,
    /// nested, has far more slots than the program has types.
    fn width(&mut self, ty: TypeId) -> usize {
        self.types.leaf_count(ty, MAX_TREE_SLOTS, &mut self.widths)
    }

    /// The slots the wasm backend copies a value of `ty` into to test it or
    /// read a part of it: none for a scalar, which it tests where it is,
    /// and for a tuple, whose members it reads where they are held.
    fn copied(&mut self, ty: TypeId) -> usize {
        match self.types.get(ty) {
            Type::Int | Type::Bool | Type::Str | Type::Float | Type::Unit | Type::Tuple(_) => 0,
            Type::Enum(_)
            | Type::Optional(_)
            | Type::Result(..)
            | Type::Error
            | Type::Bytes
            | Type::List(_)
            | Type::Struct(_)
            | Type::Dict(..)
            | Type::Set(_)
            | Type::Opaque(_)
            | Type::CPtr => self.width(ty),
        }
    }

    /// The tree for `rows`, whose columns are the occurrences `occs`, under
    /// `depth` tests.
    fn node<'p>(&mut self, occs: &[Occ], rows: Vec<Row<'p>>, depth: usize) -> Option<Node> {
        self.add_nodes(1, 0)?;
        // The `match` is exhaustive, so some row is left: the first one
        // whose patterns all match anything is chosen.
        let first = rows.first()?;
        let Some(col) = first.pats.iter().position(|p| !p.is_catch_all()) else {
            return self.leaf(first, occs);
        };
        if depth >= self.limits.room.depth {
            return None;
        }
        self.spent.depth = self.spent.depth.max(depth + 1);
        let rows = self.expand_or(rows, col)?;
        let at = occs[col];
        let ty = self.occurrences[at];
        let split = self.split(&rows, col, at)?;
        let complete = ctor_count(self.types, ty) == Some(split.cases.len());
        let (compares, holes) = test_size(ty, &split.cases);
        let blocks = test_blocks(self.types, ty, split.cases.len(), complete);
        // Each case and the default take a node at least.
        let least = split.cases.len() + usize::from(!complete);
        if !self.fits(least + compares + holes, holes, blocks) {
            return None;
        }
        self.add_nodes(compares + holes, holes)?;
        self.add_blocks(blocks)?;
        // A type of one constructor is not tested.
        if !complete || split.cases.len() > 1 {
            let taken = self.copied(ty).saturating_add(test_locals(ty));
            self.add_slots(taken)?;
        }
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
        // A leaf stores each binding of its arm, taking the `T` out of a
        // `T | None` it was narrowed from.
        self.add_nodes(binds.len(), 0)?;
        for &(_, occ) in &binds {
            let ty = self.occurrences[occ];
            if self.types.is_tagged_optional(ty) {
                let copied = self.copied(ty);
                self.add_slots(copied)?;
            }
        }
        self.leaves[row.arm] += 1;
        // When an arm is first reached by a second leaf, `emit_tree` routes
        // it through a trailing `Stmt::Switch` on `match.arm`. Charge its
        // wasm control blocks (`+3` for the first shared arm: `$end`,
        // `$default`, and its case; `+1` for each additional shared arm) and
        // two wasm locals (`match.arm` and the switch temporary) without
        // altering the single-tree node bounds.
        if self.leaves[row.arm] == 2 {
            let blocks = if !self.spent.shared {
                self.spent.shared = true;
                self.add_slots(2)?;
                3
            } else {
                1
            };
            self.add_blocks(blocks)?;
        }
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
        // Each case takes a node, so the index holds no more constructors
        // than the nodes left, and is given room for them up front.
        let reserved = rows
            .len()
            .min(MAX_DECISION_NODES.saturating_sub(self.spent.nodes));
        let mut index: HashMap<Key<'p>, usize> = HashMap::with_capacity(reserved);
        let mut cases: Vec<(&'p Ctor, Vec<Specialized<'p>>)> = Vec::new();
        for row in rows {
            let head: &'p Pat = row.pats[col];
            if let PatKind::Ctor(ctor, _) = &head.kind {
                let key = self.key(head, ctor)?;
                if !index.contains_key(&key) {
                    if index.len() == reserved {
                        return None;
                    }
                    index.insert(key, cases.len());
                    cases.push((ctor, Vec::new()));
                }
            }
        }
        if !self.fits(cases.len(), 0, 0) {
            return None;
        }
        let mut default = Vec::new();
        for row in rows {
            let mut rest = self.copy(row)?;
            let head = rest.pats.remove(col);
            match &head.kind {
                PatKind::Ctor(ctor, fields) => {
                    let found = self
                        .key(head, ctor)
                        .and_then(|key| index.get(&key).copied());
                    let case = found.and_then(|i| cases.get_mut(i))?;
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
    /// match a value it built; the fields they test or bind become
    /// occurrences, before the rest of the columns, `rest`.
    fn case<'p>(
        &mut self,
        ctor: &Ctor,
        rows: Vec<Specialized<'p>>,
        at: Occ,
        rest: &[Occ],
        depth: usize,
    ) -> Option<Case> {
        // The case and the test it emits each copy the text of a `str`.
        if let Ctor::Str(text) = ctor {
            self.add_work(2 * literal_words(text.len()))?;
        }
        let parent = self.occurrences[at];
        let field_types = ctor_fields(self.types, ctor, parent);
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
        self.add_nodes(read.len(), 0)?;
        // Each read evaluates the occurrence it reads from.
        let copied = self.copied(parent);
        self.add_slots(copied.saturating_mul(read.len()))?;
        let mut fields = Vec::with_capacity(read.len());
        for &(i, ty) in &read {
            fields.push((i, self.field(at, ctor, i, ty)?));
        }
        let mut sub_occs: Vec<Occ> = fields.iter().map(|&(_, occ)| occ).collect();
        sub_occs.extend_from_slice(rest);
        let mut sub_rows = Vec::with_capacity(rows.len());
        for (named_fields, row) in rows {
            if read.is_empty() {
                sub_rows.push(row);
                continue;
            }
            self.add_work(read.len() + row.pats.len())?;
            let mut pats: Vec<&'p Pat> = Vec::with_capacity(read.len() + row.pats.len());
            pats.extend(
                read.iter()
                    .map(|&(i, _)| named_fields.and_then(|f| f.get(i)).unwrap_or(&WILD)),
            );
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

    /// The occurrence of field `index`, of type `ty`, of the value `ctor`
    /// built at `at`: the one an earlier path read it into, or a new one,
    /// whose hidden local takes its slots.
    fn field(&mut self, at: Occ, ctor: &Ctor, index: usize, ty: TypeId) -> Option<Occ> {
        let next = self.occurrences.len();
        match self.fields.entry((at, ctor.clone(), index)) {
            Entry::Occupied(slot) => return Some(*slot.get()),
            Entry::Vacant(slot) => {
                slot.insert(next);
            }
        }
        self.occurrences.push(ty);
        let width = self.width(ty);
        self.add_slots(width)?;
        Some(next)
    }
}

/// What a test of an occurrence of type `ty` emits besides its `cases`:
/// the comparisons of a `str` test, one per literal, and the entries of an
/// enum test's jump table that no case takes, one for every tag up to the
/// largest a case tests.
fn test_size(ty: TypeId, cases: &[(&Ctor, Vec<Specialized<'_>>)]) -> (usize, usize) {
    if ty == TypeId::STR {
        return (cases.len(), 0);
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
    (0, entries.saturating_sub(cases.len()))
}

/// The wasm control blocks (`block` / `if`) a test of `ty` with `cases`
/// explicit branches opens (`super::tree::emit`, `codegen-wasm` `emit_switch`).
fn test_blocks(types: &TypeTable, ty: TypeId, cases: usize, complete: bool) -> usize {
    if complete && cases <= 1 {
        return 0;
    }
    match types.get(ty) {
        Type::Str => cases.saturating_mul(3).saturating_add(1),
        Type::Enum(_) | Type::Int => cases
            .saturating_sub(if complete { 1 } else { 0 })
            .saturating_add(2),
        Type::Bool
        | Type::Unit
        | Type::Optional(_)
        | Type::Result(..)
        | Type::Tuple(_)
        | Type::Error
        | Type::Float
        | Type::Bytes
        | Type::List(_)
        | Type::Struct(_)
        | Type::Dict(..)
        | Type::Set(_)
        | Type::Opaque(_)
        | Type::CPtr => 1,
    }
}

/// The locals the wasm backend takes for a test of a value of `ty` besides a
/// copy of it: the `int` local its `Stmt::Switch` holds an `int` in, and
/// for a `str` also the hidden `match.case` that holds the index of the
/// literal it equals. A `Stmt::Switch` on an enum tag indexes its table
/// with the tag, and a type of two constructors is tested by one `if`.
fn test_locals(ty: TypeId) -> usize {
    if ty == TypeId::INT {
        1
    } else if ty == TypeId::STR {
        2
    } else {
        0
    }
}

/// The words of `bytes` bytes of `str` literal text: 8 bytes each, on a
/// host of any word size, so that whether a tree is built does not depend
/// on the host the compiler runs on (the playground's is 32-bit).
fn literal_words(bytes: usize) -> usize {
    bytes.div_ceil(8)
}

/// What the arms of a `match` on a subject of type `ty` cost lowered one by
/// one ([`super::lower`]), counted as a tree's nodes are, and never more
/// than that lowering emits:
/// - each arm but the last: the `if` it is tested by, and a test for each
///   constructor its pattern tests whose type has others;
/// - every arm: a store for each binding.
///
/// The last arm is entered untested, and a `|` with an alternative that
/// tests nothing is not tested. Fields are not counted: the lowering reads
/// one where a test needs it, or once before the arms when several do.
pub(super) fn linear_cost(types: &TypeTable, arms: &[ArmLowering], ty: TypeId) -> usize {
    let last = arms.len().saturating_sub(1);
    arms.iter()
        .enumerate()
        .map(|(index, arm)| {
            let tests = if index == last {
                0
            } else {
                pattern_tests(types, &arm.pat, ty)
            };
            let test = if tests > 0 {
                tests.saturating_add(1)
            } else {
                0
            };
            test.saturating_add(pattern_binds(types, &arm.pat, ty))
        })
        .fold(0, usize::saturating_add)
}

/// The wasm control blocks (`if`) the arms of a `match` on a subject of type
/// `ty` open when lowered one by one ([`super::lower`]):
/// - each arm before the last: its elementary tests (`t` tests join with
///   `t - 1` short-circuit `if`s inside 1 arm `if`, plus 1 `and` `if` when an
///   earlier arm can fall through);
/// - the last arm: 1 `if` to test `!match.done` when an earlier arm can fall
///   through, else 0.
fn linear_blocks(types: &TypeTable, arms: &[ArmLowering], ty: TypeId) -> usize {
    let last = arms.len().saturating_sub(1);
    let mut fell = false;
    let mut total = 0usize;
    for (index, arm) in arms.iter().enumerate() {
        let tests = if index == last {
            0
        } else {
            pattern_tests(types, &arm.pat, ty)
        };
        let guard = if fell { 1 } else { 0 };
        total = total.saturating_add(tests.saturating_add(guard));
        fell |= arm.falls;
    }
    total
}

/// The tests the arm-by-arm lowering emits for `pat` on a value of type
/// `ty`: one for each constructor whose type has others, and none for a `|`
/// one of whose alternatives tests nothing.
fn pattern_tests(types: &TypeTable, pat: &Pat, ty: TypeId) -> usize {
    match &pat.kind {
        PatKind::Wild | PatKind::Bind(_) => 0,
        PatKind::Or(alternatives) => {
            let mut sum = 0usize;
            for alt in alternatives {
                let tests = pattern_tests(types, alt, ty);
                if tests == 0 {
                    return 0;
                }
                sum = sum.saturating_add(tests);
            }
            sum
        }
        PatKind::Ctor(ctor, fields) => {
            let own = if ctor_count(types, ty) == Some(1) {
                0
            } else {
                1
            };
            let field_types = ctor_fields(types, ctor, ty);
            fields
                .iter()
                .zip(field_types.iter())
                .map(|(field, field_ty)| pattern_tests(types, field, field_ty))
                .fold(own, usize::saturating_add)
        }
    }
}

/// The bindings of `pat` the arm-by-arm lowering stores: all but those in a
/// `|`, which binds nothing.
fn pattern_binds(types: &TypeTable, pat: &Pat, ty: TypeId) -> usize {
    match &pat.kind {
        PatKind::Bind(_) => 1,
        PatKind::Ctor(ctor, fields) => fields
            .iter()
            .zip(ctor_fields(types, ctor, ty).iter())
            .map(|(field, field_ty)| pattern_binds(types, field, field_ty))
            .fold(0, usize::saturating_add),
        PatKind::Wild | PatKind::Or(_) => 0,
    }
}

#[cfg(test)]
mod tests;
