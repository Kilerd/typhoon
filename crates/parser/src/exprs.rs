//! Expression parsing: a precedence-climbing (Pratt style) parser following
//! the table in DESIGN 3.6.
//!
//! ```text
//! or < and < not < comparison/in/is < | < ^ < & < << >> < + - < * / // % <
//! unary - + ~ < ** < call/index/attribute/postfix `?`
//! ```
//!
//! `**` is right associative and binds tighter than a unary operator on its
//! left, so `-a ** b` parses as `-(a ** b)`. Parentheses do not produce a node
//! of their own: `(a + b)` is just the `a + b` node.

use typhoon_ast::{
    Arg, AssocCall, BinOp, BoolOp, CmpOp, CompClause, CompareTail, Expr, ExprKind, FStringPart,
    Ident, Path, TypeExpr, UnaryOp, Variant,
};
use typhoon_diag::{Diagnostic, Diagnostics, Span};
use typhoon_lexer::{RawFStringPart, TokenKind};

use crate::parser::Parser;
use crate::results::VariantTest;

impl<'a> Parser<'a> {
    /// Parses a full expression.
    pub(crate) fn parse_expr(&mut self) -> Expr {
        if !self.enter() {
            return Expr::new(ExprKind::Error, self.span());
        }
        let expr = self.parse_or();
        self.leave();
        expr
    }

    fn parse_or(&mut self) -> Expr {
        let mut lhs = self.parse_and();
        while self.at(&TokenKind::Or) {
            let op_span = self.span();
            self.bump();
            self.skip_newlines();
            let rhs = self.parse_and();
            lhs = bool_op(BoolOp::Or, op_span, lhs, rhs);
        }
        lhs
    }

    fn parse_and(&mut self) -> Expr {
        let mut lhs = self.parse_not();
        while self.at(&TokenKind::And) {
            let op_span = self.span();
            self.bump();
            self.skip_newlines();
            let rhs = self.parse_not();
            lhs = bool_op(BoolOp::And, op_span, lhs, rhs);
        }
        lhs
    }

    fn parse_not(&mut self) -> Expr {
        if self.at(&TokenKind::Not) && !matches!(self.kind_at(1), TokenKind::In) {
            let op_span = self.span();
            self.bump();
            let expr = self.parse_not();
            let span = op_span.merge(expr.span);
            return Expr::new(
                ExprKind::Unary {
                    op: UnaryOp::Not,
                    op_span,
                    expr: Box::new(expr),
                },
                span,
            );
        }
        self.parse_comparison()
    }

    fn parse_comparison(&mut self) -> Expr {
        let left = self.parse_bit_or();
        let mut tail = Vec::new();
        // RFC-0004: an `is [not] Ok` / `is [not] Err` tail, which must be
        // the only one.
        let mut variant_test: Option<VariantTest> = None;
        let mut chained = false;
        loop {
            let start = self.span();
            let op = match self.kind() {
                TokenKind::EqEq => CmpOp::Eq,
                TokenKind::BangEq => CmpOp::Ne,
                TokenKind::Lt => CmpOp::Lt,
                TokenKind::LtEq => CmpOp::Le,
                TokenKind::Gt => CmpOp::Gt,
                TokenKind::GtEq => CmpOp::Ge,
                TokenKind::In => CmpOp::In,
                TokenKind::Is => CmpOp::Is,
                TokenKind::Not if matches!(self.kind_at(1), TokenKind::In) => CmpOp::NotIn,
                _ => break,
            };
            self.bump();
            // `is not` and `not in` are two tokens.
            let (op, op_span) = match op {
                CmpOp::Is if self.at(&TokenKind::Not) => {
                    let span = start.merge(self.span());
                    self.bump();
                    (CmpOp::IsNot, span)
                }
                CmpOp::NotIn => {
                    let span = start.merge(self.span());
                    self.bump();
                    (CmpOp::NotIn, span)
                }
                op => (op, start),
            };
            self.skip_newlines();
            if matches!(op, CmpOp::Is | CmpOp::IsNot)
                && let Some(variant) = self.variant_test_keyword()
            {
                let span = op_span.merge(self.span());
                self.bump();
                chained |= variant_test.is_some() || !tail.is_empty();
                variant_test.get_or_insert(VariantTest {
                    variant,
                    negated: op == CmpOp::IsNot,
                    span,
                });
                continue;
            }
            chained |= variant_test.is_some();
            let rhs = self.parse_bit_or();
            tail.push(CompareTail { op, op_span, rhs });
        }
        if let Some(test) = variant_test {
            let end = self.prev_span();
            return self.finish_variant_test(left, test, chained, end);
        }
        if tail.is_empty() {
            return left;
        }
        let span = left.span.merge(tail[tail.len() - 1].rhs.span);
        Expr::new(
            ExprKind::Compare {
                left: Box::new(left),
                tail,
            },
            span,
        )
    }

