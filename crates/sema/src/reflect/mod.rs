//! Compile-time reflection (RFC-0016): `const match T`, `const if`,
//! `const for` (`@fields`, `@tuple_fields`), `const build` (structs and
//! tuples), `@field`, `@type_name`, and `@compile_error`.
//!
//! All reflection constructs expand completely during `sema` monomorphization
//! into existing HIR nodes (`Stmt::Group`, `GetField`, `TupleGet`, `SetField`,
//! `New`, `TupleNew`, literals), with zero backend or runtime changes.
//! Union/enum reflection (`@variants`, `@variant_fields`, `@members`,
//! `const match x as v(payload)`, `const build d {}`, `@union_tag`) stays
//! rejected with a placeholder diagnostic until reflection part 3 lands.

mod const_build;
mod const_eval;
mod const_for;
mod const_if;
mod const_match;
mod defer;
mod descriptors;
mod meta;
mod patterns;
mod precheck;
mod type_name;
mod visibility;

use std::collections::HashSet;

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use crate::block_values::{Checked, Context, Outcome};
use crate::check::{Checker, Flow};
use crate::hir;
use crate::types::{StructId, TupleId, TypeId};

/// Maximum compile-time reflection expansion steps per function instance
/// (RFC-0016 §4.12 #2).
pub(crate) const MAX_CONST_UNROLL_STEPS: usize = 4_096;

/// Maximum nesting depth of compile-time reflection constructs per function
/// instance (RFC-0016 §4.12 #2).
pub(crate) const MAX_CONST_DEPTH: usize = 16;

/// Maximum cumulative compile-time reflection expansion steps across the
/// entire program (RFC-0016 §4.12 #2).
pub(crate) const MAX_PROGRAM_CONST_STEPS: usize = 262_144;

/// Placeholder message for union/enum reflection constructs deferred to part 3.
const ENUM_REFLECTION_UNSUPPORTED: &str = "compile-time union/enum reflection is not supported yet";

/// A compile-time-only descriptor handle bound inside `const for` or
/// `const build` (RFC-0016 §4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConstDescriptor {
    /// A field of a concrete struct (`@fields(T)` / `const build S for f`).
    StructField { struct_id: StructId, field_idx: u32 },
    /// A positional member of a concrete tuple (`@tuple_fields(T)` /
    /// `const build tuple<...> for m`).
    TupleMember { tuple_id: TupleId, member_idx: u32 },
}

/// Lexical stack of active compile-time descriptors within the current
/// function body.
#[derive(Debug, Default)]
pub(crate) struct ConstBindings {
    entries: Vec<(String, ConstDescriptor, Span)>,
}

impl ConstBindings {
    /// Looks up the active descriptor bound to `name`.
    pub(crate) fn get(&self, name: &str) -> Option<(ConstDescriptor, Span)> {
        self.entries
            .iter()
            .rev()
            .find(|(n, _, _)| n == name)
            .map(|(_, d, s)| (*d, *s))
    }

    /// Whether `name` is currently bound as an active descriptor.
    pub(crate) fn contains(&self, name: &str) -> bool {
        self.entries.iter().any(|(n, _, _)| n == name)
    }

    /// Pushes a descriptor binding onto the lexical stack.
    pub(crate) fn push(&mut self, name: String, desc: ConstDescriptor, span: Span) {
        self.entries.push((name, desc, span));
    }

    /// Pops the innermost descriptor binding.
    pub(crate) fn pop(&mut self) {
        self.entries.pop();
    }
}

/// Per-function reflection state on [`FnState`](crate::check::FnState).
#[derive(Debug, Default)]
pub(crate) struct ReflectFnState {
    pub(crate) bindings: ConstBindings,
    pub(crate) unroll_steps: usize,
    pub(crate) depth: usize,
    pub(crate) const_for_depth: u32,
    pub(crate) saw_deferred_const: bool,
    pub(crate) step_limit_reported: bool,
    pub(crate) depth_limit_reported: bool,
    /// Deduplicates identical diagnostics across unrolled reflection
    /// iterations in non-generic functions (RFC-0016 §4.6 #2).
    pub(crate) seen_diags: HashSet<(String, Option<Span>)>,
    /// Target type of the most recently checked `const build`, used so a
    /// diverging `const build` in an unannotated `let` keeps its known type.
    pub(crate) last_build_ty: Option<TypeId>,
}

/// Mechanical `std` deferred reflection branch-coverage report (RFC-0016
/// §4.11 #4).
#[cfg(test)]
#[derive(Debug, Default)]
pub(crate) struct StdReflectCoverage {
    /// Deferred reflection arm/branch body spans declared in `is_std` modules.
    pub(crate) deferred: HashSet<Span>,
    /// Concrete `is_std` reflection arm/branch body spans actually entered.
    pub(crate) entered: HashSet<Span>,
}

