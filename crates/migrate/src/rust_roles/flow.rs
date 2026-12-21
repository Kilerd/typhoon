//! The walk from an occurrence of a value out to where it is used: through
//! the calls, macros, tuples, arrays, and struct literals around it.

use crate::sinks::{self, Call, Callee, Shape};

use super::tree::{Group, Postfix, Tree};
use super::{MAX_DEPTH, Role, Step, TRANSPARENT, Walk, carried};

/// Methods that append their argument to the string they are called on.
const APPENDING: &[&str] = &["extend", "insert_str", "push", "push_str"];

/// What a call does with the argument the walk came through.
enum Taken {
    /// Source of this shape.
    Source(Shape),
    /// A table of `(file name, source)` pairs.
    Table,
    /// The content of a `.ty` file.
    File,
    /// Never source.
    Data,
    /// Nothing the tool knows.
    Unknown,
}

impl Tree<'_> {
    /// The role of the value at tokens `a..=b`.
    pub(super) fn walk(&mut self, a: usize, b: usize, mut w: Walk) -> Role {
        if w.depth > MAX_DEPTH {
            return Role::Unknown;
        }
        let (b, postfix, indexes) = self.postfix(b);
        for _ in 0..indexes {
            // An element of a table, or a part of a string.
            if w.path.last() == Some(&Step::Elem) {
                w.path.pop();
            } else {
                w.embedded = true;
            }
        }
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

    /// How the sink reads the literal at `at`, if the literal is a whole
    /// argument, perhaps after `&`, of a function or macro call that surely
    /// names the sink: the only literals the rewriter rewrites.
    pub(super) fn sink_argument(&self, at: usize) -> Option<Shape> {
        let open = self.parent.get(at).copied().flatten()?;
        let (k, first, last) = self.segment(open, at)?;
        if last != at || !(first..at).all(|t| self.is_punct(t, b'&')) {
            return None;
        }
        let (name, name_at, is_macro) = match self.group(open) {
            Group::Call(name) => (name, open.checked_sub(1)?, false),
            Group::Macro(name) => (name, open.checked_sub(2)?, true),
            _ => return None,
        };
        let call = Call {
            path: self.path,
            name: &name,
            arg: k,
            callee: self.callee(name_at),
            names: &self.names,
        };
        sinks::confirmed(&call, is_macro)
    }

    /// What the call whose arguments open at `open` does with its `k`th.
    fn taken(&self, open: usize, name: &str, k: usize) -> Taken {
        let call = Call {
            path: self.path,
            name,
            arg: k,
            callee: self.callee(open.saturating_sub(1)),
            names: &self.names,
        };
        if let Some(shape) = sinks::call(&call) {
            Taken::Source(shape)
        } else if sinks::table(&call) {
            Taken::Table
        } else if sinks::writes_file(&call) && k == 1 && self.names_ty(open, 0) {
            Taken::File
        } else if sinks::data_call(&call) {
            Taken::Data
        } else {
            Taken::Unknown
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
        // A closure's result is never passed as it is.
        let taken = if w.returned {
            Taken::Unknown
        } else {
            self.taken(open, name, k)
        };
        let whole = !w.embedded && w.path.is_empty();
        let file = [Step::Tuple(1, true), Step::Elem];
        match taken {
            Taken::Source(shape) if whole => return Role::Source(shape),
            Taken::File if whole => return Role::Source(Shape::Module),
            Taken::Table if !w.embedded && w.path == file => return Role::Source(Shape::Module),
            Taken::Source(_) | Taken::File | Taken::Table => return Role::Piece,
            Taken::Data if whole => return Role::Data,
            Taken::Data | Taken::Unknown => {}
        }
        let callee = self.path_start(open.saturating_sub(1));
        let end = self.close[open];
        if APPENDING.contains(&name)
            && self.callee(open.saturating_sub(1)) == Callee::Method
            && let Some(receiver) = self.receiver(open)
        {
            // The value becomes part of the string the method is called on.
            let mut out = w.deeper();
            out.embedded = true;
            return self.assigned(receiver, out);
        }
        if TRANSPARENT.contains(&name) && direct {
            return self.walk(callee, end, w);
        }
        // An unknown function: its result may carry the value.
        let mut out = w.deeper();
        out.embedded = true;
        let result = self.walk(callee, end, out);
        carried(result)
    }

    /// The variable a method whose arguments open at `open` is called on,
    /// as in `src.push_str(...)`.
    fn receiver(&self, open: usize) -> Option<usize> {
        let at = open.checked_sub(3)?;
        let plain = at == 0 || !(self.is_punct(at - 1, b'.') || self.is_punct(at - 1, b':'));
        (self.ident(at).is_some() && plain).then_some(at)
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
        let call = Call {
            path: self.path,
            name,
            arg: k,
            callee: self.callee(start),
            names: &self.names,
        };
        if let Some(shape) = sinks::macro_call(&call).filter(|_| !w.returned) {
            return if !w.embedded && w.path.is_empty() {
                Role::Source(shape)
            } else {
                Role::Piece
            };
        }
        let mut out = w.deeper();
        out.embedded = true;
        let result = self.walk(start, end, out);
        carried(result)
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
                let pair = k == 1 && self.segments(open).len() == 2 && self.names_ty(open, 0);
                w.path.push(Step::Tuple(k, pair));
            }
            Group::Array => w.path.push(Step::Elem),
            _ => {}
        }
        self.walk(open, self.close[open], w)
    }

    pub(super) fn field(&mut self, open: usize, ty: &str, a: usize, b: usize, mut w: Walk) -> Role {
        let Some((first, last)) = self.segment(open, a).map(|(_, first, last)| (first, last))
        else {
            return Role::Unknown;
        };
        let named_field = self.ident(first).filter(|_| self.is_punct(first + 1, b':'));
        let value = first + 2;
        let direct = named_field.is_some() && a >= value && self.direct(value, last, a, b);
        w.embedded |= !direct;
        if !w.embedded
            && !w.returned
            && w.path.is_empty()
            && named_field.is_some_and(|f| sinks::field(ty, f))
        {
            return Role::Source(Shape::Module);
        }
        w.path.push(Step::Field);
        let start = self.path_start(open.saturating_sub(1));
        self.walk(start, self.close[open], w)
    }
}
