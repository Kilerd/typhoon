//! The syntax tree: pure data, every node carries a [`Span`].

mod enums;
mod patterns;

use std::fmt;

use typhoon_diag::{FileId, Span};

pub use enums::{EnumDecl, VariantDecl, VariantField, VariantPayload};
pub use patterns::{MatchArm, Pattern, PatternKind, VariantPatArgs};

use crate::ops::{BinOp, BoolOp, CmpOp, UnaryOp, Variant};

/// An identifier together with the span it was written at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ident {
    /// The identifier text.
    pub name: String,
    /// Where it was written.
    pub span: Span,
}

impl Ident {
    /// Creates an identifier.
    pub fn new(name: impl Into<String>, span: Span) -> Ident {
        Ident {
            name: name.into(),
            span,
        }
    }

    /// The identifier text.
    pub fn as_str(&self) -> &str {
        &self.name
    }
}

/// A dotted name, e.g. `geo.shapes.Circle` (RFC-0005 §4.1): the path of an
/// `import`, or a possibly qualified type, trait bound or `impl` header.
///
/// A path is never empty; a plain name is a path of one segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Path {
    /// The segments, in source order; at least one.
    pub segments: Vec<Ident>,
}

impl Path {
    /// A path of the given segments.
    ///
    /// # Panics
    ///
    /// Panics if `segments` is empty: every path names something.
    pub fn new(segments: Vec<Ident>) -> Path {
        assert!(!segments.is_empty(), "a path has at least one segment");
        Path { segments }
    }

    /// The first segment, `geo` in `geo.Point`.
    pub fn first(&self) -> &Ident {
        &self.segments[0]
    }

    /// The last segment, `Point` in `geo.Point`.
    pub fn last(&self) -> &Ident {
        &self.segments[self.segments.len() - 1]
    }

    /// The only segment of a plain name, `None` for a qualified path.
    pub fn as_ident(&self) -> Option<&Ident> {
        match self.segments.as_slice() {
            [only] => Some(only),
            _ => None,
        }
    }

    /// Whether this is the plain name `name`.
    pub fn is(&self, name: &str) -> bool {
        self.as_ident().is_some_and(|ident| ident.as_str() == name)
    }

    /// Span from the first segment to the last.
    pub fn span(&self) -> Span {
        self.first().span.merge(self.last().span)
    }

    /// The segments joined by `.`, as written: `geo.shapes.Circle`.
    pub fn text(&self) -> String {
        self.to_string()
    }
}

impl From<Ident> for Path {
    fn from(ident: Ident) -> Path {
        Path {
            segments: vec![ident],
        }
    }
}

impl fmt::Display for Path {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, segment) in self.segments.iter().enumerate() {
            if index > 0 {
                f.write_str(".")?;
            }
            f.write_str(&segment.name)?;
        }
        Ok(())
    }
}

/// A whole source file.
#[derive(Debug, Clone, PartialEq)]
pub struct Module {
    /// The `import` declarations, in source order (RFC-0005 §4.1).
    pub imports: Vec<ImportDecl>,
    /// The top-level declarations, in source order.
    pub items: Vec<Item>,
    /// The span of the whole file.
    pub span: Span,
}

/// One module of a program, as the loader hands it to sema (RFC-0005 §4.2,
/// §4.6): its syntax tree, where it came from, and what the loader learned
/// about the files around it.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedModule {
    /// The dotted module path, `geo.shapes` for `<root>/geo/shapes.ty`; for
    /// the entry module, the stem of the entry file.
    pub path: String,
    /// Whether this is the entry module, the one whose `main` runs and whose
    /// symbols keep their bare names (RFC-0005 §4.2 #9, §4.6 #3).
    pub is_entry: bool,
    /// Whether this module is a compiler-embedded source `std` module
    /// (RFC-0012 §4.2 #7).
    pub is_std: bool,
    /// Whether this module is restricted to the native target
    /// (`Targets::NativeOnly`, RFC-0012 §4.2 #7, §4.6 #1). Always `false` for
    /// user modules.
    pub native_only: bool,
    /// The file the module was parsed from.
    pub file: FileId,
    /// The syntax tree, with the [`ImportKind`] of every import resolved.
    pub module: Module,
    /// The stems of the module files directly below this module,
    /// `["shapes"]` for `geo` when `<root>/geo/shapes.ty` exists. Sema uses
    /// them to suggest an import for `geo.shapes.Circle`.
    pub submodules: Vec<String>,
}