    fn parse_bit_or(&mut self) -> Expr {
        let mut lhs = self.parse_bit_xor();
        while self.at(&TokenKind::Pipe) {
            let op_span = self.span();
            self.bump();
            self.skip_newlines();
            let rhs = self.parse_bit_xor();
            lhs = bin_op(BinOp::BitOr, op_span, lhs, rhs);
        }
        lhs
    }

    fn parse_bit_xor(&mut self) -> Expr {
        let mut lhs = self.parse_bit_and();
        while self.at(&TokenKind::Caret) {
            let op_span = self.span();
            self.bump();
            self.skip_newlines();
            let rhs = self.parse_bit_and();
            lhs = bin_op(BinOp::BitXor, op_span, lhs, rhs);
        }
        lhs
    }

    fn parse_bit_and(&mut self) -> Expr {
        let mut lhs = self.parse_shift();
        while self.at(&TokenKind::Amp) {
            let op_span = self.span();
            self.bump();
            self.skip_newlines();
            let rhs = self.parse_shift();
            lhs = bin_op(BinOp::BitAnd, op_span, lhs, rhs);
        }
        lhs
    }

    fn parse_shift(&mut self) -> Expr {
        let mut lhs = self.parse_additive();
        loop {
            let op = match self.kind() {
                TokenKind::LtLt => BinOp::Shl,
                TokenKind::GtGt => BinOp::Shr,
                _ => break,
            };
            let op_span = self.span();
            self.bump();
            self.skip_newlines();
            let rhs = self.parse_additive();
            lhs = bin_op(op, op_span, lhs, rhs);
        }
        lhs
    }

    fn parse_additive(&mut self) -> Expr {
        let mut lhs = self.parse_multiplicative();
        loop {
            let op = match self.kind() {
                TokenKind::Plus => BinOp::Add,
                TokenKind::Minus => BinOp::Sub,
                _ => break,
            };
            let op_span = self.span();
            self.bump();
            self.skip_newlines();
            let rhs = self.parse_multiplicative();
            lhs = bin_op(op, op_span, lhs, rhs);
        }
        lhs
    }

    fn parse_multiplicative(&mut self) -> Expr {
        let mut lhs = self.parse_unary();
        loop {
            let op = match self.kind() {
                TokenKind::Star => BinOp::Mul,
                TokenKind::Slash => BinOp::Div,
                TokenKind::SlashSlash => BinOp::FloorDiv,
                TokenKind::Percent => BinOp::Mod,
                _ => break,
            };
            let op_span = self.span();
            self.bump();
            self.skip_newlines();
            let rhs = self.parse_unary();
            lhs = bin_op(op, op_span, lhs, rhs);
        }
        lhs
    }

    fn parse_unary(&mut self) -> Expr {
        let op = match self.kind() {
            TokenKind::Minus => UnaryOp::Neg,
            TokenKind::Plus => UnaryOp::Pos,
            TokenKind::Tilde => UnaryOp::BitNot,
            _ => return self.parse_power(),
        };
        let op_span = self.span();
        self.bump();
        let expr = self.parse_unary();
        let span = op_span.merge(expr.span);
        Expr::new(
            ExprKind::Unary {
                op,
                op_span,
                expr: Box::new(expr),
            },
            span,
        )
    }

    /// `**` binds tighter than a unary operator on its left and is right
    /// associative: `-a ** b` is `-(a ** b)` and `2 ** 3 ** 2` is
    /// `2 ** (3 ** 2)`.
    fn parse_power(&mut self) -> Expr {
        let base = self.parse_postfix();
        if !self.at(&TokenKind::StarStar) {
            return base;
        }
        let op_span = self.span();
        self.bump();
        self.skip_newlines();
        let rhs = self.parse_unary();
        bin_op(BinOp::Pow, op_span, base, rhs)
    }

