//! The parser state machine: token access, error reporting and recovery.

use typhoon_ast::{Expr, Ident};
use typhoon_diag::{Diagnostic, Diagnostics, FileId, Span};
use typhoon_lexer::{Token, TokenKind};

/// A saved parser position, used for speculative parsing (generic type
/// arguments, leading-`{` control-flow headers, and standalone block recovery).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Checkpoint {
    pos: usize,
    patches: usize,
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

/// The recursive-descent parser.
pub(crate) struct Parser<'a> {
    pub(crate) file: FileId,
    tokens: Vec<Token>,
    pos: usize,
    /// Tokens replaced by [`Parser::patch`] (used when splitting `>>`), so that
    /// a rewind can restore them.
    patches: Vec<(usize, Token)>,
    /// Whether the expression being parsed is an element of a tuple written
    /// without parentheses, outside any bracket (RFC-0015 §4.4 #7): there a
    /// `,` that ends a line ends the tuple, and generic-argument speculation
    /// does not cross it either. Set by [`Parser::in_bare_tuple`], cleared by
    /// [`Parser::in_brackets`].
    bare_tuple: bool,
    /// The tail of the block being parsed, set by the statement parser when
    /// an expression is followed by the block's `}` (RFC-0015 §4.5 #1) and
    /// taken by the block right away.
    pub(crate) pending_tail: Option<Expr>,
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
            bare_tuple: false,
            pending_tail: None,
            silence: 0,
            depth: 0,
            depth_exceeded: false,
            diags,
        }
    }

    /// Runs `f` on the elements of a tuple written without parentheses
    /// (`return a, b;`, `a, b = t;`), see [`Parser::bare_tuple`].
    pub(crate) fn in_bare_tuple<T>(&mut self, f: impl FnOnce(&mut Parser<'a>) -> T) -> T {
        let saved = std::mem::replace(&mut self.bare_tuple, true);
        let result = f(self);
        self.bare_tuple = saved;
        result
    }

    /// Runs `f` inside an expression bracket (`(...)`, `[...]`, or a `dict`
    /// or `set` literal), where a tuple without parentheses cannot continue.
    pub(crate) fn in_brackets<T>(&mut self, f: impl FnOnce(&mut Parser<'a>) -> T) -> T {
        let saved = std::mem::replace(&mut self.bare_tuple, false);
        let result = f(self);
        self.bare_tuple = saved;
        result
    }

    /// Whether a `,` followed by a token that starts a line ends the current
    /// expression: inside a tuple written without parentheses, outside any
    /// bracket (RFC-0015 §4.4 #7). Checked at the token after the `,`.
    pub(crate) fn comma_ended_line(&self) -> bool {
        self.bare_tuple && self.line_start()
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

    /// The index of the current token, used by progress guards.
    pub(crate) fn pos(&self) -> usize {
        self.pos
    }

    pub(crate) fn kind(&self) -> &TokenKind {
        &self.tokens[self.pos].kind
    }

    pub(crate) fn kind_at(&self, n: usize) -> &TokenKind {
        let last = self.tokens.len().saturating_sub(1);
        &self.tokens[(self.pos + n).min(last)].kind
    }

    pub(crate) fn span(&self) -> Span {
        self.tokens[self.pos].span
    }

    /// Whether the current token starts a line (RFC-0015 §4.2 #2). Only the
    /// layout rules of RFC-0015 §4.4 and error recovery read it.
    pub(crate) fn line_start(&self) -> bool {
        self.tokens[self.pos].line_start
    }

    /// Whether the token `n` ahead starts a line.
    pub(crate) fn line_start_at(&self, n: usize) -> bool {
        let last = self.tokens.len().saturating_sub(1);
        self.tokens[(self.pos + n).min(last)].line_start
    }

    /// The kind of the last consumed token, if any.
    pub(crate) fn prev_kind(&self) -> Option<&TokenKind> {
        self.pos
            .checked_sub(1)
            .and_then(|i| self.tokens.get(i))
            .map(|t| &t.kind)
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

    /// The span of the first consumed token of `kind` that starts at or
    /// after the byte offset `offset`.
    pub(crate) fn consumed_token_after(&self, offset: u32, kind: &TokenKind) -> Option<Span> {
        self.tokens[..self.pos]
            .iter()
            .find(|token| token.span.start >= offset && token.kind == *kind)
            .map(|token| token.span)
    }

    /// Whether the `{ ... }` at `cp` holds, at its own nesting level, a `;`
    /// or a keyword that starts a statement (RFC-0015 §4.8 #1): `let`,
    /// `return`, `break`, `continue`, `while`, `match`, or, where a
    /// statement starts, `if`, `for` or `const`, which a comprehension, an
    /// `if` expression and compile-time reflection (RFC-0016) use too.
    /// Braces are counted apart from `(` and `[`, so an unclosed `(` inside
    /// never carries the scan past the closing `}`.
    pub(crate) fn braces_hold_statement(&self, cp: Checkpoint) -> bool {
        let (mut braces, mut inner) = (0usize, 0usize);
        // The token starts a statement: the first one inside the braces, or
        // one after a nested `}` at their level.
        let mut starts = false;
        for token in &self.tokens[cp.pos..] {
            let top = braces == 1 && inner == 0;
            let at_start = std::mem::take(&mut starts) && top;
            match token.kind {
                TokenKind::LBrace => {
                    braces += 1;
                    starts = braces == 1;
                }
                TokenKind::RBrace => {
                    braces = braces.saturating_sub(1);
                    if braces == 0 {
                        return false;
                    }
                    starts = braces == 1 && inner == 0;
                }
                TokenKind::LParen | TokenKind::LBracket => inner += 1,
                TokenKind::RParen | TokenKind::RBracket => inner = inner.saturating_sub(1),
                TokenKind::Let
                | TokenKind::Return
                | TokenKind::Break
                | TokenKind::Continue
                | TokenKind::While
                | TokenKind::Match
                | TokenKind::Semi
                    if top =>
                {
                    return true;
                }
                TokenKind::If | TokenKind::For | TokenKind::Const if at_start => return true,
                TokenKind::Eof => return false,
                _ => {}
            }
        }
        false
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
    pub(crate) fn bump(&mut self) -> Token {
        let token = self.tokens[self.pos].clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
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
            // RFC-0008 §4.1 #1 / RFC-0018 §4.2 #1: reported, then read as the
            // name it was meant to be, so the rest of the declaration still
            // parses.
            TokenKind::Enum => {
                let span = self.span();
                self.expected(what);
                self.bump();
                Some(Ident::new("enum", span))
            }
            TokenKind::Union => {
                let span = self.span();
                self.expected(what);
                self.bump();
                Some(Ident::new("union", span))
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
        let idx = self.pos;
        let old = self.tokens[idx].clone();
        self.patches.push((idx, old));
        self.tokens[idx] = Token::new(kind, span);
    }

    // ---- speculation --------------------------------------------------

    pub(crate) fn checkpoint(&self) -> Checkpoint {
        Checkpoint {
            pos: self.pos,
            patches: self.patches.len(),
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

    /// The span to point a diagnostic at for the current token. `Eof` has
    /// an empty span already.
    pub(crate) fn error_span(&self) -> Span {
        self.span()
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
        let found = self.kind();
        let diag = Diagnostic::error(format!("expected {what}, found {}", found.describe()))
            .with_label(span, format!("expected {what}"));
        if *found == TokenKind::Enum {
            return diag
                .with_note("`enum` is a reserved keyword since RFC-0008; rename the identifier");
        }
        if *found == TokenKind::Union {
            return diag
                .with_note("`union` is a reserved keyword since RFC-0018; rename the identifier");
        }
        diag
    }

    /// Expects `{` on the line of a block header (RFC-0015 §4.4 #4), with
    /// dedicated recovery for an Allman-style `{` on the next line and for
    /// old colon-and-indentation `:` headers.
    ///
    /// Returns `true` when `{` was consumed and the caller should parse the
    /// block contents through its closing `}`. Returns `false` after reporting
    /// and synchronizing past a missing or `:` header.
    pub(crate) fn expect_lbrace(&mut self, after: &str, top_level: bool) -> bool {
        if self.at(&TokenKind::LBrace) {
            if self.line_start() {
                let span = self.span();
                self.report(
                    Diagnostic::error("opening `{` must be on the same line as the header")
                        .with_label(span, "move this `{` onto the previous line")
                        .with_help("move `{` to the end of the previous line"),
                );
            }
            self.bump(); // `{`
            return true;
        }
        if self.at(&TokenKind::Colon) {
            self.expected_with_help(
                &format!("`{{` after {after}"),
                "typhoon uses brace blocks `{ ... }`, not `:` and indentation",
            );
            self.bump(); // `:`
        } else {
            self.expected(&format!("`{{` after {after}"));
        }
        if top_level {
            self.sync_to_item();
        } else {
            self.skip_stmt_rest();
        }
        false
    }

    // ---- terminators --------------------------------------------------

    /// Ends a statement or a bodiless declaration with its `;` (RFC-0015
    /// §4.3). A missing `;` is reported once (§4.10 #1); when the current
    /// token starts a line, it starts the next statement, and otherwise the
    /// rest of the statement is skipped (§4.4 #1).
    pub(crate) fn expect_terminator(&mut self, after: &str) {
        if self.eat(&TokenKind::Semi) {
            return;
        }
        if !self.current_token_reported() {
            let diag = self.missing_semi(after);
            self.report(diag);
        }
        if !self.line_start() {
            self.skip_stmt_rest();
        }
    }

    /// Whether the last diagnostic already points at the current token, as
    /// ``expected an expression, found `}` `` does after `x =`: a missing `;`
    /// there would only repeat that mistake.
    pub(crate) fn current_token_reported(&self) -> bool {
        self.diags.as_slice().last().and_then(|d| d.span()) == Some(self.span())
    }

    /// `` expected `;` after <after>, found <token> `` at the current token
    /// (RFC-0015 §4.10 #1), with the note that explains the line break before
    /// it, if any.
    fn missing_semi(&self, after: &str) -> Diagnostic {
        let diag = self.missing_semi_without_note(after);
        match self.line_break_note() {
            Some(note) => diag.with_note(note),
            None => diag,
        }
    }

    /// [`Parser::missing_semi`] without its note. A token that starts a line
    /// is the first one the statement could not absorb, so the label goes at
    /// the end of the line before it, where the `;` belongs.
    pub(crate) fn missing_semi_without_note(&self, after: &str) -> Diagnostic {
        /// What always ends with `;`, even right before a `}`.
        const ALWAYS_TERMINATED: [&str; 5] = [
            "a `let` declaration",
            "an assignment",
            "`return`",
            "`break`",
            "`continue`",
        ];
        let found = self.kind();
        let mut diag = Diagnostic::error(format!(
            "expected `;` after {after}, found {}",
            found.describe()
        ));
        diag = if self.line_start() {
            diag.with_label(self.prev_span().shrink_to_end(), "add `;` here")
        } else {
            diag.with_label(self.span(), "expected `;`")
        };
        if *found == TokenKind::RBrace && ALWAYS_TERMINATED.contains(&after) {
            diag = diag.with_help(
                "assignments, `let`, `return`, `break` and `continue` always end with `;`",
            );
        }
        diag
    }

    /// Why a statement that lacks its `;` ended at the line break before the
    /// current token: a bare tuple's `,` ends its line, which a `(` or `[`
    /// after it could not continue anyway, or a call's `(` or an index's `[`
    /// starts the line (RFC-0015 §4.4 #5, #7, §4.10 #1).
    fn line_break_note(&self) -> Option<&'static str> {
        if !self.line_start() {
            None
        } else if self.prev_kind() == Some(&TokenKind::Comma) {
            Some(
                "a tuple without parentheses ends at the end of its line; write `(...)` for \
                 a multi-line tuple",
            )
        } else if matches!(self.kind(), TokenKind::LParen | TokenKind::LBracket) {
            Some(
                "a call's `(` and an index's `[` must be on the line of the expression they \
                 apply to",
            )
        } else {
            None
        }
    }

    /// Ends a block statement (`if`, `while`, `for`, `match`) after its
    /// final `}`, which `keyword` started. One `;` may follow (RFC-0015 §4.3
    /// #1); a token that would continue the statement as an expression, such
    /// as `.` or `*`, is reported and the rest of the statement skipped
    /// (§4.3 #4, §4.10 #13). Any other token starts the next statement.
    pub(crate) fn end_block_stmt(&mut self, keyword: &TokenKind) {
        let (article, help) = match keyword {
            TokenKind::If => (
                "an",
                Some("to use its value, bind it first: `let v = if ... { ... } else { ... };`"),
            ),
            TokenKind::Match => (
                "a",
                Some("to use its value, bind it first: `let v = match ... { ... };`"),
            ),
            _ => ("a", None),
        };
        self.end_statement_block(article, &keyword.describe(), help);
    }

    /// [`Parser::end_block_stmt`] for the statement that `keyword` names,
    /// such as `` `const if` ``, after `article`; `help` says how to use its
    /// value, if it has one.
    pub(crate) fn end_statement_block(&mut self, article: &str, keyword: &str, help: Option<&str>) {
        if self.eat(&TokenKind::Semi) || !self.continues_block_stmt() {
            return;
        }
        let span = self.span();
        let mut diag = Diagnostic::error(format!(
            "{article} {keyword} statement cannot be continued with {}",
            self.kind().describe()
        ))
        .with_label(
            span,
            format!("the {keyword} statement ended at the `}}` before this"),
        );
        if let Some(help) = help {
            diag = diag.with_help(help);
        }
        self.report(diag);
        self.skip_stmt();
    }

    /// Whether the current token would continue an expression that ended at
    /// a `}`: `.`, a `?` on the same line, `=`, a compound assignment, or a
    /// binary operator that is not also a prefix one (RFC-0015 §4.3 #4).
    fn continues_block_stmt(&self) -> bool {
        match self.kind() {
            TokenKind::Question => !self.line_start(),
            TokenKind::Dot
            | TokenKind::Eq
            | TokenKind::PlusEq
            | TokenKind::MinusEq
            | TokenKind::StarEq
            | TokenKind::SlashEq
            | TokenKind::SlashSlashEq
            | TokenKind::PercentEq
            | TokenKind::StarStarEq
            | TokenKind::AmpEq
            | TokenKind::PipeEq
            | TokenKind::CaretEq
            | TokenKind::LtLtEq
            | TokenKind::GtGtEq
            | TokenKind::Star
            | TokenKind::Slash
            | TokenKind::SlashSlash
            | TokenKind::Percent
            | TokenKind::StarStar
            | TokenKind::EqEq
            | TokenKind::BangEq
            | TokenKind::Lt
            | TokenKind::LtEq
            | TokenKind::Gt
            | TokenKind::GtEq
            | TokenKind::And
            | TokenKind::Or
            | TokenKind::In
            | TokenKind::Is
            | TokenKind::Pipe
            | TokenKind::Amp
            | TokenKind::Caret
            | TokenKind::LtLt
            | TokenKind::GtGt => true,
            _ => false,
        }
    }

    /// Ends a declaration with a body (`fn`, `struct`, `union`, `enum`,
    /// `impl`, `trait`, `extern`) after its closing `}`: it takes no `;`, so
    /// every `;` right after it is reported (RFC-0015 §4.10 #2). Another
    /// declaration may follow on the same line.
    pub(crate) fn end_decl(&mut self) {
        while self.at(&TokenKind::Semi) {
            self.reject_stray_semi();
        }
    }

    /// Reports and consumes a `;` that ends no statement: `;;`, a `;` at the
    /// start of a block, a `;` after a declaration's `}`, or one between the
    /// members of an `impl`, `trait`, or `extern` block (RFC-0015 §4.10 #2).
    pub(crate) fn reject_stray_semi(&mut self) {
        let span = self.span();
        self.report(
            Diagnostic::error("unnecessary `;`")
                .with_label(span, "this `;` does not end a statement")
                .with_help("remove it"),
        );
        self.bump();
    }

    /// Ends a field, a variant, or a match arm, which line breaks separate
    /// (RFC-0015 §4.4 #3): the next one must start a line, unless the body
    /// closes. A `;` is reported as `` expected <between>, found `;` `` and
    /// consumed (§4.10 #2); any other token as `expected end of line after
    /// <after>`, and the rest of its line is skipped.
    pub(crate) fn expect_line_break(&mut self, after: &str, between: &str) {
        if self.line_start() || matches!(self.kind(), TokenKind::RBrace | TokenKind::Eof) {
            return;
        }
        if self.at(&TokenKind::Semi) {
            self.expected(between);
            self.bump();
            return;
        }
        self.expected(&format!("end of line after {after}"));
        self.skip_stmt_rest();
    }

    // ---- recovery -----------------------------------------------------

    /// Skips the rest of a broken statement (RFC-0015 §4.4 #1): up to the
    /// first `;` at nesting depth 0, which is consumed, or up to a token that
    /// starts a line, a `}`, or the end of input at depth 0, which are not.
    /// `(...)`, `[...]`, and `{...}` opened on the way are skipped whole, and
    /// an `else` right after a skipped `}` goes with it, even on a new line.
    pub(crate) fn skip_stmt_rest(&mut self) {
        self.skip_to_stmt_end(false);
    }

    /// Like [`Parser::skip_stmt_rest`], from the first token of the broken
    /// statement, which is skipped even though it starts a line.
    pub(crate) fn skip_stmt(&mut self) {
        self.skip_to_stmt_end(true);
    }

    fn skip_to_stmt_end(&mut self, mut first: bool) {
        let mut depth = 0usize;
        let mut after_block = false;
        loop {
            if depth == 0 {
                match self.kind() {
                    TokenKind::Eof | TokenKind::RBrace => return,
                    TokenKind::Semi => {
                        self.bump();
                        return;
                    }
                    TokenKind::Else if after_block => {}
                    _ if self.line_start() && !first => return,
                    _ => {}
                }
            } else if self.at_eof() {
                return;
            }
            first = false;
            after_block = false;
            match self.kind() {
                TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace => depth += 1,
                TokenKind::RParen | TokenKind::RBracket => depth = depth.saturating_sub(1),
                TokenKind::RBrace => {
                    depth -= 1;
                    after_block = depth == 0;
                }
                _ => {}
            }
            self.bump();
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
    /// line and at brace depth `<= 0`: `fn`, `struct`, `union`, `enum`, `impl`,
    /// `trait`, `const`, an `@` attribute, or a declaration that gets its own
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
                | TokenKind::Union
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

    /// Whether the current token starts a line or follows a `}`: where an
    /// item may start, for [`Parser::sync_to_item`].
    pub(crate) fn at_line_start(&self) -> bool {
        self.line_start() || self.prev_kind() == Some(&TokenKind::RBrace)
    }
}