/// What an `import` path names, which only the file layout can tell
/// (RFC-0005 §4.2 #4). The parser leaves it [`ImportKind::Unresolved`]; the
/// loader records the answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ImportKind {
    /// Not yet looked up, or the path names nothing.
    #[default]
    Unresolved,
    /// The path names a module file: `import geo.shapes`.
    Module,
    /// The path names an item of the module named by all but its last
    /// segment: `import geo.shapes.Circle`.
    Item,
    /// The path begins with `std` and names a virtual standard library module
    /// or item (RFC-0006 §4.7 #1); `sema` resolves it from the built-in table.
    Std,
}

/// `import path [as name]` (RFC-0005 §4.1).
#[derive(Debug, Clone, PartialEq)]
pub struct ImportDecl {
    /// The imported path.
    pub path: Path,
    /// The name after `as`, when written.
    pub alias: Option<Ident>,
    /// Whether the path names a module or an item; set by the loader.
    pub kind: ImportKind,
    /// Span from `import` to the end of the declaration.
    pub span: Span,
}

impl ImportDecl {
    /// The name the declaration binds: the alias, or the last segment.
    pub fn binding(&self) -> &Ident {
        self.alias.as_ref().unwrap_or_else(|| self.path.last())
    }
}

/// A top-level declaration. DESIGN 3.3: only declarations may appear at the
/// top level, never statements.
#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    /// `fn name(...) -> T { ... }`
    Fn(FnDecl),
    /// `@derive(...) struct Name { ... }` (RFC-0001)
    Struct(StructDecl),
    /// `@derive(...) enum Name { ... }` (RFC-0008)
    Enum(EnumDecl),
    /// `impl Name { ... }` or `impl Trait for Name { ... }` (RFC-0001)
    Impl(ImplDecl),
    /// `const NAME: T = value` (RFC-0003)
    Const(ConstDecl),
    /// `trait Name { ... }` (DESIGN 3.11)
    Trait(TraitDecl),
    /// `@link(...) extern Name { ... }` (RFC-0007)
    Extern(ExternDecl),
}

impl Item {
    /// The span of the whole declaration.
    pub fn span(&self) -> Span {
        match self {
            Item::Fn(d) => d.span,
            Item::Struct(d) => d.span,
            Item::Enum(d) => d.span,
            Item::Impl(d) => d.span,
            Item::Const(d) => d.span,
            Item::Trait(d) => d.span,
            Item::Extern(d) => d.span,
        }
    }

    /// The declared name. An `impl` block declares no name of its own; for
    /// it this is the name of the struct it targets.
    pub fn name(&self) -> &Ident {
        match self {
            Item::Fn(d) => &d.name,
            Item::Struct(d) => &d.name,
            Item::Enum(d) => &d.name,
            Item::Impl(d) => d.target_name.last(),
            Item::Const(d) => &d.name,
            Item::Trait(d) => &d.name,
            Item::Extern(d) => &d.name,
        }
    }
}

/// One generic parameter, e.g. the `T` of `fn max<T>(...)` or the
/// `T: Eq + Hash` of `fn f<T: Eq + Hash>(...)` (DESIGN 3.9, 3.11).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenericParam {
    /// The parameter name.
    pub name: Ident,
    /// The trait bounds after `:`, empty for an unbounded parameter; each
    /// one possibly qualified, `geo.Shape` (RFC-0005).
    pub bounds: Vec<Path>,
    /// Span of the parameter, including its bounds.
    pub span: Span,
}

