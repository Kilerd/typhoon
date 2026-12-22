//! Statement and block parsing (DESIGN 3.4, 3.5).

use typhoon_ast::{
    BinOp, Block, ElifBranch, Expr, ExprKind, LetElem, LetPattern, ReflectStmt, Stmt, StmtKind,
};
use typhoon_diag::{Diagnostic, Span};
use typhoon_lexer::TokenKind;

use crate::meta_exprs::is_field_meta;
use crate::parser::Parser;

impl Parser<'_> {
    /// Parses `{ stmt* }` after a block header, returning `(block, opened)`.
    ///
    /// `opened` is `false` when the opening `{` was missing or written as `:`,
    /// in which case [`Parser::expect_lbrace`] has already emitted a targeted
    /// diagnostic and synchronized past the broken header, so the caller
    /// should not check what follows the block.
    pub(crate) fn parse_body_checked(&mut self, header: &str, top_level: bool) -> (Block, bool) {
        if !self.expect_lbrace(header, top_level) {
            return (Block::new(Vec::new(), self.prev_span()), false);
        }
        let lbrace_span = self.prev_span();
        (self.parse_block(lbrace_span), true)
    }

    /// Parses the statements inside an already-opened `{ ... }` block through
    /// its closing `}`.
    fn parse_block(&mut self, lbrace_span: Span) -> Block {
        if !self.enter() {
            self.skip_remaining_braces();
            return Block::new(Vec::new(), lbrace_span.merge(self.prev_span()));
        }
        let block = self.parse_block_inner(lbrace_span);
        self.leave();
        block
    }

    /// The statements and the tail of a block, through its `}` (RFC-0015
    /// §4.5 #1): an expression with no `;` before the `}` is the tail, and
    /// an `if`, `match`, `const if` or `const match` statement with none is
    /// the block's open end.
    fn parse_block_inner(&mut self, lbrace_span: Span) -> Block {
        let mut stmts = Vec::new();
        let mut tail = None;
        loop {
            match self.kind() {
                TokenKind::RBrace | TokenKind::Eof => break,
                // Every statement consumes its own `;`.
                TokenKind::Semi => {
                    self.reject_stray_semi();
                    continue;
                }
                _ => {}
            }
            let before = self.pos();
            if let Some(mut stmt) = self.parse_stmt() {
                stmt.semi = self.semi_after(stmt.span);
                self.check_value_positions(&stmt);
                stmts.push(stmt);
            }
            if let Some(expr) = self.pending_tail.take() {
                self.check_value_root(&expr);
                tail = Some(Box::new(expr));
            }
            if self.pos() == before {
                self.bump();
            }
        }
        let open_end = tail.is_none()
            && stmts
                .last()
                .is_some_and(|s: &Stmt| s.semi.is_none() && ends_open(s));
        self.expect(&TokenKind::RBrace, "`}`");
        let span = lbrace_span.merge(self.prev_span());
        Block {
            stmts,
            tail,
            open_end,
            span,
        }
    }

    /// Parses one statement. Returns `None` when the input only produced an
    /// error that was recovered from.
    pub(crate) fn parse_stmt(&mut self) -> Option<Stmt> {
        let start = self.span();
        match self.kind() {
            TokenKind::Pass => {
                self.reject_retired_pass();
                None
            }
            TokenKind::Break => self.parse_jump(StmtKind::Break, "`break`"),
            TokenKind::Continue => self.parse_jump(StmtKind::Continue, "`continue`"),
            TokenKind::Return => self.parse_return(),
            TokenKind::Let => self.parse_let(),
            TokenKind::Const => self.parse_const_stmt(start),
            TokenKind::If => self.parse_if(),
            TokenKind::While => self.parse_while(),
            TokenKind::For => self.parse_for(),
            TokenKind::Match => self.parse_match(),
            TokenKind::Elif => {
                self.report_retired_elif();
                self.recover_from_stray_header();
                None
            }
            TokenKind::Else => self.reject_stray_else(),
            TokenKind::Fn => self.reject_nested_decl("functions", "a `fn`", "function"),
            TokenKind::Struct => self.reject_nested_decl("structs", "a `struct`", "struct"),
            TokenKind::Union => {
                self.reject_nested_decl("`union` declarations", "a `union`", "`union`")
            }
            TokenKind::Enum => {
                self.reject_nested_decl("`enum` declarations", "an `enum`", "`enum`")
            }
            TokenKind::Impl => {
                self.reject_nested_decl("impl blocks", "an `impl` block", "`impl` block")
            }
            TokenKind::Trait => self.reject_nested_decl("traits", "a `trait`", "trait"),
            TokenKind::Extern => self.reject_nested_extern(),
            TokenKind::At => self.parse_at_stmt(start),
            TokenKind::Ident(name)
                if name == "class" && matches!(self.kind_at(1), TokenKind::Ident(_)) =>
            {
                self.reject_retired_class()
            }
            TokenKind::Import => self.reject_nested_import(),
            TokenKind::From => {
                self.reject_from();
                None
            }
            TokenKind::Pub => {
                self.reject_pub_in_body();
                self.parse_stmt()
            }
            TokenKind::Try | TokenKind::Except | TokenKind::Finally | TokenKind::Raise => {
                self.unsupported_keyword();
                None
            }
            TokenKind::Case => {
                self.reject_case();
                None
            }
            TokenKind::LBrace => self.parse_lbrace_stmt(start),
            _ => {
                let expr = self.parse_expr_or_bare_tuple();
                self.parse_stmt_after_expr(start, expr)
            }
        }
    }

    /// `break;` or `continue;`, at the keyword; `what` names it.
    fn parse_jump(&mut self, kind: StmtKind, what: &str) -> Option<Stmt> {
        let start = self.span();
        self.bump();
        let span = self.span_from(start);
        self.expect_terminator(what);
        Some(Stmt::new(kind, span))
    }

    /// Reports an `else` that follows no `if` and skips it with its block.
    fn reject_stray_else(&mut self) -> Option<Stmt> {
        let span = self.span();
        self.report(
            Diagnostic::error("`else` without a matching `if`")
                .with_label(span, "no `if` block precedes this `else`")
                .with_help("an `else` must directly follow the body of an `if` or `else if`"),
        );
        self.recover_from_stray_header();
        None
    }

    /// Reports an `import` inside a function body and skips it.
    fn reject_nested_import(&mut self) -> Option<Stmt> {
        let span = self.span();
        self.report(
            Diagnostic::error("imports are only allowed at the top of a module")
                .with_label(span, "an `import` inside a function")
                .with_help("move the `import` to the top of the file"),
        );
        self.skip_stmt();
        None
    }

    /// The span of the `;` just consumed when it ends the statement that
    /// covers `span`.
    fn semi_after(&self, span: Span) -> Option<Span> {
        let semi = self.prev_span();
        (self.prev_kind() == Some(&TokenKind::Semi) && semi.start >= span.end).then_some(semi)
    }

    /// `return;` or `return value;`, at `return`. The value starts on the
    /// line of `return`: a token on the next line is the next statement, and
    /// the missing `;` is reported (RFC-0015 §4.4 #2, §4.10 #12).
    fn parse_return(&mut self) -> Option<Stmt> {
        let start = self.span();
        self.bump();
        let ends = matches!(
            self.kind(),
            TokenKind::Semi | TokenKind::RBrace | TokenKind::Eof
        );
        let value = if ends || self.line_start() {
            None
        } else {
            Some(self.parse_expr_or_bare_tuple())
        };
        let span = self.span_from(start);
        if value.is_none() && !ends && self.line_start() {
            if !self.current_token_reported() {
                // That note explains the line break, whatever the token.
                let diag = self
                    .missing_semi_without_note("`return`")
                    .with_note("the value of `return` must start on the same line as `return`");
                self.report(diag);
            }
        } else {
            self.expect_terminator("`return`");
        }
        Some(Stmt::new(StmtKind::Return(value), span))
    }

    /// Reports the retired `pass` keyword, at `pass`, and skips it with an
    /// optional `;`. It reports nothing else when its line ends there.
    pub(crate) fn reject_retired_pass(&mut self) {
        self.report_retired_pass();
        self.bump(); // `pass`
        if !self.eat(&TokenKind::Semi)
            && !self.line_start()
            && !matches!(self.kind(), TokenKind::RBrace | TokenKind::Eof)
        {
            self.skip_stmt_rest();
        }
    }

    /// `let [mut] x [: T] [= value]` or `let (a, mut b) [: T] = value`
    /// (RFC-0003 §4.1), with the migration diagnostics of §4.6 #3.
    fn parse_let(&mut self) -> Option<Stmt> {
        let start = self.span();
        self.bump(); // `let`
        let Some(pattern) = self.parse_let_pattern() else {
            self.skip_stmt_rest();
            return None;
        };
        let ty = if self.eat(&TokenKind::Colon) {
            Some(self.parse_type())
        } else {
            None
        };
        let value = if self.eat(&TokenKind::Eq) {
            Some(self.parse_expr_or_bare_tuple())
        } else {
            None
        };
        let span = self.span_from(start);
        match (&pattern, &ty, &value) {
            (LetPattern::Single(_), None, None) => {
                let span = self.error_span();
                self.report(
                    Diagnostic::error("expected `:` or `=` in `let` declaration")
                        .with_label(span, "expected a type or a value")
                        .with_help(
                            "write `let x = value`, or `let x: T` to assign it on a later line",
                        ),
                );
                self.skip_stmt_rest();
            }
            (LetPattern::Tuple(_), _, None) => {
                let span = self.error_span();
                self.report(
                    Diagnostic::error("a tuple destructuring `let` needs a value")
                        .with_label(span, "expected `=` here")
                        .with_help(
                            "only a single name can be declared without a value: `let x: T`",
                        ),
                );
                self.skip_stmt_rest();
            }
            _ => self.expect_terminator("a `let` declaration"),
        }
        Some(Stmt::new(StmtKind::Let { pattern, ty, value }, span))
    }

    /// The names after `let`: `[mut] x` or a parenthesized tuple pattern.
    /// Returns `None` after reporting a pattern it cannot make sense of.
    fn parse_let_pattern(&mut self) -> Option<LetPattern> {
        if self.at(&TokenKind::Mut) && matches!(self.kind_at(1), TokenKind::LParen) {
            let span = self.span();
            self.report(
                Diagnostic::error("`mut` applies to individual bindings inside the tuple")
                    .with_label(span, "`mut` before a tuple pattern")
                    .with_help("write `let (mut a, mut b) = ...`"),
            );
            self.bump(); // `mut`
        }
        if self.at(&TokenKind::LParen) {
            return self.parse_let_tuple();
        }
        let first = self.parse_let_elem()?;
        if !self.at(&TokenKind::Comma) {
            return Some(LetPattern::Single(first));
        }
        // `let a, b = pair`: report once, then keep the names.
        let span = self.span();
        let mut elems = vec![first];
        while self.eat(&TokenKind::Comma) {
            if matches!(self.kind(), TokenKind::Eq | TokenKind::Colon) || self.line_start() {
                break;
            }
            elems.push(self.parse_let_elem()?);
        }
        let names: Vec<&str> = elems.iter().map(|e| e.name.as_str()).collect();
        self.report(
            Diagnostic::error("tuple destructuring requires parentheses")
                .with_label(span, "a comma after the name")
                .with_help(format!("write `let ({}) = ...`", names.join(", "))),
        );
        Some(LetPattern::Tuple(elems))
    }

    /// `[mut] x`: one name of a `let`.
    fn parse_let_elem(&mut self) -> Option<LetElem> {
        let mutable = self.eat(&TokenKind::Mut);
        let name = self.expect_ident("a variable name")?;
        Some(LetElem { name, mutable })
    }

    /// `(a, mut b)` or `(a,)`, after `let`. A lone `(a)` is reported and kept
    /// as the single name it most likely meant.
    fn parse_let_tuple(&mut self) -> Option<LetPattern> {
        let open = self.span();
        self.bump(); // `(`
        let mut elems = Vec::new();
        let mut commas = 0;
        let mut parsed = true;
        loop {
            if matches!(
                self.kind(),
                TokenKind::RParen | TokenKind::RBrace | TokenKind::Eof
            ) {
                break;
            }
            let Some(elem) = self.parse_let_elem() else {
                parsed = false;
                break;
            };
            elems.push(elem);
            if !self.eat(&TokenKind::Comma) {
                break;
            }
            commas += 1;
        }
        if !parsed {
            // Skip the rest of the pattern, however many lines it spans.
            while !matches!(
                self.kind(),
                TokenKind::RParen | TokenKind::LBrace | TokenKind::RBrace | TokenKind::Eof
            ) {
                self.bump();
            }
            self.eat(&TokenKind::RParen);
        } else {
            parsed = self.expect(&TokenKind::RParen, "`)` to close the tuple pattern");
        }
        if !parsed {
            return None;
        }
        if elems.is_empty() {
            self.report(
                Diagnostic::error("expected a variable name in the tuple pattern")
                    .with_label(open.merge(self.prev_span()), "this pattern binds nothing"),
            );
            return None;
        }
        if commas == 0 {
            let name = elems[0].name.as_str();
            self.report(
                Diagnostic::error("expected `,` in tuple destructuring pattern")
                    .with_label(open.merge(self.prev_span()), "a single name in parentheses")
                    .with_help(format!(
                        "write `let {name} = ...`, or `let ({name},) = ...` for a 1-tuple"
                    )),
            );
            return elems.pop().map(LetPattern::Single);
        }
        Some(LetPattern::Tuple(elems))
    }

    /// Reports `const` inside a function body (RFC-0003 §4.6 #4) and skips
    /// the declaration.
    pub(crate) fn reject_nested_const(&mut self) -> Option<Stmt> {
        let span = self.span();
        self.report(
            Diagnostic::error("`const` declarations are only allowed at top level")
                .with_label(span, "a `const` inside a function")
                .with_help(
                    "use `let` for an immutable local variable or move `const` to top level",
                ),
        );
        self.skip_stmt();
        None
    }

    /// Reports `class Name` inside a function body and recovers past its
    /// block.
    fn reject_retired_class(&mut self) -> Option<Stmt> {
        self.report_retired_class();
        self.recover_from_stray_header();
        None
    }

    /// Reports an `@derive(...)` line inside a function body and recovers
    /// past the struct or enum it would apply to.
    pub(crate) fn reject_nested_attribute(&mut self) -> Option<Stmt> {
        let span = self.span();
        self.report(
            Diagnostic::error("attributes are only allowed on top-level structs, unions and enums")
                .with_label(span, "an attribute inside a function")
                .with_help(
                    "write `@derive(...)` on the line above a top-level `struct`, `union`, or \
                     `enum`",
                ),
        );
        self.recover_from_stray_header();
        None
    }

    /// Reports a disallowed nested declaration (`fn`, `struct`, `union`,
    /// `enum`, `impl` or `trait`) inside a function body and recovers past its
    /// block.
    fn reject_nested_decl(&mut self, plural: &str, subject: &str, singular: &str) -> Option<Stmt> {
        let span = self.span();
        self.report(
            Diagnostic::error(format!("nested {plural} are not supported"))
                .with_label(
                    span,
                    format!("{subject} cannot be declared inside a function"),
                )
                .with_help(format!("declare the {singular} at the top level")),
        );
        self.recover_from_stray_header();
        None
    }

    /// Disambiguates a statement starting with `{`: valid dict/set expression
    /// (e.g. `{"a": 1}.clear()` or `{1, 2}` caught by sema's unused-value check)
    /// versus an unsupported standalone `{ ... }` block statement.
    fn parse_lbrace_stmt(&mut self, start: Span) -> Option<Stmt> {
        let cp = self.checkpoint();
        let expr = self.parse_expr_or_bare_tuple();
        if self.diag_count() > cp.diag_count() {
            self.rewind(cp);
            let span = self.span();
            self.report(
                Diagnostic::error("standalone blocks are not supported")
                    .with_label(span, "unexpected `{` at start of statement")
                    .with_help("remove the surrounding `{` and `}`"),
            );
            self.skip_block();
            self.eat(&TokenKind::Semi);
            return None;
        }
        self.parse_stmt_after_expr(start, expr)
    }

    /// Parses an expression, gathering a bare comma-separated list into a
    /// tuple: `a, b = t;` and `return a, b;` (DESIGN 4.1, tuples are values).
    ///
    /// Only statement position uses this; inside an expression a comma always
    /// belongs to the enclosing call, list or parenthesised tuple. Such a
    /// tuple stays on its line: a `,` followed by a token that starts a line
    /// ends it as a trailing comma (RFC-0015 §4.4 #7).
    pub(crate) fn parse_expr_or_bare_tuple(&mut self) -> Expr {
        self.in_bare_tuple(Parser::parse_bare_tuple)
    }

    fn parse_bare_tuple(&mut self) -> Expr {
        let first = self.parse_expr();
        if !self.at(&TokenKind::Comma) {
            return first;
        }
        let start = first.span;
        let mut items = vec![first];
        while self.eat(&TokenKind::Comma) {
            // A trailing comma ends the list: `a, = t;`, `x = 1,;`, `return a,;`.
            if matches!(
                self.kind(),
                TokenKind::Semi | TokenKind::RBrace | TokenKind::Eof | TokenKind::Eq
            ) || aug_assign_op(self.kind()).is_some()
                || self.line_start()
            {
                break;
            }
            let before = self.pos();
            items.push(self.parse_expr());
            if self.pos() == before {
                self.bump();
            }
        }
        Expr::new(ExprKind::Tuple(items), start.merge(self.prev_span()))
    }

    /// After an expression at statement position: assignment, a legacy
    /// annotated declaration, a plain expression statement, or the block's
    /// tail.
    pub(crate) fn parse_stmt_after_expr(&mut self, start: Span, expr: Expr) -> Option<Stmt> {
        match self.kind() {
            TokenKind::Colon => self.parse_legacy_annotation(start, expr),
            TokenKind::Eq => {
                self.bump();
                let value = self.parse_expr_or_bare_tuple();
                let span = self.span_from(start);
                self.expect_terminator("an assignment");
                // RFC-0016 §4.6 #3: `@field(x, f) = v;` writes a field.
                if !expr.is_assign_target() && !is_field_meta(&expr) {
                    self.report(
                        Diagnostic::error("invalid assignment target")
                            .with_label(expr.span, "cannot assign to this expression")
                            .with_help(
                                "assign to a variable, an attribute (`p.x`) or an index (`xs[0]`)",
                            ),
                    );
                }
                let kind = StmtKind::Assign {
                    target: expr,
                    value,
                };
                Some(Stmt::new(kind, span))
            }
            // RFC-0015 §4.5 #1: with no `;` before the `}`, the expression
            // is the block's tail, which the block takes from `pending_tail`.
            TokenKind::RBrace => {
                self.reject_bare_tuple_tail(&expr);
                self.pending_tail = Some(expr);
                None
            }
            kind => match aug_assign_op(kind) {
                Some(op) => self.parse_aug_assign(start, expr, op),
                None => {
                    let span = self.span_from(start);
                    self.expect_terminator("an expression statement");
                    Some(Stmt::new(StmtKind::Expr(expr), span))
                }
            },
        }
    }

    /// `x: T = v` or `x: T`, at the `:` after `x`: the declaration form
    /// `let` replaced (RFC-0003 §4.6 #2), reported and kept as a `let mut`,
    /// so that the lines after it add no diagnostic of their own.
    fn parse_legacy_annotation(&mut self, start: Span, expr: Expr) -> Option<Stmt> {
        self.bump(); // `:`
        let ty = self.parse_type();
        let value = if self.eat(&TokenKind::Eq) {
            Some(self.parse_expr_or_bare_tuple())
        } else {
            None
        };
        let span = self.span_from(start);
        self.expect_terminator("a variable declaration");
        let ExprKind::Name(name) = expr.kind else {
            self.report(
                Diagnostic::error("invalid annotation target")
                    .with_label(expr.span, "only a simple variable name can be annotated"),
            );
            return Some(Stmt::new(StmtKind::Expr(expr), span));
        };
        let text = name.as_str();
        let value_text = if value.is_some() { " = ..." } else { "" };
        self.report(
            Diagnostic::error(format!("expected `let` to declare local variable `{text}`"))
                .with_label(name.span, "a declaration without `let`")
                .with_help(format!(
                    "write `let {text}: T{value_text}` or `let mut {text}: T{value_text}`"
                )),
        );
        let pattern = LetPattern::Single(LetElem {
            name,
            mutable: true,
        });
        let ty = Some(ty);
        Some(Stmt::new(StmtKind::Let { pattern, ty, value }, span))
    }

    /// Reports a tuple without parentheses as a block's tail, which would
    /// read as a `set` between braces (RFC-0015 §4.5 #1, §4.10 #15).
    fn reject_bare_tuple_tail(&mut self, expr: &Expr) {
        let ExprKind::Tuple(items) = &expr.kind else {
            return;
        };
        // Parentheses would start the tuple before its first item.
        let Some(first) = items
            .first()
            .filter(|first| first.span.start == expr.span.start)
        else {
            return;
        };
        let comma = self
            .consumed_token_after(first.span.end, &TokenKind::Comma)
            .unwrap_or(expr.span);
        self.report(
            Diagnostic::error("a tuple at the end of a block must be in parentheses")
                .with_label(comma, "this `,` makes the last expression a tuple")
                .with_help("write `(a, b)`"),
        );
    }

    /// Parses a compound assignment statement `target op= value` (RFC-0011 §4.1–§4.2).
    fn parse_aug_assign(&mut self, start: Span, target: Expr, op: BinOp) -> Option<Stmt> {
        let op_span = self.span();
        self.bump();
        if matches!(target.kind, ExprKind::Tuple(_)) {
            self.report(
                Diagnostic::error("cannot use compound assignment with tuple unpacking")
                    .with_label(
                        target.span,
                        format!("tuple unpacking is not allowed with `{op}=`"),
                    )
                    .with_help("update each target on its own line"),
            );
            let _ = self.parse_expr_or_bare_tuple();
            self.expect_terminator("an assignment");
            return None;
        }
        let value = self.parse_expr();
        let span = self.span_from(start);
        self.expect_terminator("an assignment");
        if !target.is_aug_assign_target() && !matches!(target.kind, ExprKind::Error) {
            self.report(
                Diagnostic::error("invalid assignment target")
                    .with_label(target.span, "cannot assign to this expression")
                    .with_help("assign to a variable, an attribute (`p.x`) or an index (`xs[0]`)"),
            );
        }
        let kind = StmtKind::AugAssign {
            target,
            op,
            op_span,
            value,
        };
        Some(Stmt::new(kind, span))
    }

    /// Parses the condition or iterable expression of a control-flow header.
    ///
    /// Normal headers parse in LL(1) with zero backtracking. Only when the
    /// header starts directly with `{` does this check whether `{` opens a
    /// leading dict/set expression (`if {"a": 1}["a"] == 1 { ... }`,
    /// `for k in {"a": 1} { ... }`) or a missing condition/iterable
    /// (`if { ... }`, `for x in { ... }`).
    pub(crate) fn parse_header_expr(&mut self, what: &str) -> Expr {
        if !self.at(&TokenKind::LBrace) {
            return self.parse_expr();
        }
        let cp = self.checkpoint();
        let expr = self.parse_expr();
        let followed_by_body = matches!(self.kind(), TokenKind::LBrace | TokenKind::Colon);
        if self.diag_count() == cp.diag_count() && followed_by_body {
            return expr;
        }
        self.rewind(cp);
        let span = self.span();
        self.report(
            Diagnostic::error(format!("missing {what} before `{{`"))
                .with_label(span, format!("expected {what} before `{{`")),
        );
        Expr::new(ExprKind::Error, span)
    }

    fn parse_if(&mut self) -> Option<Stmt> {
        let chain = self.parse_if_chain();
        if chain.opened {
            self.end_block_stmt(&TokenKind::If);
        }
        let kind = StmtKind::If {
            cond: chain.cond,
            then: chain.then,
            elifs: chain.elifs,
            else_: chain.else_,
        };
        Some(Stmt::new(kind, chain.span))
    }

    /// An `if` in expression position, at `if` (RFC-0015 §4.6 #1). Where
    /// it may stand is checked once the statement around it is parsed
    /// ([`Parser::check_value_positions`]).
    pub(crate) fn parse_if_expr(&mut self) -> Expr {
        let chain = self.parse_if_chain();
        let kind = ExprKind::If {
            cond: Box::new(chain.cond),
            then: Box::new(chain.then),
            elifs: chain.elifs,
            else_: chain.else_.map(Box::new),
        };
        Expr::new(kind, chain.span)
    }

    /// `if c { ... } else if d { ... } else { ... }`, at `if`, through its
    /// last block.
    fn parse_if_chain(&mut self) -> IfChain {
        let start = self.span();
        self.bump(); // `if`
        let cond = self.parse_header_expr("condition");
        let (then, mut opened) = self.parse_body_checked("the `if` condition", false);
        let mut elifs = Vec::new();
        let mut else_ = None;
        let mut end = then.span;
        loop {
            // `else` may start the line after the `}` (RFC-0015 §4.3 #3).
            let header = match self.kind() {
                TokenKind::Else if matches!(self.kind_at(1), TokenKind::If) => {
                    "the `else if` condition"
                }
                TokenKind::Else => {
                    self.bump(); // `else`
                    let (body, branch_opened) = self.parse_body_checked("`else`", false);
                    opened = branch_opened;
                    end = body.span;
                    else_ = Some(body);
                    break;
                }
                TokenKind::Elif => {
                    self.report_retired_elif();
                    "the `elif` condition"
                }
                _ => break,
            };
            let branch_start = self.span();
            self.eat(&TokenKind::Else);
            self.bump(); // `if`, or the retired `elif`
            let cond = self.parse_header_expr("condition");
            let (body, branch_opened) = self.parse_body_checked(header, false);
            opened = branch_opened;
            end = body.span;
            elifs.push(ElifBranch {
                cond,
                body,
                span: branch_start.merge(end),
            });
        }
        IfChain {
            cond,
            then,
            elifs,
            else_,
            span: start.merge(end),
            opened,
        }
    }

    fn parse_while(&mut self) -> Option<Stmt> {
        let start = self.span();
        self.bump(); // `while`
        let cond = self.parse_header_expr("condition");
        let (body, opened) = self.parse_body_checked("the `while` condition", false);
        if opened {
            self.end_block_stmt(&TokenKind::While);
        }
        let span = start.merge(body.span);
        Some(Stmt::new(StmtKind::While { cond, body }, span))
    }

    fn parse_for(&mut self) -> Option<Stmt> {
        let start = self.span();
        self.bump(); // `for`
        let mutable = self.eat(&TokenKind::Mut);
        let Some(var) = self.expect_ident("a loop variable name") else {
            self.recover_from_broken_header();
            return None;
        };
        if !self.expect(&TokenKind::In, "`in` after the loop variable") {
            self.recover_from_broken_header();
            return None;
        }
        let iter = self.parse_header_expr("iterable");
        let (body, opened) = self.parse_body_checked("the `for` header", false);
        if opened {
            self.end_block_stmt(&TokenKind::For);
        }
        let span = start.merge(body.span);
        let kind = StmtKind::For {
            var,
            mutable,
            iter,
            body,
        };
        Some(Stmt::new(kind, span))
    }

    /// Reports an `extern` block written inside a function body.
    fn reject_nested_extern(&mut self) -> Option<Stmt> {
        let span = self.span();
        self.report(
            Diagnostic::error("an `extern` block must be at the top level of a module")
                .with_label(span, "an `extern` block inside a function")
                .with_help("move the `extern` block to the top level of the file"),
        );
        self.recover_from_stray_header();
        None
    }

    /// Skips a rejected header line, at its first token, plus any `{ ... }`
    /// block that follows it on the next line.
    pub(crate) fn recover_from_stray_header(&mut self) {
        self.skip_stmt();
        if self.at(&TokenKind::LBrace) {
            self.skip_block();
        }
    }

    /// Skips the rest of a header line that broke after its first token,
    /// plus any `{ ... }` block that follows it on the next line.
    pub(crate) fn recover_from_broken_header(&mut self) {
        self.skip_stmt_rest();
        if self.at(&TokenKind::LBrace) {
            self.skip_block();
        }
    }

    /// Reports a keyword that is reserved but not implemented yet.
    pub(crate) fn unsupported_keyword(&mut self) {
        let span = self.span();
        let text = self.kind().fixed_text().unwrap_or("this keyword");
        let mut diag = Diagnostic::error(format!("`{text}` is not supported yet"))
            .with_label(span, format!("`{text}` is reserved but has no meaning yet"))
            .with_note(
                "typhoon handles recoverable errors with `Result<T, E>` and `?`, see RFC-0004",
            );
        if matches!(self.kind(), TokenKind::Raise) {
            diag = diag.with_help("return `Err(error)` instead");
        }
        self.report(diag);
        self.recover_from_stray_header();
    }
}

