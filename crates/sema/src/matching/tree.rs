//! Decision trees (RFC-0008 §4.8 #2): the arms of a `match` compiled into
//! tests that each look at one part of the subject once, an enum tag or an
//! `int` through one `Stmt::Switch`.
//!
//! The tree is built over *occurrences*, the parts of the subject a test or
//! a binding reads: the subject itself, and the fields of a constructor a
//! test has established, which the emitted code stores into hidden locals
//! at the start of that case. Building has no side effect, so a tree that
//! outgrows [`MAX_DECISION_NODES`] is dropped for the linear lowering.
//!
//! An arm that several paths reach (through `|`, or patterns that overlap)
//! is not emitted on each of them: every path stores the arm's bindings and
//! the arm's index, and one `Stmt::Switch` after the tree runs the body.

use typhoon_diag::Span;

use super::lower::ArmLowering;
use super::patterns::{Ctor, Pat, PatKind};
use super::usefulness::{Matrix, WILD};
use crate::check::Checker;
use crate::hir;
use crate::protocols::build::{expr, int, local};
use crate::types::{Type, TypeId};

/// The size above which a `match` is lowered arm by arm instead: tests and
/// leaves together, per `match`.
pub(crate) const MAX_DECISION_NODES: usize = 4096;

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

/// Builds one tree.
struct Builder<'t> {
    matrix: Matrix<'t>,
    occurrences: Vec<TypeId>,
    leaves: Vec<usize>,
    nodes: usize,
}

impl Tree {
    /// The tree of `arms` on a subject of type `ty`, or `None` when it would
    /// have more than [`MAX_DECISION_NODES`] nodes.
    pub(crate) fn build(checker: &Checker<'_>, arms: &[ArmLowering], ty: TypeId) -> Option<Tree> {
        let mut builder = Builder {
            matrix: Matrix {
                types: &checker.types,
            },
            occurrences: vec![ty],
            leaves: vec![0; arms.len()],
            nodes: 0,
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
        let root = builder.node(&[0], rows)?;
        Some(Tree {
            root,
            occurrences: builder.occurrences,
            leaves: builder.leaves,
        })
    }
}

impl<'t> Builder<'t> {
    /// The tree for `rows`, whose columns are the occurrences `occs`.
    fn node<'p>(&mut self, occs: &[Occ], rows: Vec<Row<'p>>) -> Option<Node> {
        self.nodes += 1;
        if self.nodes > MAX_DECISION_NODES {
            return None;
        }
        // The `match` is exhaustive, so some row is left: the first one
        // whose patterns all match anything is chosen.
        let first = rows.first()?;
        let Some(col) = first.pats.iter().position(|p| !p.is_catch_all()) else {
            let mut binds = first.binds.clone();
            bind_column_values(&first.pats, occs, &mut binds);
            self.leaves[first.arm] += 1;
            return Some(Node::Leaf {
                arm: first.arm,
                binds,
            });
        };
        let rows = expand_or(rows, col);
        let at = occs[col];
        let ty = self.occurrences[at];
        let heads = head_ctors(&rows, col);
        let rest: Vec<Occ> = occs.iter().copied().filter(|&o| o != at).collect();
        if heads.is_empty() {
            return self.node(&rest, default_rows(&rows, col, at));
        }
        let complete = self.matrix.covers(&heads, ty);
        let mut cases = Vec::with_capacity(heads.len());
        for ctor in heads {
            cases.push(self.case(ctor, &rows, col, occs)?);
        }
        let default = if complete {
            None
        } else {
            Some(Box::new(self.node(&rest, default_rows(&rows, col, at))?))
        };
        Some(Node::Test { at, cases, default })
    }

    /// The case of `ctor` at column `col`: the rows that can match a value
    /// it built, with the fields they test or bind as new occurrences.
    fn case<'p>(&mut self, ctor: Ctor, rows: &[Row<'p>], col: usize, occs: &[Occ]) -> Option<Case> {
        let at = occs[col];
        let field_tys = self.matrix.fields(&ctor, self.occurrences[at]);
        let mut specialized: Vec<(Vec<&'p Pat>, Row<'p>)> = Vec::new();
        for row in rows {
            let mut rest = row.clone();
            let head = rest.pats.remove(col);
            let fields: Vec<&'p Pat> = match &head.kind {
                PatKind::Ctor(c, sub) if *c == ctor => sub.iter().collect(),
                PatKind::Ctor(..) | PatKind::Or(_) => continue,
                PatKind::Bind(binding) => {
                    rest.binds.push((*binding, at));
                    vec![&WILD; field_tys.len()]
                }
                PatKind::Wild => vec![&WILD; field_tys.len()],
            };
            specialized.push((fields, rest));
        }
        // A field no row tests or binds is never read, and neither is a
        // `None`, which has one value.
        let read: Vec<usize> = (0..field_tys.len())
            .filter(|&i| {
                field_tys[i] != TypeId::UNIT
                    && specialized
                        .iter()
                        .any(|(f, _)| !matches!(f[i].kind, PatKind::Wild))
            })
            .collect();
        let fields: Vec<(usize, Occ)> = read
            .iter()
            .map(|&i| {
                self.occurrences.push(field_tys[i]);
                (i, self.occurrences.len() - 1)
            })
            .collect();
        let mut sub_occs: Vec<Occ> = fields.iter().map(|&(_, occ)| occ).collect();
        sub_occs.extend(occs.iter().copied().filter(|&o| o != at));
        let sub_rows = specialized
            .into_iter()
            .map(|(f, mut row)| {
                let mut pats: Vec<&'p Pat> = read.iter().map(|&i| f[i]).collect();
                pats.append(&mut row.pats);
                Row { pats, ..row }
            })
            .collect();
        let then = self.node(&sub_occs, sub_rows)?;
        Some(Case { ctor, fields, then })
    }
}