/// One function parameter.
///
/// `self` is represented as a `Param` with [`Param::is_self`] set and
/// [`Param::ty`] `None` (DESIGN 3.8: `self` is never annotated). A non-`self`
/// parameter with `ty == None` only occurs after a syntax error; the parser has
/// already reported it.
#[derive(Debug, Clone, PartialEq)]
pub struct Param {
    /// The parameter name.
    pub name: Ident,
    /// The declared type, `None` for `self` (or after an error).
    pub ty: Option<TypeExpr>,
    /// The default value, if any. Must be a constant expression (checked by sema).
    pub default: Option<Expr>,
    /// Whether this parameter is the `self` receiver of a method.
    pub is_self: bool,
    /// Whether it was written `mut x: T`, which lets the body assign it
    /// (RFC-0003). It is not part of the function's signature.
    pub mutable: bool,
    /// Span of the whole parameter, including type and default.
    pub span: Span,
}

/// A function or method declaration.
#[derive(Debug, Clone, PartialEq)]
pub struct FnDecl {
    /// Whether it was declared `pub`: a top-level function, or a function of
    /// an inherent `impl` (RFC-0005 §4.4).
    pub is_pub: bool,
    /// The function name.
    pub name: Ident,
    /// Generic parameters, empty for a non-generic function.
    pub generics: Vec<GenericParam>,
    /// Parameters in declaration order.
    pub params: Vec<Param>,
    /// The declared return type; `None` means the function returns unit.
    pub ret: Option<TypeExpr>,
    /// The function body.
    pub body: Block,
    /// Span from the `fn` keyword to the end of the body.
    pub span: Span,
}

impl FnDecl {
    /// Whether the first parameter is `self`, i.e. this is a method.
    pub fn is_method(&self) -> bool {
        self.params.first().is_some_and(|p| p.is_self)
    }
}

/// A struct field declaration, e.g. `x: float` or `count: int = 0`.
#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    /// The field name.
    pub name: Ident,
    /// The declared type; fields are always annotated.
    pub ty: TypeExpr,
    /// The default value used by the generated keyword constructor.
    pub default: Option<Expr>,
    /// Span of the field declaration.
    pub span: Span,
}

/// A `struct` declaration (RFC-0001, DESIGN 3.8): a named record of typed
/// fields. Its behavior lives in separate [`ImplDecl`] blocks.
#[derive(Debug, Clone, PartialEq)]
pub struct StructDecl {
    /// The traits of the `@derive(...)` line above the struct, in source
    /// order; empty when there is none. Whether each one is derivable is for
    /// sema to say.
    pub derives: Vec<Ident>,
    /// Whether it was declared `pub`, which exposes the type, its keyword
    /// constructor and every field (RFC-0005 §4.4).
    pub is_pub: bool,
    /// The struct name.
    pub name: Ident,
    /// Generic parameters, empty for a non-generic struct.
    pub generics: Vec<GenericParam>,
    /// Fields, in declaration order.
    pub fields: Vec<Field>,
    /// Span from the `@derive` attribute (or the `struct` keyword when there
    /// is none) to the closing `}`.
    pub span: Span,
}

/// An `impl` block (RFC-0001): `impl<T> Name<T> { ... }` adds methods and
/// associated functions to a struct, `impl<T> Trait for Name<T> { ... }`
/// implements a trait for it.
#[derive(Debug, Clone, PartialEq)]
pub struct ImplDecl {
    /// The `impl<...>` type parameters, empty when there are none.
    pub generics: Vec<GenericParam>,
    /// The trait after `impl` in `impl Trait for Name`; `None` for an
    /// inherent `impl Name`. Possibly qualified, `geo.Shape` (RFC-0005).
    pub trait_name: Option<Path>,
    /// The struct the block is for, possibly qualified: `geo.Circle`.
    pub target_name: Path,
    /// The type arguments written on the target, `[T]` in `impl<T> Stack<T>`.
    pub target_args: Vec<TypeExpr>,
    /// The functions of the block, in source order. One whose first parameter
    /// is `self` is a method, any other one an associated function.
    pub methods: Vec<FnDecl>,
    /// Span from the `impl` keyword to the closing `}`.
    pub span: Span,
}

impl ImplDecl {
    /// The span of the header, from `impl` to the end of the target, e.g.
    /// `impl<T> Shape for Box<T>`.
    pub fn header_span(&self) -> Span {
        let end = self
            .target_args
            .last()
            .map_or(self.target_name.span(), |arg| arg.span);
        Span::new(
            self.span.file,
            self.span.start,
            end.end.max(self.span.start),
        )
    }
}

