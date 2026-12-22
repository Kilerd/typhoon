//! What the wasm backend takes for the decision trees of each function,
//! against what the checker counted toward their bound (RFC-0008 §4.8 #2),
//! for the tests that hold that count to the module.
//!
//! The module is emitted twice: as it is, and with the code of every tree
//! taken out. Each test becomes an `if false` around what it chose between;
//! each store into a hidden local or a binding goes; and the hidden locals a
//! tree declares hold nothing. The subject of each tree and every arm body
//! stay as they were. What a function's locals differ by is what its trees
//! take.

use typhoon_sema::hir;
use typhoon_sema::types::TypeId;

use crate::emit;

/// The trees of one function: the wasm locals the checker counted for them,
/// and those the wasm backend took.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeLocals {
    /// The function's name.
    pub function: String,
    /// [`hir::Function::tree_slots`].
    pub counted: usize,
    /// The locals its trees took in the module.
    pub taken: usize,
}

/// The trees of each function of `program` that has any, when each took no
/// more wasm locals than were counted for it.
///
/// # Errors
///
/// A message naming each function whose trees took more; or if a module
/// cannot be emitted or read back, a tree holds a statement a tree does
/// not emit, or the subject of a tree is stored anywhere but at its head.
pub fn tree_locals(program: &hir::Program) -> Result<Vec<TreeLocals>, String> {
    let mut bare = program.clone();
    let mut trees = Vec::with_capacity(bare.functions.len());
    for func in &mut bare.functions {
        trees.push(strip_trees(func)?);
    }
    let with = function_locals(
        &emit::emit_module(program).map_err(crate::limits::EmitError::into_message)?,
    )?;
    let without = function_locals(
        &emit::emit_module(&bare).map_err(crate::limits::EmitError::into_message)?,
    )?;
    let mut out = Vec::with_capacity(program.functions.len());
    for (index, func) in program.functions.iter().enumerate() {
        let (Some(&all), Some(&rest)) = (with.get(index), without.get(index)) else {
            return Err(format!("no body for function `{}`", func.name));
        };
        let Some(taken) = all.checked_sub(rest) else {
            return Err(format!(
                "`{}` takes {all} locals with its trees and {rest} without",
                func.name
            ));
        };
        out.push(TreeLocals {
            function: func.name.clone(),
            counted: func.tree_slots,
            taken,
        });
    }
    let over: Vec<&TreeLocals> = out.iter().filter(|t| t.taken > t.counted).collect();
    if !over.is_empty() {
        return Err(format!(
            "trees took more wasm locals than were counted for them: {over:?}"
        ));
    }
    // Every function was held to its count above; those with no tree, and
    // nothing counted or taken, are not listed.
    Ok(out
        .into_iter()
        .zip(trees)
        .filter(|(t, found)| *found > 0 || t.counted > 0 || t.taken > 0)
        .map(|(t, _)| t)
        .collect())
}

/// Takes the code of every tree out of `func` and empties the hidden locals
/// they declare, returning how many trees it found. A tree is known by the
/// store into its subject at its head: one that is never stored, as in code
/// after a `return` that the checker drops, left no code to take out.
fn strip_trees(func: &mut hir::Function) -> Result<usize, String> {
    let body = std::mem::take(&mut func.body);
    let mut strip = Strip {
        locals: &func.locals,
        trees: 0,
    };
    let body = strip.block(body)?;
    let trees = strip.trees;
    func.body = body;
    for local in &mut func.locals {
        if is_tree_local(&local.name) {
            local.ty = TypeId::UNIT;
        }
    }
    Ok(trees)
}

/// Whether `name` is a hidden local a tree declares besides its subject.
fn is_tree_local(name: &str) -> bool {
    ["match.field.", "match.case.", "match.arm."]
        .iter()
        .any(|prefix| name.starts_with(prefix))
}

/// The walk that takes trees' code out of a function.
struct Strip<'f> {
    locals: &'f [hir::Local],
    trees: usize,
}

