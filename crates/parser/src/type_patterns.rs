//! The type patterns of `const match T` arms (RFC-0016 §4.2 #2, §4.4 #2).
//!
//! ```text
//! type_pattern ::= '_' | 'struct' | 'union' | 'enum' | 'tuple'
//!                | 'list' '<' type_pat_arg '>' | 'set' '<' type_pat_arg '>'
//!                | 'dict' '<' type_pat_arg ',' type_pat_arg '>'
//!                | 'Result' '<' type_pat_arg ',' type_pat_arg '>'
//!                | type_pat_arg '|' 'None' | concrete_type_expr
//! type_pat_arg ::= '_' | IDENT | concrete_type_expr
//! ```
//!
//! Patterns are one level deep: a constructor pattern takes `type_pat_arg`s
//! only, and so does `| None`. A plain name is a fresh binder only as a
//! `type_pat_arg`, and only when it is no built-in type; at the top of an
//! arm, `User` is the type `User`, and inside a constructor pattern,
//! `User | None` is the type `User | None`.

use typhoon_ast::{Ident, TypePattern, TypePatternKind};
use typhoon_lexer::TokenKind;

use crate::parser::Parser;

/// The built-in types a plain name in a `type_pat_arg` stands for instead
/// of a binder (`None` is a keyword).
const BUILTIN_TYPES: [&str; 6] = ["int", "float", "bool", "str", "bytes", "c_ptr"];

impl Parser<'_> {
    /// One type pattern, at its first token.
    pub(crate) fn parse_type_pattern(&mut self) -> TypePattern {
        let start = self.span();
        let shape = match self.kind() {
            TokenKind::Struct => Some(TypePatternKind::Struct),
            TokenKind::Union => Some(TypePatternKind::Union),
            TokenKind::Enum => Some(TypePatternKind::Enum),
            // Not `tuple<int, str>`, nor a module named `tuple`.
            TokenKind::Ident(name)
                if name == "tuple"
                    && !matches!(self.kind_at(1), TokenKind::Lt | TokenKind::Dot) =>
            {
                Some(TypePatternKind::Tuple)
            }
            _ => None,
        };
        if let Some(kind) = shape {
            self.bump();
            return TypePattern::new(kind, start);
        }
        if self.at_ctor_pattern() {
            // `list<E> | None` is the concrete `list<E>`, made optional; a
            // broken constructor pattern was reported, whatever follows it.
            let cp = self.checkpoint();
            let pattern = self.parse_ctor_pattern();
            if matches!(pattern.kind, TypePatternKind::Error)
                || self.diag_count() != cp.diag_count()
                || !self.at(&TokenKind::Pipe)
            {
                return pattern;
            }
            self.rewind(cp);
        }
        let first = self.parse_type_pat_arg(true);
        if !self.at(&TokenKind::Pipe) || matches!(first.kind, TypePatternKind::Error) {
            return first;
        }
        self.bump(); // `|`
        if !self.eat(&TokenKind::None) {
            let span = self.expected_with_help(
                "`None` after `|` in a type pattern",
                "an optional type is matched with `P | None`",
            );
            return TypePattern::new(TypePatternKind::Error, start.merge(span));
        }
        let span = start.merge(self.prev_span());
        TypePattern::new(TypePatternKind::Optional(Box::new(first)), span)
    }

    /// Whether a constructor pattern starts here: `list`, `set`, `dict` or
    /// `Result`, then `<`.
    fn at_ctor_pattern(&self) -> bool {
        matches!(
            self.kind().ident_name(),
            Some("list" | "set" | "dict" | "Result")
        ) && self.kind_at(1) == &TokenKind::Lt
    }

    /// `list<P>`, `set<P>`, `dict<P1, P2>` or `Result<P1, P2>`, at the name.
    fn parse_ctor_pattern(&mut self) -> TypePattern {
        let start = self.span();
        let kind = self.parse_ctor_args().unwrap_or(TypePatternKind::Error);
        TypePattern::new(kind, self.span_from(start))
    }

    /// The name and the `<...>` of a constructor pattern; `None` after
    /// reporting a broken one, once.
    fn parse_ctor_args(&mut self) -> Option<TypePatternKind> {
        let name = self.kind().ident_name().unwrap_or_default().to_string();
        self.bump(); // the name
        self.bump(); // `<`
        let first = Box::new(self.parse_ctor_arg()?);
        let kind = match name.as_str() {
            "list" => TypePatternKind::List(first),
            "set" => TypePatternKind::Set(first),
            _ => {
                if !self.eat(&TokenKind::Comma) {
                    self.expected_in_ctor("`,` between the type arguments");
                    return None;
                }
                let second = Box::new(self.parse_ctor_arg()?);
                if name == "Result" {
                    TypePatternKind::Result(first, second)
                } else {
                    TypePatternKind::Dict(first, second)
                }
            }
        };
        if !self.eat_type_args_close() {
            self.expected_in_ctor("`>` to close the type pattern");
            return None;
        }
        Some(kind)
    }

    /// A `type_pat_arg` of a constructor pattern; `None` when it is broken,
    /// which was reported.
    fn parse_ctor_arg(&mut self) -> Option<TypePattern> {
        let arg = self.parse_type_pat_arg(false);
        (!matches!(arg.kind, TypePatternKind::Error)).then_some(arg)
    }

    /// Reports a missing `what` in a constructor pattern. A `|` there makes
    /// an argument a second level, as in `list<_ | None>`, which type
    /// patterns do not have.
    fn expected_in_ctor(&mut self, what: &str) {
        if self.at(&TokenKind::Pipe) {
            self.expected_with_help(
                what,
                "a type pattern is one level deep: bind the type argument, as in `list<E>`, and \
                 match it with a nested `const match E { ... }`",
            );
        } else {
            self.expected(what);
        }
    }

    /// A `type_pat_arg`: `_`, a binder, or a concrete type. A plain name is
    /// a binder at the `top` of an arm only before `| None`, and inside a
    /// constructor pattern unless a `|` follows it: `list<User | None>`
    /// holds the concrete `User | None`.
    fn parse_type_pat_arg(&mut self, top: bool) -> TypePattern {
        let span = self.span();
        let (name, next) = match (self.kind(), self.kind_at(1)) {
            (TokenKind::Ident(name), next) => (name.clone(), next.clone()),
            _ => return self.parse_concrete_pattern(top),
        };
        if name == "_" {
            self.bump();
            return TypePattern::new(TypePatternKind::Wildcard, span);
        }
        let plain = !matches!(next, TokenKind::Dot | TokenKind::Lt)
            && !BUILTIN_TYPES.contains(&name.as_str());
        if !plain || (next == TokenKind::Pipe) != top {
            return self.parse_concrete_pattern(top);
        }
        self.bump();
        TypePattern::new(TypePatternKind::Binder(Ident::new(name, span)), span)
    }

    /// A concrete type: at the `top` of an arm one without `|`, which makes
    /// the `P | None` pattern there, and inside a constructor pattern any
    /// type, `int | None` too.
    fn parse_concrete_pattern(&mut self, top: bool) -> TypePattern {
        let start = self.span();
        let cp = self.checkpoint();
        let ty = if top {
            self.try_parse_type_atom()
        } else {
            self.try_parse_type()
        };
        match ty {
            Some(ty) => TypePattern::new(TypePatternKind::Type(ty), self.span_from(start)),
            None => {
                self.rewind(cp);
                self.expected("a type pattern");
                TypePattern::new(TypePatternKind::Error, start)
            }
        }
    }
}
