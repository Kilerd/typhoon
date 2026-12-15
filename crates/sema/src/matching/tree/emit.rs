//! A decision tree as HIR (RFC-0008 §4.8 #2).
//!
//! Each case stores the fields the tree below it reads into hidden locals,
//! then runs that tree. A field several paths read is stored into the same
//! local on each. An arm that one leaf reaches runs inline there. An
//! arm that several leaves reach (through `|`, or patterns that overlap) is
//! not emitted on each of them: each stores the arm's bindings and the
//! arm's index in the hidden `match.arm`, and one `Stmt::Switch` after the
//! tree runs the body, so every arm body is emitted once.
//!
//! Each arm body is one `Stmt::Group`, so that what is not in one is the
//! tree's own code.
//!
//! No test nests a case inside another case of the same test: an enum tag
//! or an `int` is one `Stmt::Switch`, a type of two constructors one `if`,
//! and a `str` a flat run of `if`s that finds the index of its case, then
//! one `Stmt::Switch` on that index.

use typhoon_diag::Span;

use super::{Case, Node, Occ, Tree};
use crate::check::Checker;
use crate::hir;
use crate::matching::lower::ArmLowering;
use crate::matching::patterns::Ctor;
use crate::protocols::build::{and, expr, int, int_cmp, local};
use crate::types::{Type, TypeId};

/// What emitting a tree needs besides the tree.
struct Emission {
    /// The type of each occurrence.
    types: Vec<TypeId>,
    /// The value of each occurrence, once the case that reads it has
    /// stored it.
    values: Vec<Option<hir::Expr>>,
    /// The hidden local of each occurrence a case reads, once declared.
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

impl Emission {
    /// The value of occurrence `occ`; one a test has not read yet has only
    /// one value, `None`.
    fn value(&self, occ: Occ) -> hir::Expr {
        match self.values.get(occ).cloned().flatten() {
            Some(value) => value,
            None => expr(hir::ExprKind::Unit, self.types[occ], self.span),
        }
    }
}

impl Checker<'_> {
    /// The statements of `tree` for the subject `subject`; the arms several
    /// leaves reach run from one `Stmt::Switch` after it.
    pub(crate) fn emit_tree(
        &mut self,
        tree: Tree,
        subject: hir::Expr,
        arms: Vec<ArmLowering>,
    ) -> Vec<hir::Stmt> {
        let span = subject.span;
        let mut values = vec![None; tree.occurrences.len()];
        values[0] = Some(subject);
        let locals = vec![None; tree.occurrences.len()];
        let shared = tree.leaves.iter().any(|&n| n > 1);
        let chosen = shared.then(|| self.declare_hidden("match.arm", TypeId::INT, span));
        let mut em = Emission {
            types: tree.occurrences,
            values,
            locals,
            inline: Vec::with_capacity(arms.len()),
            bindings: Vec::with_capacity(arms.len()),
            chosen,
            span,
        };
        let mut after = Vec::new();
        for (index, arm) in arms.into_iter().enumerate() {
            em.bindings.push(arm.locals);
            if tree.leaves[index] > 1 {
                let body = hir::Block {
                    stmts: vec![hir::Stmt::Group(arm.body)],
                };
                after.push((index as i64, body));
                em.inline.push(None);
            } else {
                em.inline.push(Some(arm.body));
            }
        }
        let mut stmts = Vec::new();
        if let Some(chosen) = chosen {
            stmts.push(hir::Stmt::Assign {
                local: chosen,
                value: int(-1, span),
            });
        }
        stmts.extend(self.emit_node(tree.root, &mut em));
        if let Some(chosen) = chosen {
            stmts.push(hir::Stmt::Switch {
                scrutinee: local(chosen, TypeId::INT, span),
                cases: after,
                default: hir::Block::default(),
            });
        }
        stmts
    }

    fn emit_node(&mut self, node: Node, em: &mut Emission) -> Vec<hir::Stmt> {
        match node {
            Node::Leaf { arm, binds } => self.emit_leaf(arm, binds, em),
            Node::Test { at, cases, default } => self.emit_test(at, cases, default, em),
        }
    }

    /// The leaf of `arm`: its bindings stored from the occurrences `binds`,
    /// then its body, or its index for the `Stmt::Switch` after the tree.
    fn emit_leaf(
        &mut self,
        arm: usize,
        binds: Vec<(usize, Occ)>,
        em: &mut Emission,
    ) -> Vec<hir::Stmt> {
        let mut stmts: Vec<hir::Stmt> = binds
            .into_iter()
            .map(|(binding, occ)| {
                let target = em.bindings[arm][binding];
                hir::Stmt::Assign {
                    local: target,
                    value: self.binding_value(target, em.value(occ)),
                }
            })
            .collect();
        match (em.inline[arm].take(), em.chosen) {
            (Some(body), _) => stmts.push(hir::Stmt::Group(body)),
            (None, Some(chosen)) => stmts.push(hir::Stmt::Assign {
                local: chosen,
                value: int(arm as i64, em.span),
            }),
            // Every arm one leaf reaches is inline.
            (None, None) => {}
        }
        stmts
    }

