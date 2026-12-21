//! What the rewriter changes in one parsed source (RFC-0015 §4.13 #1): the
//! end of every simple statement, `import`, `const`, and bodiless signature
//! that has no `;` yet, and the places it reports for hand migration.

use typhoon_ast::{
    Arg, Block, CmpOp, CompClause, CompareTail, Expr, ExprKind, FnDecl, Item, Module, Stmt,
    StmtKind,
};
use typhoon_diag::{Diagnostics, FileId, Span};
use typhoon_lexer::{Token, TokenKind};

/// A place the rewriter cannot migrate by adding `;` (§4.4 #5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HandItem {
    /// The offset in the source of the token concerned.
    pub(crate) at: usize,
    /// What the place is.
    pub(crate) what: &'static str,
    /// The column of the token on its line, not counting any `;` before
    /// it.
    pub(crate) column: usize,
    /// The source of the construct, without its `;`: the only tokens the
    /// rewriter adds.
    pub(crate) text: String,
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
        stmt: None,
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
    /// The innermost statement being scanned.
    stmt: Option<Span>,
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
            Item::Fn(decl) => self.function(decl),
            Item::Impl(decl) => decl.methods.iter().for_each(|m| self.function(m)),
            Item::Trait(decl) => {
                for method in &decl.methods {
                    if method.has_body {
                        self.function(&method.decl);
                    } else {
                        self.defaults(&method.decl);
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

    fn function(&mut self, decl: &FnDecl) {
        self.defaults(decl);
        self.block(&decl.body);
    }

    /// The default values of a function's parameters.
    fn defaults(&mut self, decl: &FnDecl) {
        for param in &decl.params {
            if let Some(default) = &param.default {
                self.expr(default);
            }
        }
    }

    fn block(&mut self, block: &Block) {
        for stmt in &block.stmts {
            self.stmt(stmt);
        }
    }

    fn stmt(&mut self, stmt: &Stmt) {
        let outer = self.stmt.replace(stmt.span);
        self.stmt_parts(stmt);
        self.stmt = outer;
    }

    fn stmt_parts(&mut self, stmt: &Stmt) {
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

    /// Records a `;` at `end` unless the next token is one: only blanks,
    /// which the lexer skips (a lone carriage return among them), may stand
    /// between a statement and its `;`.
    fn terminate(&mut self, end: u32) {
        let next = self.tokens.partition_point(|t| t.span.start < end);
        if self.tokens.get(next).map(|t| &t.kind) != Some(&TokenKind::Semi) {
            self.scan.inserts.push(end as usize);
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
                let what = if type_args.is_some() {
                    "a generic call's `(` starts a line"
                } else {
                    "a call's `(` starts a line"
                };
                self.postfix(expr, Bracket::Paren, what);
                self.args(args);
            }
            ExprKind::AssocCall(call) => {
                self.postfix(expr, Bracket::Paren, "a call's `(` starts a line");
                self.args(&call.args);
            }
            ExprKind::Index { base, index } => {
                self.expr(base);
                self.postfix(expr, Bracket::Square, "an index's `[` starts a line");
                self.expr(index);
            }
            ExprKind::Slice { base, start, stop } => {
                self.expr(base);
                self.postfix(expr, Bracket::Square, "an index's `[` starts a line");
                for bound in [start, stop].into_iter().flatten() {
                    self.expr(bound);
                }
            }
            ExprKind::Compare { left, tail } => {
                self.expr(left);
                for t in tail {
                    self.comparison(expr.span, t);
                    self.expr(&t.rhs);
                }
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

    /// Reports the `(` or `[` that opens the arguments or index of `expr`,
    /// which ends with the matching `)` or `]`, when it starts a line: inside
    /// brackets the old parser read it as a postfix, which §4.4 #5 no longer
    /// does.
    fn postfix(&mut self, expr: &Expr, bracket: Bracket, what: &'static str) {
        let Some(index) = self.matching_open(expr.span.end, bracket) else {
            return;
        };
        if self.starts_line(index) {
            let at = self.tokens[index].span.start as usize;
            self.hand(at, what, expr.span);
        }
    }

    /// The index of the open bracket matching the close bracket that ends
    /// at `end`.
    fn matching_open(&self, end: u32, bracket: Bracket) -> Option<usize> {
        let (open, close) = bracket.kinds();
        let last = self.tokens.partition_point(|t| t.span.end < end);
        if self.tokens.get(last).map(|t| &t.kind) != Some(&close) {
            return None;
        }
        let mut depth = 0usize;
        for index in (0..=last).rev() {
            let kind = &self.tokens[index].kind;
            if *kind == close {
                depth += 1;
            } else if *kind == open {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(index);
                }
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

    /// Reports the `<` of a comparison where the strict parser reads type
    /// arguments and a generic call instead (§4.4 #5): a name or attribute
    /// before the `<`, not in parentheses, and then types, a `>`, and a `(`
    /// on the `>`'s line. The old parser read a comparison only because a
    /// line break stopped its speculation. The fix parenthesizes the left
    /// operand. A list too long or too deeply nested to read is reported
    /// to be checked by hand.
    fn comparison(&mut self, span: Span, tail: &CompareTail) {
        if tail.op != CmpOp::Lt {
            return;
        }
        let lt = self
            .tokens
            .partition_point(|t| t.span.start < tail.op_span.start);
        let before = self.tokens[..lt]
            .iter()
            .rev()
            .find(|t| t.kind != TokenKind::Newline);
        if !before.is_some_and(|t| matches!(t.kind, TokenKind::Ident(_))) {
            return;
        }
        let mut cursor = Cursor::new(&self.tokens, lt + 1);
        let (what, end) = if cursor.type_args_call(self.bare_position(lt)) {
            let what = "a comparison chain split across lines becomes a generic call";
            (what, cursor.call_end())
        } else if cursor.over {
            (
                "a comparison chain split across lines is too long to judge",
                None,
            )
        } else {
            return;
        };
        // The construct runs to the end of the call the strict parser
        // reads, past any `,` of a bare tuple, or else over the statement.
        let construct = match (end, self.stmt) {
            (Some(end), _) => Span { end, ..span },
            (None, Some(stmt)) => Span {
                start: stmt.start.min(span.start),
                end: stmt.end.max(span.end),
                ..span
            },
            (None, None) => span,
        };
        self.hand(tail.op_span.start as usize, what, construct);
    }

    /// Reports the token at `at` in the construct at `span`.
    fn hand(&mut self, at: usize, what: &'static str, span: Span) {
        let line = self
            .text
            .get(..at)
            .and_then(|t| t.rfind('\n'))
            .map_or(0, |n| n + 1);
        let column = self.without_semis(line, at).chars().count();
        let text = self.without_semis(span.start as usize, span.end as usize);
        self.scan.hand.push(HandItem {
            at,
            what,
            column,
            text,
        });
    }

    /// The source of `start..end` without its `;` tokens.
    fn without_semis(&self, start: usize, end: usize) -> String {
        let mut out = String::new();
        let mut from = start;
        for token in &self.tokens {
            let (a, b) = (token.span.start as usize, token.span.end as usize);
            if a >= end {
                break;
            }
            if token.kind == TokenKind::Semi && a >= from && b <= end {
                out.push_str(self.text.get(from..a).unwrap_or_default());
                from = b;
            }
        }
        out.push_str(self.text.get(from..end).unwrap_or_default());
        out
    }

    /// Whether token `index` is outside brackets, or directly in a block,
    /// where a `,` that ends a line ends a bare tuple (§4.4 #7).
    fn bare_position(&self, index: usize) -> bool {
        let mut depth = 0usize;
        for token in self.tokens[..index].iter().rev() {
            match token.kind {
                TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace => depth += 1,
                TokenKind::LParen | TokenKind::LBracket if depth == 0 => return false,
                TokenKind::LBrace if depth == 0 => return true,
                TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace => depth -= 1,
                _ => {}
            }
        }
        true
    }
}

/// The brackets of a call or an index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Bracket {
    Paren,
    Square,
}

impl Bracket {
    fn kinds(self) -> (TokenKind, TokenKind) {
        match self {
            Bracket::Paren => (TokenKind::LParen, TokenKind::RParen),
            Bracket::Square => (TokenKind::LBracket, TokenKind::RBracket),
        }
    }
}

/// A token as generic-argument speculation sees it, once the lexer splits
/// `>>`, `>=`, and `>>=` (DESIGN 3.9 point 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unit {
    Name,
    NoneType,
    Dot,
    Lt,
    Gt,
    Comma,
    Pipe,
    LParen,
    Other,
}

/// The tokens after a `<`, read as speculation needs them, with line
/// breaks recorded on the token after them rather than kept, as the strict
/// parser lexes them.
struct Cursor<'a> {
    tokens: &'a [Token],
    /// The next token to read.
    next: usize,
    /// Each unit, whether a line break comes before it, and its token.
    units: Vec<(Unit, bool, usize)>,
    at: usize,
    /// How many type-argument lists are open.
    depth: usize,
    /// Whether speculation went past `MAX_UNITS` or `MAX_DEPTH`, and so
    /// judged nothing.
    over: bool,
}

/// How many units speculation reads, and how deeply type arguments may
/// nest, before the place is reported to be checked by hand. No list in
/// the repository comes near either.
const MAX_UNITS: usize = 4096;
const MAX_DEPTH: usize = 128;

impl<'a> Cursor<'a> {
    fn new(tokens: &'a [Token], from: usize) -> Cursor<'a> {
        Cursor {
            tokens,
            next: from,
            units: Vec::new(),
            at: 0,
            depth: 0,
            over: false,
        }
    }

    /// The unit at `index`, reading tokens until it is there.
    fn unit(&mut self, index: usize) -> Option<(Unit, bool, usize)> {
        let mut line_break = false;
        while self.units.len() <= index {
            if self.units.len() >= MAX_UNITS {
                self.over = true;
                return None;
            }
            let at = self.next;
            let token = self.tokens.get(at)?;
            self.next += 1;
            let split: &[Unit] = match token.kind {
                TokenKind::Newline => {
                    line_break = true;
                    continue;
                }
                TokenKind::Ident(_) => &[Unit::Name],
                TokenKind::None => &[Unit::NoneType],
                TokenKind::Dot => &[Unit::Dot],
                TokenKind::Lt => &[Unit::Lt],
                TokenKind::Gt => &[Unit::Gt],
                TokenKind::GtGt => &[Unit::Gt, Unit::Gt],
                TokenKind::GtEq => &[Unit::Gt, Unit::Other],
                TokenKind::GtGtEq => &[Unit::Gt, Unit::Gt, Unit::Other],
                TokenKind::Comma => &[Unit::Comma],
                TokenKind::Pipe => &[Unit::Pipe],
                TokenKind::LParen => &[Unit::LParen],
                _ => &[Unit::Other],
            };
            for (i, unit) in split.iter().enumerate() {
                self.units.push((*unit, i == 0 && line_break, at));
            }
            line_break = false;
        }
        self.units.get(index).copied()
    }

    /// The end of the `)` that closes the call's `(` at the cursor.
    fn call_end(&mut self) -> Option<u32> {
        let (_, _, open) = self.unit(self.at)?;
        let mut depth = 0usize;
        for token in self.tokens.get(open..)? {
            match token.kind {
                TokenKind::LParen => depth += 1,
                TokenKind::RParen if depth <= 1 => return Some(token.span.end),
                TokenKind::RParen => depth -= 1,
                _ => {}
            }
        }
        None
    }

    fn peek(&mut self) -> Option<Unit> {
        self.unit(self.at).map(|u| u.0)
    }

    fn eat(&mut self, unit: Unit) -> bool {
        let found = self.peek() == Some(unit);
        if found {
            self.at += 1;
        }
        found
    }

    fn line_break(&mut self) -> bool {
        self.unit(self.at).is_some_and(|u| u.1)
    }

    /// `T, U>` followed by a `(` on the `>`'s line: the strict reading of
    /// `try_type_args` (`crates/parser/src/exprs.rs`), where a line break
    /// is a blank except after a `,` in a bare-tuple position.
    fn type_args_call(&mut self, bare: bool) -> bool {
        loop {
            if !self.ty() {
                return false;
            }
            if self.eat(Unit::Comma) {
                if bare && self.line_break() {
                    return false;
                }
                if self.eat(Unit::Gt) {
                    break;
                }
                continue;
            }
            if self.eat(Unit::Gt) {
                break;
            }
            return false;
        }
        self.peek() == Some(Unit::LParen) && !self.line_break()
    }

    /// A type: atoms joined by `|` (`crates/parser/src/types.rs`).
    fn ty(&mut self) -> bool {
        if !self.atom() {
            return false;
        }
        while self.eat(Unit::Pipe) {
            if !self.atom() {
                return false;
            }
        }
        true
    }

    /// `None`, or a dotted name with optional type arguments.
    fn atom(&mut self) -> bool {
        if self.eat(Unit::NoneType) {
            return true;
        }
        if !self.eat(Unit::Name) {
            return false;
        }
        while self.unit(self.at).map(|u| u.0) == Some(Unit::Dot)
            && self.unit(self.at + 1).map(|u| u.0) == Some(Unit::Name)
        {
            self.at += 2;
        }
        if !self.eat(Unit::Lt) {
            return true;
        }
        if self.depth >= MAX_DEPTH {
            self.over = true;
            return false;
        }
        self.depth += 1;
        let closed = self.args();
        self.depth -= 1;
        closed
    }

    /// The types and `>` of a type-argument list after its `<`.
    fn args(&mut self) -> bool {
        loop {
            if !self.ty() {
                return false;
            }
            if self.eat(Unit::Comma) {
                if self.eat(Unit::Gt) {
                    return true;
                }
                continue;
            }
            return self.eat(Unit::Gt);
        }
    }
}

#[cfg(test)]
#[path = "edits_tests.rs"]
mod tests;