    fn parse_postfix(&mut self) -> Expr {
        // `(a)` is a bracketed expression, not the identifier DESIGN 3.9 rule
        // 3 asks for, even though the brackets leave no node behind: so
        // `(a) < b > (c)` stays a comparison chain.
        let mut bracketed = self.at(&TokenKind::LParen);
        let mut expr = self.parse_primary();
        loop {
            let was_bracketed = std::mem::replace(&mut bracketed, false);
            match self.kind() {
                TokenKind::Newline if matches!(self.kind_at(1), TokenKind::Dot) => {
                    self.bump();
                }
                TokenKind::Dot => {
                    self.bump();
                    self.skip_newlines();
                    let Some(attr) = self.expect_ident("an attribute name") else {
                        break;
                    };
                    let span = expr.span.merge(attr.span);
                    expr = Expr::new(
                        ExprKind::Attribute {
                            base: Box::new(expr),
                            attr,
                        },
                        span,
                    );
                }
                TokenKind::LBracket => {
                    self.bump();
                    let mut p = self.enter_expr_delim();
                    // `s[a:b]`, `s[:b]`, `s[a:]` and `s[:]` are slices.
                    let start = if p.at(&TokenKind::Colon) {
                        None
                    } else {
                        Some(p.parse_expr())
                    };
                    if p.at(&TokenKind::Colon) {
                        expr = p.parse_slice_rest(expr, start);
                        continue;
                    }
                    let index = start.expect("parsed above when there is no `:`");
                    p.expect(&TokenKind::RBracket, "`]`");
                    let span = p.span_from(expr.span);
                    expr = Expr::new(
                        ExprKind::Index {
                            base: Box::new(expr),
                            index: Box::new(index),
                        },
                        span,
                    );
                }
                TokenKind::LParen => {
                    let args = self.parse_call_args();
                    let span = self.span_from(expr.span);
                    expr = Expr::new(
                        ExprKind::Call {
                            callee: Box::new(expr),
                            type_args: None,
                            args,
                        },
                        span,
                    );
                }
                TokenKind::Question => expr = self.parse_propagate(expr),
                // DESIGN 3.9: `Name <` may open an explicit instantiation.
                TokenKind::Lt
                    if !was_bracketed
                        && matches!(expr.kind, ExprKind::Name(_) | ExprKind::Attribute { .. }) =>
                {
                    match self.parse_type_arg_call(expr) {
                        Ok(call) => expr = call,
                        Err(callee) => return callee,
                    }
                }
                _ => break,
            }
        }
        expr
    }

    /// `callee<T, ...>(args)`, or `Name<T, ...>.f(args)` (RFC-0001), after
    /// `callee`; `Err` gives `callee` back when the `<` is a comparison.
    fn parse_type_arg_call(&mut self, callee: Expr) -> Result<Expr, Expr> {
        // RFC-0001: only a name takes `<...>.f(...)`; RFC-0005 §4.1 #3: a
        // dotted one too, `collections.Stack<int>.empty()`.
        let target = dotted_path(&callee);
        let Some((type_args, after)) = self.try_type_args(target.is_some()) else {
            return Err(callee);
        };
        if let (TypeArgsEnd::AssocCall, Some(target)) = (after, target) {
            return Ok(self.parse_assoc_call(target, type_args, callee.span));
        }
        let args = self.parse_call_args();
        let span = self.span_from(callee.span);
        Ok(Expr::new(
            ExprKind::Call {
                callee: Box::new(callee),
                type_args: Some(type_args),
                args,
            },
            span,
        ))
    }

    /// `.method(args)` after `Name<T, ...>`: an associated function called on
    /// an explicitly instantiated struct (RFC-0001), e.g. `Stack<int>.empty()`.
    fn parse_assoc_call(&mut self, target: Path, type_args: Vec<TypeExpr>, start: Span) -> Expr {
        self.bump(); // `.`
        let Some(method) = self.expect_ident("an associated function name") else {
            return Expr::new(ExprKind::Error, self.span_from(start));
        };
        let args = self.parse_call_args();
        Expr::new(
            ExprKind::AssocCall(Box::new(AssocCall {
                target,
                type_args,
                method,
                args,
            })),
            self.span_from(start),
        )
    }

