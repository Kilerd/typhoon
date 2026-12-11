//! Name resolution, type checking, definite assignment and return analysis.
//!
//! The checker walks the AST once per function, building the typed
//! [`hir`](crate::hir) as it goes. It never bails out on the first error: every
//! problem is pushed into the [`Diagnostics`] sink and the offending node is
//! replaced by a value of type [`TypeId::ERROR`], which every later rule
//! silently accepts. That keeps one mistake to one diagnostic.

use std::collections::{HashMap, HashSet};

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Diagnostics, Span};

use crate::bindings::{Assigned, Binding, BindingKind, Scopes};
use crate::hir;
use crate::types::{StructId, Type, TypeId, TypeTable};

/// A compile-time constant value: what a top-level constant or a default
/// parameter evaluates to (DESIGN §3.2, §3.3).
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ConstValue {
    Int(i64),
    Float(f64),
    Bool(bool),
    Str(String),
    /// The literal `None`. Only useful as the default of a `C | None` field or
    /// parameter, where [`Checker::coerce`] turns it into a null reference.
    Unit,
}

impl ConstValue {
    pub(crate) fn ty(&self) -> TypeId {
        match self {
            ConstValue::Int(_) => TypeId::INT,
            ConstValue::Float(_) => TypeId::FLOAT,
            ConstValue::Bool(_) => TypeId::BOOL,
            ConstValue::Str(_) => TypeId::STR,
            ConstValue::Unit => TypeId::UNIT,
        }
    }

    /// The literal HIR expression this constant is folded into at every use.
    pub(crate) fn to_expr(&self, span: Span) -> hir::Expr {
        let kind = match self {
            ConstValue::Int(v) => hir::ExprKind::Int(*v),
            ConstValue::Float(v) => hir::ExprKind::Float(*v),
            ConstValue::Bool(v) => hir::ExprKind::Bool(*v),
            ConstValue::Str(v) => hir::ExprKind::Str(v.clone()),
            ConstValue::Unit => hir::ExprKind::Unit,
        };
        hir::Expr {
            kind,
            ty: self.ty(),
            span,
        }
    }
}

/// `a `float`` / `an `int``: the article a type name needs in a sentence.
pub(crate) fn a_type(name: &str) -> String {
    let article = if name.starts_with(['i', 'a', 'e', 'o', 'u']) {
        "an"
    } else {
        "a"
    };
    format!("{article} `{name}`")
}

/// A checked function signature, available before any body is checked so that
/// functions can call each other in any order.
pub(crate) struct FnSig {
    pub(crate) name: String,
    /// The mangled symbol; methods are namespaced by their class.
    pub(crate) symbol: String,
    pub(crate) params: Vec<ParamSig>,
    pub(crate) ret: TypeId,
    pub(crate) name_span: Span,
    /// The struct a method or associated function belongs to, which `Self`
    /// names inside it (DESIGN §3.11); `None` for a free function.
    pub(crate) self_ty: Option<TypeId>,
    /// Whether the first parameter is the `self` receiver: `false` for a
    /// free function and for an associated function (RFC-0001).
    pub(crate) has_receiver: bool,
}

/// One parameter of a [`FnSig`].
pub(crate) struct ParamSig {
    pub(crate) name: String,
    pub(crate) ty: TypeId,
    pub(crate) span: Span,
    pub(crate) default: Option<ConstValue>,
}

/// A top-level constant.
pub(crate) struct ConstEntry {
    pub(crate) value: ConstValue,
    pub(crate) span: Span,
}

/// A declared struct: its id, the type of its instances, and the constant
/// defaults of its fields (one slot per field, in declaration order).
pub(crate) struct StructEntry {
    pub(crate) id: StructId,
    pub(crate) ty: TypeId,
    pub(crate) name_span: Span,
    pub(crate) defaults: Vec<Option<ConstValue>>,
}

/// The checker state: program-wide tables plus the state of the function
/// currently being checked.
pub(crate) struct Checker<'a> {
    pub(crate) diags: &'a mut Diagnostics,
    pub(crate) types: TypeTable,

    pub(crate) sigs: Vec<FnSig>,
    pub(crate) fn_index: HashMap<String, hir::FuncId>,
    pub(crate) consts: HashMap<String, ConstEntry>,
    /// Every struct by name (DESIGN §3.8).
    pub(crate) classes: HashMap<String, StructEntry>,
    /// `(struct, name)` to the function a method or associated function was
    /// lowered into; a method is an ordinary function whose first parameter
    /// is `self`.
    pub(crate) methods: HashMap<(StructId, String), hir::FuncId>,
    /// Names whose declaration was rejected. Reading one is silent: the
    /// diagnostic that killed the declaration is the only one worth having.
    pub(crate) poisoned: std::collections::HashSet<String>,
    /// The state of the function being checked.
    pub(crate) fn_state: FnState,
    /// Generic templates, their instances and the type parameters in scope
    /// (DESIGN §3.9, §4.5).
    pub(crate) generics: crate::generics::Generics,
    /// The middle operands of the comparison chain being checked, keyed by
    /// node address: `None` until the operand is first lowered, then the
    /// expression that re-reads its value (DESIGN §3.6: a middle operand is
    /// evaluated exactly once).
    pub(crate) chain_operands: HashMap<*const ast::Expr, Option<hir::Expr>>,
    /// Greater than zero while a constant expression is checked that a
    /// short-circuit means is never evaluated (DESIGN §3.6).
    pub(crate) const_unreached: u32,
    /// Traits, bounds, derived methods and the protocol tables codegen reads
    /// (DESIGN §3.11).
    pub(crate) traits: crate::traits::Traits,
}

