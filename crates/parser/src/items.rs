//! Top-level declarations: `fn`, `struct`, `impl`, `trait` and `const`
//! (DESIGN 3.2, 3.3, 3.8, 3.11; RFC-0001, RFC-0003); `enum` is in
//! `enum_decl.rs`.

use typhoon_ast::{
    Block, ConstDecl, Field, FnDecl, Ident, ImplDecl, Item, LinkAttr, Param, Path, StructDecl,
    TraitDecl, TraitMethod, TypeExpr, TypeExprKind,
};
use typhoon_diag::{Diagnostic, Span};
use typhoon_lexer::TokenKind;

use crate::parser::Parser;

impl Parser<'_> {
    /// Parses one top-level declaration, recovering to the next item on error.
    pub(crate) fn parse_item(&mut self) -> Option<Item> {
        match self.kind() {
            TokenKind::Fn => self.parse_fn_decl(true).map(Item::Fn),
            TokenKind::Struct => self.parse_struct_decl(Vec::new(), None).map(Item::Struct),
            TokenKind::Enum => self.parse_enum_decl(Vec::new(), None).map(Item::Enum),
            TokenKind::Impl => self.parse_impl_decl().map(Item::Impl),
            TokenKind::Trait => self.parse_trait_decl().map(Item::Trait),
            TokenKind::Const => {
                let start = self.span();
                self.bump(); // `const`
                self.parse_const_decl(start).map(Item::Const)
            }
            TokenKind::Extern => self.parse_extern_decl(Vec::new(), None).map(Item::Extern),
            TokenKind::Let => {
                let span = self.span();
                self.report(
                    Diagnostic::error("top-level `let` declarations are not allowed")
                        .with_label(span, "a `let` outside of a function")
                        .with_help(
                            "declare a compile-time constant with `const NAME: T = ...` \
                             or move `let` inside `fn main() {}`",
                        ),
                );
                self.bump();
                self.sync_to_item();
                None
            }
            TokenKind::At => self.parse_attributed_item(),
            TokenKind::Pub => self.parse_pub_item(),
            TokenKind::Ident(name) if name == "def" => {
                let span = self.span();
                self.report(
                    Diagnostic::error("unknown keyword `def`")
                        .with_label(span, "`def` is not a typhoon keyword")
                        .with_help("use `fn` to declare a function"),
                );
                self.bump();
                self.sync_to_item();
                None
            }
            // `class Name ...`; a lone `class` stays an ordinary name.
            TokenKind::Ident(name)
                if name == "class" && matches!(self.kind_at(1), TokenKind::Ident(_)) =>
            {
                self.report_retired_class();
                self.bump();
                self.sync_to_item();
                None
            }
            TokenKind::Elif => {
                self.report_retired_elif();
                self.bump();
                self.sync_to_item();
                None
            }
            TokenKind::Pass => {
                self.report_retired_pass();
                self.bump();
                self.sync_to_item();
                None
            }
            // RFC-0003 §4.6 #4: the constant form before `const`.
            TokenKind::Ident(name) if matches!(self.kind_at(1), TokenKind::Colon) => {
                let name = name.clone();
                let span = self.span();
                self.report(
                    Diagnostic::error(format!(
                        "expected `const` before top-level constant `{name}`"
                    ))
                    .with_label(span, "a constant without `const`")
                    .with_help(format!("write `const {name}: T = ...`")),
                );
                self.parse_const_decl(span).map(Item::Const)
            }
            // An `import` after `pub @derive(...)`, or `from`: the module
            // loop handles both at the start of a declaration.
            TokenKind::Import | TokenKind::From => {
                let span = self.span();
                self.report(
                    Diagnostic::error("expected a declaration after the attribute")
                        .with_label(span, "an attribute applies to a `struct`"),
                );
                self.sync_to_item();
                None
            }
            TokenKind::Try | TokenKind::Except | TokenKind::Finally | TokenKind::Raise => {
                self.unsupported_keyword();
                None
            }
            TokenKind::Case => {
                self.report_case();
                self.sync_to_item();
                None
            }
            _ => self.reject_top_level_stmt(),
        }
    }

    /// Reports a statement at the top level, at its first token, and skips
    /// to the next declaration.
    fn reject_top_level_stmt(&mut self) -> Option<Item> {
        let span = self.span();
        self.report(
            Diagnostic::error("top-level statements are not allowed")
                .with_label(
                    span,
                    "only `fn`, `struct`, `enum`, `impl`, `trait` and `const` \
                     declarations may appear here",
                )
                .with_help("put code in `fn main() {}`"),
        );
        self.bump();
        self.sync_to_item();
        None
    }

    /// `fn name<T>(params) -> ret { ... }`.
    pub(crate) fn parse_fn_decl(&mut self, top_level: bool) -> Option<FnDecl> {
        let start = self.span();
        self.bump(); // `fn`
        let Some(name) = self.expect_ident("a function name") else {
            if top_level {
                self.sync_to_item();
            } else {
                self.recover_from_stray_header();
            }
            return None;
        };
        let generics = self.parse_generic_params();
        let params = self.parse_params();
        let ret = if self.eat(&TokenKind::Arrow) {
            self.skip_newlines();
            Some(self.parse_type())
        } else {
            None
        };
        let (body, opened) = self.parse_body_checked("the function header", top_level);
        if opened {
            self.expect_stmt_end("the function body");
        }
        let span = start.merge(body.span);
        Some(FnDecl {
            is_pub: false,
            name,
            generics,
            params,
            ret,
            body,
            span,
        })
    }

    /// `(a: int, b: float = 1.0)`, or `(self, ...)` for a method.
    fn parse_params(&mut self) -> Vec<Param> {
        let mut params = Vec::new();
        if !self.expect(&TokenKind::LParen, "`(` after the function name") {
            return params;
        }
        let mut p = self.enter_expr_delim();
        loop {
            if matches!(
                p.kind(),
                TokenKind::RParen
                    | TokenKind::LBrace
                    | TokenKind::RBrace
                    | TokenKind::Arrow
                    | TokenKind::Eof
            ) {
                break;
            }
            let before = p.pos();
            if let Some(param) = p.parse_param() {
                params.push(param);
            }
            if p.pos() == before {
                p.bump();
            }
            if !p.eat(&TokenKind::Comma) {
                break;
            }
        }
        p.expect(&TokenKind::RParen, "`)`");
        params
    }

    fn parse_param(&mut self) -> Option<Param> {
        let start = self.span();
        let mut_span = self.span();
        let mutable = self.eat(&TokenKind::Mut);
        let name = self.expect_ident("a parameter name")?;
        // DESIGN 3.8: the `self` receiver carries no type annotation.
        let is_self = name.name == "self" && !self.at(&TokenKind::Colon);
        if is_self && mutable {
            // RFC-0003 §4.3 #2: `self` of a heap struct is never rebound.
            self.report(
                Diagnostic::error("`self` cannot be marked `mut`")
                    .with_label(mut_span, "remove this `mut`")
                    .with_help(
                        "heap struct fields can be modified through `self` directly; \
                         to rebind a local copy, use `let mut cur = self`",
                    ),
            );
        }
        let ty = if is_self {
            None
        } else if self.expect(&TokenKind::Colon, "`:` after the parameter name") {
            Some(self.parse_type())
        } else {
            self.report(
                Diagnostic::error(format!("parameter `{}` needs a type annotation", name.name))
                    .with_label(name.span, "add `: T` here")
                    .with_note("parameter types are always explicit, see DESIGN.md section 3.2"),
            );
            None
        };
        let default = if self.eat(&TokenKind::Eq) {
            Some(self.parse_expr())
        } else {
            None
        };
        Some(Param {
            name,
            ty,
            default,
            is_self,
            mutable: mutable && !is_self,
            span: self.span_from(start),
        })
    }

    /// `NAME: T = value` at the top level, after `const` (or where `const`
    /// is missing); `start` is where the declaration began.
    pub(crate) fn parse_const_decl(&mut self, start: Span) -> Option<ConstDecl> {
        let name = self.expect_ident("a constant name")?;
        self.expect(&TokenKind::Colon, "`:` after the constant name");
        self.skip_newlines();
        let ty = self.parse_type();
        if !self.expect(&TokenKind::Eq, "`=` after the constant type") {
            self.sync_to_item();
            return None;
        }
        self.skip_newlines();
        let value = self.parse_expr();
        let span = self.span_from(start);
        self.expect_terminator("a constant declaration");
        Some(ConstDecl {
            is_pub: false,
            name,
            ty,
            value,
            span,
        })
    }

    /// The `@derive(...)` or `@link(...)` line(s) above an item, then the item.
    /// `@derive` applies to a `struct` (RFC-0001) or an `enum` (RFC-0008) and
    /// `@link` applies to an `extern` block (RFC-0007).
    fn parse_attributed_item(&mut self) -> Option<Item> {
        let start = self.span();
        let (derives, first_derive, links) = self.parse_item_attributes();
        // RFC-0005 §4.1, RFC-0007 §4.1: attributes come before `pub`.
        let is_pub = self.at(&TokenKind::Pub)
            && matches!(
                self.kind_at(1),
                TokenKind::Struct | TokenKind::Enum | TokenKind::Extern
            );
        if is_pub {
            self.bump(); // `pub`
        }
        if matches!(self.kind(), TokenKind::Struct | TokenKind::Enum) {
            if let Some(first_link) = links.first() {
                self.report(
                    Diagnostic::error("`@link(...)` can only be applied to an `extern` block")
                        .with_label(self.span(), "expected `extern` here")
                        .with_secondary(first_link.span, "attribute written here"),
                );
            }
            if self.at(&TokenKind::Enum) {
                return self.parse_enum_decl(derives, Some(start)).map(|mut decl| {
                    decl.is_pub = is_pub;
                    Item::Enum(decl)
                });
            }
            return self
                .parse_struct_decl(derives, Some(start))
                .map(|mut decl| {
                    decl.is_pub = is_pub;
                    Item::Struct(decl)
                });
        }
        if self.at(&TokenKind::Extern) {
            if let Some(first) = first_derive {
                self.report(
                    Diagnostic::error(
                        "`@derive(...)` can only be applied to a `struct` or `enum`, \
                         found `extern`",
                    )
                    .with_label(self.span(), "expected `struct` or `enum` here")
                    .with_secondary(first, "attribute written here"),
                );
            }
            return self.parse_extern_decl(links, Some(start)).map(|mut decl| {
                decl.is_pub = is_pub;
                Item::Extern(decl)
            });
        }
        self.report_misplaced_attrs(first_derive, &links);
        if self.at_eof() {
            return None;
        }
        self.parse_item()
    }

    /// Parses one or more leading `@...` attribute lines before a declaration.
    fn parse_item_attributes(&mut self) -> (Vec<Ident>, Option<Span>, Vec<LinkAttr>) {
        let mut derives: Vec<Ident> = Vec::new();
        let mut first_derive: Option<Span> = None;
        let mut links = Vec::new();
        while self.at(&TokenKind::At) {
            let attr_start = self.span();
            self.bump(); // `@`
            let TokenKind::Ident(name) = self.kind().clone() else {
                self.expected("an attribute name after `@`");
                self.sync_to_newline();
                self.skip_newlines();
                continue;
            };
            let attr = attr_start.merge(self.span());
            match name.as_str() {
                "derive" => {
                    if let Some(list) = self.parse_derive_attr_body(attr_start) {
                        let span = attr_start.merge(self.prev_span());
                        match first_derive {
                            Some(first) => self.report(
                                Diagnostic::error("only one `@derive(...)` may precede a struct")
                                    .with_label(span, "second `@derive` attribute")
                                    .with_secondary(first, "first `@derive` attribute")
                                    .with_help("list every trait in a single `@derive(...)`"),
                            ),
                            None => first_derive = Some(span),
                        }
                        derives.extend(list);
                    }
                }
                "link" => {
                    if let Some(link) = self.parse_link_attr(attr_start) {
                        links.push(link);
                    }
                }
                _ => {
                    self.report(
                        Diagnostic::error(format!("unknown attribute `@{name}`"))
                            .with_label(attr, "not a typhoon attribute")
                            .with_help(
                                "attributes are `@derive(...)` above a `struct` and \
                                 `@link(\"...\")` above an `extern` block",
                            ),
                    );
                    self.sync_to_newline();
                }
            }
            self.skip_newlines();
        }
        (derives, first_derive, links)
    }

    /// Reports `@derive` / `@link` attributes that precede neither `struct`,
    /// `enum` nor `extern`.
    fn report_misplaced_attrs(&mut self, first_derive: Option<Span>, links: &[LinkAttr]) {
        if let Some(first) = first_derive {
            let span = self.error_span();
            let found = self.kind().describe();
            self.report(
                Diagnostic::error(format!(
                    "`@derive(...)` can only be applied to a `struct` or `enum`, found {found}"
                ))
                .with_label(span, "expected `struct` or `enum` here")
                .with_secondary(first, "attribute written here"),
            );
        }
        if let Some(first_link) = links.first() {
            let span = self.error_span();
            self.report(
                Diagnostic::error("`@link(...)` can only be applied to an `extern` block")
                    .with_label(span, "expected `extern` here")
                    .with_secondary(first_link.span, "attribute written here"),
            );
        }
    }

    /// `derive(A, B)` through the end of its line, after `@` was consumed and
    /// `derive` was recognized.
    fn parse_derive_attr_body(&mut self, at: Span) -> Option<Vec<Ident>> {
        self.bump(); // `derive`
        if !self.at(&TokenKind::LParen) {
            self.expected("`(` after `@derive`");
            self.sync_to_newline();
            return None;
        }
        let list = self.parse_paren_ident_list("a trait name");
        if list.is_empty() {
            self.report(
                Diagnostic::error("`@derive()` lists no traits")
                    .with_label(at.merge(self.prev_span()), "nothing to derive")
                    .with_help("name the traits to derive, e.g. `@derive(Eq, Repr)`, or remove it"),
            );
        }
        match self.kind() {
            TokenKind::Newline => {}
            // `@derive(Eq) struct P {}`: report, then parse the item anyway.
            TokenKind::Struct | TokenKind::Enum => {
                let span = self.span();
                let item = self.kind().describe();
                self.report(
                    Diagnostic::error("`@derive(...)` must be on a line of its own")
                        .with_label(span, format!("start a new line before {item}")),
                );
            }
            _ => {
                self.expected("end of line after `@derive(...)`");
                self.sync_to_newline();
            }
        }
        Some(list)
    }

    /// `struct Name<T> { fields }` (RFC-0001), with the traits of the
    /// `@derive(...)` line above it, which starts at `attr_start`.
    pub(crate) fn parse_struct_decl(
        &mut self,
        derives: Vec<Ident>,
        attr_start: Option<Span>,
    ) -> Option<StructDecl> {
        let start = attr_start.unwrap_or_else(|| self.span());
        self.bump(); // `struct`
        let Some(name) = self.expect_ident("a struct name") else {
            self.sync_to_item();
            return None;
        };
        let generics = self.parse_generic_params();
        if self.at(&TokenKind::LParen) {
            // The old `class C(T1, T2):` trait list.
            let list_start = self.span();
            self.parse_paren_ident_list("a trait name");
            self.report(
                Diagnostic::error("a `struct` header does not take a trait or base-class list")
                    .with_label(list_start.merge(self.prev_span()), "remove this list")
                    .with_help(format!(
                        "use `@derive(...)` for derivable traits or `impl Trait for {} {{ ... }}` \
                         for trait implementations",
                        name.as_str()
                    )),
            );
        }
        if !self.expect_lbrace("the struct header", true) {
            return Some(StructDecl {
                derives,
                is_pub: false,
                name,
                generics,
                fields: Vec::new(),
                span: start.merge(self.prev_span()),
            });
        }
        let mut fields = Vec::new();
        let end = self.parse_struct_body(&name, &mut fields);
        self.expect_stmt_end("the struct body");
        Some(StructDecl {
            derives,
            is_pub: false,
            name,
            generics,
            fields,
            span: start.merge(end),
        })
    }

    /// The `{ ... }` of `struct name`, after its `{`: the fields go into
    /// `fields`. Returns the span of the closing `}`.
    fn parse_struct_body(&mut self, name: &Ident, fields: &mut Vec<Field>) -> Span {
        let mut p = self.enter_block_delim();
        loop {
            p.skip_newlines();
            if matches!(p.kind(), TokenKind::RBrace | TokenKind::Eof) {
                break;
            }
            let before = p.pos();
            match p.kind() {
                TokenKind::Pub
                    if matches!(p.kind_at(1), TokenKind::Ident(_))
                        && matches!(p.kind_at(2), TokenKind::Colon) =>
                {
                    p.reject_pub_field();
                    p.parse_field_group(fields);
                }
                TokenKind::Pub if matches!(p.kind_at(1), TokenKind::Fn) => {
                    p.bump(); // `pub`
                    p.reject_method_in_struct(name);
                }
                TokenKind::Fn => p.reject_method_in_struct(name),
                TokenKind::Pass => {
                    p.report_retired_pass();
                    p.bump();
                    p.expect_terminator("`pass`");
                }
                // `enum: T` is reported by the field parser (RFC-0008 §4.1 #1).
                TokenKind::Ident(_) | TokenKind::Enum
                    if matches!(p.kind_at(1), TokenKind::Colon) =>
                {
                    p.parse_field_group(fields);
                }
                _ => {
                    let span = p.span();
                    p.report(
                        Diagnostic::error("expected a field declaration")
                            .with_label(span, "not a field (`name: T`)")
                            .with_help("a struct body contains only fields"),
                    );
                    p.recover_from_stray_header();
                }
            }
            if p.pos() == before {
                p.bump();
            }
        }
        p.expect(&TokenKind::RBrace, "`}` to close the struct body");
        p.prev_span()
    }

    /// Reports a `fn` inside a struct body and skips it (RFC-0001: methods
    /// live in `impl` blocks).
    fn reject_method_in_struct(&mut self, name: &Ident) {
        let span = self.span();
        self.report(
            Diagnostic::error("methods cannot be declared inside a `struct` body")
                .with_label(span, "a `fn` inside a struct body")
                .with_help(format!(
                    "move methods into an `impl {} {{ ... }}` block",
                    name.as_str()
                )),
        );
        self.recover_from_stray_header();
    }

    /// Parses one or more comma-separated field declarations inside a struct
    /// body: `field_decl (',' NEWLINE* field_decl)* ','?`.
    pub(crate) fn parse_field_group(&mut self, fields: &mut Vec<Field>) {
        loop {
            let before = self.pos();
            if let Some(field) = self.parse_field() {
                fields.push(field);
            }
            if self.eat(&TokenKind::Comma) {
                if self.at(&TokenKind::Newline) {
                    self.skip_newlines();
                    if matches!(self.kind(), TokenKind::Ident(_))
                        && matches!(self.kind_at(1), TokenKind::Colon)
                    {
                        continue;
                    }
                    break;
                }
                // A `fn` after the comma is explained by the body loop.
                if matches!(
                    self.kind(),
                    TokenKind::RBrace | TokenKind::Eof | TokenKind::Fn
                ) {
                    break;
                }
                if self.pos() == before {
                    self.bump();
                }
                continue;
            }
            self.expect_stmt_end("a field declaration");
            break;
        }
    }

    /// `(A, B)`: a parenthesized list of names, as in `@derive(Eq, Hash)`.
    fn parse_paren_ident_list(&mut self, what: &str) -> Vec<Ident> {
        let mut names = Vec::new();
        self.bump(); // `(`
        let closed = {
            let mut p = self.enter_expr_delim();
            loop {
                if matches!(
                    p.kind(),
                    TokenKind::RParen | TokenKind::LBrace | TokenKind::RBrace | TokenKind::Eof
                ) {
                    break;
                }
                let before = p.pos();
                if let Some(name) = p.expect_ident(what) {
                    names.push(name);
                } else if p.pos() == before {
                    p.bump();
                }
                if !p.eat(&TokenKind::Comma) {
                    break;
                }
            }
            p.expect(&TokenKind::RParen, "`)`")
        };
        if !closed {
            // Skip the rest of a malformed list so the line still parses.
            while !matches!(
                self.kind(),
                TokenKind::LBrace | TokenKind::RBrace | TokenKind::Newline | TokenKind::Eof
            ) {
                self.bump();
            }
        }
        names
    }

    /// `impl<T> Name<T> { ... }` or `impl<T> Trait for Name<T> { ... }`
    /// (RFC-0001). Traits take no type parameters, so a trait impl is told
    /// apart by `Ident for` right after the generic parameters.
    pub(crate) fn parse_impl_decl(&mut self) -> Option<ImplDecl> {
        let start = self.span();
        self.bump(); // `impl`
        let generics = self.parse_generic_params();
        let Some((trait_name, target_name, target_args)) = self.parse_impl_header() else {
            self.sync_to_item();
            return None;
        };
        let header = if trait_name.is_some() {
            "the `impl ... for` header"
        } else {
            "the `impl` header"
        };
        let mut decl = ImplDecl {
            generics,
            trait_name,
            target_name,
            target_args,
            methods: Vec::new(),
            span: start,
        };
        if !self.expect_lbrace(header, true) {
            decl.span = start.merge(self.prev_span());
            return Some(decl);
        }
        let end = self.parse_impl_body(&mut decl);
        self.expect_stmt_end("the impl block");
        decl.span = start.merge(end);
        Some(decl)
    }

    /// The rest of an `impl` header after its generic parameters,
    /// `[Trait for] Name<args>`: the trait, the target and its arguments.
    /// Both names may be qualified, `impl geo.Shape for Square` (RFC-0005
    /// §4.1 #3): a path is read first, and it names the trait exactly when
    /// `for` follows it.
    fn parse_impl_header(&mut self) -> Option<(Option<Path>, Path, Vec<TypeExpr>)> {
        let (name, args) = self.parse_impl_target()?;
        if !self.at(&TokenKind::For) {
            return Some((None, name, args));
        }
        if let Some(last) = args.last() {
            // `impl<T> Into<T> for Foo`: a trait with type arguments.
            self.report(
                Diagnostic::error("generic traits are not supported")
                    .with_label(
                        name.span().merge(last.span),
                        "a trait takes no type parameters",
                    )
                    .with_note("see DESIGN.md section 3.11"),
            );
        }
        self.bump(); // `for`
        let (target_name, target_args) = self.parse_impl_target()?;
        Some((Some(name), target_name, target_args))
    }

    /// The `{ ... }` of an `impl` block, after its `{`: the methods go into
    /// `decl`. Returns the span of the closing `}`.
    fn parse_impl_body(&mut self, decl: &mut ImplDecl) -> Span {
        let mut p = self.enter_block_delim();
        loop {
            p.skip_newlines();
            if matches!(p.kind(), TokenKind::RBrace | TokenKind::Eof) {
                break;
            }
            let before = p.pos();
            match p.kind() {
                // RFC-0005 §4.1: only an inherent `impl` takes `pub fn`.
                TokenKind::Pub if matches!(p.kind_at(1), TokenKind::Fn) => {
                    let is_pub = decl.trait_name.is_none();
                    let start = p.span();
                    if is_pub {
                        p.bump(); // `pub`
                    } else {
                        p.reject_pub_trait_method();
                    }
                    if let Some(mut method) = p.parse_fn_decl(false) {
                        if is_pub {
                            method.is_pub = true;
                            method.span = start.merge(method.span);
                        }
                        decl.methods.push(method);
                    }
                }
                TokenKind::Fn => {
                    if let Some(method) = p.parse_fn_decl(false) {
                        decl.methods.push(method);
                    }
                }
                TokenKind::Pass => {
                    p.report_retired_pass();
                    p.bump();
                    p.expect_terminator("`pass`");
                }
                TokenKind::Ident(_) if matches!(p.kind_at(1), TokenKind::Colon) => {
                    let span = p.span();
                    p.report(
                        Diagnostic::error("fields cannot be declared in an `impl` block")
                            .with_label(span, "a field declaration")
                            .with_help(format!(
                                "declare fields in `struct {} {{ ... }}`",
                                decl.target_name
                            )),
                    );
                    p.recover_from_stray_header();
                }
                _ => {
                    let span = p.span();
                    p.report(
                        Diagnostic::error("expected a method declaration")
                            .with_label(span, "an `impl` block contains only `fn` declarations"),
                    );
                    p.recover_from_stray_header();
                }
            }
            if p.pos() == before {
                p.bump();
            }
        }
        p.expect(&TokenKind::RBrace, "`}` to close the impl block");
        p.prev_span()
    }

    /// `Name` or `Name<A, B>`, possibly qualified: the target of an `impl`,
    /// or its trait when `for` follows.
    fn parse_impl_target(&mut self) -> Option<(Path, Vec<TypeExpr>)> {
        let ty = self.parse_type();
        match ty.kind {
            TypeExprKind::Named { name, args } => Some((name, args)),
            // `parse_type` already reported a missing type.
            TypeExprKind::Error => None,
            _ => {
                self.report(
                    Diagnostic::error("expected a struct name")
                        .with_label(ty.span, "an `impl` block is for a struct")
                        .with_help("write `impl Name { ... }` or `impl Trait for Name { ... }`"),
                );
                None
            }
        }
    }

    /// `trait Name { ... }` plus its body of method signatures (DESIGN 3.11).
    /// A method whose header is followed on the same line by `{` is a default
    /// implementation; one ending at the line or `}` is required.
    pub(crate) fn parse_trait_decl(&mut self) -> Option<TraitDecl> {
        let start = self.span();
        self.bump(); // `trait`
        let Some(name) = self.expect_ident("a trait name") else {
            self.sync_to_item();
            return None;
        };
        if self.at(&TokenKind::Lt) {
            let span = self.span();
            self.report(
                Diagnostic::error("generic traits are not supported")
                    .with_label(span, "a trait takes no type parameters")
                    .with_note("see DESIGN.md section 3.11"),
            );
            self.parse_generic_params();
        }
        if !self.expect_lbrace("the trait header", true) {
            return Some(TraitDecl {
                is_pub: false,
                name,
                methods: Vec::new(),
                span: start.merge(self.prev_span()),
            });
        }
        let mut methods = Vec::new();
        let end = {
            let mut p = self.enter_block_delim();
            loop {
                p.skip_newlines();
                if matches!(p.kind(), TokenKind::RBrace | TokenKind::Eof) {
                    break;
                }
                let before = p.pos();
                match p.kind() {
                    TokenKind::Pub if matches!(p.kind_at(1), TokenKind::Fn) => {
                        p.reject_pub_trait_method();
                        if let Some(method) = p.parse_trait_method() {
                            methods.push(method);
                        }
                    }
                    TokenKind::Fn => {
                        if let Some(method) = p.parse_trait_method() {
                            methods.push(method);
                        }
                    }
                    TokenKind::Pass => {
                        p.report_retired_pass();
                        p.bump();
                        p.expect_terminator("`pass`");
                    }
                    _ => {
                        let span = p.span();
                        p.report(
                            Diagnostic::error("expected a method declaration")
                                .with_label(span, "a trait contains only `fn` signatures")
                                .with_help("traits have no fields; declare them on the structs"),
                        );
                        p.recover_from_stray_header();
                    }
                }
                if p.pos() == before {
                    p.bump();
                }
            }
            p.expect(&TokenKind::RBrace, "`}` to close the trait body");
            p.prev_span()
        };
        self.expect_stmt_end("the trait body");
        Some(TraitDecl {
            is_pub: false,
            name,
            methods,
            span: start.merge(end),
        })
    }

    /// One `fn` inside a trait: a signature, with or without a default body.
    fn parse_trait_method(&mut self) -> Option<TraitMethod> {
        let start = self.span();
        self.bump(); // `fn`
        let Some(name) = self.expect_ident("a method name") else {
            self.recover_from_stray_header();
            return None;
        };
        let generics = self.parse_generic_params();
        let params = self.parse_params();
        let ret = if self.eat(&TokenKind::Arrow) {
            self.skip_newlines();
            Some(self.parse_type())
        } else {
            None
        };
        let has_default_body = self.at(&TokenKind::LBrace)
            || self.at(&TokenKind::Colon)
            || (self.at(&TokenKind::Newline) && matches!(self.kind_at(1), TokenKind::LBrace));
        if has_default_body {
            let (body, opened) = self.parse_body_checked("the method header", false);
            if opened {
                self.expect_stmt_end("the method body");
            }
            let span = start.merge(body.span);
            return Some(TraitMethod {
                decl: FnDecl {
                    is_pub: false,
                    name,
                    generics,
                    params,
                    ret,
                    body,
                    span,
                },
                has_body: true,
            });
        }
        let span = self.span_from(start);
        self.expect_terminator("a required method signature");
        // RFC-0003 §4.3 #2: `mut` only matters to a body.
        for param in params.iter().filter(|p| p.mutable) {
            self.report(
                Diagnostic::error(format!(
                    "the parameter `{}` of a required method cannot be `mut`",
                    param.name.as_str()
                ))
                .with_label(param.span, "`mut` in a signature without a body")
                .with_help(
                    "remove `mut` from the trait signature; implementations may mark \
                     local parameters `mut` independently",
                ),
            );
        }
        Some(TraitMethod {
            decl: FnDecl {
                is_pub: false,
                name,
                generics,
                params,
                ret,
                body: Block {
                    stmts: Vec::new(),
                    span,
                },
                span,
            },
            has_body: false,
        })
    }

    fn parse_field(&mut self) -> Option<Field> {
        let start = self.span();
        let name = self.expect_ident("a field name")?;
        self.expect(&TokenKind::Colon, "`:` after the field name");
        self.skip_newlines();
        let ty = self.parse_type();
        let default = if self.eat(&TokenKind::Eq) {
            self.skip_newlines();
            Some(self.parse_expr())
        } else {
            None
        };
        let span = self.span_from(start);
        Some(Field {
            name,
            ty,
            default,
            span,
        })
    }
}