    /// Speculatively parses `<T, U>` in expression context (DESIGN 3.9 point 3,
    /// the C# rule): it is a type-argument list only if the whole list parses as
    /// types and the matching `>` is immediately followed by `(`, or — when
    /// `assoc` says the base is a name, bare or dotted — by `.name(` (RFC-0001,
    /// RFC-0005 §4.1 #3). `.` cannot
    /// start the right operand of `>`, so neither reading clashes with a
    /// comparison chain. Otherwise the parser rewinds and `<` stays a
    /// comparison operator.
    fn try_type_args(&mut self, assoc: bool) -> Option<(Vec<TypeExpr>, TypeArgsEnd)> {
        let cp = self.checkpoint();
        let args = self.speculate(|p| {
            if !p.eat(&TokenKind::Lt) {
                return None;
            }
            let mut args = Vec::new();
            loop {
                if matches!(p.kind(), TokenKind::Eof | TokenKind::Newline) {
                    return None;
                }
                args.push(p.try_parse_type()?);
                if p.eat(&TokenKind::Comma) {
                    if p.eat_type_args_close() {
                        break;
                    }
                    continue;
                }
                if p.eat_type_args_close() {
                    break;
                }
                return None;
            }
            if args.is_empty() {
                return None;
            }
            if p.at(&TokenKind::LParen) {
                return Some((args, TypeArgsEnd::Call));
            }
            let assoc_call = assoc
                && p.at(&TokenKind::Dot)
                && matches!(p.kind_at(1), TokenKind::Ident(_))
                && matches!(p.kind_at(2), TokenKind::LParen);
            assoc_call.then_some((args, TypeArgsEnd::AssocCall))
        });
        if args.is_none() {
            self.rewind(cp);
        }
        args
    }

    /// Parses `(a, b=1)`, including keyword arguments and a trailing comma.
    pub(crate) fn parse_call_args(&mut self) -> Vec<Arg> {
        let mut args = Vec::new();
        if !self.eat(&TokenKind::LParen) {
            return args;
        }
        let mut p = self.enter_expr_delim();
        let mut keyword_span: Option<Span> = None;
        loop {
            if matches!(
                p.kind(),
                TokenKind::RParen | TokenKind::RBrace | TokenKind::Eof
            ) {
                break;
            }
            let before = p.pos();
            let start = p.span();
            let is_keyword =
                matches!(p.kind(), TokenKind::Ident(_)) && matches!(p.kind_at(1), TokenKind::Eq);
            let arg = if is_keyword {
                let name = p.expect_ident("an argument name").expect("checked above");
                p.bump(); // `=`
                let value = p.parse_expr();
                keyword_span = Some(name.span);
                Arg {
                    name: Some(name),
                    value,
                    span: p.span_from(start),
                }
            } else {
                let value = p.parse_expr();
                let span = p.span_from(start);
                if let Some(keyword_span) = keyword_span {
                    p.report(
                        Diagnostic::error("positional argument follows keyword argument")
                            .with_label(span, "positional argument")
                            .with_secondary(keyword_span, "keyword argument used here")
                            .with_help("move positional arguments before keyword arguments"),
                    );
                }
                Arg {
                    name: None,
                    value,
                    span,
                }
            };
            args.push(arg);
            if !p.eat(&TokenKind::Comma) {
                break;
            }
            if p.pos() == before {
                p.bump();
            }
        }
        p.expect(&TokenKind::RParen, "`)`");
        args
    }

    /// The rest of a slice after its optional start: `:stop]`. A third
    /// component (`s[a:b:c]`) is reported, then skipped.
    fn parse_slice_rest(&mut self, base: Expr, start: Option<Expr>) -> Expr {
        self.bump(); // `:`
        let stop = if matches!(
            self.kind(),
            TokenKind::RBracket | TokenKind::Colon | TokenKind::RBrace | TokenKind::Eof
        ) {
            None
        } else {
            Some(self.parse_expr())
        };
        if self.at(&TokenKind::Colon) {
            let step_span = self.span();
            self.bump();
            if !matches!(
                self.kind(),
                TokenKind::RBracket | TokenKind::RBrace | TokenKind::Eof
            ) {
                let _ = self.parse_expr();
            }
            self.report(
                Diagnostic::error("a slice step is not supported")
                    .with_label(step_span, "only `[start:stop]` slices are supported")
                    .with_help("slice without a step, e.g. `s[a:b]`"),
            );
        }
        self.expect(&TokenKind::RBracket, "`]`");
        let span = self.span_from(base.span);
        Expr::new(
            ExprKind::Slice {
                base: Box::new(base),
                start: start.map(Box::new),
                stop: stop.map(Box::new),
            },
            span,
        )
    }