/// What the checker knows about the function whose body it is checking; it
/// starts afresh with every function.
pub(crate) struct FnState {
    pub(crate) locals: Vec<hir::Local>,
    /// How each local was bound, parallel to `locals` (RFC-0003).
    pub(crate) bindings: Vec<Binding>,
    /// The names in scope at the current point (RFC-0003 §4.2).
    pub(crate) scope: Scopes,
    /// Which locals hold a value at the current point (DESIGN §3.4,
    /// RFC-0003 §4.4).
    pub(crate) assigned: Assigned,
    pub(crate) ret_ty: TypeId,
    pub(crate) fn_name: String,
    pub(crate) loop_depth: u32,
    /// Locals of type `C | None` that the control flow has proved non-`None`
    /// at the current point (DESIGN §3.8).
    pub(crate) narrowed: HashSet<hir::LocalId>,
}

impl FnState {
    /// The state at the start of the body of `fn_name`, returning `ret_ty`.
    pub(crate) fn new(fn_name: String, ret_ty: TypeId) -> FnState {
        FnState {
            locals: Vec::new(),
            bindings: Vec::new(),
            scope: Scopes::default(),
            assigned: Assigned::default(),
            ret_ty,
            fn_name,
            loop_depth: 0,
            narrowed: HashSet::new(),
        }
    }
}

/// Whether control can fall out of the bottom of a block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Flow {
    /// Execution may continue after the block.
    Falls,
    /// Every path out of the block is a `return`, `break` or `continue`.
    Diverges,
}

impl Flow {
    pub(crate) fn diverges(self) -> bool {
        self == Flow::Diverges
    }
}

