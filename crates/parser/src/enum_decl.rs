//! Tagged `union` and pure `enum` declarations
//! (RFC-0008 §4.1, RFC-0018 §4.2–§4.4).

use typhoon_ast::{
    EnumDecl, EnumKind, Ident, TypeExpr, TypeExprKind, VariantDecl, VariantField, VariantPayload,
};
use typhoon_diag::{Diagnostic, Span};
use typhoon_lexer::TokenKind;

use crate::parser::Parser;

impl Parser<'_> {
    /// `union Name<T> { variants }`, at `union`, with the traits of the
    /// `@derive(...)` line above it; `attr_start` is where the attribute (or
    /// `pub`) starts.
    pub(crate) fn parse_enum_decl(
        &mut self,
        derives: Vec<Ident>,
        attr_start: Option<Span>,
    ) -> Option<EnumDecl> {
        let start = attr_start.unwrap_or_else(|| self.span());
        self.bump(); // `union`
        let Some(name) = self.expect_ident("a union name") else {
            self.sync_to_item();
            return None;
        };
        let generics = self.parse_generic_params();
        let mut decl = EnumDecl {
            kind: EnumKind::Union,
            is_pub: false,
            derives,
            name,
            generics,
            backing: None,
            variants: Vec::new(),
            span: start,
        };
        if !self.expect_lbrace("the union header", true) {
            decl.span = start.merge(self.prev_span());
            return Some(decl);
        }
        let open = self.prev_span();
        let errors = self.diag_count();
        let end = self.parse_enum_body(&mut decl.variants);
        if decl.variants.is_empty() && self.diag_count() == errors {
            // RFC-0008 §4.2 #1, RFC-0018 §4.8 #3.
            self.report(
                Diagnostic::error("a `union` must declare at least one variant")
                    .with_label(open.merge(end), "no variants")
                    .with_secondary(decl.name.span, "union declared here"),
            );
        }
        self.end_decl();
        decl.span = start.merge(end);
        Some(decl)
    }

    /// `enum Name { members }` (RFC-0018 §4.2–§4.4), at `enum`, with the
    /// traits of the `@derive(...)` line above it; `attr_start` is where the
    /// attribute (or `pub`) starts.
    pub(crate) fn parse_pure_enum_decl(
        &mut self,
        derives: Vec<Ident>,
        attr_start: Option<Span>,
    ) -> Option<EnumDecl> {
        let start = attr_start.unwrap_or_else(|| self.span());
        self.bump(); // `enum`
        let Some(name) = self.expect_ident("an enum name") else {
            self.sync_to_item();
            return None;
        };
        if self.at(&TokenKind::Lt) && !self.line_start() {
            self.reject_pure_enum_generics(&name);
        }
        let backing = self.parse_pure_enum_backing();
        let mut decl = EnumDecl {
            kind: EnumKind::Pure,
            is_pub: false,
            derives,
            name,
            generics: Vec::new(),
            backing,
            variants: Vec::new(),
            span: start,
        };
        if !self.expect_lbrace("the enum header", true) {
            decl.span = start.merge(self.prev_span());
            return Some(decl);
        }
        let open = self.prev_span();
        let errors = self.diag_count();
        let end = self.parse_pure_enum_body(&decl.name, &mut decl.variants);
        if decl.variants.is_empty() && self.diag_count() == errors {
            // RFC-0018 §4.4 #1, §4.8 #3.
            self.report(
                Diagnostic::error("an `enum` must declare at least one member")
                    .with_label(open.merge(end), "no members")
                    .with_secondary(decl.name.span, "enum declared here"),
            );
        }
        self.end_decl();
        decl.span = start.merge(end);
        Some(decl)
    }

    /// Rejects `<T, ...>` on a pure `enum` header (RFC-0018 §4.8 #5).
    fn reject_pure_enum_generics(&mut self, name: &Ident) {
        let gen_start = self.span();
        let params = self.parse_generic_params();
        let gen_span = gen_start.merge(self.prev_span());
        let param_list = params
            .iter()
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let help = if param_list.is_empty() {
            format!(
                "use `union {}<T>` for generic tagged sum types",
                name.as_str()
            )
        } else {
            format!(
                "use `union {}<{param_list}>` for generic tagged sum types",
                name.as_str()
            )
        };
        self.report(
            Diagnostic::error("pure `enum` declarations cannot have generic parameters")
                .with_label(gen_span, "generic parameters are not allowed on `enum`")
                .with_help(help),
        );
    }

    /// Parses an optional `: type_expr` on a pure `enum` header, distinguishing
    /// legacy `enum E:\n` (left to `expect_lbrace`), `enum E: {` (RFC-0018
    /// §4.2 #2), and the PR 2 -> PR 3 transitional `: <type>` diagnostic
    /// (RFC-0018 §4.3 #3).
    fn parse_pure_enum_backing(&mut self) -> Option<TypeExpr> {
        if !self.at(&TokenKind::Colon) || self.line_start_at(1) {
            return None;
        }
        let colon = self.span();
        self.bump(); // `:`
        if self.at(&TokenKind::LBrace) {
            self.report(
                Diagnostic::error("expected a backing type after `:` in `enum` header")
                    .with_label(colon, "missing backing type")
                    .with_help(
                        "remove `:` for a pure-label enum, or write `: int` or `: str` before `{`",
                    ),
            );
            return Some(TypeExpr::new(TypeExprKind::Error, colon));
        }
        let ty = self.parse_type();
        let span = colon.merge(ty.span);
        self.report(
            Diagnostic::error("backing types on `enum` are not supported yet")
                .with_label(span, "backing types are not supported yet")
                .with_help(
                    "remove `: ...` for a pure-label `enum`; `: int` and `: str` backing types \
                     arrive in a follow-up PR",
                ),
        );
        Some(ty)
    }

    /// The `{ ... }` of a pure `enum`, after its `{`: members separated by
    /// line breaks, commas or both. Returns the span of the closing `}`.
    fn parse_pure_enum_body(&mut self, enum_name: &Ident, members: &mut Vec<VariantDecl>) -> Span {
        loop {
            if matches!(self.kind(), TokenKind::RBrace | TokenKind::Eof) {
                break;
            }
            let before = self.pos();
            self.parse_pure_member_group(enum_name, members);
            if self.pos() == before {
                self.bump();
            }
        }
        self.expect(&TokenKind::RBrace, "`}` to close the enum body");
        self.prev_span()
    }

    /// `member (',' member)* ','?`, through the end of its line.
    fn parse_pure_member_group(&mut self, enum_name: &Ident, members: &mut Vec<VariantDecl>) {
        loop {
            let Some(member) = self.parse_pure_enum_member(enum_name) else {
                self.skip_stmt_rest();
                return;
            };
            members.push(member);
            if !self.eat(&TokenKind::Comma) {
                self.expect_line_break(
                    "a member declaration",
                    "`,` or a line break between members",
                );
                return;
            }
            if matches!(self.kind(), TokenKind::RBrace | TokenKind::Eof) {
                return;
            }
        }
    }

    /// One pure `enum` member: `Name` or `Name = expr`, rejecting `pub` and
    /// same-line `(...)` / `{...}` payloads (RFC-0018 §4.2 #2, §4.8 #4, #7).
    fn parse_pure_enum_member(&mut self, enum_name: &Ident) -> Option<VariantDecl> {
        if self.at(&TokenKind::Pub) {
            self.reject_pub_member();
        }
        let name = self.expect_ident("a member name")?;
        if !self.line_start() && matches!(self.kind(), TokenKind::LParen | TokenKind::LBrace) {
            self.reject_pure_enum_payload(enum_name);
        }
        let value = if self.eat(&TokenKind::Eq) {
            Some(self.parse_decl_expr())
        } else {
            None
        };
        let span = name.span.merge(self.prev_span());
        Some(VariantDecl {
            name,
            payload: VariantPayload::Unit,
            value,
            span,
        })
    }

    /// Rejects `(...)` or `{...}` payloads on a pure `enum` member (RFC-0018 §4.8 #4).
    fn reject_pure_enum_payload(&mut self, enum_name: &Ident) {
        let open = self.span();
        if self.at(&TokenKind::LBrace) {
            self.skip_block();
        } else {
            self.bump(); // `(`
            let mut depth = 1usize;
            while depth > 0 {
                match self.kind() {
                    TokenKind::Eof | TokenKind::RBrace => break,
                    TokenKind::LParen => {
                        depth += 1;
                        self.bump();
                    }
                    TokenKind::RParen => {
                        depth -= 1;
                        self.bump();
                    }
                    _ => {
                        self.bump();
                    }
                }
            }
        }
        let payload_span = open.merge(self.prev_span());
        self.report(
            Diagnostic::error("pure `enum` members cannot carry payloads")
                .with_label(payload_span, "payloads are not allowed on `enum` members")
                .with_help(format!(
                    "use `union` for variants with payloads: `union {} {{ ... }}`",
                    enum_name.as_str()
                )),
        );
    }

    /// Reports `pub` on a pure `enum` member (RFC-0018 §4.8 #7), at `pub`.
    fn reject_pub_member(&mut self) {
        let span = self.span();
        self.report(
            Diagnostic::error("members take the visibility of their enum")
                .with_label(span, "a member has no visibility of its own")
                .with_help("remove `pub`; every member of a `pub enum` is public"),
        );
        self.bump(); // `pub`
    }

    /// The `{ ... }` of a `union`, after its `{`: variants separated by
    /// line breaks, commas or both. Returns the span of the closing `}`.
    fn parse_enum_body(&mut self, variants: &mut Vec<VariantDecl>) -> Span {
        loop {
            if matches!(self.kind(), TokenKind::RBrace | TokenKind::Eof) {
                break;
            }
            let before = self.pos();
            self.parse_variant_group(variants);
            if self.pos() == before {
                self.bump();
            }
        }
        self.expect(&TokenKind::RBrace, "`}` to close the union body");
        self.prev_span()
    }

    /// `variant (',' variant)* ','?`, through the end of its line; a `,`
    /// may also end the line.
    fn parse_variant_group(&mut self, variants: &mut Vec<VariantDecl>) {
        loop {
            let Some(variant) = self.parse_variant() else {
                self.skip_stmt_rest();
                return;
            };
            variants.push(variant);
            if !self.eat(&TokenKind::Comma) {
                self.expect_line_break(
                    "a variant declaration",
                    "`,` or a line break between variants",
                );
                return;
            }
            if matches!(self.kind(), TokenKind::RBrace | TokenKind::Eof) {
                return;
            }
        }
    }

    /// One variant: a name, then `(...)` for a payload.
    fn parse_variant(&mut self) -> Option<VariantDecl> {
        if self.at(&TokenKind::Pub) {
            self.reject_pub_variant();
        }
        let name = self.expect_ident("a variant name")?;
        // A `(` or `{` on the next line starts no payload (RFC-0015 §4.4 #3).
        let payload = match self.kind() {
            _ if self.line_start() => VariantPayload::Unit,
            TokenKind::LParen => self.parse_variant_payload(&name),
            TokenKind::LBrace => self.reject_brace_variant(&name),
            _ => VariantPayload::Unit,
        };
        let span = name.span.merge(self.prev_span());
        Some(VariantDecl {
            name,
            payload,
            value: None,
            span,
        })
    }

    /// The `(...)` of a variant: types, or `name: T` fields when the first
    /// item starts `IDENT ':'` (RFC-0008 §4.1 #2).
    fn parse_variant_payload(&mut self, name: &Ident) -> VariantPayload {
        let open = self.span();
        self.bump(); // `(`
        if self.eat(&TokenKind::RParen) {
            let parens = open.merge(self.prev_span());
            self.report(
                Diagnostic::error("unit variants do not take parentheses")
                    .with_label(parens, "remove `()`")
                    .with_help(format!("write `{}` without `()`", name.name)),
            );
            return VariantPayload::Unit;
        }
        let named = self.at_named_field();
        let mut types = Vec::new();
        let mut fields = Vec::new();
        loop {
            if matches!(
                self.kind(),
                TokenKind::RParen | TokenKind::RBrace | TokenKind::Eof
            ) {
                break;
            }
            let before = self.pos();
            self.parse_payload_item(named, &mut types, &mut fields);
            if self.pos() == before {
                self.bump();
            }
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect(&TokenKind::RParen, "`)` to close the variant payload");
        if named {
            VariantPayload::Named(fields)
        } else {
            VariantPayload::Tuple(types)
        }
    }

    /// One item of a payload whose first item chose `named` or positional;
    /// an item of the other shape is reported and dropped.
    fn parse_payload_item(
        &mut self,
        named: bool,
        types: &mut Vec<TypeExpr>,
        fields: &mut Vec<VariantField>,
    ) {
        if self.at(&TokenKind::Pub) {
            self.reject_pub_variant();
        }
        let is_named = self.at_named_field();
        if is_named != named {
            let span = self.span();
            self.report(
                Diagnostic::error("cannot mix positional and named fields in a variant")
                    .with_label(span, "every field must be positional, or every one named"),
            );
        }
        if is_named {
            let field = self.parse_variant_field();
            if let (true, Some(field)) = (named, field) {
                fields.push(field);
            }
        } else {
            let ty = self.parse_type();
            if !named {
                types.push(ty);
            }
        }
    }

    /// `name: T` inside a payload, at `name`; a default value is reported.
    fn parse_variant_field(&mut self) -> Option<VariantField> {
        let start = self.span();
        let name = self.expect_ident("a field name")?;
        self.expect(&TokenKind::Colon, "`:` after the field name");
        let ty = self.parse_type();
        if self.at(&TokenKind::Eq) {
            let eq = self.span();
            self.bump(); // `=`
            let value = self.parse_expr();
            self.report(
                Diagnostic::error("union variant fields cannot have default values")
                    .with_label(eq.merge(value.span), "remove the default value"),
            );
        }
        let span = self.span_from(start);
        Some(VariantField { name, ty, span })
    }

    /// Whether the current payload item is `name: T`, past a stray `pub`;
    /// `enum:` and `union:` count, so `expect_ident` reports the keyword once.
    fn at_named_field(&self) -> bool {
        let at = usize::from(self.at(&TokenKind::Pub));
        matches!(
            self.kind_at(at),
            TokenKind::Ident(_) | TokenKind::Enum | TokenKind::Union
        ) && self.kind_at(at + 1) == &TokenKind::Colon
    }

    /// Reports a Rust-style `Name { field: T }` variant, at `{`, and reads
    /// its fields as if they were written in parentheses; `Name {}` reads as
    /// the unit variant it stands for.
    fn reject_brace_variant(&mut self, name: &Ident) -> VariantPayload {
        let open = self.span();
        self.bump(); // `{`
        let mut fields = Vec::new();
        let empty = self.at(&TokenKind::RBrace);
        while matches!(
            self.kind(),
            TokenKind::Ident(_) | TokenKind::Enum | TokenKind::Union
        ) && self.kind_at(1) == &TokenKind::Colon
        {
            let Some(field) = self.parse_variant_field() else {
                break;
            };
            fields.push(field);
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        let (label, help) = if empty {
            (
                "a unit variant takes no braces",
                format!("write `{}` without `{{}}`", name.name),
            )
        } else {
            let mut written: Vec<String> = fields
                .iter()
                .map(|f| format!("{}: {}", f.name.name, written_type(&f.ty)))
                .collect();
            if written.is_empty() {
                written.push("field: T".to_string());
            }
            let help = format!(
                "use parentheses for named fields: `{}({})`",
                name.name,
                written.join(", ")
            );
            ("named fields go in parentheses", help)
        };
        self.report(
            Diagnostic::error("brace-style union variants are not supported")
                .with_label(open, label)
                .with_help(help),
        );
        // Whatever the fields did not cover, up to the closing `}`.
        self.skip_remaining_braces();
        if empty {
            VariantPayload::Unit
        } else {
            VariantPayload::Named(fields)
        }
    }

    /// Reports `pub` on a variant or a payload field (RFC-0008 §4.1 #3), at
    /// `pub`, and skips it.
    fn reject_pub_variant(&mut self) {
        let span = self.span();
        self.report(
            Diagnostic::error("variants take the visibility of their union")
                .with_label(span, "a variant has no visibility of its own")
                .with_help("remove `pub`; every variant of a `pub union` is public"),
        );
        self.bump(); // `pub`
    }
}

/// A type as it would be written, for a suggestion: `list<int>`,
/// `int | None`.
fn written_type(ty: &TypeExpr) -> String {
    match &ty.kind {
        TypeExprKind::Named { name, args } if args.is_empty() => name.text(),
        TypeExprKind::Named { name, args } => {
            let args: Vec<String> = args.iter().map(written_type).collect();
            format!("{name}<{}>", args.join(", "))
        }
        TypeExprKind::Union(members) => {
            let members: Vec<String> = members.iter().map(written_type).collect();
            members.join(" | ")
        }
        TypeExprKind::None => "None".to_string(),
        TypeExprKind::Error => "_".to_string(),
    }
}