#[cfg(test)]
impl StdReflectCoverage {
    /// Returns every deferred `is_std` reflection arm/branch span that was
    /// never entered during concrete instantiation.
    pub(crate) fn uncovered(&self) -> Vec<Span> {
        let mut out: Vec<Span> = self.deferred.difference(&self.entered).copied().collect();
        out.sort_by_key(|s| (s.file.0, s.start, s.end));
        out
    }
}

/// Program-wide reflection state on [`Generics`](crate::generics::Generics).
#[derive(Debug, Default)]
pub(crate) struct ProgramReflect {
    pub(crate) program_steps: usize,
    pub(crate) program_limit_reported: bool,
    /// `const match` keyword spans whose static pairwise subsumption has
    /// already been verified once (RFC-0016 §4.4 #3).
    pub(crate) checked_subsumption: HashSet<Span>,
    #[cfg(test)]
    pub(crate) std_deferred_arms: HashSet<Span>,
    #[cfg(test)]
    pub(crate) std_entered_arms: HashSet<Span>,
}

/// A value-producing reflection construct handled through `block_values`.
#[derive(Clone, Copy)]
pub(crate) enum ReflectValue<'a> {
    Match(&'a ast::ConstMatch, Span),
    If(&'a ast::ConstIf, Span),
    Build(&'a ast::Expr, &'a ast::ConstBuild),
}

impl<'a> ReflectValue<'a> {
    /// Extracts a value-producing reflection construct from a statement, when
    /// it can be the tail of an open-ended block (`const match` or
    /// `const if`).
    pub(crate) fn of_stmt(stmt: &'a ast::Stmt) -> Option<ReflectValue<'a>> {
        let ast::StmtKind::Reflect(reflect) = &stmt.kind else {
            return None;
        };
        match reflect.as_ref() {
            ast::ReflectStmt::ConstMatch(dispatch) => {
                Some(ReflectValue::Match(dispatch, stmt.span))
            }
            ast::ReflectStmt::ConstIf(chain) => Some(ReflectValue::If(chain, stmt.span)),
            ast::ReflectStmt::ConstFor(_) => None,
        }
    }

    /// Extracts a value-producing reflection construct from an expression
    /// (`const match`, `const if`, or `const build`).
    pub(crate) fn of_expr(expr: &'a ast::Expr) -> Option<ReflectValue<'a>> {
        let ast::ExprKind::Reflect(reflect) = &expr.kind else {
            return None;
        };
        match reflect.as_ref() {
            ast::ReflectExpr::ConstMatch(dispatch) => {
                Some(ReflectValue::Match(dispatch, expr.span))
            }
            ast::ReflectExpr::ConstIf(chain) => Some(ReflectValue::If(chain, expr.span)),
            ast::ReflectExpr::ConstBuild(build) => Some(ReflectValue::Build(expr, build)),
            ast::ReflectExpr::Meta(_) => None,
        }
    }

    /// Source span of the construct.
    pub(crate) fn span(self) -> Span {
        match self {
            ReflectValue::Match(_, span) | ReflectValue::If(_, span) => span,
            ReflectValue::Build(expr, _) => expr.span,
        }
    }
}

impl Checker<'_> {
    /// Reports a union/enum reflection construct that belongs to RFC-0016 part 3.
    pub(crate) fn reject_enum_reflection(&mut self, what: &str, span: Span) {
        self.error(
            Diagnostic::error(ENUM_REFLECTION_UNSUPPORTED)
                .with_label(
                    span,
                    format!("{what} is compile-time union/enum reflection"),
                )
                .with_note(
                    "compile-time union/enum reflection (RFC-0016, RFC-0018) is not supported yet",
                ),
        );
    }

    /// Checks a reflection statement (`const match`, `const if`, `const for`).
    pub(crate) fn check_reflect_stmt(
        &mut self,
        stmt: &ast::ReflectStmt,
    ) -> (Option<hir::Stmt>, Flow) {
        match stmt {
            ast::ReflectStmt::ConstMatch(dispatch) => self.check_const_match_stmt(dispatch),
            ast::ReflectStmt::ConstIf(chain) => self.check_const_if_stmt(chain),
            ast::ReflectStmt::ConstFor(unrolled) => self.check_const_for_stmt(unrolled),
        }
    }

    /// Checks a value-producing reflection construct in `ctx`.
    pub(crate) fn check_reflect_value(&mut self, value: ReflectValue<'_>, ctx: Context) -> Checked {
        match value {
            ReflectValue::Match(dispatch, _) => self.check_const_match_value(dispatch, ctx),
            ReflectValue::If(chain, span) => self.check_const_if_value(chain, span, ctx),
            ReflectValue::Build(expr, build) => self.check_const_build(expr, build, ctx),
        }
    }

    /// Checks a reflection expression in ordinary expression position.
    pub(crate) fn check_reflect_expr(
        &mut self,
        expr: &ast::Expr,
        reflect: &ast::ReflectExpr,
    ) -> hir::Expr {
        let span = expr.span;
        let misplaced = match reflect {
            ast::ReflectExpr::Meta(meta) => return self.check_meta_expr(meta, span),
            // Misplaced value forms were already reported by the parser.
            ast::ReflectExpr::ConstMatch(d) => ReflectValue::Match(d, span),
            ast::ReflectExpr::ConstIf(c) => ReflectValue::If(c, span),
            ast::ReflectExpr::ConstBuild(b) => ReflectValue::Build(expr, b),
        };
        let unknown = Context::Target {
            ty: TypeId::ERROR,
            returns: false,
        };
        let _ = self.check_reflect_value(misplaced, unknown);
        self.error_expr(span)
    }

    /// Charges one compile-time expansion step against both the per-instance
    /// and program-wide budgets (RFC-0016 §4.12 #2, §4.14 #19).
    pub(super) fn charge_const_step(&mut self, span: Span) -> bool {
        if self.fn_state.reflect.unroll_steps >= MAX_CONST_UNROLL_STEPS {
            if !self.fn_state.reflect.step_limit_reported {
                self.fn_state.reflect.step_limit_reported = true;
                let fn_name = self.fn_state.fn_name.clone();
                self.error(
                    Diagnostic::error(format!(
                        "compile-time reflection in `{fn_name}` exceeded the \
                         {MAX_CONST_UNROLL_STEPS}-step expansion budget"
                    ))
                    .with_label(span, "expansion budget exceeded here")
                    .with_note(
                        "compile-time reflection expansion is bounded per function instance",
                    ),
                );
            }
            return false;
        }
        if self.generics.reflect.program_steps >= MAX_PROGRAM_CONST_STEPS {
            if !self.generics.must_use.in_pass && !self.generics.reflect.program_limit_reported {
                self.generics.reflect.program_limit_reported = true;
                self.error(
                    Diagnostic::error(format!(
                        "program-wide compile-time reflection exceeded the \
                         {MAX_PROGRAM_CONST_STEPS}-step expansion budget"
                    ))
                    .with_label(span, "program-wide expansion budget exceeded here")
                    .with_note("compile-time reflection expansion is bounded across the program"),
                );
            }
            return false;
        }
        self.fn_state.reflect.unroll_steps += 1;
        self.generics.reflect.program_steps += 1;
        true
    }

    /// Runs `f` with reflection nesting depth incremented by 1, returning
    /// `None` and reporting §4.14 #19 if `MAX_CONST_DEPTH` would be exceeded.
    pub(super) fn in_const_depth<T>(
        &mut self,
        span: Span,
        f: impl FnOnce(&mut Self) -> T,
    ) -> Option<T> {
        if self.fn_state.reflect.depth >= MAX_CONST_DEPTH {
            if !self.fn_state.reflect.depth_limit_reported {
                self.fn_state.reflect.depth_limit_reported = true;
                self.error(
                    Diagnostic::error(format!(
                        "compile-time reflection exceeded the maximum nesting depth of \
                         {MAX_CONST_DEPTH}"
                    ))
                    .with_label(span, "nesting depth limit exceeded here")
                    .with_note("nested reflection constructs are limited to depth 16"),
                );
            }
            return None;
        }
        self.fn_state.reflect.depth += 1;
        let out = f(self);
        self.fn_state.reflect.depth -= 1;
        Some(out)
    }

    /// Produces a placeholder [`Checked`] value for a deferred reflection
    /// construct during definition-time checking (RFC-0016 §4.11 #2).
    pub(super) fn deferred_value_checked(&self, ctx: Context, span: Span) -> Checked {
        match ctx {
            Context::Discard(_) => Checked::bare(Outcome::Diverges),
            Context::Target { ty, .. } => {
                let placeholder = hir::Expr {
                    kind: hir::ExprKind::Unit,
                    ty,
                    span,
                };
                Checked::bare(Outcome::Value(
                    crate::block_values::Tail::Expr(placeholder),
                    ty,
                ))
            }
            Context::NoTarget => Checked::bare(Outcome::reported(span)),
        }
    }
}

#[cfg(test)]
mod tests;