/// Adds the bindings left in `pats`, all catch-alls, to `binds`.
fn bind_column_values(pats: &[&Pat], occs: &[Occ], binds: &mut Vec<(usize, Occ)>) {
    for (pat, &occ) in pats.iter().zip(occs) {
        if let PatKind::Bind(binding) = pat.kind {
            binds.push((binding, occ));
        }
    }
}

/// `rows` with each `|` in column `col` replaced by one row per
/// alternative.
fn expand_or<'p>(rows: Vec<Row<'p>>, col: usize) -> Vec<Row<'p>> {
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        match &row.pats[col].kind {
            PatKind::Or(alternatives) => {
                for alt in alternatives {
                    let mut copy = row.clone();
                    copy.pats[col] = alt;
                    out.push(copy);
                }
            }
            PatKind::Wild | PatKind::Bind(_) | PatKind::Ctor(..) => out.push(row),
        }
    }
    out
}

/// The distinct constructors in column `col`, in order of appearance.
fn head_ctors(rows: &[Row<'_>], col: usize) -> Vec<Ctor> {
    let mut out: Vec<Ctor> = Vec::new();
    for row in rows {
        if let PatKind::Ctor(ctor, _) = &row.pats[col].kind
            && !out.contains(ctor)
        {
            out.push(ctor.clone());
        }
    }
    out
}

/// The rows whose pattern in column `col` (the occurrence `at`) matches
/// anything, without that column.
fn default_rows<'p>(rows: &[Row<'p>], col: usize, at: Occ) -> Vec<Row<'p>> {
    let mut out = Vec::new();
    for row in rows {
        let mut rest = row.clone();
        match rest.pats.remove(col).kind {
            PatKind::Bind(binding) => rest.binds.push((binding, at)),
            PatKind::Wild => {}
            PatKind::Ctor(..) | PatKind::Or(_) => continue,
        }
        out.push(rest);
    }
    out
}

/// What emitting a tree needs besides the tree.
struct Emission {
    /// The local holding each occurrence, once its case has stored it.
    locals: Vec<Option<hir::LocalId>>,
    /// The bodies of the arms one leaf reaches, taken where they are
    /// emitted.
    inline: Vec<Option<hir::Block>>,
    /// The locals of each arm's bindings.
    bindings: Vec<Vec<hir::LocalId>>,
    /// The index of the arm a path through the tree chose, for the arms
    /// several paths reach.
    chosen: Option<hir::LocalId>,
    span: Span,
}

