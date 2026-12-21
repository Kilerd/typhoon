//! The parser state machine: token access, delimiter depth, error reporting and recovery.

use std::ops::{Deref, DerefMut};

use typhoon_ast::Ident;
use typhoon_diag::{Diagnostic, Diagnostics, FileId, Span};
use typhoon_lexer::{Token, TokenKind};

/// A saved parser position, used for speculative parsing (generic type
/// arguments, leading-`{` control-flow headers, and standalone block recovery).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Checkpoint {
    pos: usize,
    patches: usize,
    expr_delim_depth: u32,
    diag_count: usize,
    silence: u32,
    depth_exceeded: bool,
}

impl Checkpoint {
    /// The diagnostic count at the moment the checkpoint was taken.
    pub(crate) fn diag_count(&self) -> usize {
        self.diag_count
    }
}

/// RAII guard that adjusts [`Parser::expr_delim_depth`] and restores the
/// previous depth on drop, preventing leaks across early returns and error
/// recovery paths.
pub(crate) struct ExprDelimGuard<'p, 'a> {
    parser: &'p mut Parser<'a>,
    saved_depth: u32,
}

impl<'a> Deref for ExprDelimGuard<'_, 'a> {
    type Target = Parser<'a>;

    fn deref(&self) -> &Self::Target {
        self.parser
    }
}

impl DerefMut for ExprDelimGuard<'_, '_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.parser
    }
}

impl Drop for ExprDelimGuard<'_, '_> {
    fn drop(&mut self) {
        self.parser.expr_delim_depth = self.saved_depth;
    }
}

/// The recursive-descent parser.
pub(crate) struct Parser<'a> {
    pub(crate) file: FileId,
    tokens: Vec<Token>,
    pos: usize,
    /// Tokens replaced by [`Parser::patch`] (used when splitting `>>`), so that
    /// a rewind can restore them.
    patches: Vec<(usize, Token)>,
    /// Nesting depth of expression delimiters (`(...)`, `[...]`, and expression
    /// `{...}`). While non-zero, interior `Newline` tokens are skipped via
    /// [`Parser::effective_pos`].
    expr_delim_depth: u32,
    /// While non-zero, diagnostics are dropped (speculative parsing).
    silence: u32,
    /// Current nesting depth of expressions and blocks.
    depth: u32,
    /// Set once the nesting limit was hit, so it is reported only once.
    depth_exceeded: bool,
    diags: &'a mut Diagnostics,
}

impl<'a> Parser<'a> {
    /// How deeply expressions and blocks may nest before the parser gives up,
    /// chosen so that recursive descent cannot overflow the stack.
    const MAX_DEPTH: u32 = 128;