/// One method of a trait: a signature, plus a default body when one was
/// written (DESIGN 3.11).
#[derive(Debug, Clone, PartialEq)]
pub struct TraitMethod {
    /// The signature; `decl.body` is empty when there is no default body.
    pub decl: FnDecl,
    /// Whether a default body was written. A method without one is required.
    pub has_body: bool,
}

/// A `trait` declaration (DESIGN 3.11): a set of method signatures, some with
/// default bodies. Traits have no fields.
#[derive(Debug, Clone, PartialEq)]
pub struct TraitDecl {
    /// Whether it was declared `pub`; its methods take its visibility
    /// (RFC-0005 §4.4).
    pub is_pub: bool,
    /// The trait name.
    pub name: Ident,
    /// The methods, in declaration order.
    pub methods: Vec<TraitMethod>,
    /// Span from the `trait` keyword to the end of the body.
    pub span: Span,
}

/// A top-level constant, e.g. `const PI: float = 3.14159` (RFC-0003).
#[derive(Debug, Clone, PartialEq)]
pub struct ConstDecl {
    /// Whether it was declared `pub` (RFC-0005 §4.4).
    pub is_pub: bool,
    /// The constant name.
    pub name: Ident,
    /// Its declared type; constants are always annotated (DESIGN 3.3).
    pub ty: TypeExpr,
    /// The initializer, which must be a constant expression (checked by sema).
    pub value: Expr,
    /// Span of the whole declaration.
    pub span: Span,
}

/// One `@link("...")` attribute above an `extern` block (RFC-0007 §4.1, §4.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkAttr {
    /// The link input string inside the quotes.
    pub value: String,
    /// Span of the whole `@link("...")` attribute.
    pub span: Span,
}

/// One C function signature inside an `extern` block (RFC-0007 §4.1).
#[derive(Debug, Clone, PartialEq)]
pub struct ExternFn {
    /// The C symbol name.
    pub name: Ident,
    /// Positional parameters as `(name, type)` in declaration order.
    pub params: Vec<(Ident, TypeExpr)>,
    /// Optional return type; `None` means C `void`.
    pub ret: Option<TypeExpr>,
    /// Span from `fn` to the end of the signature.
    pub span: Span,
}

/// A named `extern` block declaring C functions (RFC-0007 §4.1).
#[derive(Debug, Clone, PartialEq)]
pub struct ExternDecl {
    /// Whether the block and all of its functions are `pub`.
    pub is_pub: bool,
    /// Span of the `extern` keyword itself.
    pub keyword_span: Span,
    /// The block name, used to qualify calls (`libc.strlen(s)`).
    pub name: Ident,
    /// `@link(...)` attributes above the block, in source order.
    pub links: Vec<LinkAttr>,
    /// Declared C function signatures, in source order.
    pub fns: Vec<ExternFn>,
    /// Span from the first `@link` (or `pub` / `extern`) to the closing `}`.
    pub span: Span,
}

/// A brace-delimited block of statements, possibly ending in a tail
/// expression that is its value (RFC-0015 §4.5 #1).
#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    /// The statements of the block.
    pub stmts: Vec<Stmt>,
    /// The last expression of the block when no `;` follows it: the block's
    /// value.
    pub tail: Option<Box<Expr>>,
    /// Whether the block ends in an `if` or `match` statement without a `;`
    /// after it, which stays the last element of `stmts`; whether that
    /// statement is the block's value is for sema to say (RFC-0015 §4.6 #2,
    /// §4.7 #2).
    pub open_end: bool,
    /// Span covering the block body.
    pub span: Span,
}

impl Block {
    /// A block of `stmts` without a tail.
    pub fn new(stmts: Vec<Stmt>, span: Span) -> Block {
        Block {
            stmts,
            tail: None,
            open_end: false,
            span,
        }
    }

