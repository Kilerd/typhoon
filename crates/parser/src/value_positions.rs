//! Where an `if` or a `match` may be a value (RFC-0015 §4.6 #1, §4.7 #2,
//! §4.10 #14): as the whole initializer of a `let`, the whole value
//! assigned to a single name, the whole operand of `return`, or a block's
//! tail. One anywhere else in an expression is reported once its statement
//! has been parsed, and the parse goes on as if it were allowed, so the rest
//! of the expression is still checked. The same holds for a `const match`,
//! a `const if` and a `const build` (RFC-0016 §4.2 #2, §4.14 #2), and a
//! `const build` is never a statement of its own either.
//!
//! The blocks of an `if` or `match` expression are not visited again: their
//! statements and tails were checked as they were parsed.

use typhoon_ast::{
    CompClause, ConstMatch, ConstMatchKind, ElifBranch, Expr, ExprKind, FStringPart, MetaExpr,
    ReflectExpr, ReflectStmt, Stmt, StmtKind,
};
use typhoon_diag::{Diagnostic, Span};

use crate::parser::Parser;
use crate::reflect::is_const_build;

impl Parser<'_> {
    /// Reports every `if` and `match` expression of `stmt` that is not in a
    /// value position.
    pub(crate) fn check_value_positions(&mut self, stmt: &Stmt) {
        match &stmt.kind {
            StmtKind::Let { value, .. } | StmtKind::Return(value) => {
                if let Some(value) = value {
                    self.check_value_root(value);
                }
            }
            // Parentheses leave no trace, so `(x) = if ...;` is a name too.
            StmtKind::Assign { target, value } => {
                self.check_nested_values(target);
                if matches!(target.kind, ExprKind::Name(_)) {
                    self.check_value_root(value);
                } else {
                    self.check_nested_values(value);
                }
            }
            StmtKind::AugAssign { target, value, .. } => {
                self.check_nested_values(target);
                self.check_nested_values(value);
            }
            StmtKind::Expr(expr) if is_const_build(expr) => self.report_discarded_build(expr),
            StmtKind::Expr(expr)
            | StmtKind::While { cond: expr, .. }
            | StmtKind::For { iter: expr, .. }
            | StmtKind::Match { subject: expr, .. } => self.check_nested_values(expr),
            StmtKind::If { cond, elifs, .. } => self.check_conditions(cond, elifs),
            StmtKind::Break | StmtKind::Continue => {}
            StmtKind::Reflect(reflect) => match &**reflect {
                ReflectStmt::ConstMatch(dispatch) => self.check_dispatch_subject(dispatch),
                ReflectStmt::ConstIf(chain) => self.check_conditions(&chain.cond, &chain.elifs),
                ReflectStmt::ConstFor(_) => {}
            },
        }
    }

    /// An expression whose root may be an `if` or a `match`: the value of a
    /// `let`, of an assignment to a name, of a `return`, or a block's tail.
    pub(crate) fn check_value_root(&mut self, expr: &Expr) {
        match &expr.kind {
            ExprKind::If { cond, elifs, .. } => self.check_conditions(cond, elifs),
            ExprKind::Match { subject, .. } => self.check_nested_values(subject),
            ExprKind::Reflect(reflect) => match &**reflect {
                ReflectExpr::ConstMatch(dispatch) => self.check_dispatch_subject(dispatch),
                ReflectExpr::ConstIf(chain) => self.check_conditions(&chain.cond, &chain.elifs),
                ReflectExpr::ConstBuild(_) => {}
                ReflectExpr::Meta(_) => self.check_nested_values(expr),
            },
            _ => self.check_nested_values(expr),
        }
    }

    /// The subject of a `const match x as v(p)`, which is a header; a type
    /// holds no expression.
    fn check_dispatch_subject(&mut self, dispatch: &ConstMatch) {
        if let ConstMatchKind::Variant { subject, .. } = &dispatch.kind {
            self.check_nested_values(subject);
        }
    }

    /// `` `const build` produces a value and cannot be used as a statement ``
    /// (RFC-0016 §4.14 #2), for the expression statement `expr`.
    fn report_discarded_build(&mut self, expr: &Expr) {
        self.report(
            Diagnostic::error("`const build` produces a value and cannot be used as a statement")
                .with_label(expr.span, "the value of this `const build` is discarded")
                .with_help(
                    "bind it, `let v = const build ...;`, or make it the last expression of \
                     the block",
                ),
        );
    }

    /// The expression of a declaration (a constant, a default value), in
    /// which no `if` or `match` may stand.
    pub(crate) fn parse_decl_expr(&mut self) -> Expr {
        let expr = self.parse_expr();
        self.check_nested_values(&expr);
        expr
    }

    /// An expression in which no `if` or `match` may stand.
    pub(crate) fn check_nested_values(&mut self, expr: &Expr) {
        self.misplaced_values(expr, Evaluation::Once);
    }

    /// The conditions of an `if` chain, which are headers.
    fn check_conditions(&mut self, cond: &Expr, elifs: &[ElifBranch]) {
        self.check_nested_values(cond);
        for elif in elifs {
            self.check_nested_values(&elif.cond);
        }
    }

    /// Reports every `if` and `match` inside `expr`, which is evaluated as
    /// `evaluation` says, in source order. A worklist rather than recursion:
    /// a postfix chain such as `f()()()` nests without the parser's depth
    /// limit.
    fn misplaced_values(&mut self, expr: &Expr, evaluation: Evaluation) {
        let mut pending = vec![(expr, evaluation)];
        while let Some((expr, evaluation)) = pending.pop() {
            let first = pending.len();
            match &expr.kind {
                ExprKind::If { cond, elifs, .. } => {
                    let span = expr.span;
                    let keyword = Span::new(span.file, span.start, (span.start + 2).min(span.end));
                    self.report_misplaced(Construct::If, keyword, evaluation);
                    pending.push((cond, evaluation));
                    pending.extend(elifs.iter().map(|elif| (&elif.cond, evaluation)));
                }
                ExprKind::Match { subject, span, .. } => {
                    self.report_misplaced(Construct::Match, *span, evaluation);
                    pending.push((subject, evaluation));
                }
                ExprKind::Reflect(reflect) => {
                    self.misplaced_reflection(reflect, evaluation, &mut pending);
                }
                ExprKind::BoolOp { lhs, rhs, .. } => {
                    pending.push((lhs, evaluation));
                    pending.push((rhs, Evaluation::Conditional));
                }
                ExprKind::ListComp { elem, clauses } | ExprKind::SetComp { elem, clauses } => {
                    pending.push((elem, Evaluation::Conditional));
                    comprehension_parts(clauses, evaluation, &mut pending);
                }
                ExprKind::DictComp {
                    key,
                    value,
                    clauses,
                } => {
                    pending.push((key, Evaluation::Conditional));
                    pending.push((value, Evaluation::Conditional));
                    comprehension_parts(clauses, evaluation, &mut pending);
                }
                _ => children(expr, |child| pending.push((child, evaluation))),
            }
            // Popped last, the first child is visited first.
            pending[first..].reverse();
        }
    }

    /// Reports the `const match`, `const if` or `const build` that
    /// `reflect` is, which `evaluation` evaluates, and pushes its parts onto
    /// `pending`; the operands of a meta-primitive may hold anything.
    fn misplaced_reflection<'e>(
        &mut self,
        reflect: &'e ReflectExpr,
        evaluation: Evaluation,
        pending: &mut Vec<(&'e Expr, Evaluation)>,
    ) {
        match reflect {
            ReflectExpr::ConstMatch(dispatch) => {
                self.report_misplaced(Construct::ConstMatch, dispatch.keyword, evaluation);
                if let ConstMatchKind::Variant { subject, .. } = &dispatch.kind {
                    pending.push((subject, evaluation));
                }
            }
            ReflectExpr::ConstIf(chain) => {
                self.report_misplaced(Construct::ConstIf, chain.keyword, evaluation);
                pending.push((&chain.cond, evaluation));
                pending.extend(chain.elifs.iter().map(|elif| (&elif.cond, evaluation)));
            }
            ReflectExpr::ConstBuild(build) => {
                self.report_misplaced(Construct::ConstBuild, build.keyword, evaluation);
            }
            ReflectExpr::Meta(MetaExpr::Field { target: e, .. })
            | ReflectExpr::Meta(MetaExpr::UnionTag(e) | MetaExpr::CompileError(e)) => {
                pending.push((e, evaluation));
            }
            ReflectExpr::Meta(MetaExpr::TypeName(_)) => {}
        }
    }

    /// `` an `if` expression cannot be used here `` or `` a `match`
    /// expression cannot be used here `` (RFC-0015 §4.10 #14), and likewise
    /// for `const match`, `const if` and `const build` (RFC-0016 §4.14 #2),
    /// at the `keyword` of the expression.
    fn report_misplaced(&mut self, construct: Construct, keyword: Span, evaluation: Evaluation) {
        let (what, bind) = match construct {
            Construct::If => ("an `if`", "`let v = if ... { ... } else { ... };`"),
            Construct::Match => ("a `match`", "`let v = match ... { ... };`"),
            Construct::ConstMatch => ("a `const match`", "`let v = const match ... { ... };`"),
            Construct::ConstIf => (
                "a `const if`",
                "`let v = const if ... { ... } else { ... };`",
            ),
            Construct::ConstBuild => ("a `const build`", "`let v = const build ...;`"),
        };
        // Binding it first would evaluate it every time, but a `const
        // build` has no statement form to put around the expression.
        let help = if evaluation == Evaluation::Once || construct == Construct::ConstBuild {
            format!("bind it first: {bind}")
        } else {
            format!("use {what} statement around the whole expression")
        };
        self.report(
            Diagnostic::error(format!("{what} expression cannot be used here"))
                .with_label(
                    keyword,
                    format!(
                        "{what} can be a value only as a whole `let` initializer, the value \
                         assigned to a variable, a `return` value, or the last expression of a \
                         block"
                    ),
                )
                .with_help(help),
        );
    }
}

