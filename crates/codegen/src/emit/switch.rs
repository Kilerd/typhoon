//! [`hir::Stmt::Switch`]: one LLVM `switch` on an `int` — the tag of an enum,
//! an `int` a `match` tests for literals, or its arm index (RFC-0008 §4.8
//! #2) — with a block per case; LLVM picks a jump table or a search.

use typhoon_sema::hir;

use super::Emitter;

impl<'p> Emitter<'p> {
    /// Jumps to the case whose value equals `scrutinee`, or to `default`.
    /// A block that does not end in a jump of its own continues after the
    /// statement.
    pub(super) fn emit_switch(
        &mut self,
        func: &'p hir::Function,
        scrutinee: &hir::Expr,
        cases: &[(i64, hir::Block)],
        default: &hir::Block,
    ) {
        let value = self.expr(func, scrutinee);
        let default_label = self.fresh_label("switch.default");
        let end = self.fresh_label("switch.end");
        let labels: Vec<String> = cases
            .iter()
            .map(|_| self.fresh_label("switch.case"))
            .collect();
        let arms: Vec<String> = cases
            .iter()
            .zip(&labels)
            .map(|((case, _), label)| format!("i64 {case}, label %{label}"))
            .collect();
        self.emit(&format!(
            "switch i64 {value}, label %{default_label} [ {} ]",
            arms.join(" ")
        ));
        self.terminated = true;
        for ((_, block), label) in cases.iter().zip(&labels) {
            self.start_block(label);
            self.block(func, block);
            if !self.terminated {
                self.br(&end);
            }
        }
        self.start_block(&default_label);
        self.block(func, default);
        if !self.terminated {
            self.br(&end);
        }
        self.start_block(&end);
    }
}