    pub(crate) fn new(file: FileId, tokens: Vec<Token>, diags: &'a mut Diagnostics) -> Parser<'a> {
        Parser {
            file,
            tokens,
            pos: 0,
            patches: Vec::new(),
            expr_delim_depth: 0,
            silence: 0,
            depth: 0,
            depth_exceeded: false,
            diags,
        }
    }

    /// Enters an expression delimiter (`(...)`, `[...]`, or expression `{...}`),
    /// incrementing `expr_delim_depth` until the returned guard is dropped.
    pub(crate) fn enter_expr_delim(&mut self) -> ExprDelimGuard<'_, 'a> {
        let saved_depth = self.expr_delim_depth;
        self.expr_delim_depth += 1;
        ExprDelimGuard {
            parser: self,
            saved_depth,
        }
    }

    /// Enters a statement or declaration block `{ ... }`, resetting
    /// `expr_delim_depth` to `0` until the returned guard is dropped.
    pub(crate) fn enter_block_delim(&mut self) -> ExprDelimGuard<'_, 'a> {
        let saved_depth = self.expr_delim_depth;
        self.expr_delim_depth = 0;
        ExprDelimGuard {
            parser: self,
            saved_depth,
        }
    }

    /// Enters one level of expression or block nesting.
    ///
    /// Returns `false` when the nesting limit is reached; the caller must then
    /// produce an error node instead of recursing. Hitting the limit reports
    /// one diagnostic and silences the rest, because everything after it would
    /// be noise from unwinding the recursion.
    pub(crate) fn enter(&mut self) -> bool {
        if self.depth >= Self::MAX_DEPTH {
            if !self.depth_exceeded {
                self.depth_exceeded = true;
                let span = self.span();
                self.report(
                    Diagnostic::error("this input is nested too deeply")
                        .with_label(span, "the parser gave up here")
                        .with_note(format!(
                            "expressions and blocks may be nested at most {} levels deep",
                            Self::MAX_DEPTH
                        )),
                );
                // Everything reported while unwinding would be noise.
                self.silence += 1;
            }
            return false;
        }
        self.depth += 1;
        true
    }

    /// Leaves one level of nesting, balancing [`Parser::enter`].
    pub(crate) fn leave(&mut self) {
        self.depth -= 1;
    }

    /// Borrows the diagnostic sink, for sub-parsers (f-string holes).
    pub(crate) fn diags(&mut self) -> &mut Diagnostics {
        self.diags
    }

    /// Current number of recorded diagnostics.
    pub(crate) fn diag_count(&self) -> usize {
        self.diags.len()
    }

    /// Whether diagnostics are currently suppressed for speculative parsing.
    pub(crate) fn is_silenced(&self) -> bool {
        self.silence > 0
    }

    // ---- token access -------------------------------------------------

    /// Resolves the logical current token index, skipping `Newline` tokens when
    /// inside expression delimiters (`expr_delim_depth > 0`).
    fn effective_pos(&self) -> usize {
        let mut idx = self.pos;
        if self.expr_delim_depth > 0 {
            let last = self.tokens.len().saturating_sub(1);
            while idx < last && matches!(self.tokens[idx].kind, TokenKind::Newline) {
                idx += 1;
            }
        }
        idx
    }

    /// The logical index of the current token, used by progress guards.
    pub(crate) fn pos(&self) -> usize {
        self.effective_pos()
    }

    /// Whether newlines were skipped to reach the current token, i.e. it
    /// starts a new line inside expression delimiters.
    pub(crate) fn skipped_newline(&self) -> bool {
        self.effective_pos() != self.pos
    }

    pub(crate) fn kind(&self) -> &TokenKind {
        &self.tokens[self.effective_pos()].kind
    }

    pub(crate) fn kind_at(&self, n: usize) -> &TokenKind {
        let last = self.tokens.len().saturating_sub(1);
        if self.expr_delim_depth == 0 {
            let i = (self.pos + n).min(last);
            return &self.tokens[i].kind;
        }
        let mut idx = self.effective_pos();
        let mut remaining = n;
        while remaining > 0 && idx < last {
            idx += 1;
            while idx < last && matches!(self.tokens[idx].kind, TokenKind::Newline) {
                idx += 1;
            }
            remaining -= 1;
        }
        &self.tokens[idx].kind
    }

    pub(crate) fn span(&self) -> Span {
        self.tokens[self.effective_pos()].span
    }

    /// The span of the last consumed token (the current one at the start of
    /// input).
    pub(crate) fn prev_span(&self) -> Span {
        if self.pos == 0 {
            self.tokens[0].span
        } else {
            self.tokens[self.pos - 1].span
        }
    }

    /// Builds a node span reaching from `start` to the last consumed token.
    pub(crate) fn span_from(&self, start: Span) -> Span {
        start.merge(self.prev_span())
    }

    pub(crate) fn at(&self, kind: &TokenKind) -> bool {
        self.kind() == kind
    }

    pub(crate) fn at_eof(&self) -> bool {
        matches!(self.kind(), TokenKind::Eof)
    }

    /// Consumes and returns the current token. At `Eof` the position does not
    /// advance, which guarantees termination of every recovery loop.
    ///
    /// Advances `self.pos` to `effective_pos() + 1` without skipping trailing
    /// `Newline` tokens after the consumed token, so a `Newline` immediately
    /// following `)` / `]` / `}` remains intact once `expr_delim_depth` returns
    /// to `0`.
    pub(crate) fn bump(&mut self) -> Token {
        let idx = self.effective_pos();
        let token = self.tokens[idx].clone();
        if idx + 1 < self.tokens.len() {
            self.pos = idx + 1;
        } else {
            self.pos = idx;
        }
        token
    }

    /// Consumes the current token if it has the given kind.
    pub(crate) fn eat(&mut self, kind: &TokenKind) -> bool {
        if self.at(kind) {
            self.bump();
            true
        } else {
            false
        }
    }

    /// Consumes an identifier, or reports `expected <what>`.
    pub(crate) fn expect_ident(&mut self, what: &str) -> Option<Ident> {
        match self.kind() {
            TokenKind::Ident(name) => {
                let name = name.clone();
                let span = self.span();
                self.bump();
                Some(Ident::new(name, span))
            }
            TokenKind::Elif => {
                self.report_retired_elif();
                None
            }
            TokenKind::Pass => {
                self.report_retired_pass();
                None
            }
            // RFC-0008 §4.1 #1: reported, then read as the name it was meant
            // to be, so the rest of the declaration still parses.
            TokenKind::Enum => {
                let span = self.span();
                self.expected(what);
                self.bump();
                Some(Ident::new("enum", span))
            }
            _ => {
                self.expected(what);
                None
            }
        }
    }

    /// Consumes `kind`, or reports `expected <what>, found <token>`.
    pub(crate) fn expect(&mut self, kind: &TokenKind, what: &str) -> bool {
        if self.eat(kind) {
            true
        } else {
            self.expected(what);
            false
        }
    }

    /// Replaces the current logical token, remembering the old one so that
    /// [`Parser::rewind`] can restore it. Used to split `>>` into two `>`.
    pub(crate) fn patch(&mut self, kind: TokenKind, span: Span) {
        let idx = self.effective_pos();
        let old = self.tokens[idx].clone();
        self.patches.push((idx, old));
        self.tokens[idx] = Token::new(kind, span);
        self.pos = idx;
    }

    // ---- speculation --------------------------------------------------

    pub(crate) fn checkpoint(&self) -> Checkpoint {
        Checkpoint {
            pos: self.pos,
            patches: self.patches.len(),
            expr_delim_depth: self.expr_delim_depth,
            diag_count: self.diags.len(),
            silence: self.silence,
            depth_exceeded: self.depth_exceeded,
        }
    }

    pub(crate) fn rewind(&mut self, cp: Checkpoint) {
        while self.patches.len() > cp.patches {
            let (index, token) = self.patches.pop().expect("patch stack underflow");
            self.tokens[index] = token;
        }
        self.pos = cp.pos;
        self.expr_delim_depth = cp.expr_delim_depth;
        self.diags.truncate(cp.diag_count);
        self.silence = cp.silence;
        self.depth_exceeded = cp.depth_exceeded;
    }

    /// Runs `f` without reporting any diagnostic.
    pub(crate) fn speculate<T>(&mut self, f: impl FnOnce(&mut Parser<'a>) -> T) -> T {
        self.silence += 1;
        let result = f(self);
        self.silence -= 1;
        result
    }

    // ---- diagnostics --------------------------------------------------

    pub(crate) fn report(&mut self, diag: Diagnostic) {
        if self.silence == 0 {
            self.diags.push(diag);
        }
    }

    /// Reports the retired `elif` keyword diagnostic.
    pub(crate) fn report_retired_elif(&mut self) {
        let span = self.span();
        self.report(
            Diagnostic::error("unknown keyword `elif`")
                .with_label(span, "`elif` is not a typhoon keyword")
                .with_help("use `else if` instead"),
        );
    }

    /// Reports `class` opening a declaration: RFC-0001 replaced it with
    /// `struct`, and it is no keyword any more.
    pub(crate) fn report_retired_class(&mut self) {
        let span = self.span();
        self.report(
            Diagnostic::error("unknown keyword `class`")
                .with_label(span, "`class` is not a typhoon keyword")
                .with_help("use `struct` to declare a data type; typhoon has no inheritance"),
        );
    }

    /// Reports the retired `pass` keyword diagnostic.
    pub(crate) fn report_retired_pass(&mut self) {
        let span = self.span();
        self.report(
            Diagnostic::error("unknown keyword `pass`")
                .with_label(span, "`pass` is not a typhoon keyword")
                .with_help("use an empty block `{}` instead"),
        );
    }

    /// The span to point a diagnostic at for the current token.
    ///
    /// Layout tokens (`Newline`, `Eof`) are collapsed to an empty span at their
    /// start, so that "expected ..., found end of line" renders a single caret
    /// at the end of the line instead of underlining the line break itself.
    pub(crate) fn error_span(&self) -> Span {
        let span = self.span();
        match self.kind() {
            TokenKind::Newline | TokenKind::Eof => span.shrink_to_start(),
            _ => span,
        }
    }

    /// Reports `expected <what>, found <token>` at the current logical token
    /// and returns its span.
    pub(crate) fn expected(&mut self, what: &str) -> Span {
        let span = self.error_span();
        let diag = self.expected_diag(what, span);
        self.report(diag);
        span
    }

    /// Like [`Parser::expected`], plus a `help` line.
    pub(crate) fn expected_with_help(&mut self, what: &str, help: &str) -> Span {
        let span = self.error_span();
        let diag = self.expected_diag(what, span).with_help(help);
        self.report(diag);
        span
    }

    /// `expected <what>, found <token>` at `span`. A keyword that used to be
    /// an identifier gets a note saying so (RFC-0008 §4.1 #1).
    fn expected_diag(&self, what: &str, span: Span) -> Diagnostic {
        let found = &self.tokens[self.effective_pos()].kind;
        let diag = Diagnostic::error(format!("expected {what}, found {}", found.describe()))
            .with_label(span, format!("expected {what}"));
        if *found == TokenKind::Enum {
            return diag
                .with_note("`enum` is a reserved keyword since RFC-0008; rename the identifier");
        }
        diag
    }

    /// Expects `{` on the same logical line as a block header, with dedicated
    /// recovery for Allman-style `\n{` and old colon-and-indentation `:` headers.
    ///
    /// Returns `true` when `{` was consumed and the caller should parse the
    /// block contents through its closing `}`. Returns `false` after reporting
    /// and synchronizing past a missing or `:` header.
    pub(crate) fn expect_lbrace(&mut self, after: &str, top_level: bool) -> bool {
        if self.eat(&TokenKind::LBrace) {
            return true;
        }
        if self.at(&TokenKind::Newline) && matches!(self.kind_at(1), TokenKind::LBrace) {
            self.bump(); // `Newline`
            let span = self.span();
            self.report(
                Diagnostic::error("opening `{` must be on the same line as the header")
                    .with_label(span, "move this `{` onto the previous line")
                    .with_help("move `{` to the end of the previous line"),
            );
            self.bump(); // `{`
            return true;
        }
        if self.at(&TokenKind::Colon) {
            self.expected_with_help(
                &format!("`{{` after {after}"),
                "typhoon uses brace blocks `{ ... }`, not `:` and indentation",
            );
            self.bump(); // `:` (never skip_newlines here)
            if top_level {
                self.sync_to_item();
            } else {
                self.sync_to_newline();
            }
            return false;
        }
        self.expected(&format!("`{{` after {after}"));
        if top_level {
            self.sync_to_item();
        } else {
            self.sync_to_newline();
        }
        false
    }

    // ---- recovery -----------------------------------------------------

    /// Consumes the newline that ends a statement or top-level declaration, or
    /// succeeds without consuming at `}` or `Eof`. Rejects `;` with a targeted
    /// diagnostic.
    pub(crate) fn expect_stmt_end(&mut self, after: &str) {
        if self.eat(&TokenKind::Newline) {
            return;
        }
        if matches!(self.kind(), TokenKind::RBrace | TokenKind::Eof) {
            return;
        }
        if self.at(&TokenKind::Semi) {
            let span = self.span();
            self.report(
                Diagnostic::error("semicolons are not used in typhoon")
                    .with_label(span, "remove this `;`")
                    .with_help("write each statement on its own line"),
            );
            self.bump();
            self.eat(&TokenKind::Newline);
            return;
        }
        self.expected(&format!("end of line after {after}"));
        self.sync_to_newline();
    }

    /// Ends a statement or a bodiless declaration, which may also end with
    /// one `;` (RFC-0015 §4.13 #2.1): the `;` is consumed and the line must
    /// still end after it, as [`Parser::expect_stmt_end`] checks. A second
    /// `;` is rejected there with today's message. Declaration bodies,
    /// fields, variants, and match arms keep calling `expect_stmt_end`
    /// directly, so a `;` after them stays an error.
    pub(crate) fn expect_terminator(&mut self, after: &str) {
        self.eat(&TokenKind::Semi);
        self.expect_stmt_end(after);
    }

    /// Skips tokens until just past the end of the current logical line,
    /// staying inside the current brace block and skipping any balanced nested
    /// `{ ... }` regions encountered on the broken line.
    pub(crate) fn sync_to_newline(&mut self) {
        loop {
            match self.kind() {
                TokenKind::Eof | TokenKind::RBrace => return,
                TokenKind::Newline => {
                    self.bump();
                    return;
                }
                TokenKind::LBrace => {
                    self.skip_block();
                }
                _ => {
                    self.bump();
                }
            }
        }
    }

    /// Skips a balanced `{ ... }` region starting at `{`.
    pub(crate) fn skip_block(&mut self) {
        if !self.eat(&TokenKind::LBrace) {
            return;
        }
        self.skip_remaining_braces();
    }

    /// Skips tokens until the matching `}` of an already-opened `{` is consumed.
    pub(crate) fn skip_remaining_braces(&mut self) {
        let mut depth = 1usize;
        while depth > 0 {
            match self.kind() {
                TokenKind::Eof => return,
                TokenKind::LBrace => {
                    depth += 1;
                    self.bump();
                }
                TokenKind::RBrace => {
                    depth -= 1;
                    self.bump();
                }
                _ => {
                    self.bump();
                }
            }
        }
    }

    /// Skips forward to the next plausible top-level item at the start of a
    /// line and at brace depth `<= 0`: `fn`, `struct`, `enum`, `impl`, `trait`,
    /// `const`, an `@` attribute, or a declaration that gets its own
    /// diagnostic: a top-level `let`, a constant `NAME :` without `const`, or
    /// a legacy `def` / `class Name` (so that a file full of them gets one
    /// diagnostic each).
    pub(crate) fn sync_to_item(&mut self) {
        let mut depth = 0i32;
        loop {
            match self.kind() {
                TokenKind::Eof => return,
                TokenKind::LBrace => {
                    depth += 1;
                    self.bump();
                }
                TokenKind::RBrace => {
                    depth -= 1;
                    self.bump();
                }
                TokenKind::Fn
                | TokenKind::Struct
                | TokenKind::Enum
                | TokenKind::Impl
                | TokenKind::Trait
                | TokenKind::Const
                | TokenKind::Extern
                | TokenKind::Let
                | TokenKind::At
                | TokenKind::Pub
                | TokenKind::Import
                | TokenKind::From
                    if depth <= 0 && self.at_line_start() =>
                {
                    return;
                }
                TokenKind::Ident(name)
                    if depth <= 0 && self.at_line_start() && self.starts_item(name) =>
                {
                    return;
                }
                _ => {
                    self.bump();
                }
            }
        }
    }

    /// Whether the identifier `name` at the current position starts an item
    /// [`Parser::sync_to_item`] stops at: a constant `NAME :`, or a legacy
    /// `def` / `class Name` declaration that gets its own diagnostic.
    fn starts_item(&self, name: &str) -> bool {
        match self.kind_at(1) {
            TokenKind::Colon => true,
            TokenKind::Ident(_) if name == "class" => true,
            _ => name == "def",
        }
    }

    /// Whether the current logical token is the first one of its logical line.
    pub(crate) fn at_line_start(&self) -> bool {
        let idx = self.effective_pos();
        idx == 0
            || matches!(
                self.tokens[idx - 1].kind,
                TokenKind::Newline | TokenKind::RBrace
            )
    }

    /// Skips any `Newline` tokens at the current position.
    pub(crate) fn skip_newlines(&mut self) {
        while self.eat(&TokenKind::Newline) {}
    }
}