/// The parts of an `if` chain, from `if` through its last block.
struct IfChain {
    cond: Expr,
    then: Block,
    elifs: Vec<ElifBranch>,
    else_: Option<Block>,
    /// From `if` to the end of the last block.
    span: Span,
    /// Whether the last block was opened, so that its `}` ends the chain.
    opened: bool,
}

/// Whether the statement `stmt`, last in a block and without a `;`, leaves
/// the block open-ended (RFC-0015 §4.6 #2, §4.7 #2; RFC-0016 §4.2 #2): an
/// `if`, a `match`, a `const if`, or a `const match`.
fn ends_open(stmt: &Stmt) -> bool {
    match &stmt.kind {
        StmtKind::If { .. } | StmtKind::Match { .. } => true,
        StmtKind::Reflect(reflect) => !matches!(**reflect, ReflectStmt::ConstFor(_)),
        _ => false,
    }
}

/// Maps a compound assignment operator token to its underlying binary operator
/// (RFC-0011 §4.1).
fn aug_assign_op(kind: &TokenKind) -> Option<BinOp> {
    Some(match kind {
        TokenKind::PlusEq => BinOp::Add,
        TokenKind::MinusEq => BinOp::Sub,
        TokenKind::StarEq => BinOp::Mul,
        TokenKind::SlashEq => BinOp::Div,
        TokenKind::SlashSlashEq => BinOp::FloorDiv,
        TokenKind::PercentEq => BinOp::Mod,
        TokenKind::StarStarEq => BinOp::Pow,
        TokenKind::AmpEq => BinOp::BitAnd,
        TokenKind::PipeEq => BinOp::BitOr,
        TokenKind::CaretEq => BinOp::BitXor,
        TokenKind::LtLtEq => BinOp::Shl,
        TokenKind::GtGtEq => BinOp::Shr,
        _ => return None,
    })
}