impl Strip<'_> {
    /// `block`, with the code of every tree in it taken out.
    fn block(&mut self, block: hir::Block) -> Result<hir::Block, String> {
        let mut stmts = Vec::with_capacity(block.stmts.len());
        for stmt in block.stmts {
            stmts.push(self.stmt(stmt)?);
        }
        Ok(hir::Block { stmts })
    }

    fn stmt(&mut self, stmt: hir::Stmt) -> Result<hir::Stmt, String> {
        Ok(match stmt {
            hir::Stmt::Group(block) if self.is_tree(&block) => self.tree(block)?,
            hir::Stmt::Assign { local, .. } if self.is_subject(local) => {
                return Err(format!(
                    "the subject of a tree, local {}, is stored outside the head of a tree",
                    local.index()
                ));
            }
            hir::Stmt::Group(block) => hir::Stmt::Group(self.block(block)?),
            hir::Stmt::If { cond, then, else_ } => hir::Stmt::If {
                cond,
                then: self.block(then)?,
                else_: else_.map(|block| self.block(block)).transpose()?,
            },
            hir::Stmt::While { cond, body } => hir::Stmt::While {
                cond,
                body: self.block(body)?,
            },
            hir::Stmt::ForRange {
                var,
                start,
                stop,
                step,
                body,
            } => hir::Stmt::ForRange {
                var,
                start,
                stop,
                step,
                body: self.block(body)?,
            },
            hir::Stmt::ForEach {
                var,
                iter,
                over,
                body,
            } => hir::Stmt::ForEach {
                var,
                iter,
                over,
                body: self.block(body)?,
            },
            hir::Stmt::Switch {
                scrutinee,
                cases,
                default,
            } => hir::Stmt::Switch {
                scrutinee,
                cases: cases
                    .into_iter()
                    .map(|(value, block)| Ok((value, self.block(block)?)))
                    .collect::<Result<_, String>>()?,
                default: self.block(default)?,
            },
            other @ (hir::Stmt::Assign { .. }
            | hir::Stmt::Expr(_)
            | hir::Stmt::SetIndex { .. }
            | hir::Stmt::SetByte { .. }
            | hir::Stmt::DictSet { .. }
            | hir::Stmt::SetField { .. }
            | hir::Stmt::Return(_)
            | hir::Stmt::Panic(_)
            | hir::Stmt::ProcessExit(_)
            | hir::Stmt::Break
            | hir::Stmt::Continue) => other,
        })
    }

    /// Whether `block` is a lowered `match` whose arms are a tree: it starts
    /// by storing the subject into `match.tree`.
    fn is_tree(&self, block: &hir::Block) -> bool {
        let Some(hir::Stmt::Assign { local, .. }) = block.stmts.first() else {
            return false;
        };
        self.is_subject(*local)
    }

    /// Whether `local` is the subject of a tree.
    fn is_subject(&self, local: hir::LocalId) -> bool {
        self.locals
            .get(local.index())
            .is_some_and(|l| l.name.starts_with("match.tree."))
    }

    /// The lowered `match` `block` with its subject stored, and only its
    /// arm bodies left of its tree.
    fn tree(&mut self, block: hir::Block) -> Result<hir::Stmt, String> {
        self.trees += 1;
        let mut stmts = block.stmts.into_iter();
        let mut out: Vec<hir::Stmt> = stmts.next().into_iter().collect();
        for stmt in stmts {
            self.code(stmt, &mut out)?;
        }
        Ok(hir::Stmt::Group(hir::Block { stmts: out }))
    }

    /// The statement `stmt` of a tree's own code, with what it does taken
    /// out, onto `out`: a test leaves an `if false` around each block it
    /// chose between, a store goes, and an arm body stays.
    fn code(&mut self, stmt: hir::Stmt, out: &mut Vec<hir::Stmt>) -> Result<(), String> {
        match stmt {
            hir::Stmt::Group(body) => out.push(hir::Stmt::Group(self.block(body)?)),
            hir::Stmt::Assign { local, .. } if self.is_subject(local) => {
                return Err(format!(
                    "the subject of a tree, local {}, is stored inside a tree",
                    local.index()
                ));
            }
            hir::Stmt::Assign { .. } => {}
            hir::Stmt::If { cond, then, else_ } => {
                out.push(never(cond.span, self.code_block(then)?));
                if let Some(block) = else_ {
                    out.push(never(cond.span, self.code_block(block)?));
                }
            }
            hir::Stmt::Switch {
                scrutinee,
                cases,
                default,
            } => {
                for (_, block) in cases {
                    out.push(never(scrutinee.span, self.code_block(block)?));
                }
                out.push(never(scrutinee.span, self.code_block(default)?));
            }
            other @ (hir::Stmt::Expr(_)
            | hir::Stmt::While { .. }
            | hir::Stmt::ForRange { .. }
            | hir::Stmt::ForEach { .. }
            | hir::Stmt::SetIndex { .. }
            | hir::Stmt::SetByte { .. }
            | hir::Stmt::DictSet { .. }
            | hir::Stmt::SetField { .. }
            | hir::Stmt::Return(_)
            | hir::Stmt::Panic(_)
            | hir::Stmt::ProcessExit(_)
            | hir::Stmt::Break
            | hir::Stmt::Continue) => {
                return Err(format!("a decision tree holds `{other:?}`"));
            }
        }
        Ok(())
    }

    fn code_block(&mut self, block: hir::Block) -> Result<hir::Block, String> {
        let mut stmts = Vec::with_capacity(block.stmts.len());
        for stmt in block.stmts {
            self.code(stmt, &mut stmts)?;
        }
        Ok(hir::Block { stmts })
    }
}

/// `if false { then }`.
fn never(span: typhoon_diag::Span, then: hir::Block) -> hir::Stmt {
    hir::Stmt::If {
        cond: hir::Expr {
            kind: hir::ExprKind::Bool(false),
            ty: TypeId::BOOL,
            span,
        },
        then,
        else_: None,
    }
}

/// The locals each function body of the module `wasm` declares, besides
/// its parameters, in the order of the code section.
fn function_locals(wasm: &[u8]) -> Result<Vec<usize>, String> {
    let mut out = Vec::new();
    for payload in wasmparser::Parser::new(0).parse_all(wasm) {
        let payload = payload.map_err(|err| err.to_string())?;
        if let wasmparser::Payload::CodeSectionEntry(body) = payload {
            let mut count = 0usize;
            for local in body.get_locals_reader().map_err(|err| err.to_string())? {
                let (n, _) = local.map_err(|err| err.to_string())?;
                count = count.saturating_add(n as usize);
            }
            out.push(count);
        }
    }
    Ok(out)
}
