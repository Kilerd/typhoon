//! The walk from an occurrence of a value out to where it is used: through
//! the calls, macros, tuples, arrays, and struct literals around it.

use crate::sinks::{self, Shape};

use super::tree::{Group, Postfix, Tree};
use super::{MAX_DEPTH, Role, Step, TRANSPARENT, Walk, carried, finish};

impl Tree<'_> {
    /// The role of the value at tokens `a..=b`.
    pub(super) fn walk(&mut self, a: usize, b: usize, mut w: Walk) -> Role {
        if w.depth > MAX_DEPTH {
            return Role::Unknown;
        }
        let (b, postfix) = self.postfix(b);
        match postfix {
            Postfix::Inspected => return Role::Data,
            Postfix::Opaque => w.embedded = true,
            Postfix::Plain => {}
        }
        let Some(open) = self.parent[a] else {
            return self.statement(None, a, b, w);
        };
        match self.group(open) {
            Group::Block => self.statement(Some(open), a, b, w),
            Group::Index => Role::Data,
            Group::Struct(ty) => self.field(open, &ty, a, b, w),
            Group::Call(name) => self.call_arg(open, &name, a, b, w),
            Group::Macro(name) => self.macro_arg(open, &name, a, b, w),
            group @ (Group::Tuple | Group::Paren | Group::Array) => {
                self.element(open, &group, a, b, w)
            }
        }
    }

    pub(super) fn call_arg(
        &mut self,
        open: usize,
        name: &str,
        a: usize,
        b: usize,
        mut w: Walk,
    ) -> Role {
        let Some((k, first, last)) = self.segment(open, a) else {
            return Role::Unknown;
        };
        let direct = self.direct(first, last, a, b);
        w.embedded |= !direct;
        if let Some(shape) = sinks::call(self.path, name, k) {
            return if !w.embedded && w.path.is_empty() {
                Role::Source(shape)
            } else {
                finish(&w, Role::Piece)
            };
        }
        if !w.embedded && w.path.is_empty() && sinks::data_call(self.path, name) {
            return Role::Data;
        }
        w.named |= self.names_ty_file(open, k);
        let callee = self.path_start(open.saturating_sub(1));
        let end = self.close[open];
        if TRANSPARENT.contains(&name) && direct {
            return self.walk(callee, end, w);
        }
        // An unknown function: its result may carry the value.
        let mut out = w.deeper();
        out.embedded = true;
        let result = self.walk(callee, end, out);
        finish(&w, carried(result))
    }

    pub(super) fn macro_arg(
        &mut self,
        open: usize,
        name: &str,
        a: usize,
        b: usize,
        mut w: Walk,
    ) -> Role {
        let Some((k, first, last)) = self.segment(open, a) else {
            return Role::Unknown;
        };
        let direct = self.direct(first, last, a, b);
        w.embedded |= !direct;
        if sinks::data_macro(name) {
            return Role::Data;
        }
        let start = open.saturating_sub(2);
        let end = self.close[open];
        if name == "vec" {
            w.path.push(Step::Elem);
            return self.walk(start, end, w);
        }
        if name == "concat" || sinks::template_arg(name).is_some() {
            return if self.holds_program(open) {
                Role::InCall
            } else {
                Role::Data
            };
        }
        if let Some(shape) = sinks::macro_call(self.path, name, k) {
            return if !w.embedded && w.path.is_empty() {
                Role::Source(shape)
            } else {
                finish(&w, Role::Piece)
            };
        }
        let mut out = w.deeper();
        out.embedded = true;
        let result = self.walk(start, end, out);
        finish(&w, carried(result))
    }

    pub(super) fn element(
        &mut self,
        open: usize,
        group: &Group,
        a: usize,
        b: usize,
        mut w: Walk,
    ) -> Role {
        let Some((k, first, last)) = self.segment(open, a) else {
            return Role::Unknown;
        };
        w.embedded |= !self.direct(first, last, a, b);
        match group {
            Group::Tuple => {
                w.path.push(Step::Tuple(k));
                w.named |= self.names_ty_file(open, k);
            }
            Group::Array => w.path.push(Step::Elem),
            _ => {}
        }
        self.walk(open, self.close[open], w)
    }

    pub(super) fn field(&mut self, open: usize, ty: &str, a: usize, b: usize, mut w: Walk) -> Role {
        let Some((k, first, last)) = self.segment(open, a) else {
            return Role::Unknown;
        };
        let named_field = self.ident(first).filter(|_| self.is_punct(first + 1, b':'));
        let value = first + 2;
        let direct = named_field.is_some() && a >= value && self.direct(value, last, a, b);
        w.embedded |= !direct;
        if !w.embedded && w.path.is_empty() && named_field.is_some_and(|f| sinks::field(ty, f)) {
            return Role::Source(Shape::Module);
        }
        w.named |= self.names_ty_file(open, k);
        w.path.push(Step::Field);
        let start = self.path_start(open.saturating_sub(1));
        self.walk(start, self.close[open], w)
    }
}