    /// Whether the block has a value tail, decided from the syntax alone
    /// (RFC-0015 §4.6 #2): a tail expression, or an open end whose last `if`
    /// has a branch, or whose last `match` an arm, with a value tail.
    pub fn has_value_tail(&self) -> bool {
        if self.tail.is_some() {
            return true;
        }
        match self.stmts.last().filter(|_| self.open_end).map(|s| &s.kind) {
            Some(StmtKind::If {
                then, elifs, else_, ..
            }) => {
                then.has_value_tail()
                    || elifs.iter().any(|elif| elif.body.has_value_tail())
                    || else_.as_ref().is_some_and(Block::has_value_tail)
            }
            Some(StmtKind::Match { arms, .. }) => arms.iter().any(|arm| arm.body.has_value_tail()),
            _ => false,
        }
    }
}

/// A statement: a [`StmtKind`] plus its span.
#[derive(Debug, Clone, PartialEq)]
pub struct Stmt {
    /// What kind of statement this is.
    pub kind: StmtKind,
    /// Span of the statement, excluding its terminating `;`.
    pub span: Span,
    /// Span of the `;` that ends the statement, when one does.
    pub semi: Option<Span>,
}

impl Stmt {
    /// A statement without a `;` after it.
    pub fn new(kind: StmtKind, span: Span) -> Stmt {
        Stmt {
            kind,
            span,
            semi: None,
        }
    }
}

/// The `elif cond:` arm of an `if` statement.
#[derive(Debug, Clone, PartialEq)]
pub struct ElifBranch {
    /// The condition.
    pub cond: Expr,
    /// The body.
    pub body: Block,
    /// Span from `elif` to the end of the body.
    pub span: Span,
}

/// The kinds of statement typhoon has (DESIGN 3.4, 3.5; RFC-0011).
#[derive(Debug, Clone, PartialEq)]
pub enum StmtKind {
    /// An expression evaluated for its effect, e.g. `print(x)`.
    Expr(Expr),
    /// `target = value`. `target` is a `Name`, `Attribute` or `Index`.
    Assign {
        /// The assignment target.
        target: Expr,
        /// The assigned value.
        value: Expr,
    },
    /// `target op= value` (RFC-0011). `target` is a `Name`, `Attribute`, or
    /// `Index` (never a tuple unpacking target).
    AugAssign {
        /// The assignment target.
        target: Expr,
        /// The underlying binary operator.
        op: BinOp,
        /// Span of the compound operator token (`+=`, `//=`, ...).
        op_span: Span,
        /// The right-hand operand.
        value: Expr,
    },
    /// `let [mut] x [: T] [= value]` or `let (a, mut b) [: T] = value`
    /// (RFC-0003). A single name has a type, a value or both; a tuple pattern
    /// always has a value (both checked by the parser).
    Let {
        /// The bound name or names.
        pattern: LetPattern,
        /// The declared type, if written.
        ty: Option<TypeExpr>,
        /// The initializer; `None` for a deferred `let x: T`.
        value: Option<Expr>,
    },
    /// `return` or `return value`.
    Return(Option<Expr>),
    /// `if` / `else if` / `else`.
    If {
        /// The `if` condition.
        cond: Expr,
        /// The `if` body.
        then: Block,
        /// Zero or more `else if` arms.
        elifs: Vec<ElifBranch>,
        /// The optional `else` body.
        else_: Option<Block>,
    },
    /// `while cond { ... }`.
    While {
        /// The loop condition.
        cond: Expr,
        /// The loop body.
        body: Block,
    },
    /// `for [mut] var in iter { ... }`.
    For {
        /// The loop variable.
        var: Ident,
        /// Whether it was written `for mut var`, which lets the body assign
        /// it (RFC-0003).
        mutable: bool,
        /// The iterated expression.
        iter: Expr,
        /// The loop body.
        body: Block,
    },
    /// `break`.
    Break,
    /// `continue`.
    Continue,
    /// `match subject { pattern => { ... } ... }` (RFC-0008 §4.4).
    Match {
        /// The matched expression, evaluated once.
        subject: Expr,
        /// The arms, tested in source order.
        arms: Vec<MatchArm>,
        /// Span of the `match` keyword, where exhaustiveness errors point.
        span: Span,
    },
}