impl<'a> Checker<'a> {
    pub(crate) fn new(diags: &'a mut Diagnostics) -> Checker<'a> {
        Checker {
            diags,
            types: TypeTable::new(),
            sigs: Vec::new(),
            fn_index: HashMap::new(),
            consts: HashMap::new(),
            classes: HashMap::new(),
            methods: HashMap::new(),
            poisoned: HashSet::new(),
            fn_state: FnState::new(String::new(), TypeId::UNIT),
            generics: crate::generics::Generics::default(),
            chain_operands: HashMap::new(),
            const_unreached: 0,
            traits: crate::traits::Traits::default(),
        }
    }

    // -- diagnostics ------------------------------------------------------

    pub(crate) fn error(&mut self, diag: Diagnostic) {
        // Inside generic code, add the instantiation stack (or drop a repeat).
        if let Some(diag) = self.in_instantiation(diag) {
            self.diags.push(diag);
        }
    }

    /// Reports a feature that parses but has no meaning before `milestone`.
    pub(crate) fn unsupported(&mut self, span: Span, what: &str, milestone: &str) {
        self.error(
            Diagnostic::error(format!(
                "{what} is not supported yet (planned for {milestone})"
            ))
            .with_label(span, "not supported yet")
            .with_note("see DESIGN.md section 3.10 for the roadmap"),
        );
    }

    /// Reports `expected <a>, found <b>` at `span`.
    pub(crate) fn mismatch(&mut self, span: Span, expected: TypeId, found: TypeId) {
        if expected == TypeId::ERROR || found == TypeId::ERROR {
            return;
        }
        let (e, f) = (self.types.name(expected), self.types.name(found));
        let mut diag = Diagnostic::error(format!("mismatched types: expected `{e}`, found `{f}`"))
            .with_label(span, format!("expected `{e}`, found `{f}`"));
        diag = match (self.types.get(expected), self.types.get(found)) {
            (_, Type::Optional(inner)) if inner == expected => diag.with_help(
                "narrow it first: test it with `x is None` / `x is not None` in an `if`",
            ),
            (Type::Float, Type::Int) => diag.with_help("use `float(x)` to convert an `int`"),
            (Type::Int, Type::Float) => diag.with_help("use `int(x)` to convert a `float`"),
            (Type::Bool, _) => diag.with_help("compare explicitly, e.g. `x != 0`"),
            _ => diag,
        };
        self.error(diag);
    }

    /// Reports a mismatch unless `expr` already has type `expected`.
    pub(crate) fn expect_ty(&mut self, expr: hir::Expr, expected: TypeId) -> hir::Expr {
        if expr.ty != expected && expr.ty != TypeId::ERROR && expected != TypeId::ERROR {
            self.mismatch(expr.span, expected, expr.ty);
        }
        expr
    }

    /// An expression node standing in for one that failed to check.
    pub(crate) fn error_expr(&self, span: Span) -> hir::Expr {
        hir::Expr {
            kind: hir::ExprKind::Unit,
            ty: TypeId::ERROR,
            span,
        }
    }

    // -- types ------------------------------------------------------------

    /// Resolves a written type to a [`TypeId`], reporting unknown and
    /// not-yet-supported types.
    pub(crate) fn resolve_type(&mut self, ty: &ast::TypeExpr) -> TypeId {
        match &ty.kind {
            ast::TypeExprKind::Error => TypeId::ERROR,
            ast::TypeExprKind::None => TypeId::UNIT,
            ast::TypeExprKind::Union(members) => self.resolve_union(members, ty.span),
            ast::TypeExprKind::Named { name, args } => {
                let args: Vec<TypeId> = args.iter().map(|a| self.resolve_type(a)).collect();
                self.resolve_named(name, &args, ty.span)
            }
        }
    }

    /// `T | None`, the only union typhoon has (DESIGN §3.8, §3.10).
    fn resolve_union(&mut self, members: &[ast::TypeExpr], span: Span) -> TypeId {
        let resolved: Vec<TypeId> = members.iter().map(|m| self.resolve_type(m)).collect();
        if resolved.contains(&TypeId::ERROR) {
            return TypeId::ERROR;
        }
        let mut nones = 0;
        let mut others: Vec<TypeId> = Vec::new();
        for ty in resolved {
            // `T | None | None` and `(T | None) | None` are both `T | None`.
            let ty = match self.types.as_optional(ty) {
                Some(inner) => {
                    nones += 1;
                    inner
                }
                None => ty,
            };
            if ty == TypeId::UNIT {
                nones += 1;
            } else if !others.contains(&ty) {
                others.push(ty);
            }
        }
        if nones >= 1 && others.len() == 1 {
            return self.types.optional_of(others[0]);
        }
        let written: Vec<String> = others.iter().map(|t| self.types.name(*t)).collect();
        let (message, label) = if others.is_empty() {
            (
                "`None | None` is not a type".to_string(),
                "a union needs a member besides `None`",
            )
        } else {
            (
                format!("the union `{}` is not supported", written.join(" | ")),
                "only `T | None` may be written as a union",
            )
        };
        self.error(
            Diagnostic::error(message)
                .with_label(span, label)
                .with_help(
                    "use `T | None` for a value that may be absent, \
                     or a struct to hold the alternatives",
                )
                .with_note("typhoon's only union is `T | None`, see DESIGN.md section 3.10"),
        );
        TypeId::ERROR
    }

    fn resolve_named(&mut self, name: &ast::Ident, args: &[TypeId], span: Span) -> TypeId {
        let text = name.as_str();
        let arity_error = |checker: &mut Self, wanted: &str| {
            checker.error(
                Diagnostic::error(format!("`{text}` takes {wanted}"))
                    .with_label(span, "wrong number of type arguments"),
            );
        };
        match text {
            "list" => {
                if args.len() != 1 {
                    arity_error(self, "exactly one type argument, e.g. `list<int>`");
                    return TypeId::ERROR;
                }
                if args[0] == TypeId::ERROR {
                    return TypeId::ERROR;
                }
                if args[0] == TypeId::UNIT {
                    self.error(
                        Diagnostic::error("`list<None>` has no values")
                            .with_label(span, "`None` is not a value type"),
                    );
                    return TypeId::ERROR;
                }
                self.types.list_of(args[0])
            }
            "tuple" => {
                if args.is_empty() {
                    arity_error(self, "at least one type argument, e.g. `tuple<int, str>`");
                    return TypeId::ERROR;
                }
                if args.contains(&TypeId::ERROR) {
                    return TypeId::ERROR;
                }
                if args.contains(&TypeId::UNIT) {
                    self.error(
                        Diagnostic::error("a tuple member cannot have type `None`")
                            .with_label(span, "`None` is not a value type"),
                    );
                    return TypeId::ERROR;
                }
                self.types.tuple_of(args)
            }
            "int" | "float" | "bool" | "str" if !args.is_empty() => {
                arity_error(self, "no type arguments");
                TypeId::ERROR
            }
            "int" => TypeId::INT,
            "float" => TypeId::FLOAT,
            "bool" => TypeId::BOOL,
            "str" => TypeId::STR,
            "dict" | "set" => self.resolve_hash_type(text, args, span),
            "i8" | "i16" | "i32" | "i64" | "u8" | "u16" | "u32" | "u64" | "f32" | "f64" => {
                let what = format!("the fixed-width type `{text}`");
                self.unsupported(span, &what, "M3");
                TypeId::ERROR
            }
            // DESIGN §3.9: a type parameter in scope, or a generic class.
            _ if self.type_param(text).is_some() => self.resolve_type_param(name, args, span),
            _ if self.generics.has_class(text) => self.resolve_generic_class(name, args, span),
            _ if !args.is_empty() && self.classes.contains_key(text) => {
                arity_error(self, "no type arguments; it is not generic");
                TypeId::ERROR
            }
            _ if !args.is_empty() => {
                if self.poisoned.contains(text) {
                    return TypeId::ERROR;
                }
                self.error(
                    Diagnostic::error(format!("cannot find type `{text}` in this scope"))
                        .with_label(span, "not a known type"),
                );
                TypeId::ERROR
            }
            _ => match self.classes.get(text) {
                Some(entry) => entry.ty,
                None => {
                    if self.poisoned.contains(text) {
                        return TypeId::ERROR;
                    }
                    if self.trait_as_type(text, span) {
                        return TypeId::ERROR;
                    }
                    self.error(
                        Diagnostic::error(format!("cannot find type `{text}` in this scope"))
                            .with_label(span, "not a known type")
                            .with_help(
                                "M2 has `int`, `float`, `bool`, `str`, `list<T>`, \
                                 `tuple<A, B>` and the structs declared in this file",
                            ),
                    );
                    TypeId::ERROR
                }
            },
        }
    }

    // -- assignability -----------------------------------------------------

    /// Adapts `expr` to `expected`, reporting a mismatch when it cannot.
    ///
    /// The only widening typhoon performs is `T` to `T | None` (DESIGN §3.8):
    /// a reference stays the same pointer and `None` becomes the null one; any
    /// other `T` gets a tag. Everything else must match exactly — there are no
    /// implicit conversions (DESIGN §4.3).
    pub(crate) fn coerce(&mut self, expr: hir::Expr, expected: TypeId) -> hir::Expr {
        if expected == TypeId::ERROR || expr.ty == TypeId::ERROR || expr.ty == expected {
            return expr;
        }
        if let Type::Optional(want) = self.types.get(expected) {
            let span = expr.span;
            if expr.ty == want {
                if !self.types.is_tagged_optional(expected) {
                    return hir::Expr {
                        ty: expected,
                        ..expr
                    };
                }
                return hir::Expr {
                    kind: hir::ExprKind::OptionalSome(Box::new(expr)),
                    ty: expected,
                    span,
                };
            }
            if expr.ty == TypeId::UNIT {
                let none = hir::Expr {
                    kind: hir::ExprKind::NoneRef,
                    ty: expected,
                    span,
                };
                if matches!(expr.kind, hir::ExprKind::Unit) {
                    return none;
                }
                // A call of a unit function still has to run.
                return hir::Expr {
                    kind: hir::ExprKind::Seq {
                        stmts: hir::Block {
                            stmts: vec![hir::Stmt::Expr(expr)],
                        },
                        value: Box::new(none),
                    },
                    ty: expected,
                    span,
                };
            }
        }
        self.mismatch(expr.span, expected, expr.ty);
        hir::Expr {
            ty: TypeId::ERROR,
            ..expr
        }
    }

    /// Reports the use of a possibly-`None` value where a `T` is required, and
    /// how to narrow it.
    pub(crate) fn require_narrowed(&mut self, span: Span, ty: TypeId) {
        let name = self.types.name(ty);
        let class = match self.types.get(ty) {
            Type::Optional(inner) => self.types.name(inner),
            _ => name.clone(),
        };
        self.error(
            Diagnostic::error(format!("`{name}` may be `None` here"))
                .with_label(span, format!("this is `{name}`, not `{class}`"))
                .with_help(
                    "narrow it first: assign it to a local, then test it in an `if` \
                     with `x is None` / `x is not None`",
                )
                .with_note(
                    "narrowing happens only inside an `if`; it does not flow through `and`, \
                     `or` or a loop condition, see DESIGN.md section 3.8",
                ),
        );
    }

    /// Whether a value of type `found` may be stored where `expected` is
    /// required (DESIGN §4.3: no implicit conversions, except `C` widening to
    /// `C | None`).
    pub(crate) fn assignable(&self, expected: TypeId, found: TypeId) -> bool {
        if expected == found || expected == TypeId::ERROR || found == TypeId::ERROR {
            return true;
        }
        match (self.types.get(expected), self.types.get(found)) {
            (Type::Optional(want), _) => want == found || found == TypeId::UNIT,
            _ => false,
        }
    }

    // -- statements -------------------------------------------------------

    /// Checks a block, which is a scope of its own (RFC-0003 §4.2).
    pub(crate) fn check_block(&mut self, block: &ast::Block) -> (hir::Block, Flow) {
        self.in_scope(|checker| {
            let mut out = hir::Block::default();
            let mut flow = Flow::Falls;
            for stmt in &block.stmts {
                let (lowered, stmt_flow) = checker.check_stmt(stmt);
                // Statements after a `return` are dead but still type-checked.
                if let Some(lowered) = lowered
                    && flow == Flow::Falls
                {
                    out.stmts.push(lowered);
                }
                if stmt_flow.diverges() {
                    flow = Flow::Diverges;
                }
            }
            (out, flow)
        })
    }

    fn check_stmt(&mut self, stmt: &ast::Stmt) -> (Option<hir::Stmt>, Flow) {
        match &stmt.kind {
            ast::StmtKind::Expr(expr) => {
                if matches!(expr.kind, ast::ExprKind::Error) {
                    return (None, Flow::Falls);
                }
                let value = self.check_expr(expr);
                // RFC-0002: only a call may discard its value (RFC-0001 adds
                // `Name<T>.f()`).
                let is_call = matches!(
                    expr.kind,
                    ast::ExprKind::Call { .. } | ast::ExprKind::AssocCall(_)
                );
                if !is_call && value.ty != TypeId::ERROR {
                    self.error(
                        Diagnostic::error("value is not used")
                            .with_label(expr.span, "this expression's value is discarded")
                            .with_help(
                                "to continue a multi-line expression, put the operator at the end of the previous line or wrap the expression in parentheses",
                            ),
                    );
                }
                (Some(hir::Stmt::Expr(value)), Flow::Falls)
            }
            ast::StmtKind::Assign { target, value } => {
                (self.check_assign(target, value), Flow::Falls)
            }
            ast::StmtKind::Let { pattern, ty, value } => (
                self.check_let(pattern, ty.as_ref(), value.as_ref(), stmt.span),
                Flow::Falls,
            ),
            ast::StmtKind::Return(value) => {
                (self.check_return(stmt.span, value.as_ref()), Flow::Diverges)
            }
            ast::StmtKind::If {
                cond,
                then,
                elifs,
                else_,
            } => self.check_if(cond, then, elifs, else_.as_ref()),
            ast::StmtKind::While { cond, body } => self.check_while(cond, body),
            ast::StmtKind::For {
                var,
                mutable,
                iter,
                body,
            } => self.check_for(var, *mutable, iter, body),
            ast::StmtKind::Break => {
                if self.fn_state.loop_depth == 0 {
                    self.error(
                        Diagnostic::error("`break` outside of a loop")
                            .with_label(stmt.span, "not inside a `while` or `for` loop"),
                    );
                    return (None, Flow::Falls);
                }
                (Some(hir::Stmt::Break), Flow::Diverges)
            }
            ast::StmtKind::Continue => {
                if self.fn_state.loop_depth == 0 {
                    self.error(
                        Diagnostic::error("`continue` outside of a loop")
                            .with_label(stmt.span, "not inside a `while` or `for` loop"),
                    );
                    return (None, Flow::Falls);
                }
                (Some(hir::Stmt::Continue), Flow::Diverges)
            }
        }
    }

    fn check_assign(&mut self, target: &ast::Expr, value: &ast::Expr) -> Option<hir::Stmt> {
        match &target.kind {
            ast::ExprKind::Name(name) => self.check_name_assign(target.span, name, value),
            ast::ExprKind::Attribute { base, attr } => self.check_field_assign(base, attr, value),
            ast::ExprKind::Index { base, index } => self.check_index_assign(base, index, value),
            ast::ExprKind::Tuple(items) => self.check_unpack_assign(items, value, target.span),
            // The parser has already reported an invalid target.
            _ => {
                self.check_expr(value);
                None
            }
        }
    }

    /// `obj.field = value` (DESIGN §3.8).
    fn check_field_assign(
        &mut self,
        base: &ast::Expr,
        attr: &ast::Ident,
        value: &ast::Expr,
    ) -> Option<hir::Stmt> {
        let obj = self.check_expr(base);
        let Some((class, field)) = self.resolve_field(&obj, attr) else {
            self.check_expr(value);
            return None;
        };
        let declared = self.types.class(class).fields[field as usize].ty;
        let value = self.check_expr_hint(value, Some(declared));
        if !self.assignable(declared, value.ty) {
            self.mismatch(value.span, declared, value.ty);
            return None;
        }
        let value = self.coerce(value, declared);
        Some(hir::Stmt::SetField {
            obj,
            class,
            field,
            value,
        })
    }

    /// `xs[i] = value`; `str` is immutable and tuples are values, so only a
    /// `list<T>` can be assigned through (DESIGN §4.2).
    fn check_index_assign(
        &mut self,
        base: &ast::Expr,
        index: &ast::Expr,
        value: &ast::Expr,
    ) -> Option<hir::Stmt> {
        let list = self.check_expr(base);
        if self.types.as_dict(list.ty).is_some() {
            return self.check_dict_assign(list, index, value);
        }
        let Some(elem) = self.types.as_list(list.ty) else {
            if list.ty != TypeId::ERROR {
                let found = self.types.name(list.ty);
                let mut diag =
                    Diagnostic::error(format!("cannot assign through an index into `{found}`"))
                        .with_label(base.span, format!("this is {}", a_type(&found)));
                diag = match self.types.get(list.ty) {
                    Type::Str => {
                        diag.with_help("`str` is immutable; build a new one with `+` or `replace`")
                    }
                    Type::Tuple(_) => diag.with_help("tuples are values and cannot be mutated"),
                    Type::Set(_) => diag.with_help("use `s.add(x)` to add to a set"),
                    _ => diag.with_help(
                        "only a `list<T>` or a `dict<K, V>` supports indexed assignment",
                    ),
                };
                self.error(diag);
            }
            self.check_expr(index);
            self.check_expr(value);
            return None;
        };
        let index = self.check_expr(index);
        let index = self.expect_ty(index, TypeId::INT);
        let value = self.check_expr_hint(value, Some(elem));
        if !self.assignable(elem, value.ty) {
            self.mismatch(value.span, elem, value.ty);
            return None;
        }
        let value = self.coerce(value, elem);
        Some(hir::Stmt::SetIndex { list, index, value })
    }

    /// `a, b = t`: the right-hand side is evaluated once into a temporary and
    /// then destructured (DESIGN §4.2). Every name must already be a local in
    /// scope (RFC-0003 §4.2 #5).
    fn check_unpack_assign(
        &mut self,
        targets: &[ast::Expr],
        value: &ast::Expr,
        span: Span,
    ) -> Option<hir::Stmt> {
        let value = self.check_expr(value);
        let Some(members) = self.tuple_members(&value, value.ty, targets.len(), span) else {
            // The unknown names are bound anyway, so that reading them
            // afterwards adds no diagnostic of its own.
            for target in targets {
                if let ast::ExprKind::Name(name) = &target.kind {
                    self.declare_poisoned_local(name);
                }
            }
            return None;
        };

        let temp = self.declare_temp(value.ty, span);
        let temp_ty = value.ty;
        let mut stmts = vec![hir::Stmt::Assign { local: temp, value }];
        for (index, target) in targets.iter().enumerate() {
            let member = hir::Expr {
                kind: hir::ExprKind::TupleGet {
                    tuple: Box::new(hir::Expr {
                        kind: hir::ExprKind::Local(temp),
                        ty: temp_ty,
                        span: target.span,
                    }),
                    index: index as u32,
                },
                ty: members[index],
                span: target.span,
            };
            if let Some(stmt) = self.assign_checked(target, member) {
                stmts.push(stmt);
            }
        }
        Some(hir::Stmt::Group(hir::Block { stmts }))
    }

    /// Stores an already-checked value into an assignment target.
    fn assign_checked(&mut self, target: &ast::Expr, value: hir::Expr) -> Option<hir::Stmt> {
        match &target.kind {
            ast::ExprKind::Name(name) => self.assign_checked_name(name, target.span, value),
            ast::ExprKind::Attribute { base, attr } => {
                let obj = self.check_expr(base);
                let (class, field) = self.resolve_field(&obj, attr)?;
                let declared = self.types.class(class).fields[field as usize].ty;
                if !self.assignable(declared, value.ty) {
                    self.mismatch(value.span, declared, value.ty);
                    return None;
                }
                let value = self.coerce(value, declared);
                Some(hir::Stmt::SetField {
                    obj,
                    class,
                    field,
                    value,
                })
            }
            ast::ExprKind::Index { base, index } => {
                let list = self.check_expr(base);
                if self.types.as_dict(list.ty).is_some() {
                    let key = self.check_dict_key_of(&list, index)?;
                    return self.dict_store(list, key, value);
                }
                let elem = self.types.as_list(list.ty)?;
                let index = self.check_expr(index);
                let index = self.expect_ty(index, TypeId::INT);
                if !self.assignable(elem, value.ty) {
                    self.mismatch(value.span, elem, value.ty);
                    return None;
                }
                let value = self.coerce(value, elem);
                Some(hir::Stmt::SetIndex { list, index, value })
            }
            _ => None,
        }
    }

    fn check_return(&mut self, span: Span, value: Option<&ast::Expr>) -> Option<hir::Stmt> {
        match (value, self.fn_state.ret_ty) {
            (None, TypeId::UNIT) => Some(hir::Stmt::Return(None)),
            (None, ret) => {
                let name = self.types.name(ret);
                let fn_name = self.fn_state.fn_name.clone();
                self.error(
                    Diagnostic::error(format!(
                        "`return` with no value in function `{fn_name}` returning `{name}`"
                    ))
                    .with_label(span, format!("expected a `{name}` value"))
                    .with_help(format!("write `return <{name}>`")),
                );
                None
            }
            (Some(expr), TypeId::UNIT) => {
                let value = self.check_expr(expr);
                if value.ty != TypeId::ERROR && value.ty != TypeId::UNIT {
                    let fn_name = self.fn_state.fn_name.clone();
                    let ty = self.types.name(value.ty);
                    self.error(
                        Diagnostic::error(format!(
                            "cannot return a value from function `{fn_name}`, which returns no value"
                        ))
                        .with_label(expr.span, format!("this is a `{ty}` value"))
                        .with_help(format!("add `-> {ty}` to the signature of `{fn_name}`")),
                    );
                    return None;
                }
                Some(hir::Stmt::Return(None))
            }
            (Some(expr), ret) => {
                let value = self.check_expr_hint(expr, Some(ret));
                if !self.assignable(ret, value.ty) {
                    self.mismatch(value.span, ret, value.ty);
                    return None;
                }
                let value = self.coerce(value, ret);
                Some(hir::Stmt::Return(Some(value)))
            }
        }
    }

    fn check_if(
        &mut self,
        cond: &ast::Expr,
        then: &ast::Block,
        elifs: &[ast::ElifBranch],
        else_: Option<&ast::Block>,
    ) -> (Option<hir::Stmt>, Flow) {
        let narrow = self.narrowing_of(cond);
        let cond = self.check_condition(cond);
        let entry = self.fn_state.assigned.clone();
        let entry_narrow = self.fn_state.narrowed.clone();

        self.apply_narrowing(narrow, true);
        let (then_block, then_flow) = self.check_block(then);
        let then_assigned = std::mem::replace(&mut self.fn_state.assigned, entry);
        let then_narrow = std::mem::replace(&mut self.fn_state.narrowed, entry_narrow.clone());
        self.apply_narrowing(narrow, false);

        // `elif` chains lower to a nested `if` in the `else` branch.
        let (else_block, else_flow) = match elifs.split_first() {
            Some((head, rest)) => {
                let (stmt, flow) = self.check_if(&head.cond, &head.body, rest, else_);
                let block = hir::Block {
                    stmts: stmt.into_iter().collect(),
                };
                (Some(block), flow)
            }
            None => match else_ {
                Some(body) => {
                    let (block, flow) = self.check_block(body);
                    (Some(block), flow)
                }
                None => (None, Flow::Falls),
            },
        };
        self.fn_state.assigned = Assigned::join(
            then_flow,
            &then_assigned,
            else_flow,
            &self.fn_state.assigned,
        );
        let else_narrow = std::mem::replace(&mut self.fn_state.narrowed, entry_narrow);
        self.fn_state.narrowed = match (then_flow.diverges(), else_flow.diverges()) {
            (true, true) => HashSet::new(),
            (true, false) => else_narrow,
            (false, true) => then_narrow,
            (false, false) => then_narrow.intersection(&else_narrow).copied().collect(),
        };
        let flow = if then_flow.diverges() && else_flow.diverges() && else_block.is_some() {
            Flow::Diverges
        } else {
            Flow::Falls
        };
        (
            Some(hir::Stmt::If {
                cond,
                then: then_block,
                else_: else_block,
            }),
            flow,
        )
    }

    /// The narrowing an `if` condition performs when it holds: the local it
    /// talks about, and whether a true condition proves it is *not* `None`.
    ///
    /// Only the two shapes DESIGN §3.8 promises are recognised — `x is None`
    /// and `x is not None`, optionally behind a `not` — because they are the
    /// ones that make `C | None` usable without a general flow analysis.
    pub(crate) fn narrowing_of(&self, cond: &ast::Expr) -> Option<(hir::LocalId, bool)> {
        match &cond.kind {
            ast::ExprKind::Unary {
                op: ast::UnaryOp::Not,
                expr,
                ..
            } => {
                let (id, non_none) = self.narrowing_of(expr)?;
                Some((id, !non_none))
            }
            ast::ExprKind::Compare { left, tail } if tail.len() == 1 => {
                let non_none = match tail[0].op {
                    ast::CmpOp::Is => false,
                    ast::CmpOp::IsNot => true,
                    _ => return None,
                };
                let (name, other) = match (&left.kind, &tail[0].rhs.kind) {
                    (ast::ExprKind::Name(name), other) => (name, other),
                    (other, ast::ExprKind::Name(name)) => (name, other),
                    _ => return None,
                };
                if !matches!(other, ast::ExprKind::None) {
                    return None;
                }
                let id = self.fn_state.scope.get(name.as_str())?;
                match self.types.get(self.fn_state.locals[id.index()].ty) {
                    Type::Optional(_) => Some((id, non_none)),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Applies the narrowing of a condition to the current state; `holds` is
    /// whether the condition is known true on this path.
    pub(crate) fn apply_narrowing(&mut self, narrow: Option<(hir::LocalId, bool)>, holds: bool) {
        if let Some((id, non_none)) = narrow {
            if non_none == holds {
                self.fn_state.narrowed.insert(id);
            } else {
                self.fn_state.narrowed.remove(&id);
            }
        }
    }

    /// Forgets what is known about every local the block assigns, because a
    /// loop body runs an unknown number of times. `loop_var` is the variable
    /// of a `for` loop whose body this is.
    ///
    /// The names are resolved here, at the loop header (RFC-0003 §4.5 #2): a
    /// name the body binds itself with `let` or `for` is skipped, so a
    /// shadowing local never costs an outer one its narrowing.
    fn forget_narrowing_assigned_in(&mut self, body: &ast::Block, loop_var: Option<&ast::Ident>) {
        let mut shadowed: Vec<&str> = loop_var.map(ast::Ident::as_str).into_iter().collect();
        let mut names = HashSet::new();
        assigned_names(body, &mut shadowed, &mut names);
        for name in names {
            if let Some(id) = self.fn_state.scope.get(name) {
                self.fn_state.narrowed.remove(&id);
            }
        }
    }

    fn check_while(&mut self, cond: &ast::Expr, body: &ast::Block) -> (Option<hir::Stmt>, Flow) {
        let narrow = self.narrowing_of(cond);
        // The condition runs again after every iteration, so it sees what the
        // body left behind: like the body and the code after the loop, it
        // keeps the narrowing of a local only if the body never assigns it.
        self.forget_narrowing_assigned_in(body, None);
        let cond = self.check_condition(cond);
        let entry = self.fn_state.assigned.clone();
        let entry_narrow = self.fn_state.narrowed.clone();
        // The condition holds inside the body, but the body may reassign the
        // local, so anything it touches loses its narrowing.
        self.apply_narrowing(narrow, true);
        self.forget_narrowing_assigned_in(body, None);
        self.fn_state.loop_depth += 1;
        let (body, _) = self.check_block(body);
        self.fn_state.loop_depth -= 1;
        // The body may run zero times, so nothing it assigns is definite; and
        // it can assign only what it declares or what is `mut`, which is not
        // worth remembering either.
        self.fn_state.assigned = entry;
        self.fn_state.narrowed = entry_narrow;
        (Some(hir::Stmt::While { cond, body }), Flow::Falls)
    }

    /// `for [mut] var in iter { body }`: `iter` is checked where the loop
    /// is, `var` is a fresh local of the loop's own scope (RFC-0003 §4.2 #3).
    fn check_for(
        &mut self,
        var: &ast::Ident,
        mutable: bool,
        iter: &ast::Expr,
        body: &ast::Block,
    ) -> (Option<hir::Stmt>, Flow) {
        let var = LoopVar { name: var, mutable };
        // `range(...)` is a language form, not a value: it compiles to a
        // counting loop and allocates nothing (DESIGN §3.5).
        if self.is_range_call(iter) {
            let Some((start, stop, step)) = self.check_range(iter) else {
                return (self.check_dead_loop_body(var.name, body), Flow::Falls);
            };
            let (var_id, body) = self.check_loop(var, TypeId::INT, body);
            return (
                Some(hir::Stmt::ForRange {
                    var: var_id,
                    start,
                    stop,
                    step,
                    body,
                }),
                Flow::Falls,
            );
        }

        let iterable = self.check_expr(iter);
        // A dict or a set is iterated through a snapshot of its keys.
        let iterable = self.keys_snapshot(iterable);
        let (over, elem) = match self.types.get(iterable.ty) {
            Type::List(elem) => (hir::IterKind::List, elem),
            Type::Str => (hir::IterKind::Str, TypeId::STR),
            Type::Error => return (self.check_dead_loop_body(var.name, body), Flow::Falls),
            Type::Optional(_) => {
                self.require_narrowed(iterable.span, iterable.ty);
                return (self.check_dead_loop_body(var.name, body), Flow::Falls);
            }
            _ => {
                let found = self.types.name(iterable.ty);
                self.error(
                    Diagnostic::error(format!("cannot iterate over {}", a_type(&found)))
                        .with_label(iter.span, format!("this is {}", a_type(&found)))
                        .with_help(
                            "`for` walks a `range(...)`, a `list<T>` or a `str`, \
                             or the keys of a `dict<K, V>` or a `set<T>`",
                        )
                        .with_note("see DESIGN.md section 3.5"),
                );
                return (self.check_dead_loop_body(var.name, body), Flow::Falls);
            }
        };
        let (var_id, body) = self.check_loop(var, elem, body);
        (
            Some(hir::Stmt::ForEach {
                var: var_id,
                iter: iterable,
                over,
                body,
            }),
            Flow::Falls,
        )
    }

    /// Binds the loop variable, of type `elem`, in a scope of its own and
    /// checks the body in it, restoring the entry state afterwards: the body
    /// may run zero times, so nothing it assigns or narrows survives the
    /// loop.
    fn check_loop(
        &mut self,
        var: LoopVar<'_>,
        elem: TypeId,
        body: &ast::Block,
    ) -> (hir::LocalId, hir::Block) {
        let entry = self.fn_state.assigned.clone();
        // The body runs an unknown number of times: neither it nor the code
        // after the loop knows more about what it assigns than their types.
        self.forget_narrowing_assigned_in(body, Some(var.name));
        let entry_narrow = self.fn_state.narrowed.clone();
        let binding = Binding {
            kind: BindingKind::LoopVar,
            mutable: var.mutable,
            loop_depth: self.fn_state.loop_depth,
        };
        let checked = self.in_scope(|checker| {
            let name = var.name;
            let id = checker.declare_local(name.as_str(), elem, name.span, binding, true);
            checker.fn_state.loop_depth += 1;
            let (body, _) = checker.check_block(body);
            checker.fn_state.loop_depth -= 1;
            (id, body)
        });
        self.fn_state.assigned = entry;
        self.fn_state.narrowed = entry_narrow;
        checked
    }

    /// Checks the body of a loop whose header was rejected, so that mistakes
    /// inside it are still reported, and drops the result.
    ///
    /// The loop variable is bound with the error type first, so that using it
    /// in the body does not add a second diagnostic about the same mistake.
    fn check_dead_loop_body(&mut self, var: &ast::Ident, body: &ast::Block) -> Option<hir::Stmt> {
        self.in_scope(|checker| {
            checker.bind_poisoned(var);
            checker.fn_state.loop_depth += 1;
            let _ = checker.check_block(body);
            checker.fn_state.loop_depth -= 1;
        });
        None
    }

    /// Whether `iter` is a call to the builtin `range`.
    pub(crate) fn is_range_call(&self, iter: &ast::Expr) -> bool {
        let ast::ExprKind::Call { callee, .. } = &iter.kind else {
            return false;
        };
        matches!(&callee.kind, ast::ExprKind::Name(n) if n.as_str() == "range")
            && !self.fn_state.scope.contains("range")
    }

    /// Checks the `range(...)` header of a `for` loop (DESIGN §3.5).
    pub(crate) fn check_range(
        &mut self,
        iter: &ast::Expr,
    ) -> Option<(hir::Expr, hir::Expr, hir::Expr)> {
        let ast::ExprKind::Call {
            type_args, args, ..
        } = &iter.kind
        else {
            return None;
        };
        if type_args.is_some() {
            self.error(
                Diagnostic::error("`range` is not generic")
                    .with_label(iter.span, "unexpected type arguments")
                    .with_help("remove the `<...>`"),
            );
            return None;
        }
        if let Some(kw) = args.iter().find(|a| a.name.is_some()) {
            self.error(
                Diagnostic::error("`range` does not take keyword arguments")
                    .with_label(kw.span, "unexpected keyword argument"),
            );
            return None;
        }
        if args.is_empty() || args.len() > 3 {
            self.error(
                Diagnostic::error(format!(
                    "`range` takes 1, 2 or 3 arguments, but {} were supplied",
                    args.len()
                ))
                .with_label(iter.span, "wrong number of arguments")
                .with_help("`range(stop)`, `range(start, stop)` or `range(start, stop, step)`"),
            );
            return None;
        }
        let mut checked = Vec::with_capacity(args.len());
        for arg in args {
            let e = self.check_expr(&arg.value);
            let e = self.expect_ty(e, TypeId::INT);
            checked.push(e);
        }
        let span = iter.span;
        let int = |v: i64| hir::Expr {
            kind: hir::ExprKind::Int(v),
            ty: TypeId::INT,
            span,
        };
        let mut it = checked.into_iter();
        let (start, stop, step) = match args.len() {
            1 => (int(0), it.next().unwrap(), int(1)),
            2 => (it.next().unwrap(), it.next().unwrap(), int(1)),
            _ => (it.next().unwrap(), it.next().unwrap(), it.next().unwrap()),
        };
        Some((start, stop, step))
    }

    /// Checks a condition: it must be a `bool`, there is no truthiness
    /// (DESIGN §3.6).
    pub(crate) fn check_condition(&mut self, cond: &ast::Expr) -> hir::Expr {
        let expr = self.check_expr(cond);
        if expr.ty != TypeId::BOOL && expr.ty != TypeId::ERROR {
            let found = self.types.name(expr.ty);
            self.error(
                Diagnostic::error(format!(
                    "mismatched types: expected `bool`, found `{found}`"
                ))
                .with_label(expr.span, format!("expected `bool`, found `{found}`"))
                .with_help("compare explicitly, e.g. `x != 0`")
                .with_note("typhoon has no truthiness, see DESIGN.md section 3.6"),
            );
            return self.error_expr(expr.span);
        }
        expr
    }
}

/// The variable of a `for` loop, as written.
#[derive(Clone, Copy)]
struct LoopVar<'a> {
    name: &'a ast::Ident,
    mutable: bool,
}

/// Collects every name a block assigns, at any depth, so that a loop can
/// forget the narrowing of the locals its body may overwrite.
///
/// `shadowed` holds the names bound inside the loop body at the current
/// point (a `let` of the block, the variable of a nested `for`, ...): an
/// assignment to one of them writes that inner local, never an outer one, so
/// it is not collected. Every block drops what it added before returning,
/// so an inner `let x` never hides a later assignment to an outer `x`.
fn assigned_names<'a>(
    block: &'a ast::Block,
    shadowed: &mut Vec<&'a str>,
    out: &mut HashSet<&'a str>,
) {
    fn target_names<'a>(expr: &'a ast::Expr, shadowed: &[&'a str], out: &mut HashSet<&'a str>) {
        match &expr.kind {
            ast::ExprKind::Name(name) if !shadowed.contains(&name.as_str()) => {
                out.insert(name.as_str());
            }
            ast::ExprKind::Tuple(items) => {
                for item in items {
                    target_names(item, shadowed, out);
                }
            }
            _ => {}
        }
    }
    let mark = shadowed.len();
    for stmt in &block.stmts {
        match &stmt.kind {
            ast::StmtKind::Assign { target, .. } => target_names(target, shadowed, out),
            ast::StmtKind::Let { pattern, .. } => {
                shadowed.extend(pattern.elems().iter().map(|e| e.name.as_str()));
            }
            ast::StmtKind::If {
                then, elifs, else_, ..
            } => {
                assigned_names(then, shadowed, out);
                for elif in elifs {
                    assigned_names(&elif.body, shadowed, out);
                }
                if let Some(else_) = else_ {
                    assigned_names(else_, shadowed, out);
                }
            }
            ast::StmtKind::While { body, .. } => assigned_names(body, shadowed, out),
            ast::StmtKind::For { var, body, .. } => {
                shadowed.push(var.as_str());
                assigned_names(body, shadowed, out);
                shadowed.pop();
            }
            _ => {}
        }
    }
    shadowed.truncate(mark);
}