    pub(crate) fn parse_primary(&mut self) -> Expr {
        let span = self.span();
        match self.kind().clone() {
            TokenKind::Int(value) => {
                self.bump();
                Expr::new(ExprKind::Int(value), span)
            }
            TokenKind::Float(value) => {
                self.bump();
                Expr::new(ExprKind::Float(value), span)
            }
            TokenKind::Str(value) => {
                self.bump();
                Expr::new(ExprKind::Str(value), span)
            }
            TokenKind::Bytes(value) => {
                self.bump();
                Expr::new(ExprKind::Bytes(value), span)
            }
            TokenKind::FString(parts) => {
                self.bump();
                let parts = self.parse_fstring_parts(parts);
                Expr::new(ExprKind::FString(parts), span)
            }
            TokenKind::True => {
                self.bump();
                Expr::new(ExprKind::Bool(true), span)
            }
            TokenKind::False => {
                self.bump();
                Expr::new(ExprKind::Bool(false), span)
            }
            TokenKind::None => {
                self.bump();
                Expr::new(ExprKind::None, span)
            }
            TokenKind::Ident(name) => {
                self.bump();
                Expr::new(ExprKind::Name(Ident::new(name, span)), span)
            }
            TokenKind::Ok => self.parse_result_ctor(Variant::Ok),
            TokenKind::Err => self.parse_result_ctor(Variant::Err),
            TokenKind::Question if self.at_line_start() => self.parse_stray_question(),
            TokenKind::LParen => self.parse_paren_or_tuple(),
            TokenKind::LBracket => self.parse_list(),
            TokenKind::LBrace => self.parse_dict_or_set(),
            TokenKind::Elif => {
                self.report_retired_elif();
                self.bump();
                Expr::new(ExprKind::Error, span)
            }
            TokenKind::Pass => {
                self.report_retired_pass();
                self.bump();
                Expr::new(ExprKind::Error, span)
            }
            TokenKind::Match | TokenKind::Case => self.reject_keyword_expr(),
            // RFC-0008 §4.1 #1: reported with its note, then skipped.
            TokenKind::Enum => {
                self.expected("an expression");
                self.bump();
                Expr::new(ExprKind::Error, span)
            }
            _ => {
                self.expected("an expression");
                Expr::new(ExprKind::Error, span)
            }
        }
    }

    /// `(e)` yields `e` itself; `(a, b)` and `()` yield a tuple.
    fn parse_paren_or_tuple(&mut self) -> Expr {
        let start = self.span();
        self.bump();
        let mut p = self.enter_expr_delim();
        if p.at(&TokenKind::RParen) {
            p.bump();
            return Expr::new(ExprKind::Tuple(Vec::new()), p.span_from(start));
        }
        let first = p.parse_expr();
        if !p.at(&TokenKind::Comma) {
            p.expect(&TokenKind::RParen, "`)`");
            return first;
        }
        let mut items = vec![first];
        while p.eat(&TokenKind::Comma) {
            if matches!(
                p.kind(),
                TokenKind::RParen | TokenKind::RBrace | TokenKind::Eof
            ) {
                break;
            }
            let before = p.pos();
            items.push(p.parse_expr());
            if p.pos() == before {
                p.bump();
            }
        }
        p.expect(&TokenKind::RParen, "`)`");
        Expr::new(ExprKind::Tuple(items), p.span_from(start))
    }

