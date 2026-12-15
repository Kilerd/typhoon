//! [`hir::Stmt::Switch`] on wasm: one `br_table` on an `int` — the tag of an
//! enum (RFC-0008 §4.6 #2) — into a block per case.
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

use std::borrow::Cow;

use typhoon_sema::hir;
use wasm_encoder::{BlockType, Instruction};

use super::Emitter;

impl<'p> Emitter<'p> {
    /// Runs the case whose value equals `scrutinee`, or `default`; the case
    /// values are distinct and non-negative.
    pub(crate) fn emit_switch(
        &mut self,
        func: &'p hir::Function,
        scrutinee: &hir::Expr,
        cases: &[(i64, hir::Block)],
        default: &hir::Block,
    ) {
        let end = self.open_block(BlockType::Empty);
        self.open_block(BlockType::Empty);
        for _ in cases {
            self.open_block(BlockType::Empty);
        }
        self.expr(func, scrutinee);
        self.ins(Instruction::I32WrapI64);
        // From the innermost block, case `i` is `i` frames out and the
        // default `n`.
        let n = cases.len() as u32;
        let size = cases
            .iter()
            .filter_map(|(value, _)| usize::try_from(*value).ok())
            .max()
            .map_or(0, |max| max + 1);
        let mut table = vec![n; size];
        for (index, (value, _)) in cases.iter().enumerate() {
            if let Some(slot) = usize::try_from(*value).ok().and_then(|v| table.get_mut(v)) {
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
}
