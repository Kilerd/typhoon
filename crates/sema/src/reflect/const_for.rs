//! `const for` bounded structural unrolling over `@fields(T)` and
//! `@tuple_fields(T)` (RFC-0016 §4.6 #1–#2).
//!
//! `@variants(T)` and `@variant_fields(v)` are enum reflection (PR 3) and were
//! already reported by `Qualify`.

use typhoon_ast as ast;
use typhoon_diag::Diagnostic;

use super::ConstDescriptor;
use crate::block_values::Discarded;
use crate::check::{Checker, Flow};
use crate::hir;
use crate::types::{Type, TypeId};

/// Outcome of resolving a `const for` iterable.
enum ResolvedIter {
    /// Concrete list of descriptors to unroll.
    Descriptors(Vec<ConstDescriptor>),
    /// Deferred at definition time because the inspected type is opaque.
    Deferred,
    /// Already reported error (or enum reflection placeholder).
    Error,
}

impl Checker<'_> {
    /// Checks and unrolls `const for d in @fields(T) / @tuple_fields(T) { ... }`.
    pub(super) fn check_const_for_stmt(
        &mut self,
        unrolled: &ast::ConstFor,
    ) -> (Option<hir::Stmt>, Flow) {
        let descriptors = match self.resolve_const_iter(unrolled) {
            ResolvedIter::Descriptors(list) => list,
            ResolvedIter::Deferred => {
                self.record_std_deferred_arm(unrolled.body.span);
                self.defer_block_with(&unrolled.body, Some(&unrolled.var), &[], false);
                self.assume_const_for_ran(unrolled);
                return (None, Flow::Diverges);
            }
            ResolvedIter::Error => {
                self.assume_const_for_ran(unrolled);
                return (None, Flow::Diverges);
            }
        };
        if descriptors.is_empty() {
            return (Some(hir::Stmt::Group(hir::Block::default())), Flow::Falls);
        }
        self.record_std_entered_arm(unrolled.body.span);
        let bind_name = unrolled.var.as_str() != "_";
        let Some((stmts, flow)) = self.in_const_depth(unrolled.keyword, |checker| {
            checker.fn_state.reflect.const_for_depth += 1;
            let mut stmts = Vec::new();
            let mut flow = Flow::Falls;
            for desc in descriptors {
                if !checker.charge_const_step(unrolled.keyword) {
                    break;
                }
                if bind_name {
                    checker.fn_state.reflect.bindings.push(
                        unrolled.var.name.clone(),
                        desc,
                        unrolled.var.span,
                    );
                }
                let entry_assigned = checker.fn_state.assigned.clone();
                let (block, iter_flow) = checker.check_block(&unrolled.body, Discarded::ConstFor);
                if iter_flow.diverges() {
                    checker.fn_state.assigned = entry_assigned;
                }
                if bind_name {
                    checker.fn_state.reflect.bindings.pop();
                }
                if flow == Flow::Falls {
                    stmts.extend(block.stmts);
                }
                if iter_flow.diverges() {
                    flow = Flow::Diverges;
                }
            }
            checker.fn_state.reflect.const_for_depth -= 1;
            (stmts, flow)
        }) else {
            return (None, Flow::Falls);
        };
        (Some(hir::Stmt::Group(hir::Block { stmts })), flow)
    }

    fn resolve_const_iter(&mut self, unrolled: &ast::ConstFor) -> ResolvedIter {
        match &unrolled.iter {
            ast::ConstIter::Fields(ty_expr) => {
                self.validate_descriptor_binder(&unrolled.var);
                let ty = self.resolve_type(ty_expr);
                if self.generics.validating && self.contains_opaque_param(ty) {
                    return ResolvedIter::Deferred;
                }
                if ty == TypeId::ERROR {
                    return ResolvedIter::Error;
                }
                let Type::Struct(sid) = self.types.get(ty) else {
                    let found = self.types.name(ty);
                    self.error(
                        Diagnostic::error(format!(
                            "`@fields(...)` requires a `struct` type, found `{found}`"
                        ))
                        .with_label(
                            ty_expr.span,
                            format!("expected a `struct`, found `{found}`"),
                        ),
                    );
                    return ResolvedIter::Error;
                };
                if self.is_opaque(sid) {
                    if self.generics.validating {
                        return ResolvedIter::Deferred;
                    }
                    self.error(
                        Diagnostic::error("`@fields(...)` requires a concrete `struct` type")
                            .with_label(ty_expr.span, "type parameter is not concrete"),
                    );
                    return ResolvedIter::Error;
                }
                self.check_reflect_struct_visibility(sid, unrolled.iter_span);
                let count = self.types.class(sid).fields.len();
                let list = (0..count as u32)
                    .map(|field_idx| ConstDescriptor::StructField {
                        struct_id: sid,
                        field_idx,
                    })
                    .collect();
                ResolvedIter::Descriptors(list)
            }
            ast::ConstIter::TupleFields(ty_expr) => {
                self.validate_descriptor_binder(&unrolled.var);
                let ty = self.resolve_type(ty_expr);
                if self.generics.validating && self.contains_opaque_param(ty) {
                    return ResolvedIter::Deferred;
                }
                if ty == TypeId::ERROR {
                    return ResolvedIter::Error;
                }
                let Type::Tuple(tid) = self.types.get(ty) else {
                    let found = self.types.name(ty);
                    self.error(
                        Diagnostic::error(format!(
                            "`@tuple_fields(...)` requires a `tuple` type, found `{found}`"
                        ))
                        .with_label(ty_expr.span, format!("expected a `tuple`, found `{found}`")),
                    );
                    return ResolvedIter::Error;
                };
                let count = self.types.tuple_members(tid).len();
                let list = (0..count as u32)
                    .map(|member_idx| ConstDescriptor::TupleMember {
                        tuple_id: tid,
                        member_idx,
                    })
                    .collect();
                ResolvedIter::Descriptors(list)
            }
            // Union/enum iterables were already reported by Qualify.
            ast::ConstIter::Variants(_)
            | ast::ConstIter::VariantFields(_)
            | ast::ConstIter::Members(_) => ResolvedIter::Error,
        }
    }
}
