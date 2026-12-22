//! Compile-time reflection after `const` (RFC-0016 §4.2): `const match`,
//! `const if`, `const for`, and `const build`, at the start of a statement
//! or as a value. `build` is a keyword only right after `const`, so
//! `let build = 1;` and `fn build()` stay valid.

use typhoon_ast::{
    BuildFields, ConstBuild, ConstFor, ConstIf, ConstMatch, ConstMatchArm, ConstMatchKind,
    ElifBranch, Expr, ExprKind, Ident, ReflectExpr, ReflectStmt, Stmt, StmtKind, TypeExpr,
    TypeExprKind, TypePatternKind,
};
use typhoon_diag::{Diagnostic, Span};
use typhoon_lexer::TokenKind;

use crate::parser::Parser;

impl Parser<'_> {
    /// A statement at `const` (RFC-0016 §4.2 #2): `const match`, `const if`
    /// and `const for` end at their `}` and take at most one `;`; `const
    /// build` is a value. `const build: T = v` and every other `const` is a
    /// constant declaration, which is reported.
    pub(crate) fn parse_const_stmt(&mut self, start: Span) -> Option<Stmt> {
        let (stmt, span, opened) = match self.kind_at(1) {
            TokenKind::Match => {
                let dispatch = self.parse_const_match()?;
                (
                    ReflectStmt::ConstMatch(dispatch),
                    self.span_from(start),
                    true,
                )
            }
            TokenKind::If => {
                let (chain, span, opened) = self.parse_const_if();
                (ReflectStmt::ConstIf(chain), span, opened)
            }
            TokenKind::For => {
                let (unrolled, span, opened) = self.parse_const_for()?;
                (ReflectStmt::ConstFor(unrolled), span, opened)
            }
            _ if self.at_const_build() => return self.parse_const_build_stmt(start),
            _ => return self.reject_nested_const(),
        };
        if opened {
            self.end_const_stmt(&stmt);
        }
        Some(Stmt::new(StmtKind::Reflect(Box::new(stmt)), span))
    }

    /// Compile-time reflection in expression position, at `@` or `const`.
    /// Where a `const match`, `const if` or `const build` may stand is
    /// checked once the statement around it is parsed
    /// ([`Parser::check_value_positions`]).
    pub(crate) fn parse_reflect_expr(&mut self) -> Expr {
        if self.at(&TokenKind::At) {
            return self.parse_meta_expr();
        }
        let start = self.span();
        let reflect = match self.kind_at(1) {
            TokenKind::Match => self.parse_const_match().map(ReflectExpr::ConstMatch),
            TokenKind::If => Some(ReflectExpr::ConstIf(self.parse_const_if().0)),
            TokenKind::For => {
                self.reject_const_for_value();
                None
            }
            _ if self.at_const_build() => self.parse_const_build().map(ReflectExpr::ConstBuild),
            _ => {
                self.expected("an expression");
                return Expr::new(ExprKind::Error, start);
            }
        };
        let kind = match reflect {
            Some(reflect) => ExprKind::Reflect(Box::new(reflect)),
            None => ExprKind::Error,
        };
        Expr::new(kind, self.span_from(start))
    }

    /// Whether the `const` here starts a `const build`: `build` after it,
    /// unless a `:` or `=` follows, as in the constant `const build: int =
    /// 1`.
    fn at_const_build(&self) -> bool {
        self.kind_at(1).ident_name() == Some("build")
            && !matches!(self.kind_at(2), TokenKind::Colon | TokenKind::Eq)
    }

    /// Ends a `const match`, `const if` or `const for` statement after its
    /// final `}`, as [`Parser::end_block_stmt`] ends an `if`.
    fn end_const_stmt(&mut self, stmt: &ReflectStmt) {
        let (keyword, help) = match stmt {
            ReflectStmt::ConstMatch(_) => (
                "`const match`",
                Some("to use its value, bind it first: `let v = const match ... { ... };`"),
            ),
            ReflectStmt::ConstIf(_) => (
                "`const if`",
                Some(
                    "to use its value, bind it first: \
                     `let v = const if ... { ... } else { ... };`",
                ),
            ),
            ReflectStmt::ConstFor(_) => ("`const for`", None),
        };
        self.end_statement_block("a", keyword, help);
    }

    /// `const build ...` at the start of a statement: the block's tail
    /// before its `}`, or a discarded value (RFC-0016 §4.14 #2), which is
    /// reported once the statement is complete and takes one optional `;`
    /// instead of a missing-`;` error.
    fn parse_const_build_stmt(&mut self, start: Span) -> Option<Stmt> {
        let expr = self.parse_expr_or_bare_tuple();
        // Before the block's `}`, it is the tail, even on the next line.
        let ends = match self.kind() {
            TokenKind::RBrace => false,
            TokenKind::Semi | TokenKind::Eof => true,
            _ => self.line_start(),
        };
        if !ends || !is_const_build(&expr) {
            return self.parse_stmt_after_expr(start, expr);
        }
        let span = self.span_from(start);
        self.eat(&TokenKind::Semi);
        Some(Stmt::new(StmtKind::Expr(expr), span))
    }

    /// `const match T { ... }` or `const match x as v(payload) { ... }`, at
    /// `const`, through its `}`; `None` when its header broke, which was
    /// reported and skipped.
    fn parse_const_match(&mut self) -> Option<ConstMatch> {
        let start = self.span();
        let variant = self.const_match_has_as();
        self.bump(); // `const`
        self.bump(); // `match`
        let keyword = self.span_from(start);
        let kind = if variant {
            self.parse_variant_dispatch()?
        } else {
            self.parse_type_dispatch()?
        };
        Some(ConstMatch { kind, keyword })
    }

    /// Whether the `const match` here dispatches on a variant: an `as`
    /// comes before the header's `{` (RFC-0016 §4.2 #2). `as` only ever
    /// appears in an `import` otherwise, never in a type or an expression.
    /// Only `(...)` and `[...]` nest; `<` is a comparison as often as a type
    /// list, and the header may span lines.
    fn const_match_has_as(&self) -> bool {
        let mut depth = 0usize;
        for offset in 2.. {
            match self.kind_at(offset) {
                TokenKind::As if depth == 0 => return true,
                TokenKind::LParen | TokenKind::LBracket => depth += 1,
                TokenKind::RParen | TokenKind::RBracket => depth = depth.saturating_sub(1),
                TokenKind::LBrace | TokenKind::RBrace | TokenKind::Semi if depth == 0 => {
                    return false;
                }
                TokenKind::Eof => return false,
                _ => {}
            }
        }
        false
    }

    /// `T { pattern => { ... } ... }`, after `const match`.
    fn parse_type_dispatch(&mut self) -> Option<ConstMatchKind> {
        let subject = self.parse_type();
        if matches!(subject.kind, TypeExprKind::Error) {
            self.recover_from_broken_header();
            return None;
        }
        if !self.expect_lbrace("the `const match` type", false) {
            return None;
        }
        let mut arms = Vec::new();
        while !matches!(self.kind(), TokenKind::RBrace | TokenKind::Eof) {
            let before = self.pos();
            if let Some(arm) = self.parse_const_match_arm() {
                arms.push(arm);
            }
            if self.pos() == before {
                self.bump();
            }
        }
        self.expect(&TokenKind::RBrace, "`}` to close the `const match`");
        Some(ConstMatchKind::Type { subject, arms })
    }

    /// `pattern => { ... }`, ended by its line like a `match` arm.
    fn parse_const_match_arm(&mut self) -> Option<ConstMatchArm> {
        let before = self.pos();
        let pattern = self.parse_type_pattern();
        if !self.at(&TokenKind::FatArrow) {
            // A broken pattern was reported already.
            if !matches!(pattern.kind, TypePatternKind::Error) {
                self.expected("`=>` after the pattern");
            }
            // Skips the arm's line even when nothing of it was read.
            if self.pos() == before {
                self.recover_from_stray_header();
            } else {
                self.recover_from_broken_header();
            }
            return None;
        }
        self.bump(); // `=>`
        let (body, opened) = self.parse_body_checked("`=>`", false);
        if opened {
            self.expect_line_break("the match arm", "a line break between match arms");
        }
        Some(ConstMatchArm {
            span: pattern.span.merge(body.span),
            pattern,
            body,
        })
    }

    /// `x as v(payload) { ... }`, after `const match`.
    fn parse_variant_dispatch(&mut self) -> Option<ConstMatchKind> {
        let subject = self.parse_expr();
        let Some((variant, payload)) = self.parse_variant_binding() else {
            self.recover_from_broken_header();
            return None;
        };
        let (body, opened) = self.parse_body_checked("the `const match` header", false);
        opened.then_some(ConstMatchKind::Variant {
            subject,
            variant,
            payload,
            body,
        })
    }

    /// `as v(payload)`; `None` after reporting what is missing.
    fn parse_variant_binding(&mut self) -> Option<(Ident, Ident)> {
        if !self.expect(&TokenKind::As, "`as` after the `const match` subject") {
            return None;
        }
        let variant = self.expect_ident("a variant descriptor name")?;
        if !self.expect(&TokenKind::LParen, "`(` after the variant descriptor") {
            return None;
        }
        let payload = self.expect_ident("a payload name")?;
        if !self.expect(&TokenKind::RParen, "`)` after the payload name") {
            return None;
        }
        Some((variant, payload))
    }

    /// `const if c { ... } else const if d { ... } else { ... }`, at
    /// `const`, through its last block; its span, and whether that block
    /// was opened, so that its `}` ends the chain.
    fn parse_const_if(&mut self) -> (ConstIf, Span, bool) {
        let start = self.span();
        self.bump(); // `const`
        self.bump(); // `if`
        let keyword = self.span_from(start);
        let cond = self.parse_header_expr("condition");
        let (then, mut opened) = self.parse_body_checked("the `const if` condition", false);
        let mut end = then.span;
        let mut elifs = Vec::new();
        let mut else_ = None;
        // `else` may start the line after the `}` (RFC-0015 §4.3 #3).
        while self.at(&TokenKind::Else) {
            let branch_start = self.span();
            match (self.kind_at(1), self.kind_at(2)) {
                (TokenKind::LBrace, _) => {
                    self.bump(); // `else`
                    let (body, branch_opened) = self.parse_body_checked("`else`", false);
                    (opened, end) = (branch_opened, body.span);
                    else_ = Some(body);
                    break;
                }
                (TokenKind::Const, TokenKind::If) => {
                    self.bump(); // `else`
                    self.bump(); // `const`
                }
                // Reported, then read as the `else const if` it most
                // likely meant, so the branch is still parsed.
                (TokenKind::If, _) => {
                    self.bump(); // `else`
                    self.report_else_after_const_if();
                }
                _ => {
                    self.bump(); // `else`
                    self.report_else_after_const_if();
                    self.recover_from_broken_header();
                    opened = false;
                    break;
                }
            }
            self.bump(); // `if`
            let cond = self.parse_header_expr("condition");
            let (body, branch_opened) =
                self.parse_body_checked("the `else const if` condition", false);
            (opened, end) = (branch_opened, body.span);
            elifs.push(ElifBranch {
                cond,
                body,
                span: branch_start.merge(end),
            });
        }
        let chain = ConstIf {
            cond,
            then,
            elifs,
            else_,
            keyword,
        };
        (chain, start.merge(end), opened)
    }

    /// `` expected `{` or `const if` after `else` in `const if` ``
    /// (RFC-0016 §4.14 #1), at the token after `else`.
    fn report_else_after_const_if(&mut self) {
        self.expected_with_help(
            "`{` or `const if` after `else` in `const if`",
            "write `else const if` for a compile-time branch, or `else { if ... { ... } }` for \
             a runtime branch",
        );
    }

    /// `const for d in @fields(T) { ... }`, at `const`; its span, and
    /// whether its block was opened. `None` when its header broke, which
    /// was reported and skipped.
    fn parse_const_for(&mut self) -> Option<(ConstFor, Span, bool)> {
        let start = self.span();
        self.bump(); // `const`
        self.bump(); // `for`
        let keyword = self.span_from(start);
        let Some(var) = self.expect_ident("a loop variable name") else {
            self.recover_from_broken_header();
            return None;
        };
        if !self.expect(&TokenKind::In, "`in` after the loop variable") {
            self.recover_from_broken_header();
            return None;
        }
        let Some((iter, iter_span)) = self.parse_const_iter() else {
            self.recover_from_broken_header();
            return None;
        };
        let (body, opened) = self.parse_body_checked("the `const for` header", false);
        let span = start.merge(body.span);
        let unrolled = ConstFor {
            var,
            iter,
            iter_span,
            body,
            keyword,
        };
        Some((unrolled, span, opened))
    }

    /// Reports a `const for` used as a value, at `const`, once it is parsed.
    fn reject_const_for_value(&mut self) {
        let start = self.span();
        let span = self.parse_const_for().map_or(start, |(_, span, _)| span);
        self.report(
            Diagnostic::error("a `const for` loop cannot be used as a value")
                .with_label(span, "a `const for` is a statement")
                .with_help("move the `const for` before this statement"),
        );
    }

    /// `const build T for f { ... }`, `const build v for f { ... }` or
    /// `const build v {}`, at `const`; `None` after reporting a broken one.
    fn parse_const_build(&mut self) -> Option<ConstBuild> {
        let start = self.span();
        self.bump(); // `const`
        self.bump(); // `build`
        let keyword = self.span_from(start);
        let target = self.parse_type();
        if matches!(target.kind, TypeExprKind::Error) {
            return None;
        }
        let fields = if self.eat(&TokenKind::For) {
            let var = self.expect_ident("a field descriptor name")?;
            let (body, opened) = self.parse_body_checked("the `const build` header", false);
            if !opened {
                return None;
            }
            Some(BuildFields { var, body })
        } else {
            self.parse_unit_build(&target)?;
            None
        };
        Some(ConstBuild {
            target,
            fields,
            keyword,
        })
    }

    /// The `{}` of `const build v {}`, after the variant descriptor `v`;
    /// `None` after reporting anything else.
    fn parse_unit_build(&mut self, target: &TypeExpr) -> Option<()> {
        let descriptor = matches!(
            &target.kind,
            TypeExprKind::Named { name, args } if name.as_ident().is_some() && args.is_empty()
        );
        if !self.at(&TokenKind::LBrace) {
            self.expected("`for` or `{}` after the `const build` target");
            return None;
        }
        if !descriptor {
            self.expected_with_help(
                "`for` after the `const build` type",
                "only a variant or enum member descriptor is built with `{}`: `const build v {}` \
                 or `const build m {}`",
            );
            return None;
        }
        if !self.expect_lbrace("the `const build` variant", false) {
            return None;
        }
        if !self.eat(&TokenKind::RBrace) {
            self.expected_with_help(
                "`}`",
                "`const build d {}` builds a unit variant or pure enum member; give a payload \
                 with `const build v for f { ... }`",
            );
            self.skip_remaining_braces();
        }
        Some(())
    }
}

/// Whether `expr` is a `const build`, which parentheses leave no trace of.
pub(crate) fn is_const_build(expr: &Expr) -> bool {
    matches!(&expr.kind, ExprKind::Reflect(reflect) if matches!(**reflect, ReflectExpr::ConstBuild(_)))
}
