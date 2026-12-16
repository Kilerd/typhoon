//! What the rewriter changes in one parsed source (RFC-0015 §4.13 #1): the
//! end of every simple statement, `import`, `const`, and bodiless signature
//! that has no `;` yet, and the places it reports for hand migration.

use typhoon_ast::{Arg, Block, CompClause, Expr, ExprKind, Item, Module, Stmt, StmtKind, TypeExpr};
use typhoon_diag::{Diagnostics, FileId};
use typhoon_lexer::{Token, TokenKind};

/// A place the rewriter cannot migrate by adding `;` (§4.4 #5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HandItem {
    /// The offset in the source of the token concerned.
    pub(crate) at: usize,
    /// What the place is.
    pub(crate) what: &'static str,
}

/// The result of scanning one source.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Scan {
    /// The offsets at which a `;` goes, in source order.
    pub(crate) inserts: Vec<usize>,
    /// The places reported for hand migration, in source order.
    pub(crate) hand: Vec<HandItem>,
}

/// Scans `module`, parsed from `text`.
pub(crate) fn scan(module: &Module, text: &str) -> Scan {
    let mut diags = Diagnostics::new();
    let mut scanner = Scanner {
        text,
        tokens: typhoon_lexer::tokenize(FileId(0), text, &mut diags),
        scan: Scan::default(),
    };
    scanner.module(module);
    let mut scan = scanner.scan;
    scan.inserts.sort_unstable();
    scan.inserts.dedup();
    scan.hand.sort_by_key(|item| item.at);
    scan.hand.dedup();
    scan
}

struct Scanner<'a> {
    text: &'a str,
    tokens: Vec<Token>,
    scan: Scan,
}

