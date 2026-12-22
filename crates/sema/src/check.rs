//! Name resolution, type checking, definite assignment and return analysis.
//!
//! The checker walks the AST once per function, building the typed
//! [`hir`](crate::hir) as it goes. It never bails out on the first error: every
//! problem is pushed into the [`Diagnostics`] sink and the offending node is
//! replaced by a value of type [`TypeId::ERROR`], which every later rule
//! silently accepts. That keeps one mistake to one diagnostic.

mod resolve;

use std::collections::{HashMap, HashSet};

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Diagnostics, Span};
use typhoon_std_sources::StdSources;

use crate::bindings::{Assigned, Binding, BindingKind, Scopes};
use crate::block_values::{Branching, Discarded};
pub(crate) use crate::consts::ConstValue;
use crate::hir;
use crate::matching::MatchParts;
use crate::narrow::{self, Narrowed};
use crate::types::{Nominal, StructId, Type, TypeId, TypeTable};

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

/// A declared struct: its id, name span, and the constant defaults of its
/// fields (one slot per field, in declaration order).
pub(crate) struct StructEntry {
    pub(crate) id: StructId,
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
    /// Evaluated field defaults indexed by [`StructId`] for compile-time
    /// reflection `f.default` (RFC-0016 §4.8 #3).
    pub(crate) defaults_by_struct: HashMap<StructId, Vec<Option<ConstValue>>>,
    /// Every enum by name (RFC-0008).
    pub(crate) enums: crate::enums::Enums,
    /// `(type, name)` to the function a method or associated function was
    /// lowered into; a method is an ordinary function whose first parameter
    /// is `self`.
    pub(crate) methods: HashMap<(Nominal, String), hir::FuncId>,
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
    /// The modules of the program and what their imports bind (RFC-0005).
    pub(crate) modules: crate::modules::Modules,
    /// `extern` blocks, `@link` inputs and native-only uses (RFC-0007).
    pub(crate) ffi: crate::ffi::Ffi,
    /// Active embedded source `std` module table (RFC-0012 §4.1 #2, §4.9 #1).
    pub(crate) std_sources: StdSources,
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
    /// Span of the written return type, when there is one.
    pub(crate) ret_span: Option<Span>,
    pub(crate) fn_name: String,
    /// Whether this is the entry point `main` (DESIGN §3.3, RFC-0004 §4.4).
    pub(crate) is_main: bool,
    pub(crate) loop_depth: u32,
    /// What the control flow has proved about locals at the current point:
    /// `T | None` ones that are not `None` (DESIGN §3.8), `Result` ones whose
    /// variant is known (RFC-0004 §4.3).
    pub(crate) narrowed: Narrowed,
    /// The wasm locals the decision trees of this function take
    /// (RFC-0008 §4.8 #2).
    pub(crate) tree_slots: usize,
    /// The superlinear excess nodes the decision trees of this function cost
    /// past their arm-by-arm lowering (RFC-0008 §4.8 #2).
    pub(crate) tree_nodes: usize,
    /// How many tests the decision trees lowered so far add to a path, past
    /// the first of each, along the deepest chain of `match`es nested in
    /// arms (RFC-0008 §4.8 #2).
    pub(crate) tree_depth: usize,
    /// Reusable `match.done` and `match.tag` locals for arm-by-arm lowering,
    /// indexed by `match` nesting depth (RFC-0008 §4.8 #2).
    pub(crate) match_scratch: crate::matching::MatchScratch,
    /// Per-function compile-time reflection state (RFC-0016).
    pub(crate) reflect: crate::reflect::ReflectFnState,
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
            ret_span: None,
            fn_name,
            is_main: false,
            loop_depth: 0,
            narrowed: Narrowed::new(),
            tree_slots: 0,
            tree_nodes: 0,
            tree_depth: 0,
            match_scratch: crate::matching::MatchScratch::default(),
            reflect: crate::reflect::ReflectFnState::default(),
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
    pub(crate) fn new(diags: &'a mut Diagnostics, std_sources: StdSources) -> Checker<'a> {
        Checker {
            diags,
            types: TypeTable::new(),
            sigs: Vec::new(),
            fn_index: HashMap::new(),
            consts: HashMap::new(),
            classes: HashMap::new(),
            defaults_by_struct: HashMap::new(),
            enums: crate::enums::Enums::default(),
            methods: HashMap::new(),
            poisoned: HashSet::new(),
            fn_state: FnState::new(String::new(), TypeId::UNIT),
            generics: crate::generics::Generics::default(),
            chain_operands: HashMap::new(),
            const_unreached: 0,
            traits: crate::traits::Traits::default(),
            modules: crate::modules::Modules::default(),
            ffi: crate::ffi::Ffi::default(),
            std_sources,
        }
    }

    // -- diagnostics ------------------------------------------------------

    pub(crate) fn error(&mut self, diag: Diagnostic) {
        // Inside generic code, add the instantiation stack (or drop a repeat).
        if let Some(diag) = self.in_instantiation(diag) {
            let diag = self.finalize_std_diag(diag);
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
            _ => match self.bytes_str_mismatch_help(expected, found) {
                Some(help) => diag.with_help(help),
                None => diag,
            },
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
        if self.generics.validating && self.fn_state.reflect.saw_deferred_const {
            return;
        }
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

    pub(crate) fn check_stmt(&mut self, stmt: &ast::Stmt) -> (Option<hir::Stmt>, Flow) {
        match &stmt.kind {
            ast::StmtKind::Expr(expr) => self.check_expr_stmt(expr),
            ast::StmtKind::Assign { target, value } => self.check_assign(target, value),
            ast::StmtKind::AugAssign {
                target,
                op,
                op_span,
                value,
            } => (
                self.check_aug_assign(target, *op, *op_span, value, stmt.span),
                Flow::Falls,
            ),
            ast::StmtKind::Let { pattern, ty, value } => {
                self.check_let(pattern, ty.as_ref(), value.as_ref(), stmt.span)
            }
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
                    let mut diag = Diagnostic::error("`break` outside of a loop")
                        .with_label(stmt.span, "not inside a `while` or `for` loop");
                    if self.fn_state.reflect.const_for_depth > 0 {
                        diag = diag.with_note(
                            "`const for` is unrolled at compile time and is not a loop target",
                        );
                    }
                    self.error(diag);
                    return (None, Flow::Falls);
                }
                (Some(hir::Stmt::Break), Flow::Diverges)
            }
            ast::StmtKind::Continue => {
                if self.fn_state.loop_depth == 0 {
                    let mut diag = Diagnostic::error("`continue` outside of a loop")
                        .with_label(stmt.span, "not inside a `while` or `for` loop");
                    if self.fn_state.reflect.const_for_depth > 0 {
                        diag = diag.with_note(
                            "`const for` is unrolled at compile time and is not a loop target",
                        );
                    }
                    self.error(diag);
                    return (None, Flow::Falls);
                }
                (Some(hir::Stmt::Continue), Flow::Diverges)
            }
            ast::StmtKind::Match {
                subject,
                arms,
                span,
            } => self.check_match(MatchParts {
                subject,
                arms,
                keyword: *span,
                span: stmt.span,
            }),
            ast::StmtKind::Reflect(reflect) => self.check_reflect_stmt(reflect),
        }
    }

    fn check_assign(&mut self, target: &ast::Expr, value: &ast::Expr) -> (Option<hir::Stmt>, Flow) {
        if self.reject_descriptor_assign(target) {
            self.check_expr(value);
            return (None, Flow::Falls);
        }
        let stmt = match &target.kind {
            ast::ExprKind::Name(name) => return self.check_name_assign(target.span, name, value),
            ast::ExprKind::Attribute { base, attr } => self.check_field_assign(base, attr, value),
            ast::ExprKind::Index { base, index } => self.check_index_assign(base, index, value),
            ast::ExprKind::Tuple(items) => self.check_unpack_assign(items, value, target.span),
            ast::ExprKind::Reflect(reflect) => {
                self.check_reflect_assign(reflect, target.span, value)
            }
            // The parser has already reported an invalid target.
            _ => {
                self.check_expr(value);
                None
            }
        };
        (stmt, Flow::Falls)
    }

    /// `obj.field = value` (DESIGN §3.8).
    fn check_field_assign(
        &mut self,
        base: &ast::Expr,
        attr: &ast::Ident,
        value: &ast::Expr,
    ) -> Option<hir::Stmt> {
        let obj = self.check_expr(base);
        if self.reject_pure_enum_prop_assign(&obj, attr) {
            self.check_expr(value);
            return None;
        }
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
        if list.ty == TypeId::BYTES {
            let value = self.check_expr_hint(value, Some(TypeId::INT));
            return self.finish_bytes_index_assign(list, index, value);
        }
        let Some(elem) = self.types.as_list(list.ty) else {
            self.reject_non_index_assign(list.ty, base.span);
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
        let Some(members) = self.tuple_members(value.span, value.ty, targets.len(), span) else {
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
                if self.reject_pure_enum_prop_assign(&obj, attr) {
                    return None;
                }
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
                if list.ty == TypeId::BYTES {
                    return self.finish_bytes_index_assign(list, index, value);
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
        if let Some(parts) = value.and_then(Branching::of_expr) {
            return self.check_return_branching(parts);
        }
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
                // A unit operand is still evaluated, e.g. `return r.unwrap()`
                // or `return log(x)` (RFC-0004 §4.2 #4).
                if matches!(value.kind, hir::ExprKind::Unit) {
                    return Some(hir::Stmt::Return(None));
                }
                Some(hir::Stmt::Group(hir::Block {
                    stmts: vec![hir::Stmt::Expr(value), hir::Stmt::Return(None)],
                }))
            }
            (Some(expr), ret) => {
                let value = self.check_expr_hint(expr, Some(ret));
                let value = self.returned_value(expr, value, ret)?;
                Some(hir::Stmt::Return(Some(value)))
            }
        }
    }

    /// `value`, checked from `expr`, as the result of a function returning
    /// `ret`, coerced to it; a mismatch is reported as for `return`, with a
    /// help that wraps the value when that would fit (RFC-0004 §4.2 #4).
    pub(crate) fn returned_value(
        &mut self,
        expr: &ast::Expr,
        value: hir::Expr,
        ret: TypeId,
    ) -> Option<hir::Expr> {
        if self.assignable(ret, value.ty) {
            return Some(self.coerce(value, ret));
        }
        match self.wrap_help(ret, value.ty, expr) {
            Some(help) => {
                let (e, f) = (self.types.name(ret), self.types.name(value.ty));
                self.error(
                    Diagnostic::error(format!("mismatched types: expected `{e}`, found `{f}`"))
                        .with_label(value.span, format!("expected `{e}`, found `{f}`"))
                        .with_help(help),
                );
            }
            None => self.mismatch(value.span, ret, value.ty),
        }
        None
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
        let (then_block, then_flow) = self.check_block(then, Discarded::If);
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
                    let (block, flow) = self.check_block(body, Discarded::If);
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
        self.fn_state.narrowed = narrow::join(then_flow, then_narrow, else_flow, else_narrow);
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
        let (body, _) = self.check_block(body, Discarded::While);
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
            Type::Bytes => (hir::IterKind::Bytes, TypeId::INT),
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
                            "`for` walks a `range(...)`, a `list<T>`, a `str`, `bytes`, \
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
            let (body, _) = checker.check_block(body, Discarded::For);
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
            let _ = checker.check_block(body, Discarded::For);
            checker.fn_state.loop_depth -= 1;
        });
        None
    }

    /// Whether `iter` is a call to the builtin `range`.
    pub(crate) fn is_range_call(&self, iter: &ast::Expr) -> bool {
        let ast::ExprKind::Call { callee, .. } = &iter.kind else {
            return false;
        };
        matches!(&callee.kind, ast::ExprKind::Name(n) if n.as_str() == "range" && self.means_builtin(n))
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