/// The expressions that hold blocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Construct {
    If,
    Match,
    ConstMatch,
    ConstIf,
    ConstBuild,
}

/// How often an expression runs when its statement does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Evaluation {
    /// Exactly once.
    Once,
    /// Only on some paths, or once per element: on the right of `and` or
    /// `or`, or inside a comprehension.
    Conditional,
}

/// The clauses of a comprehension, pushed onto `pending`: only the first
/// iterable is evaluated exactly once, every other part once per element,
/// or not at all.
fn comprehension_parts<'a>(
    clauses: &'a [CompClause],
    evaluation: Evaluation,
    pending: &mut Vec<(&'a Expr, Evaluation)>,
) {
    for (index, clause) in clauses.iter().enumerate() {
        let expr = match clause {
            CompClause::For { iter, .. } => iter,
            CompClause::If { cond, .. } => cond,
        };
        let evaluation = if index == 0 {
            evaluation
        } else {
            Evaluation::Conditional
        };
        pending.push((expr, evaluation));
    }
}

/// Passes the direct subexpressions of `expr` to `push`, apart from those
/// of an `if`, a `match`, compile-time reflection, a short-circuit
/// operator, and a comprehension.
fn children<'a>(expr: &'a Expr, mut push: impl FnMut(&'a Expr)) {
    match &expr.kind {
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Str(_)
        | ExprKind::Bytes(_)
        | ExprKind::Bool(_)
        | ExprKind::None
        | ExprKind::Name(_)
        | ExprKind::AssocValue(_)
        | ExprKind::Error
        | ExprKind::If { .. }
        | ExprKind::Match { .. }
        | ExprKind::Reflect(_)
        | ExprKind::BoolOp { .. }
        | ExprKind::ListComp { .. }
        | ExprKind::SetComp { .. }
        | ExprKind::DictComp { .. } => {}
        ExprKind::FString(parts) => {
            for part in parts {
                if let FStringPart::Expr { expr, .. } = part {
                    push(expr);
                }
            }
        }
        ExprKind::Attribute { base: e, .. }
        | ExprKind::Unary { expr: e, .. }
        | ExprKind::Propagate(e)
        | ExprKind::ResultCtor { value: e, .. }
        | ExprKind::IsVariant { value: e, .. } => push(e),
        ExprKind::Call { callee, args, .. } => {
            push(callee);
            args.iter().for_each(|arg| push(&arg.value));
        }
        ExprKind::AssocCall(call) => call.args.iter().for_each(|arg| push(&arg.value)),
        ExprKind::Index { base, index } => {
            push(base);
            push(index);
        }
        ExprKind::Slice { base, start, stop } => {
            push(base);
            start.iter().chain(stop).for_each(|e| push(e));
        }
        ExprKind::Binary { lhs, rhs, .. } => {
            push(lhs);
            push(rhs);
        }
        ExprKind::Compare { left, tail } => {
            push(left);
            tail.iter().for_each(|link| push(&link.rhs));
        }
        ExprKind::List(items) | ExprKind::Set(items) | ExprKind::Tuple(items) => {
            items.iter().for_each(push);
        }
        ExprKind::Dict(entries) => {
            for (key, value) in entries {
                push(key);
                push(value);
            }
        }
    }
}