    fn parse_list(&mut self) -> Expr {
        let start = self.span();
        self.bump();
        let mut p = self.enter_expr_delim();
        // `[elem for x in xs if cond]` (DESIGN 3.10) is told apart from a
        // literal by the `for` right after its first element.
        let mut items = Vec::new();
        if !matches!(
            p.kind(),
            TokenKind::RBracket | TokenKind::RBrace | TokenKind::Eof
        ) {
            let first = p.parse_expr();
            if p.at(&TokenKind::For) {
                return p.parse_list_comp(start, first);
            }
            items.push(first);
            if p.eat(&TokenKind::Comma) {
                items.extend(p.parse_comma_list(&TokenKind::RBracket));
            }
        }
        p.expect(&TokenKind::RBracket, "`]`");
        Expr::new(ExprKind::List(items), p.span_from(start))
    }

    /// The rest of `[elem for ...]`, from the first `for` to the `]`.
    fn parse_list_comp(&mut self, start: Span, elem: Expr) -> Expr {
        let clauses = self.parse_comp_clauses();
        self.expect(&TokenKind::RBracket, "`]`");
        Expr::new(
            ExprKind::ListComp {
                elem: Box::new(elem),
                clauses,
            },
            self.span_from(start),
        )
    }

    /// `for x in xs if cond for y in ys ...`: the clauses of a comprehension,
    /// starting at its first `for`. The iterable and the condition are
    /// ordinary expressions, which stop in front of the next `for` / `if`
    /// keyword by themselves.
    fn parse_comp_clauses(&mut self) -> Vec<CompClause> {
        let mut clauses = Vec::new();
        loop {
            let start = self.span();
            match self.kind() {
                TokenKind::For => {
                    self.bump();
                    if self.at(&TokenKind::Mut) {
                        // RFC-0003 §4.1: comprehension variables are always
                        // immutable.
                        let span = self.span();
                        self.report(
                            Diagnostic::error("a comprehension variable cannot be `mut`")
                                .with_label(span, "remove this `mut`")
                                .with_note("comprehension variables are always immutable"),
                        );
                        self.bump();
                    }
                    let Some(var) = self.expect_ident("a comprehension variable name") else {
                        break;
                    };
                    if !self.expect(&TokenKind::In, "`in` after the comprehension variable") {
                        break;
                    }
                    let iter = self.parse_expr();
                    let span = self.span_from(start);
                    clauses.push(CompClause::For { var, iter, span });
                }
                TokenKind::If => {
                    self.bump();
                    let cond = self.parse_expr();
                    let span = self.span_from(start);
                    clauses.push(CompClause::If { cond, span });
                }
                _ => break,
            }
        }
        clauses
    }

    fn parse_dict_or_set(&mut self) -> Expr {
        let start = self.span();
        self.bump();
        let mut p = self.enter_expr_delim();
        // DESIGN 3.7: an empty `{}` is an empty dict; an empty set is `set()`.
        if p.eat(&TokenKind::RBrace) {
            return Expr::new(ExprKind::Dict(Vec::new()), p.span_from(start));
        }
        let first = p.parse_expr();
        // `{x for ...}` and `{k: v for ...}` are comprehensions (DESIGN 3.10),
        // told apart from a literal by the `for` after the first element.
        if p.at(&TokenKind::For) {
            let clauses = p.parse_comp_clauses();
            p.expect(&TokenKind::RBrace, "`}`");
            return Expr::new(
                ExprKind::SetComp {
                    elem: Box::new(first),
                    clauses,
                },
                p.span_from(start),
            );
        }
        if p.eat(&TokenKind::Colon) {
            let value = p.parse_expr();
            if p.at(&TokenKind::For) {
                let clauses = p.parse_comp_clauses();
                p.expect(&TokenKind::RBrace, "`}`");
                return Expr::new(
                    ExprKind::DictComp {
                        key: Box::new(first),
                        value: Box::new(value),
                        clauses,
                    },
                    p.span_from(start),
                );
            }
            let mut entries = vec![(first, value)];
            while p.eat(&TokenKind::Comma) {
                if p.at(&TokenKind::RBrace) || p.at_eof() {
                    break;
                }
                let before = p.pos();
                let key = p.parse_expr();
                p.expect(&TokenKind::Colon, "`:` after a dict key");
                let value = p.parse_expr();
                entries.push((key, value));
                if p.pos() == before {
                    p.bump();
                }
            }
            p.expect(&TokenKind::RBrace, "`}`");
            return Expr::new(ExprKind::Dict(entries), p.span_from(start));
        }
        let mut items = vec![first];
        while p.eat(&TokenKind::Comma) {
            if p.at(&TokenKind::RBrace) || p.at_eof() {
                break;
            }
            let before = p.pos();
            items.push(p.parse_expr());
            if p.pos() == before {
                p.bump();
            }
        }
        p.expect(&TokenKind::RBrace, "`}`");
        Expr::new(ExprKind::Set(items), p.span_from(start))
    }

