//! [`hir::Stmt::Switch`] on wasm (RFC-0008 §4.8 #2).
//!
//! An enum tag is in `0..N`, so it indexes one `br_table` directly; a value
//! past the table takes the default:
//!
//! ```text
//! block $end
//!   block $default
//!     block $case.n-1
//!       ...
//!         block $case.0
//!           scrutinee  i32.wrap_i64
//!           br_table   the case of each value, else $default
//!         end
//!         case 0 body   br $end
//!       ...
//!     end
//!     case n-1 body   br $end
//!   end
//!   default body
//! end
//! ```
//!
//! Any other `int` may hold any value. When the case values are dense
//! (`max - min <= 2 * cases` and `max - min <= 256`), the same `br_table`
//! is indexed by `scrutinee - min` after an unsigned bounds check, done on
//! the `i64` before it is truncated; otherwise each case is one `if` in a
//! chain.

use std::borrow::Cow;

use typhoon_sema::hir;
use wasm_encoder::{BlockType, Instruction, ValType};

use super::Emitter;

/// The widest span of case values a `br_table` covers.
const MAX_TABLE_SPAN: i128 = 256;

impl<'p> Emitter<'p> {
    /// Runs the case whose value equals `scrutinee`, or `default`; the case
    /// values are distinct.
    pub(crate) fn emit_switch(
        &mut self,
        func: &'p hir::Function,
        scrutinee: &hir::Expr,
        cases: &[(i64, hir::Block)],
        default: &hir::Block,
    ) {
        let is_tag = matches!(scrutinee.kind, hir::ExprKind::EnumTag(_));
        let min = cases.iter().map(|(v, _)| *v).min().unwrap_or(0);
        let max = cases.iter().map(|(v, _)| *v).max().unwrap_or(0);
        let span = i128::from(max) - i128::from(min);
        let dense = span <= 2 * cases.len() as i128 && span <= MAX_TABLE_SPAN;
        if !is_tag && !dense {
            self.emit_switch_chain(func, scrutinee, cases, default);
            return;
        }
        let end = self.open_block(BlockType::Empty);
        let default_label = self.open_block(BlockType::Empty);
        for _ in cases {
            self.open_block(BlockType::Empty);
        }
        self.expr(func, scrutinee);
        let base = if is_tag { 0 } else { min };
        if !is_tag {
            // The offset from the smallest case, checked against the table
            // while it is still an `i64`.
            if base != 0 {
                self.ins(Instruction::I64Const(base));
                self.ins(Instruction::I64Sub);
            }
            let offset = self.scratch(ValType::I64);
            self.ins(Instruction::LocalTee(offset));
            self.ins(Instruction::I64Const((span + 1) as i64));
            self.ins(Instruction::I64LtU);
            self.ins(Instruction::I32Eqz);
            self.br_if(default_label);
            self.ins(Instruction::LocalGet(offset));
        }
        self.ins(Instruction::I32WrapI64);
        // From the innermost block, case `i` is `i` frames out and the
        // default `n`.
        let n = cases.len() as u32;
        let size = cases
            .iter()
            .filter_map(|(value, _)| usize::try_from(value.wrapping_sub(base)).ok())
            .max()
            .map_or(0, |max| max + 1);
        let mut table = vec![n; size];
        for (index, (value, _)) in cases.iter().enumerate() {
            let slot = usize::try_from(value.wrapping_sub(base)).ok();
            if let Some(slot) = slot.and_then(|v| table.get_mut(v)) {
                *slot = index as u32;
            }
        }
        self.ins(Instruction::BrTable(Cow::Owned(table), n));
        for (_, block) in cases {
            self.end();
            self.block(func, block);
            self.br(end);
        }
        self.end();
        self.block(func, default);
        self.end();
    }

    /// A sparse `int` switch: one equality test per case, in order.
    fn emit_switch_chain(
        &mut self,
        func: &'p hir::Function,
        scrutinee: &hir::Expr,
        cases: &[(i64, hir::Block)],
        default: &hir::Block,
    ) {
        self.expr(func, scrutinee);
        let value = self.scratch(ValType::I64);
        self.ins(Instruction::LocalSet(value));
        let end = self.open_block(BlockType::Empty);
        for (case, block) in cases {
            self.ins(Instruction::LocalGet(value));
            self.ins(Instruction::I64Const(*case));
            self.ins(Instruction::I64Eq);
            self.open_if(BlockType::Empty);
            self.block(func, block);
            self.br(end);
            self.end();
        }
        self.block(func, default);
        self.end();
    }
}
