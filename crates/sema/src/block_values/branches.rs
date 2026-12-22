//! What `if` and `match` expressions share (RFC-0015 §4.6, §4.7 #3): each
//! is one value made of several blocks, the branches of the one and the
//! arms of the other, which are checked in the context of its position and
//! judged together.

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use super::{Checked, Context, IfParts, NoValue, Outcome, SemiStmt};
use crate::check::Checker;
use crate::matching::MatchParts;
use crate::reflect::ReflectValue;
use crate::types::TypeId;

/// An `if`, `match`, or compile-time reflection construct whose value is used.
#[derive(Clone, Copy)]
pub(crate) enum Branching<'a> {
    If(IfParts<'a>),
    Match(MatchParts<'a>),
    Reflect(ReflectValue<'a>),
}

impl<'a> Branching<'a> {
    /// The parts of `stmt` when it is an `if`, `match`, `const if`, or
    /// `const match` statement.
    pub(crate) fn of(stmt: &'a ast::Stmt) -> Option<Branching<'a>> {
        IfParts::of(stmt)
            .map(Branching::If)
            .or_else(|| MatchParts::of(stmt).map(Branching::Match))
            .or_else(|| ReflectValue::of_stmt(stmt).map(Branching::Reflect))
    }

    /// The parts of `expr` when it is an `if`, `match`, `const if`,
    /// `const match`, or `const build` expression.
    pub(crate) fn of_expr(expr: &'a ast::Expr) -> Option<Branching<'a>> {
        IfParts::of_expr(expr)
            .map(Branching::If)
            .or_else(|| MatchParts::of_expr(expr).map(Branching::Match))
            .or_else(|| ReflectValue::of_expr(expr).map(Branching::Reflect))
    }

    /// From the keyword to the end of the last block.
    pub(crate) fn span(self) -> Span {
        match self {
            Branching::If(parts) => parts.span,
            Branching::Match(parts) => parts.span,
            Branching::Reflect(parts) => parts.span(),
        }
    }

    fn construct(self) -> Construct {
        match self {
            Branching::If(_) => Construct::If,
            Branching::Match(_) => Construct::Match,
            Branching::Reflect(ReflectValue::Match(..)) => Construct::ConstMatch,
            Branching::Reflect(ReflectValue::If(..)) => Construct::ConstIf,
            Branching::Reflect(ReflectValue::Build(..)) => Construct::ConstBuild,
        }
    }
}

/// Which construct a diagnostic is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Construct {
    If,
    Match,
    ConstMatch,
    ConstIf,
    ConstBuild,
}

impl Construct {
    /// The keyword spelling of the construct.
    fn keyword(self) -> &'static str {
        match self {
            Construct::If => "if",
            Construct::Match => "match",
            Construct::ConstMatch => "const match",
            Construct::ConstIf => "const if",
            Construct::ConstBuild => "const build",
        }
    }
}

/// One branch of an `if` expression, or one arm of a `match` expression, as
/// its diagnostics see it.
pub(crate) struct Branch {
    /// `` `if` branch ``, `` `else if` branch ``, `` `else` branch `` or
    /// `match arm`.
    kind: &'static str,
    /// The `}` that ends it.
    close: Span,
    result: BranchResult,
}

/// What a branch produces.
enum BranchResult {
    /// A value of the type, written at the span.
    Value(TypeId, Span),
    Diverges,
    NoValue(NoValue),
}

impl Branch {
    /// The branch `kind` whose source is `block`, checked into `checked`,
    /// whose reason for having no value it takes.
    pub(crate) fn of(kind: &'static str, block: &ast::Block, checked: &mut Checked) -> Branch {
        let result = match &mut checked.outcome {
            Outcome::Value(tail, ty) => BranchResult::Value(*ty, tail.span()),
            Outcome::Diverges => BranchResult::Diverges,
            Outcome::NoValue(missing) => {
                BranchResult::NoValue(std::mem::replace(missing, NoValue::Plain))
            }
        };
        let end = block.span.end;
        let close = Span::new(
            block.span.file,
            end.saturating_sub(1).max(block.span.start),
            end,
        );
        Branch {
            kind,
            close,
            result,
        }
    }
}

/// The type of the first of `branches` with a value, and where it is.
pub(crate) fn first_value(branches: &[Branch]) -> Option<(TypeId, Span)> {
    branches.iter().find_map(|branch| match branch.result {
        BranchResult::Value(ty, span) => Some((ty, span)),
        _ => None,
    })
}

impl Checker<'_> {
    /// Checks the `if`, `match`, or reflection expression `parts`, whose
    /// branches are in `ctx`.
    pub(crate) fn check_branching(&mut self, parts: Branching<'_>, ctx: Context) -> Checked {
        match parts {
            Branching::If(parts) => self.check_if_value(parts, ctx),
            Branching::Match(parts) => self.check_match_value(parts, ctx),
            Branching::Reflect(parts) => self.check_reflect_value(parts, ctx),
        }
    }

    /// Reports what is wrong with the branches of an `if` or the arms of a
    /// `match` together, and returns its type: branch types that differ
    /// without a target (RFC-0015 §4.10 #6), and branches without a value
    /// (#7).
    pub(crate) fn judge_branches(
        &mut self,
        construct: Construct,
        ctx: Context,
        branches: Vec<Branch>,
    ) -> TypeId {
        let first = first_value(&branches);
        let first_idx = branches
            .iter()
            .position(|b| matches!(b.result, BranchResult::Value(..)));
        let values: Vec<TypeId> = branches
            .iter()
            .filter_map(|branch| match branch.result {
                BranchResult::Value(ty, _) => Some(ty),
                _ => None,
            })
            .collect();
        let no_value = branches
            .iter()
            .any(|branch| matches!(branch.result, BranchResult::NoValue(_)));
        let ty = match (ctx, first) {
            (Context::Target { ty, .. }, _) => ty,
            (Context::Discard(_), _) => TypeId::UNIT,
            // #7 already says that a variable cannot hold `None`.
            (Context::NoTarget, Some((TypeId::UNIT, _))) if no_value => TypeId::ERROR,
            (Context::NoTarget, Some((first, _))) if values.iter().all(|ty| *ty == first) => first,
            (Context::NoTarget, _) => TypeId::ERROR,
        };
        for (idx, branch) in branches.into_iter().enumerate() {
            match branch.result {
                BranchResult::Value(found, span) => {
                    if let (Context::NoTarget, Some((first_ty, first_span))) = (ctx, first)
                        && Some(idx) != first_idx
                    {
                        let first = (first_ty, first_span);
                        self.report_branch_types(construct, first, found, span);
                    }
                }
                BranchResult::NoValue(missing) => {
                    let branch = (branch.kind, branch.close);
                    self.report_branch_without_value(construct, branch, missing, ctx, &values);
                }
                BranchResult::Diverges => {}
            }
        }
        ty
    }

    /// `` `if` and `else` have incompatible types `` or `` `match` arms
    /// have incompatible types `` (RFC-0015 §4.10 #6), without an expected
    /// type; `first` is the type of the first branch with a value, and
    /// where it is.
    fn report_branch_types(
        &mut self,
        construct: Construct,
        (first, first_span): (TypeId, Span),
        found: TypeId,
        span: Span,
    ) {
        if first == found || first == TypeId::ERROR || found == TypeId::ERROR {
            return;
        }
        let (want, got) = (self.types.name(first), self.types.name(found));
        let message = match construct {
            Construct::If => "`if` and `else` have incompatible types",
            Construct::Match => "`match` arms have incompatible types",
            Construct::ConstMatch => "`const match` arms have incompatible types",
            Construct::ConstIf => "`const if` branches have incompatible types",
            Construct::ConstBuild => "`const build` body has an incompatible type",
        };
        let mut diag = Diagnostic::error(message)
            .with_label(span, format!("expected `{want}`, found `{got}`"));
        if first_span != span {
            diag = diag.with_secondary(first_span, format!("this branch is `{want}`"));
        } else {
            diag = diag.with_note(format!("an earlier variant arm produced `{want}`"));
        }
        let value = match (first, found) {
            (TypeId::UNIT, value) | (value, TypeId::UNIT) => Some(self.types.name(value)),
            _ => None,
        };
        if let Some(value) = value {
            diag = diag.with_help(format!(
                "annotate the type, e.g. `let x: {value} | None = {} ...`",
                construct.keyword()
            ));
        }
        self.error(diag);
    }

    /// `` this `else` branch has no value `` or `this match arm has no
    /// value` (RFC-0015 §4.10 #7); `branch` is its kind and its closing `}`.
    /// In a target context the branch could end in a value of the target;
    /// in the no-target one, in a value of the type every other branch with
    /// a value has (`values`).
    fn report_branch_without_value(
        &mut self,
        construct: Construct,
        (kind, close): (&str, Span),
        missing: NoValue,
        ctx: Context,
        values: &[TypeId],
    ) {
        let semi = match missing {
            NoValue::Semi(semi) => Some(*semi),
            NoValue::Plain => None,
        };
        let target = match ctx {
            // The target is unknown after an error.
            Context::Discard(_)
            | Context::Target {
                ty: TypeId::ERROR, ..
            } => {
                if let Some(semi) = semi {
                    self.report_unused(semi);
                }
                return;
            }
            Context::Target { ty, .. } => Some(ty),
            Context::NoTarget => None,
        };
        let diag = Diagnostic::error(format!("this {kind} has no value"))
            .with_label(close, "the branch can reach its end without a value");
        match semi {
            Some(semi) if self.fits_branch(&semi, target, values) => {
                let diag = diag.with_secondary(semi.semi, "help: remove this `;`");
                self.report_replacing(diag, &semi);
                return;
            }
            Some(semi) => self.report_unused(semi),
            None => {}
        }
        let help = match (target, values.first()) {
            (Some(target), _) if self.types.as_optional(target).is_some() => {
                "end the branch with `None`".to_string()
            }
            (Some(ty), _) | (None, Some(&ty)) if ty != TypeId::UNIT && ty != TypeId::ERROR => {
                format!(
                    "end the branch with an expression of type `{}`",
                    self.types.name(ty)
                )
            }
            _ => match construct {
                Construct::If => {
                    "give the branches a value of one type that a variable can hold, or use \
                     an `if` statement"
                }
                Construct::Match => {
                    "give the arms a value of one type that a variable can hold, or use a \
                     `match` statement"
                }
                Construct::ConstMatch => {
                    "give the matched arm a value that a variable can hold, or use a \
                     `const match` statement"
                }
                Construct::ConstIf => {
                    "give the taken branch a value that a variable can hold, or use a \
                     `const if` statement"
                }
                Construct::ConstBuild => "end the `const build` body with a value for the field",
            }
            .to_string(),
        };
        self.error(diag.with_help(help));
    }

    /// Whether `semi` could be the value of a branch (RFC-0015 §4.5 #6):
    /// with a `target`, it could be assigned to it; without one, a variable
    /// can hold its type, and every branch with a value has exactly that
    /// type (`values`).
    fn fits_branch(&self, semi: &SemiStmt, target: Option<TypeId>, values: &[TypeId]) -> bool {
        match target {
            Some(target) => self.could_be(semi, target),
            None => {
                semi.ty != TypeId::UNIT
                    && semi.ty != TypeId::ERROR
                    && values.iter().all(|ty| *ty == semi.ty)
            }
        }
    }

    /// An `if` or `match` expression where no value position takes it,
    /// which only error recovery reaches: its branches are still checked,
    /// and it stands for an error.
    pub(crate) fn check_misplaced_branching(&mut self, expr: &ast::Expr) -> crate::hir::Expr {
        if let Some(parts) = Branching::of_expr(expr) {
            let unknown = Context::Target {
                ty: TypeId::ERROR,
                returns: false,
            };
            self.check_branching(parts, unknown);
        }
        self.error_expr(expr.span)
    }

    /// `` cannot infer the type of this `if`: every branch exits ``
    /// (RFC-0015 §4.10 #8), for an `if` or a `match` that initializes a
    /// `let` without a type.
    pub(crate) fn report_uninferred(&mut self, parts: Branching<'_>) {
        let (part, statement) = match parts.construct() {
            Construct::If => ("branch", "an `if` statement"),
            Construct::Match => ("arm", "a `match` statement"),
            Construct::ConstMatch => ("arm", "a `const match` statement"),
            Construct::ConstIf => ("branch", "a `const if` statement"),
            Construct::ConstBuild => ("field", "an explicit type annotation"),
        };
        let keyword = parts.construct().keyword();
        let help = if matches!(parts.construct(), Construct::ConstBuild) {
            "annotate the variable type explicitly".to_string()
        } else {
            format!("use {statement}, or annotate the type")
        };
        self.error(
            Diagnostic::error(format!(
                "cannot infer the type of this `{keyword}`: every branch exits"
            ))
            .with_label(
                parts.span(),
                format!("no {part} of this `{keyword}` produces a value"),
            )
            .with_help(help),
        );
    }
}