    /// Comma separated expressions with an optional trailing comma, stopping
    /// before `close`.
    fn parse_comma_list(&mut self, close: &TokenKind) -> Vec<Expr> {
        let mut items = Vec::new();
        loop {
            if self.at(close) || matches!(self.kind(), TokenKind::RBrace | TokenKind::Eof) {
                break;
            }
            let before = self.pos();
            items.push(self.parse_expr());
            if !self.eat(&TokenKind::Comma) {
                break;
            }
            if self.pos() == before {
                self.bump();
            }
        }
        items
    }

    /// Turns the lexer's raw f-string parts into AST parts, sub-parsing every
    /// `{...}` hole with spans that point back into the original file.
    fn parse_fstring_parts(&mut self, raw: Vec<RawFStringPart>) -> Vec<FStringPart> {
        let mut parts = Vec::with_capacity(raw.len());
        for part in raw {
            match part {
                RawFStringPart::Literal { value, span } => {
                    parts.push(FStringPart::Literal { value, span });
                }
                RawFStringPart::Expr {
                    text,
                    span,
                    spec,
                    spec_span,
                    full_span,
                } => {
                    let expr = self.parse_fragment(&text, span);
                    parts.push(FStringPart::Expr {
                        expr: Box::new(expr),
                        spec,
                        spec_span,
                        span: full_span,
                    });
                }
            }
        }
        parts
    }

    /// Parses `text` (the source slice of `span`) as a standalone expression.
    ///
    /// When the parent parser is silenced (`speculate`), sub-parser and
    /// sub-lexer diagnostics are isolated in a scratch buffer. Otherwise they
    /// flow into the parent's `Diagnostics` sink so `Checkpoint::rewind`
    /// truncates them cleanly on trial-parse rewind.
    fn parse_fragment(&mut self, text: &str, span: Span) -> Expr {
        let file = self.file;
        if self.is_silenced() {
            let mut scratch = Diagnostics::new();
            let tokens = typhoon_lexer::tokenize_fragment(file, text, span.start, &mut scratch);
            let mut sub = Parser::new(file, tokens, &mut scratch);
            return sub.parse_expr();
        }
        let tokens = typhoon_lexer::tokenize_fragment(file, text, span.start, self.diags());
        let mut sub = Parser::new(file, tokens, self.diags());
        let expr = sub.parse_expr();
        if !matches!(sub.kind(), TokenKind::Newline | TokenKind::Eof) {
            sub.expected("the end of the f-string expression");
        }
        expr
    }
}

/// What follows the `>` of a type-argument list in an expression.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TypeArgsEnd {
    /// `(`: a generic call or constructor, `max<int>(a, b)`.
    Call,
    /// `.name(`: an associated function call, `Stack<int>.empty()`.
    AssocCall,
}

/// The path a dotted name spells, `a.b.c` for the attributes `a.b.c`; `None`
/// for any other expression.
fn dotted_path(expr: &Expr) -> Option<Path> {
    match &expr.kind {
        ExprKind::Name(name) => Some(Path::from(name.clone())),
        ExprKind::Attribute { base, attr } => {
            let mut path = dotted_path(base)?;
            path.segments.push(attr.clone());
            Some(path)
        }
        _ => None,
    }
}

fn bin_op(op: BinOp, op_span: Span, lhs: Expr, rhs: Expr) -> Expr {
    let span = lhs.span.merge(rhs.span);
    Expr::new(
        ExprKind::Binary {
            op,
            op_span,
            lhs: Box::new(lhs),
            rhs: Box::new(rhs),
        },
        span,
    )
}

fn bool_op(op: BoolOp, op_span: Span, lhs: Expr, rhs: Expr) -> Expr {
    let span = lhs.span.merge(rhs.span);
    Expr::new(
        ExprKind::BoolOp {
            op,
            op_span,
            lhs: Box::new(lhs),
            rhs: Box::new(rhs),
        },
        span,
    )
}