impl Scanner<'_> {
    fn module(&mut self, module: &Module) {
        for import in &module.imports {
            self.terminate(import.span.end);
        }
        for item in &module.items {
            self.item(item);
        }
    }

    fn item(&mut self, item: &Item) {
        match item {
            Item::Fn(decl) => self.block(&decl.body),
            Item::Impl(decl) => decl.methods.iter().for_each(|m| self.block(&m.body)),
            Item::Trait(decl) => {
                for method in &decl.methods {
                    if method.has_body {
                        self.block(&method.decl.body);
                    } else {
                        self.terminate(method.decl.span.end);
                    }
                }
            }
            Item::Extern(decl) => decl.fns.iter().for_each(|f| self.terminate(f.span.end)),
            Item::Const(decl) => {
                self.terminate(decl.span.end);
                self.expr(&decl.value);
            }
            Item::Struct(decl) => {
                for field in &decl.fields {
                    if let Some(default) = &field.default {
                        self.expr(default);
                    }
                }
            }
            Item::Enum(_) => {}
        }
    }

    fn block(&mut self, block: &Block) {
        for stmt in &block.stmts {
            self.stmt(stmt);
        }
    }

    fn stmt(&mut self, stmt: &Stmt) {
        match &stmt.kind {
            StmtKind::Expr(expr) => {
                self.terminate(stmt.span.end);
                self.expr(expr);
            }
            StmtKind::Assign { target, value } | StmtKind::AugAssign { target, value, .. } => {
                self.terminate(stmt.span.end);
                self.expr(target);
                self.expr(value);
            }
            StmtKind::Let { value, .. } | StmtKind::Return(value) => {
                self.terminate(stmt.span.end);
                if let Some(value) = value {
                    self.expr(value);
                }
            }
            StmtKind::Break | StmtKind::Continue => self.terminate(stmt.span.end),
            StmtKind::If {
                cond,
                then,
                elifs,
                else_,
            } => {
                self.expr(cond);
                self.block(then);
                for branch in elifs {
                    self.expr(&branch.cond);
                    self.block(&branch.body);
                }
                if let Some(body) = else_ {
                    self.block(body);
                }
            }
            StmtKind::While { cond, body }
            | StmtKind::For {
                iter: cond, body, ..
            } => {
                self.expr(cond);
                self.block(body);
            }
            StmtKind::Match { subject, arms, .. } => {
                self.expr(subject);
                arms.iter().for_each(|arm| self.block(&arm.body));
            }
        }
    }

    /// Records a `;` at `end` unless one already follows on the same line.
    fn terminate(&mut self, end: u32) {
        let end = end as usize;
        let rest = self.text.get(end..).unwrap_or_default();
        if !rest.trim_start_matches([' ', '\t']).starts_with(';') {
            self.scan.inserts.push(end);
        }
    }

    fn expr(&mut self, expr: &Expr) {
        match &expr.kind {
            ExprKind::Call {
                callee,
                type_args,
                args,
            } => {
                self.expr(callee);
                let after = type_args
                    .as_deref()
                    .and_then(<[TypeExpr]>::last)
                    .map_or(callee.span.end, |ty| ty.span.end);
                let what = if type_args.is_some() {
                    "a generic call's `(` starts a line"
                } else {
                    "a call's `(` starts a line"
                };
                self.postfix(after, TokenKind::LParen, what);
                self.args(args);
            }
            ExprKind::AssocCall(call) => {
                self.postfix(
                    call.method.span.end,
                    TokenKind::LParen,
                    "a call's `(` starts a line",
                );
                self.args(&call.args);
            }
            ExprKind::Index { base, index } => {
                self.expr(base);
                self.postfix(
                    base.span.end,
                    TokenKind::LBracket,
                    "an index's `[` starts a line",
                );
                self.expr(index);
            }
            ExprKind::Slice { base, start, stop } => {
                self.expr(base);
                self.postfix(
                    base.span.end,
                    TokenKind::LBracket,
                    "an index's `[` starts a line",
                );
                for bound in [start, stop].into_iter().flatten() {
                    self.expr(bound);
                }
            }
            ExprKind::Compare { left, tail } => {
                self.expr(left);
                for pair in tail.windows(2) {
                    self.comparison_chain(left, &pair[0], &pair[1]);
                }
                tail.iter().for_each(|t| self.expr(&t.rhs));
            }
            _ => self.children(expr),
        }
    }

    /// Visits the operands of an expression with no postfix token of its own.
    fn children(&mut self, expr: &Expr) {
        match &expr.kind {
            ExprKind::Attribute { base: inner, .. }
            | ExprKind::Unary { expr: inner, .. }
            | ExprKind::ResultCtor { value: inner, .. }
            | ExprKind::Propagate(inner)
            | ExprKind::IsVariant { value: inner, .. } => self.expr(inner),
            ExprKind::Binary { lhs, rhs, .. } | ExprKind::BoolOp { lhs, rhs, .. } => {
                self.expr(lhs);
                self.expr(rhs);
            }
            ExprKind::List(items) | ExprKind::Set(items) | ExprKind::Tuple(items) => {
                items.iter().for_each(|item| self.expr(item));
            }
            ExprKind::Dict(entries) => {
                for (key, value) in entries {
                    self.expr(key);
                    self.expr(value);
                }
            }
            ExprKind::ListComp { elem, clauses } | ExprKind::SetComp { elem, clauses } => {
                self.expr(elem);
                self.clauses(clauses);
            }
            ExprKind::DictComp {
                key,
                value,
                clauses,
            } => {
                self.expr(key);
                self.expr(value);
                self.clauses(clauses);
            }
            // F-string holes are lexed apart from the file's tokens, and a
            // hole cannot hold a line break.
            _ => {}
        }
    }

    fn args(&mut self, args: &[Arg]) {
        args.iter().for_each(|arg| self.expr(&arg.value));
    }

    fn clauses(&mut self, clauses: &[CompClause]) {
        for clause in clauses {
            match clause {
                CompClause::For { iter, .. } => self.expr(iter),
                CompClause::If { cond, .. } => self.expr(cond),
            }
        }
    }

    /// Reports the `open` token of a call or index whose operand ends at
    /// `after` when it starts a line: inside brackets the old parser read it
    /// as a postfix, which §4.4 #5 no longer does.
    fn postfix(&mut self, after: u32, open: TokenKind, what: &'static str) {
        let Some(index) = self.next_token(after as usize, &open) else {
            return;
        };
        if self.starts_line(index) {
            let at = self.tokens[index].span.start as usize;
            self.scan.hand.push(HandItem { at, what });
        }
    }

    /// The index of the first `open` token at or after `at`, past only the
    /// tokens that can sit between an operand and its postfix: the `)` of a
    /// parenthesized operand, the `>` of type arguments, and line breaks.
    fn next_token(&self, at: usize, open: &TokenKind) -> Option<usize> {
        let first = self
            .tokens
            .partition_point(|t| (t.span.start as usize) < at);
        for (index, token) in self.tokens.iter().enumerate().skip(first) {
            match &token.kind {
                kind if kind == open => return Some(index),
                TokenKind::RParen | TokenKind::Gt | TokenKind::GtGt | TokenKind::Newline => {}
                _ => return None,
            }
        }
        None
    }

    /// Whether a line break separates token `index` from the token before it.
    fn starts_line(&self, index: usize) -> bool {
        let start = self.tokens[index].span.start as usize;
        let previous = self.tokens[..index]
            .iter()
            .rev()
            .find(|t| t.kind != TokenKind::Newline)
            .map_or(0, |t| t.span.end as usize);
        self.text
            .get(previous..start)
            .is_some_and(|between| between.contains('\n'))
    }

    /// Reports `a <` ... `b > (c)` where a line break between `<` and `>` is
    /// all that kept the old parser from reading the generic call
    /// `a<b>(c)`, which the strict parser reads (§4.4 #5).
    fn comparison_chain(
        &mut self,
        left: &Expr,
        lt: &typhoon_ast::CompareTail,
        gt: &typhoon_ast::CompareTail,
    ) {
        use typhoon_ast::CmpOp;
        if lt.op != CmpOp::Lt || gt.op != CmpOp::Gt {
            return;
        }
        let callee = matches!(left.kind, ExprKind::Name(_) | ExprKind::Attribute { .. });
        let type_like = matches!(lt.rhs.kind, ExprKind::Name(_) | ExprKind::Attribute { .. });
        let lt_start = lt.op_span.start as usize;
        let gt_start = gt.op_span.start as usize;
        let broken = self
            .text
            .get(lt_start..gt_start)
            .is_some_and(|s| s.contains('\n'));
        let paren = self.next_token(gt.op_span.end as usize, &TokenKind::LParen);
        if callee && type_like && broken && paren.is_some_and(|index| !self.starts_line(index)) {
            self.scan.hand.push(HandItem {
                at: lt_start,
                what: "a comparison chain split across lines becomes a generic call",
            });
        }
    }
}

#[cfg(test)]
#[path = "edits_tests.rs"]
mod tests;
