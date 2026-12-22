//! `import` declarations, `pub`, and the dotted paths both are written with
//! (RFC-0005 §4.1).
//!
//! The parser only reads what is written: whether an import path names a
//! module or an item of one is decided by the loader from the file layout,
//! and whether a `pub` item may be used somewhere is decided by sema.

use typhoon_ast::{ImportDecl, ImportKind, Item, Path};
use typhoon_diag::{Diagnostic, Span};
use typhoon_lexer::TokenKind;

use crate::parser::Parser;

/// One top-level declaration of a module.
pub(crate) enum TopDecl {
    /// `import path [as name]`.
    Import(ImportDecl),
    /// Any other declaration.
    Item(Item),
}

impl Parser<'_> {
    /// Parses one top-level declaration, an `import` or an item, recovering
    /// to the next declaration on error.
    pub(crate) fn parse_top_decl(&mut self) -> Option<TopDecl> {
        match self.kind() {
            TokenKind::Import => self.parse_import_decl().map(TopDecl::Import),
            TokenKind::Pub if matches!(self.kind_at(1), TokenKind::Import) => {
                let span = self.span();
                self.report(
                    Diagnostic::error("re-exports are not supported")
                        .with_label(span, "an `import` binds a name for this module only")
                        .with_help(
                            "import the item from the module that declares it, or wrap it in \
                             a `pub fn` of this module",
                        ),
                );
                self.bump(); // `pub`
                self.parse_import_decl().map(TopDecl::Import)
            }
            TokenKind::From => {
                self.reject_from();
                None
            }
            _ => self.parse_item().map(TopDecl::Item),
        }
    }

    /// Reports an `import` written after the first item, which RFC-0005
    /// §4.1 #3 still processes.
    pub(crate) fn import_after_item(&mut self, import: Span, first_item: Span) {
        self.report(
            Diagnostic::error("imports must come before other declarations")
                .with_label(import, "this `import` follows a declaration")
                .with_secondary(
                    first_item.shrink_to_start(),
                    "the first declaration is here",
                )
                .with_help("move every `import` to the top of the file"),
        );
    }

    /// `import path [as name]`, at `import`.
    fn parse_import_decl(&mut self) -> Option<ImportDecl> {
        let start = self.span();
        self.bump(); // `import`
        if self.at(&TokenKind::Dot) {
            let span = self.span();
            self.report(
                Diagnostic::error("relative imports are not supported")
                    .with_label(span, "a path cannot start with `.`")
                    .with_help("write the path from the root, the directory of the entry file"),
            );
            self.skip_stmt_rest();
            return None;
        }
        let errors = self.diag_count();
        // A path that needed recovery, `import enum` (RFC-0008 §4.1 #1), is
        // not followed.
        let Some(path) = self
            .parse_import_path()
            .filter(|_| self.diag_count() == errors)
        else {
            self.skip_stmt_rest();
            return None;
        };
        let alias = if self.eat(&TokenKind::As) {
            let Some(alias) = self.expect_ident("a name after `as`") else {
                self.skip_stmt_rest();
                return None;
            };
            Some(alias)
        } else {
            None
        };
        let span = self.span_from(start);
        if self.at(&TokenKind::Comma) {
            let comma = self.span();
            self.report(
                Diagnostic::error("an `import` declaration takes one path")
                    .with_label(comma, "a second path starts here")
                    .with_help("write one `import` per line"),
            );
            self.skip_stmt_rest();
        } else {
            self.expect_terminator("an `import` declaration");
        }
        Some(ImportDecl {
            path,
            alias,
            kind: ImportKind::Unresolved,
            span,
        })
    }

    /// `a.b.c` after `import`; reports a wildcard `a.*`.
    fn parse_import_path(&mut self) -> Option<Path> {
        let mut segments = vec![self.expect_ident("a module name after `import`")?];
        while self.at(&TokenKind::Dot) {
            self.bump(); // `.`
            if self.at(&TokenKind::Star) {
                let span = self.span();
                self.report(
                    Diagnostic::error("wildcard imports are not supported")
                        .with_label(span, "every imported name is written out")
                        .with_help("import the module, or each item"),
                );
                return None;
            }
            segments.push(self.expect_ident("a name after `.`")?);
        }
        Some(Path::new(segments))
    }

    /// `name ('.' name)*` where a trait bound or an `impl` header names a
    /// trait or a struct, possibly qualified: `geo.Shape`.
    pub(crate) fn parse_path(&mut self, what: &str) -> Option<Path> {
        let mut segments = vec![self.expect_ident(what)?];
        while self.at(&TokenKind::Dot) && matches!(self.kind_at(1), TokenKind::Ident(_)) {
            self.bump(); // `.`
            segments.push(self.expect_ident(what)?);
        }
        Some(Path::new(segments))
    }

    /// Reports `from path import name, ...` (RFC-0005 §4.1 #3), with help
    /// built from what was written, and skips the line.
    pub(crate) fn reject_from(&mut self) {
        let start = self.span();
        self.bump(); // `from`
        let path = self.speculate(|p| {
            let mut segments = vec![p.expect_quiet_ident()?];
            while p.eat(&TokenKind::Dot) {
                segments.push(p.expect_quiet_ident()?);
            }
            Some(Path::new(segments))
        });
        let first = match path {
            Some(_) if self.eat(&TokenKind::Import) => self.speculate(|p| p.expect_quiet_ident()),
            _ => None,
        };
        while !matches!(
            self.kind(),
            TokenKind::Semi | TokenKind::RBrace | TokenKind::Eof
        ) && !self.line_start()
        {
            self.bump();
        }
        let span = start.merge(self.prev_span());
        let help = match (&path, &first) {
            (Some(path), Some(name)) => format!(
                "write `import {path}.{name}`, or `import {path}` and use `{}.{name}`",
                path.last().as_str(),
                name = name.as_str()
            ),
            (Some(path), None) => format!("write `import {path}`, or `import {path}.Name`"),
            _ => "write `import path.Name` for each name".to_string(),
        };
        self.report(
            Diagnostic::error("`from ... import` is not supported")
                .with_label(span, "typhoon has one import form, `import path [as name]`")
                .with_help(help),
        );
        self.eat(&TokenKind::Semi);
    }

    /// An identifier, or `None` without a diagnostic.
    fn expect_quiet_ident(&mut self) -> Option<typhoon_ast::Ident> {
        let TokenKind::Ident(name) = self.kind().clone() else {
            return None;
        };
        let span = self.span();
        self.bump();
        Some(typhoon_ast::Ident::new(name, span))
    }

    /// `pub fn`, `pub struct`, `pub enum`, `pub trait` or `pub const` at the
    /// top level, at `pub`; reports `pub` where no visibility applies.
    pub(crate) fn parse_pub_item(&mut self) -> Option<Item> {
        let start = self.span();
        self.bump(); // `pub`
        match self.kind() {
            TokenKind::Fn => {
                let mut decl = self.parse_fn_decl(true)?;
                decl.is_pub = true;
                decl.span = start.merge(decl.span);
                Some(Item::Fn(decl))
            }
            TokenKind::Struct => {
                let mut decl = self.parse_struct_decl(Vec::new(), Some(start))?;
                decl.is_pub = true;
                Some(Item::Struct(decl))
            }
            TokenKind::Union => {
                let mut decl = self.parse_enum_decl(Vec::new(), Some(start))?;
                decl.is_pub = true;
                Some(Item::Enum(decl))
            }
            TokenKind::Enum => {
                let mut decl = self.parse_pure_enum_decl(Vec::new(), Some(start))?;
                decl.is_pub = true;
                Some(Item::Enum(decl))
            }
            TokenKind::Trait => {
                let mut decl = self.parse_trait_decl()?;
                decl.is_pub = true;
                decl.span = start.merge(decl.span);
                Some(Item::Trait(decl))
            }
            TokenKind::Const => {
                self.bump(); // `const`
                let mut decl = self.parse_const_decl(start)?;
                decl.is_pub = true;
                Some(Item::Const(decl))
            }
            TokenKind::Extern => {
                let mut decl = self.parse_extern_decl(Vec::new(), Some(start))?;
                decl.is_pub = true;
                Some(Item::Extern(decl))
            }
            TokenKind::Impl => {
                self.report(
                    Diagnostic::error("an `impl` block has no visibility")
                        .with_label(start, "remove this `pub`")
                        .with_help("mark individual methods `pub`"),
                );
                self.parse_impl_decl().map(Item::Impl)
            }
            TokenKind::At => {
                self.report(
                    Diagnostic::error("attributes come before `pub`")
                        .with_label(start, "`pub` written before the attribute")
                        .with_help("write `@derive(...)` on its own line above `pub struct`"),
                );
                let item = self.parse_item();
                match item {
                    Some(Item::Struct(mut decl)) => {
                        decl.is_pub = true;
                        Some(Item::Struct(decl))
                    }
                    Some(Item::Enum(mut decl)) => {
                        decl.is_pub = true;
                        Some(Item::Enum(decl))
                    }
                    Some(Item::Extern(mut decl)) => {
                        decl.is_pub = true;
                        Some(Item::Extern(decl))
                    }
                    other => other,
                }
            }
            _ => {
                self.expected("`fn`, `struct`, `union`, `enum`, `trait` or `const` after `pub`");
                self.sync_to_item();
                None
            }
        }
    }

    /// Reports `pub` on a method of a trait or of an `impl Trait for S`
    /// block, at `pub`, and skips it.
    pub(crate) fn reject_pub_trait_method(&mut self) {
        let span = self.span();
        self.report(
            Diagnostic::error("trait methods take the visibility of their trait")
                .with_label(span, "remove this `pub`")
                .with_help("make the trait `pub` to expose its methods"),
        );
        self.bump(); // `pub`
    }

    /// Reports `pub` on a struct field, at `pub`, and skips it.
    pub(crate) fn reject_pub_field(&mut self) {
        let span = self.span();
        self.report(
            Diagnostic::error("fields take the visibility of their struct")
                .with_label(span, "a field has no visibility of its own")
                .with_help("remove `pub`; every field of a `pub struct` is public"),
        );
        self.bump(); // `pub`
    }

    /// Reports `pub` inside a function body, at `pub`, and skips it.
    pub(crate) fn reject_pub_in_body(&mut self) {
        let span = self.span();
        self.report(
            Diagnostic::error("`pub` cannot be used inside a function body")
                .with_label(span, "a local has no visibility")
                .with_help("remove `pub`"),
        );
        self.bump(); // `pub`
    }
}
