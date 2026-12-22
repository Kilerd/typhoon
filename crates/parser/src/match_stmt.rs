//! `match` statements and expressions, and patterns (RFC-0008 §4.1,
//! RFC-0015 §4.7).

use typhoon_ast::{
    Expr, ExprKind, Ident, MatchArm, Path, Pattern, PatternKind, Stmt, StmtKind, Variant,
    VariantPatArgs,
};
use typhoon_diag::{Diagnostic, Span};
use typhoon_lexer::TokenKind;

use crate::parser::Parser;

impl Parser<'_> {
    /// A `match` statement, at `match`.
    pub(crate) fn parse_match(&mut self) -> Option<Stmt> {
        let parts = self.parse_match_parts()?;
        self.end_block_stmt(&TokenKind::Match);
        let kind = StmtKind::Match {
            subject: parts.subject,
            arms: parts.arms,
            span: parts.keyword,
        };
        Some(Stmt::new(kind, parts.span))
    }

    /// A `match` in expression position, at `match` (RFC-0015 §4.7 #2).
    /// Where it may stand is checked once the statement around it is parsed
    /// ([`Parser::check_value_positions`]).
    pub(crate) fn parse_match_expr(&mut self) -> Expr {
        let start = self.span();
        let Some(parts) = self.parse_match_parts() else {
            return Expr::new(ExprKind::Error, start.merge(self.prev_span()));
        };
        let kind = ExprKind::Match {
            subject: Box::new(parts.subject),
            arms: parts.arms,
            span: parts.keyword,
        };
        Expr::new(kind, parts.span)
    }

    /// `match subject { arms }`, at `match`, through its `}`; `None` when
    /// the `{` is missing, which is reported. The subject is a control-flow
    /// header (RFC-0002 §4.4), so `match { ... }` reports the missing
    /// subject.
    fn parse_match_parts(&mut self) -> Option<MatchParts> {
        let start = self.span();
        self.bump(); // `match`
        let subject = self.parse_header_expr("match subject");
        if !self.expect_lbrace("the `match` subject", false) {
            return None;
        }
        let open = self.prev_span();
        let errors = self.diag_count();
        let (arms, end) = self.parse_match_body();
        if arms.is_empty() && self.diag_count() == errors {
            // RFC-0008 §4.4 #1.
            self.report(
                Diagnostic::error("`match` must have at least one arm")
                    .with_label(open.merge(end), "no arms")
                    .with_secondary(start, "this `match`")
                    .with_help("add an arm such as `_ => { ... }`"),
            );
        }
        Some(MatchParts {
            subject,
            arms,
            keyword: start,
            span: start.merge(end),
        })
    }

    /// The arms of a `match`, after its `{`, through the closing `}`, whose
    /// span is returned with them.
    fn parse_match_body(&mut self) -> (Vec<MatchArm>, Span) {
        let mut arms = Vec::new();
        loop {
            if matches!(self.kind(), TokenKind::RBrace | TokenKind::Eof) {
                break;
            }
            let before = self.pos();
            if self.at(&TokenKind::Case) {
                self.report_case();
                self.recover_from_stray_header();
            } else if let Some(arm) = self.parse_match_arm() {
                arms.push(arm);
            }
            if self.pos() == before {
                self.bump();
            }
        }
        self.expect(&TokenKind::RBrace, "`}` to close the `match`");
        let end = self.prev_span();
        (arms, end)
    }

    /// `pattern => { ... }`, ended by its line (RFC-0008 §4.1 #3).
    fn parse_match_arm(&mut self) -> Option<MatchArm> {
        let pattern = self.parse_or_pattern();
        if !self.expect(&TokenKind::FatArrow, "`=>` after the pattern") {
            self.recover_from_broken_header();
            return None;
        }
        let (body, opened) = self.parse_body_checked("`=>`", false);
        if opened {
            self.expect_line_break("the match arm", "a line break between match arms");
        }
        Some(MatchArm {
            span: pattern.span.merge(body.span),
            pattern,
            body,
        })
    }

    /// `pattern ('|' pattern)*`.
    fn parse_or_pattern(&mut self) -> Pattern {
        let first = self.parse_pattern();
        if !self.at(&TokenKind::Pipe) {
            return first;
        }
        let start = first.span;
        let mut alternatives = vec![first];
        while self.eat(&TokenKind::Pipe) {
            alternatives.push(self.parse_pattern());
        }
        let span = start.merge(self.prev_span());
        Pattern::new(PatternKind::Or(alternatives), span)
    }

    /// One pattern, without a top-level `|`.
    fn parse_pattern(&mut self) -> Pattern {
        if !self.enter() {
            return Pattern::new(PatternKind::Error, self.span());
        }
        let pattern = self.parse_pattern_inner();
        self.leave();
        pattern
    }

    fn parse_pattern_inner(&mut self) -> Pattern {
        let span = self.span();
        let kind = match self.kind().clone() {
            TokenKind::Ident(name) if self.kind_at(1) == &TokenKind::Dot => {
                return self.parse_variant_pattern(Ident::new(name, span));
            }
            TokenKind::Ident(name) => self.binding_pattern(name, span, false),
            TokenKind::Mut => return self.parse_mut_binding(),
            TokenKind::Int(value) => PatternKind::Int(value),
            TokenKind::Minus => return self.parse_negative_pattern(),
            TokenKind::True => PatternKind::Bool(true),
            TokenKind::False => PatternKind::Bool(false),
            TokenKind::None => PatternKind::None,
            TokenKind::Str(value) => PatternKind::Str(value),
            TokenKind::Ok => return self.parse_result_pattern(Variant::Ok),
            TokenKind::Err => return self.parse_result_pattern(Variant::Err),
            TokenKind::LParen => return self.parse_paren_pattern(),
            TokenKind::Float(_) => {
                self.report_float_pattern(span);
                PatternKind::Error
            }
            TokenKind::FString(_) => {
                self.report(
                    Diagnostic::error(
                        "f-strings cannot be used in patterns; use a plain string literal",
                    )
                    .with_label(span, "an f-string in a pattern"),
                );
                PatternKind::Error
            }
            TokenKind::Case => {
                self.report_case();
                PatternKind::Error
            }
            // Reported with the reserved-keyword note and read past, so the
            // arm's `=>` is not reported missing as well; `..` (RFC-0008
            // §4.1 #1: it only ends a list of named fields) likewise.
            TokenKind::Enum | TokenKind::Union | TokenKind::DotDot => {
                self.expected("a pattern");
                PatternKind::Error
            }
            _ => {
                self.expected("a pattern");
                return Pattern::new(PatternKind::Error, span);
            }
        };
        self.bump();
        Pattern::new(kind, span)
    }

    /// `x`, `_` or `Self` read as a whole pattern; `mutable` when it
    /// followed `mut`.
    fn binding_pattern(&mut self, name: String, span: Span, mutable: bool) -> PatternKind {
        match name.as_str() {
            "_" if mutable => {
                self.report(
                    Diagnostic::error("wildcard `_` cannot be marked `mut`")
                        .with_label(span, "`_` binds nothing")
                        .with_help("remove `mut`"),
                );
                PatternKind::Error
            }
            "_" => PatternKind::Wildcard,
            "Self" => {
                self.report(
                    Diagnostic::error("`Self` cannot be used as a pattern binding")
                        .with_label(span, "`Self` names a type")
                        .with_help("match a variant with `Self.Variant`, or use another name"),
                );
                PatternKind::Error
            }
            _ => PatternKind::Binding {
                name: Ident::new(name, span),
                mutable,
            },
        }
    }

    /// `mut x`, at `mut`.
    fn parse_mut_binding(&mut self) -> Pattern {
        let start = self.span();
        self.bump(); // `mut`
        // `expect_ident` reads a reported `enum` as the name it stands for.
        let Some(name) = self.expect_ident("a name after `mut`") else {
            return Pattern::new(PatternKind::Error, start);
        };
        let kind = self.binding_pattern(name.name, name.span, true);
        Pattern::new(kind, start.merge(name.span))
    }

    /// `-5` or `-1.5` (rejected), at `-`.
    fn parse_negative_pattern(&mut self) -> Pattern {
        let start = self.span();
        self.bump(); // `-`
        let span = start.merge(self.span());
        let kind = match self.kind().clone() {
            TokenKind::Int(value) => match value.checked_neg() {
                Some(value) => PatternKind::Int(value),
                None => {
                    self.report(
                        Diagnostic::error("integer literal is out of range for `int`")
                            .with_label(span, "below the smallest `int`"),
                    );
                    PatternKind::Error
                }
            },
            // `-9223372036854775808` after the `}` of the previous arm
            // (RFC-0015 §4.2 #5).
            TokenKind::IntMinMagnitude => PatternKind::Int(i64::MIN),
            TokenKind::Float(_) => {
                self.report_float_pattern(span);
                PatternKind::Error
            }
            _ => {
                self.expected("an integer literal after `-`");
                return Pattern::new(PatternKind::Error, start);
            }
        };
        self.bump();
        Pattern::new(kind, span)
    }

    /// `Ok(p)` or `Err(p)`, at the constructor.
    fn parse_result_pattern(&mut self, variant: Variant) -> Pattern {
        let start = self.span();
        self.bump(); // `Ok` / `Err`
        if !self.at(&TokenKind::LParen) {
            self.expected(&format!("`(` after `{variant}` in a pattern"));
            return Pattern::new(PatternKind::Error, start);
        }
        self.bump(); // `(`
        let inner = self.parse_or_pattern();
        self.expect(&TokenKind::RParen, "`)`");
        let kind = PatternKind::Result {
            variant,
            inner: Box::new(inner),
        };
        Pattern::new(kind, start.merge(self.prev_span()))
    }

    /// `(p)` (grouping), `(p,)` or `(p1, p2, ...)`, at `(`.
    fn parse_paren_pattern(&mut self) -> Pattern {
        let start = self.span();
        self.bump(); // `(`
        let first = self.parse_or_pattern();
        if !self.at(&TokenKind::Comma) {
            self.expect(&TokenKind::RParen, "`)`");
            return first;
        }
        let mut items = vec![first];
        while self.eat(&TokenKind::Comma) {
            if matches!(self.kind(), TokenKind::RParen) {
                break;
            }
            let before = self.pos();
            items.push(self.parse_or_pattern());
            if self.pos() == before {
                break;
            }
        }
        self.expect(&TokenKind::RParen, "`)`");
        Pattern::new(PatternKind::Tuple(items), start.merge(self.prev_span()))
    }

    /// `Enum.Variant`, `mod.Enum.Variant` or `Self.Variant`, then its
    /// sub-patterns, at the first name. The last name is the variant.
    fn parse_variant_pattern(&mut self, first: Ident) -> Pattern {
        let start = first.span;
        self.bump(); // the first name
        let mut segments = vec![first];
        while self.eat(&TokenKind::Dot) {
            let Some(name) = self.expect_ident("a variant name after `.`") else {
                return Pattern::new(PatternKind::Error, start.merge(self.prev_span()));
            };
            segments.push(name);
        }
        // The lookahead saw `IDENT '.'`, so there are at least two names.
        let Some(variant) = segments.pop() else {
            return Pattern::new(PatternKind::Error, start);
        };
        let type_path = Path::new(segments);
        let args = if self.at(&TokenKind::LParen) {
            self.parse_variant_pattern_args()
        } else {
            VariantPatArgs::Unit
        };
        let kind = PatternKind::Variant {
            type_path,
            variant,
            args,
        };
        Pattern::new(kind, start.merge(self.prev_span()))
    }

    /// The `(...)` of a variant pattern: positional sub-patterns, or
    /// `name=pattern` fields (chosen by `IDENT '='` at the first one),
    /// optionally ending in `..`; or `(..)` alone.
    fn parse_variant_pattern_args(&mut self) -> VariantPatArgs {
        self.bump(); // `(`
        if self.eat(&TokenKind::DotDot) {
            if !self.expect(&TokenKind::RParen, "`)` after `..`") {
                self.skip_rest_of_pattern_args();
            }
            return VariantPatArgs::Named {
                fields: Vec::new(),
                rest: true,
            };
        }
        let named = self.at_named_pattern_field();
        let mut items = Vec::new();
        let mut fields = Vec::new();
        let mut rest = false;
        while !matches!(
            self.kind(),
            TokenKind::RParen | TokenKind::RBrace | TokenKind::Eof
        ) {
            if self.at(&TokenKind::DotDot) {
                // RFC-0008 §4.1 #1: `..` only ends a list of named fields.
                if !named {
                    self.expected("a pattern");
                }
                self.bump();
                rest = named;
                self.eat(&TokenKind::Comma);
                break;
            }
            let before = self.pos();
            self.parse_pattern_arg(named, &mut items, &mut fields);
            if self.pos() == before || !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        if !self.expect(&TokenKind::RParen, "`)` to close the variant pattern") {
            self.skip_rest_of_pattern_args();
        }
        if named {
            VariantPatArgs::Named { fields, rest }
        } else {
            VariantPatArgs::Tuple(items)
        }
    }

    /// After an error inside a variant pattern's `(...)`, skips to just past
    /// its `)`, so the arm's `=>` is not reported missing as well. Stops
    /// early at a token no pattern holds (`=>`, a brace, the end of the
    /// file), so an unclosed `(` loses nothing after it.
    fn skip_rest_of_pattern_args(&mut self) {
        let mut depth = 0usize;
        loop {
            match self.kind() {
                TokenKind::FatArrow | TokenKind::LBrace | TokenKind::RBrace | TokenKind::Eof => {
                    return;
                }
                TokenKind::RParen if depth == 0 => {
                    self.bump();
                    return;
                }
                TokenKind::LParen => depth += 1,
                TokenKind::RParen => depth -= 1,
                _ => {}
            }
            self.bump();
        }
    }

    /// One sub-pattern of a variant pattern whose first one chose `named` or
    /// positional; one of the other shape is reported and dropped.
    fn parse_pattern_arg(
        &mut self,
        named: bool,
        items: &mut Vec<Pattern>,
        fields: &mut Vec<(Ident, Pattern)>,
    ) {
        let is_named = self.at_named_pattern_field();
        if is_named != named {
            let span = self.span();
            self.report(
                Diagnostic::error("cannot mix positional and named fields in a variant")
                    .with_label(span, "every field must be positional, or every one named"),
            );
        }
        if !is_named {
            let item = self.parse_or_pattern();
            if !named {
                items.push(item);
            }
            return;
        }
        let Some(name) = self.expect_ident("a field name") else {
            return;
        };
        self.bump(); // `=`
        let item = self.parse_or_pattern();
        if named {
            fields.push((name, item));
        }
    }

    /// Whether the current sub-pattern is `name=pattern`; `enum=` counts, so
    /// `expect_ident` reports the keyword once.
    fn at_named_pattern_field(&self) -> bool {
        matches!(
            self.kind(),
            TokenKind::Ident(_) | TokenKind::Enum | TokenKind::Union
        ) && self.kind_at(1) == &TokenKind::Eq
    }

    /// Reports a float literal in a pattern, spanning `span`.
    fn report_float_pattern(&mut self, span: Span) {
        self.report(
            Diagnostic::error("floating-point literals cannot be used in patterns")
                .with_label(span, "a `float` literal")
                .with_note(
                    "floating-point `NaN` and `-0.0` do not have structural pattern \
                     equality; use `if` comparisons instead",
                ),
        );
    }

    /// Reports `case` (RFC-0008 §4.1 #3), at `case`; the caller recovers.
    pub(crate) fn report_case(&mut self) {
        let span = self.span();
        self.report(
            Diagnostic::error("`case` is not used in `match`")
                .with_label(span, "write `Pattern => { ... }` instead of `case Pattern`")
                .with_help("remove `case` and follow the pattern with `=> { ... }`"),
        );
    }

    /// Reports `case` written as a statement or a declaration and skips it.
    pub(crate) fn reject_case(&mut self) {
        self.report_case();
        self.recover_from_stray_header();
    }
}

/// The parts of a `match`, from `match` through its last arm.
struct MatchParts {
    subject: Expr,
    arms: Vec<MatchArm>,
    /// The `match` keyword.
    keyword: Span,
    /// From `match` to the closing `}`.
    span: Span,
}