impl Checker<'_> {
    /// The statements of `tree`, for a subject stored in `subject` (none for
    /// a `None` subject); the arms several leaves reach run from one
    /// `Stmt::Switch` after it.
    pub(crate) fn emit_tree(
        &mut self,
        tree: Tree,
        subject: Option<hir::LocalId>,
        arms: Vec<ArmLowering>,
        span: Span,
    ) -> Vec<hir::Stmt> {
        let mut locals = vec![None; tree.occurrences.len()];
        locals[0] = subject;
        let shared = tree.leaves.iter().any(|&n| n > 1);
        let chosen = shared.then(|| self.declare_hidden("match.arm", TypeId::INT, span));
        let mut emission = Emission {
            locals,
            inline: Vec::with_capacity(arms.len()),
            bindings: Vec::with_capacity(arms.len()),
            chosen,
            span,
        };
        let mut after = Vec::new();
        for (index, arm) in arms.into_iter().enumerate() {
            emission.bindings.push(arm.locals);
            if tree.leaves[index] > 1 {
                after.push((index as i64, arm.body));
                emission.inline.push(None);
            } else {
                emission.inline.push(Some(arm.body));
            }
        }
        let mut stmts = Vec::new();
        if let Some(chosen) = chosen {
            stmts.push(hir::Stmt::Assign {
                local: chosen,
                value: int(-1, span),
            });
        }
        stmts.extend(self.emit_node(tree.root, &tree.occurrences, &mut emission));
        if let Some(chosen) = chosen {
            stmts.push(hir::Stmt::Switch {
                scrutinee: local(chosen, TypeId::INT, span),
                cases: after,
                default: hir::Block::default(),
            });
        }
        stmts
    }

    fn emit_node(&mut self, node: Node, occs: &[TypeId], em: &mut Emission) -> Vec<hir::Stmt> {
        match node {
            Node::Leaf { arm, binds } => {
                let mut stmts: Vec<hir::Stmt> = binds
                    .into_iter()
                    .map(|(binding, occ)| {
                        let target = em.bindings[arm][binding];
                        let value = self.occurrence(em, occs, occ);
                        hir::Stmt::Assign {
                            local: target,
                            value: self.binding_value(target, value),
                        }
                    })
                    .collect();
                match (em.inline[arm].take(), em.chosen) {
                    (Some(body), _) => stmts.extend(body.stmts),
                    (None, Some(chosen)) => stmts.push(hir::Stmt::Assign {
                        local: chosen,
                        value: int(arm as i64, em.span),
                    }),
                    // Every arm one leaf reaches is inline.
                    (None, None) => {}
                }
                stmts
            }
            Node::Test { at, cases, default } => self.emit_test(at, cases, default, occs, em),
        }
    }

    /// One test: a `Stmt::Switch` on an enum tag or an `int`, an `if` on a
    /// two-way type, a chain of `if`s on a `str`, or nothing at all on a
    /// type with one constructor.
    fn emit_test(
        &mut self,
        at: Occ,
        cases: Vec<Case>,
        default: Option<Box<Node>>,
        occs: &[TypeId],
        em: &mut Emission,
    ) -> Vec<hir::Stmt> {
        let value = self.occurrence(em, occs, at);
        let mut blocks: Vec<(Ctor, hir::Block)> = Vec::with_capacity(cases.len());
        for case in cases {
            let mut stmts: Vec<hir::Stmt> = Vec::new();
            for (field, occ) in case.fields {
                let ty = occs[occ];
                let hidden = self.declare_hidden("match", ty, em.span);
                em.locals[occ] = Some(hidden);
                let read = self.ctor_field(&case.ctor, &value, field, ty);
                stmts.push(hir::Stmt::Assign {
                    local: hidden,
                    value: read,
                });
            }
            stmts.extend(self.emit_node(case.then, occs, em));
            blocks.push((case.ctor, hir::Block { stmts }));
        }
        let default = default.map(|node| hir::Block {
            stmts: self.emit_node(*node, occs, em),
        });
        self.dispatch(&value, blocks, default)
    }

    /// The statement that runs the block of the constructor that built
    /// `value`, or `default`.
    fn dispatch(
        &self,
        value: &hir::Expr,
        mut blocks: Vec<(Ctor, hir::Block)>,
        default: Option<hir::Block>,
    ) -> Vec<hir::Stmt> {
        let switched = match self.types.get(value.ty) {
            Type::Enum(_) => Some(expr(
                hir::ExprKind::EnumTag(Box::new(value.clone())),
                TypeId::INT,
                value.span,
            )),
            Type::Int => Some(value.clone()),
            _ => None,
        };
        if blocks.len() == 1 && default.is_none() {
            return blocks.pop().map(|(_, b)| b.stmts).unwrap_or_default();
        }
        if let Some(scrutinee) = switched {
            // With no default, the last case is the default.
            let default = match default {
                Some(block) => block,
                None => blocks.pop().map(|(_, b)| b).unwrap_or_default(),
            };
            let cases = blocks
                .into_iter()
                .map(|(ctor, block)| (switch_value(&ctor), block))
                .collect();
            return vec![hir::Stmt::Switch {
                scrutinee,
                cases,
                default,
            }];
        }
        // An `if` chain: one test per case, the last case or the default at
        // the end.
        let mut chain = match default {
            Some(block) => block,
            None => blocks.pop().map(|(_, b)| b).unwrap_or_default(),
        };
        for (ctor, block) in blocks.into_iter().rev() {
            let Some(cond) = self.ctor_test(&ctor, value) else {
                return block.stmts;
            };
            chain = hir::Block {
                stmts: vec![hir::Stmt::If {
                    cond,
                    then: block,
                    else_: Some(chain),
                }],
            };
        }
        chain.stmts
    }

    /// The local holding occurrence `occ`, as an expression; a `None` is
    /// never stored.
    fn occurrence(&self, em: &Emission, occs: &[TypeId], occ: Occ) -> hir::Expr {
        match em.locals[occ] {
            Some(id) => local(id, occs[occ], em.span),
            None => expr(hir::ExprKind::Unit, occs[occ], em.span),
        }
    }
}

/// The value a `Stmt::Switch` case of `ctor` tests for: the tag of an enum
/// variant, or an `int` literal.
fn switch_value(ctor: &Ctor) -> i64 {
    match ctor {
        Ctor::Variant(tag) => i64::from(*tag),
        Ctor::Int(value) => *value,
        Ctor::Bool(_)
        | Ctor::None
        | Ctor::Present
        | Ctor::Result(_)
        | Ctor::Tuple
        | Ctor::Str(_) => 0,
    }
}