/// One name bound by a `let`, with its own `mut` (RFC-0003).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LetElem {
    /// The bound name.
    pub name: Ident,
    /// Whether it was written `mut name`.
    pub mutable: bool,
}

/// What a `let` binds (RFC-0003 §4.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LetPattern {
    /// `let [mut] x`.
    Single(LetElem),
    /// `let (a, mut b)` or the 1-tuple `let (a,)`. Nested patterns and `_`
    /// are not part of the language.
    Tuple(Vec<LetElem>),
}

impl LetPattern {
    /// The bound names, in source order.
    pub fn elems(&self) -> &[LetElem] {
        match self {
            LetPattern::Single(elem) => std::slice::from_ref(elem),
            LetPattern::Tuple(elems) => elems,
        }
    }
}

/// One part of an f-string.
#[derive(Debug, Clone, PartialEq)]
pub enum FStringPart {
    /// Literal text between the `{...}` holes; `{{` and `}}` are already
    /// decoded into single braces.
    Literal {
        /// The literal text.
        value: String,
        /// Span of the text inside the string literal.
        span: Span,
    },
    /// A `{expr}` or `{expr:spec}` hole.
    Expr {
        /// The interpolated expression.
        expr: Box<Expr>,
        /// The raw format spec after `:`, without the colon (DESIGN 3.7).
        spec: Option<String>,
        /// Span of the format spec text, if there is one.
        spec_span: Option<Span>,
        /// Span of the whole hole, including the braces.
        span: Span,
    },
}

/// The parts of an [`ExprKind::AssocCall`], `Stack<int>.empty()`.
#[derive(Debug, Clone, PartialEq)]
pub struct AssocCall {
    /// The struct the function belongs to, possibly qualified:
    /// `collections.Stack` (RFC-0005).
    pub target: Path,
    /// The type arguments written on `target`; never empty.
    pub type_args: Vec<TypeExpr>,
    /// The associated function.
    pub method: Ident,
    /// The arguments, in source order.
    pub args: Vec<Arg>,
}

/// One argument at a call site.
#[derive(Debug, Clone, PartialEq)]
pub struct Arg {
    /// `Some(name)` for a keyword argument `name=value`.
    pub name: Option<Ident>,
    /// The argument expression.
    pub value: Expr,
    /// Span of the whole argument.
    pub span: Span,
}

/// The `op rhs` tail of a comparison, e.g. the `< c` of `a < b < c`.
#[derive(Debug, Clone, PartialEq)]
pub struct CompareTail {
    /// The comparison operator.
    pub op: CmpOp,
    /// Span of the operator itself (`is not` spans both keywords).
    pub op_span: Span,
    /// The right-hand operand.
    pub rhs: Expr,
}

/// One `for` or `if` clause of a comprehension, e.g. the `for x in xs` and
/// `if x > 0` of `[x for x in xs if x > 0]` (DESIGN 3.10).
#[derive(Debug, Clone, PartialEq)]
pub enum CompClause {
    /// `for var in iter`.
    For {
        /// The comprehension variable, scoped to the comprehension.
        var: Ident,
        /// The iterated expression.
        iter: Expr,
        /// Span from `for` to the end of the iterable.
        span: Span,
    },
    /// `if cond`.
    If {
        /// The filter condition.
        cond: Expr,
        /// Span from `if` to the end of the condition.
        span: Span,
    },
}

/// An expression: an [`ExprKind`] plus its span.
#[derive(Debug, Clone, PartialEq)]
pub struct Expr {
    /// What kind of expression this is.
    pub kind: ExprKind,
    /// Span of the expression.
    pub span: Span,
}

impl Expr {
    /// Creates an expression node.
    pub fn new(kind: ExprKind, span: Span) -> Expr {
        Expr { kind, span }
    }

    /// Whether this expression is a valid assignment target
    /// (`Name`, `Attribute`, `Index`, or a non-empty tuple of those, which is
    /// the unpacking form `a, b = ...`).
    pub fn is_assign_target(&self) -> bool {
        if self.is_aug_assign_target() {
            return true;
        }
        matches!(&self.kind, ExprKind::Tuple(items) if !items.is_empty() && items.iter().all(Expr::is_assign_target))
    }