    /// One test of the occurrence `at`: each case stores the fields it
    /// reads, then runs its tree.
    fn emit_test(
        &mut self,
        at: Occ,
        cases: Vec<Case>,
        default: Option<Box<Node>>,
        em: &mut Emission,
    ) -> Vec<hir::Stmt> {
        let value = em.value(at);
        let mut blocks: Vec<(Ctor, hir::Block)> = Vec::with_capacity(cases.len());
        for case in cases {
            let mut stmts: Vec<hir::Stmt> = Vec::new();
            for (field, occ) in case.fields {
                let ty = em.types[occ];
                let hidden = match em.locals[occ] {
                    Some(hidden) => hidden,
                    None => {
                        let hidden = self.declare_match_local("match.field", ty, em.span);
                        em.locals[occ] = Some(hidden);
                        hidden
                    }
                };
                stmts.push(hir::Stmt::Assign {
                    local: hidden,
                    value: self.ctor_field(&case.ctor, &value, field, ty),
                });
                em.values[occ] = Some(local(hidden, ty, em.span));
            }
            stmts.extend(self.emit_node(case.then, em));
            blocks.push((case.ctor, hir::Block { stmts }));
        }
        let default = default.map(|node| hir::Block {
            stmts: self.emit_node(*node, em),
        });
        self.dispatch(&value, blocks, default)
    }

    /// The statements that run the block of the constructor that built
    /// `value`, or `default`, which is `None` when the blocks cover every
    /// value.
    fn dispatch(
        &mut self,
        value: &hir::Expr,
        mut blocks: Vec<(Ctor, hir::Block)>,
        default: Option<hir::Block>,
    ) -> Vec<hir::Stmt> {
        if blocks.len() == 1 && default.is_none() {
            return blocks.pop().map(|(_, b)| b.stmts).unwrap_or_default();
        }
        let scrutinee = match self.types.get(value.ty) {
            Type::Enum(_) => expr(
                hir::ExprKind::EnumTag(Box::new(value.clone())),
                TypeId::INT,
                value.span,
            ),
            Type::Int => value.clone(),
            Type::Str => return self.dispatch_str(value, blocks, default),
            // Two constructors at most, or none a pattern names.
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
            | Type::CPtr => return self.dispatch_if(value, blocks, default),
        };
        // With no default, the last case is the default.
        let default = match default {
            Some(block) => block,
            None => blocks.pop().map(|(_, b)| b).unwrap_or_default(),
        };
        let cases = blocks
            .into_iter()
            .map(|(ctor, block)| (switch_value(&ctor), block))
            .collect();
        vec![hir::Stmt::Switch {
            scrutinee,
            cases,
            default,
        }]
    }

    /// A test of a type with two constructors: one `if`.
    fn dispatch_if(
        &self,
        value: &hir::Expr,
        mut blocks: Vec<(Ctor, hir::Block)>,
        default: Option<hir::Block>,
    ) -> Vec<hir::Stmt> {
        let otherwise = match default {
            Some(block) => block,
            None => blocks.pop().map(|(_, b)| b).unwrap_or_default(),
        };
        let Some((ctor, then)) = blocks.pop() else {
            return otherwise.stmts;
        };
        match self.ctor_test(&ctor, value) {
            Some(cond) => vec![hir::Stmt::If {
                cond,
                then,
                else_: Some(otherwise),
            }],
            None => then.stmts,
        }
    }

    /// A test of a `str`: a flat run of `if`s stores the index of the case
    /// whose literal `value` equals, while none has, in a hidden `int`, and
    /// one `Stmt::Switch` on it runs that case, or `default`.
    fn dispatch_str(
        &mut self,
        value: &hir::Expr,
        blocks: Vec<(Ctor, hir::Block)>,
        default: Option<hir::Block>,
    ) -> Vec<hir::Stmt> {
        let span = value.span;
        let found = self.declare_hidden("match.case", TypeId::INT, span);
        let found_at = || local(found, TypeId::INT, span);
        let mut stmts = vec![hir::Stmt::Assign {
            local: found,
            value: int(-1, span),
        }];
        let mut cases = Vec::with_capacity(blocks.len());
        for (index, (ctor, block)) in blocks.into_iter().enumerate() {
            let index = index as i64;
            if let Some(test) = self.ctor_test(&ctor, value) {
                let cond = if index == 0 {
                    test
                } else {
                    and(int_cmp(hir::CmpOp::Eq, found_at(), int(-1, span)), test)
                };
                stmts.push(hir::Stmt::If {
                    cond,
                    then: hir::Block {
                        stmts: vec![hir::Stmt::Assign {
                            local: found,
                            value: int(index, span),
                        }],
                    },
                    else_: None,
                });
            }
            cases.push((index, block));
        }
        stmts.push(hir::Stmt::Switch {
            scrutinee: found_at(),
            cases,
            default: default.unwrap_or_default(),
        });
        stmts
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