    /// Whether this expression is a valid compound assignment target
    /// (`Name`, `Attribute`, or `Index`; RFC-0011 §4.2).
    pub fn is_aug_assign_target(&self) -> bool {
        matches!(
            self.kind,
            ExprKind::Name(_) | ExprKind::Attribute { .. } | ExprKind::Index { .. }
        )
    }
}

/// The kinds of expression typhoon has (DESIGN 3.6, 3.7).
///
/// Parenthesized expressions do **not** get their own node: `(a + b)` parses to
/// the `Binary` node for `a + b`, with the span of `a + b` (not including the
/// parentheses). `(1, "a")` is a [`ExprKind::Tuple`].
#[derive(Debug, Clone, PartialEq)]
pub enum ExprKind {
    /// An integer literal. Out-of-range literals are reported by the lexer.
    Int(i64),
    /// A float literal.
    Float(f64),
    /// A string literal with escapes already decoded.
    Str(String),
    /// A bytes literal (`b"..."` / `b'...'`, RFC-0009 §4.2).
    Bytes(Vec<u8>),
    /// An f-string literal.
    FString(Vec<FStringPart>),
    /// `True` / `False`.
    Bool(bool),
    /// `None`.
    None,
    /// A variable or function name.
    Name(Ident),
    /// `base.attr`.
    Attribute {
        /// The receiver.
        base: Box<Expr>,
        /// The attribute name.
        attr: Ident,
    },
    /// `callee(args)` or `callee<T>(args)`.
    Call {
        /// The called expression.
        callee: Box<Expr>,
        /// Explicit type arguments, `None` when none were written (DESIGN 3.9).
        type_args: Option<Vec<TypeExpr>>,
        /// The arguments, in source order.
        args: Vec<Arg>,
    },
    /// `Name<T, ...>.method(args)`: an associated function called on an
    /// explicitly instantiated generic struct, e.g. `Stack<int>.empty()`
    /// (RFC-0001). `Point.origin()` and `Stack.empty()`, without type
    /// arguments, stay a [`ExprKind::Call`] of an [`ExprKind::Attribute`].
    /// Boxed so that the rare call does not widen every expression node.
    AssocCall(Box<AssocCall>),
    /// `base[index]`.
    Index {
        /// The indexed expression.
        base: Box<Expr>,
        /// The index expression.
        index: Box<Expr>,
    },
    /// `base[start:stop]`, either bound optional. A step (`a:b:c`) is
    /// rejected by the parser.
    Slice {
        /// The sliced expression.
        base: Box<Expr>,
        /// The first offset, `None` when omitted (`s[:b]`).
        start: Option<Box<Expr>>,
        /// The end offset, `None` when omitted (`s[a:]`).
        stop: Option<Box<Expr>>,
    },
    /// A prefix operator application.
    Unary {
        /// The operator.
        op: UnaryOp,
        /// Span of the operator token.
        op_span: Span,
        /// The operand.
        expr: Box<Expr>,
    },
    /// An arithmetic or bitwise binary operation.
    Binary {
        /// The operator.
        op: BinOp,
        /// Span of the operator token.
        op_span: Span,
        /// Left operand.
        lhs: Box<Expr>,
        /// Right operand.
        rhs: Box<Expr>,
    },
    /// `lhs and rhs` / `lhs or rhs`.
    BoolOp {
        /// The operator.
        op: BoolOp,
        /// Span of the operator token.
        op_span: Span,
        /// Left operand.
        lhs: Box<Expr>,
        /// Right operand.
        rhs: Box<Expr>,
    },
    /// A comparison, possibly chained: `a < b < c` (DESIGN 3.6).
    Compare {
        /// The left-most operand.
        left: Box<Expr>,
        /// One entry per `op rhs` pair; a chain has more than one.
        tail: Vec<CompareTail>,
    },
    /// `[a, b]`.
    List(Vec<Expr>),
    /// `[elem for x in xs if cond ...]`: a list comprehension (DESIGN 3.10).
    /// The first clause is always a `for`.
    ListComp {
        /// The element expression.
        elem: Box<Expr>,
        /// The `for` / `if` clauses, in source order.
        clauses: Vec<CompClause>,
    },
    /// `{k: v}`. An empty `{}` is a dict, not a set (DESIGN 3.7).
    Dict(Vec<(Expr, Expr)>),
    /// `{a, b}`.
    Set(Vec<Expr>),
    /// `{key: value for x in xs if cond ...}`: a dict comprehension
    /// (DESIGN 3.10). The first clause is always a `for`.
    DictComp {
        /// The key expression.
        key: Box<Expr>,
        /// The value expression.
        value: Box<Expr>,
        /// The `for` / `if` clauses, in source order.
        clauses: Vec<CompClause>,
    },
    /// `{elem for x in xs if cond ...}`: a set comprehension (DESIGN 3.10).
    /// The first clause is always a `for`.
    SetComp {
        /// The element expression.
        elem: Box<Expr>,
        /// The `for` / `if` clauses, in source order.
        clauses: Vec<CompClause>,
    },
    /// `(a, b)`.
    Tuple(Vec<Expr>),
    /// `Ok(value)` / `Err(value)`: a `Result` constructor (RFC-0004).
    ResultCtor {
        /// Which variant is built.
        variant: Variant,
        /// The payload.
        value: Box<Expr>,
    },
    /// `value?`: unwraps an `Ok` / non-`None` payload or returns the error
    /// or `None` from the enclosing function (RFC-0004).
    Propagate(Box<Expr>),
    /// `value is Ok`, `value is not Err`: a variant test (RFC-0004).
    IsVariant {
        /// The tested expression.
        value: Box<Expr>,
        /// The variant tested for.
        variant: Variant,
        /// `true` for `is not`.
        negated: bool,
    },
    /// `if c { a } else { b }` used as a value: the whole initializer of a
    /// `let`, the value assigned to a name, the operand of `return`, or a
    /// block's tail (RFC-0015 §4.6 #1). An `if` that starts a statement is a
    /// [`StmtKind::If`] instead.
    If {
        /// The `if` condition.
        cond: Box<Expr>,
        /// The `if` body, boxed like the `else` body to keep [`Expr`] small.
        then: Box<Block>,
        /// Zero or more `else if` arms.
        elifs: Vec<ElifBranch>,
        /// The `else` body, which a value needs.
        else_: Option<Box<Block>>,
    },
    /// `match subject { ... }` used as a value, in the positions of an `if`
    /// expression (RFC-0015 §4.7 #2). A `match` that starts a statement is
    /// a [`StmtKind::Match`] instead.
    Match {
        /// The matched expression, evaluated once.
        subject: Box<Expr>,
        /// The arms, tested in source order.
        arms: Vec<MatchArm>,
        /// Span of the `match` keyword, where exhaustiveness errors point.
        span: Span,
    },
    /// A placeholder produced by parser error recovery. A diagnostic has
    /// already been reported; later phases should ignore these nodes.
    Error,
}

/// A type as written in the source, e.g. `int`, `list<int>`, `int | None`.
#[derive(Debug, Clone, PartialEq)]
pub struct TypeExpr {
    /// What kind of type expression this is.
    pub kind: TypeExprKind,
    /// Span of the type expression.
    pub span: Span,
}

impl TypeExpr {
    /// Creates a type expression node.
    pub fn new(kind: TypeExprKind, span: Span) -> TypeExpr {
        TypeExpr { kind, span }
    }
}

/// The kinds of type expression (DESIGN 3.9, 3.10, 4.1).
#[derive(Debug, Clone, PartialEq)]
pub enum TypeExprKind {
    /// A named type with optional type arguments: `int`, `list<int>`,
    /// `dict<str, list<int>>`, `Stack<T>`, `geo.Point` (RFC-0005).
    Named {
        /// The type name, possibly qualified.
        name: Path,
        /// Type arguments, empty when none were written.
        args: Vec<TypeExpr>,
    },
    /// `A | B | ...`, in practice `T | None` (DESIGN 3.10, M3).
    Union(Vec<TypeExpr>),
    /// The unit type, written `None`.
    None,
    /// A placeholder produced by parser error recovery.
    Error,
}

#[cfg(test)]
mod tests;
