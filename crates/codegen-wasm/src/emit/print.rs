//! Printing: `print` and `eprint`, f-strings, and the writers and formatters
//! behind them, one per type (DESIGN §4.6, RFC-0010 §4.2 #2).

use typhoon_sema::hir;
use typhoon_sema::types::{Nominal, Type, TypeId};
use wasm_encoder::{BlockType, Instruction, ValType};

use super::Emitter;
use crate::rt::Rt;

impl<'p> Emitter<'p> {
    // -- print and formatting ------------------------------------------

    /// `print(a, b)` / `eprint(a, b)`: every argument is evaluated first, then
    /// written with a single space between them and a newline at the end
    /// (DESIGN §4.6, RFC-0010 §4.2 #2, §4.12 #4).
    pub(crate) fn print(&mut self, func: &'p hir::Function, args: &[hir::Expr], stderr: bool) {
        let values: Vec<(TypeId, Vec<u32>)> = args
            .iter()
            .map(|arg| (arg.ty, self.spill_expr(func, arg)))
            .collect();
        if stderr {
            self.call_rt(Rt::EprintBegin);
        }
        for (index, (ty, slots)) in values.iter().enumerate() {
            if index > 0 {
                self.call_rt(Rt::PrintSep);
            }
            // A container holding class instances is rendered first, so that
            // what their `__repr__`s print comes before it (DESIGN §3.11).
            if self.types.prints_with_user_code(*ty) {
                self.capture_repr(*ty, slots);
                let text = self.scratch(ValType::I32);
                self.ins(Instruction::LocalSet(text));
                self.print_value(TypeId::STR, &[text], false);
                continue;
            }
            self.print_value_in(*ty, slots, crate::PrintContext::top_level(stderr));
        }
        self.call_rt(if stderr { Rt::EprintEnd } else { Rt::PrintEnd });
    }

    /// Pushes what `print` writes for the spilled `value` inside a container,
    /// captured into a fresh `str`: `repr(x)` (DESIGN §3.11).
    pub(crate) fn capture_repr(&mut self, ty: TypeId, value: &[u32]) {
        self.call_rt(Rt::ReprBegin);
        self.print_value(ty, value, true);
        self.call_rt(Rt::ReprEnd);
    }

    /// An f-string: every hole is converted to a `str` and the pieces are
    /// concatenated left to right (DESIGN §3.7).
    pub(crate) fn fstring(&mut self, func: &'p hir::Function, parts: &[hir::FStringPart]) {
        let mut started = false;
        for part in parts {
            match part {
                hir::FStringPart::Literal(text) => {
                    self.push_string(text);
                }
                hir::FStringPart::Value { expr, spec } => {
                    let ty = expr.ty;
                    self.expr(func, expr);
                    self.format_value(ty, *spec);
                }
            }
            if started {
                self.call_rt(Rt::StrConcat);
            }
            started = true;
        }
        if !started {
            self.push_string("");
        }
    }

    /// Converts the scalar on top of the stack to a `str`, the way `print` and
    /// f-strings render it.
    pub(crate) fn format_value(&mut self, ty: TypeId, spec: hir::FormatSpec) {
        if let hir::FormatSpec::Fixed(precision) = spec {
            self.ins(Instruction::I64Const(i64::from(precision)));
            self.call_rt(Rt::StrFromFloatFixed);
            return;
        }
        match self.types.get(ty) {
            // `"None"`, or the payload formatted.
            Type::Optional(inner) => {
                let value = self.spill(ty);
                let payload = usize::from(self.types.is_tagged_optional(ty));
                let inner_value = value[payload..].to_vec();
                self.optional_present(ty, &value);
                self.open_if(BlockType::Result(ValType::I32));
                self.push_locals(&inner_value);
                self.format_value(inner, spec);
                self.else_();
                self.push_string("None");
                self.end();
            }
            Type::Str => {}
            Type::Int => self.call_rt(Rt::StrFromInt),
            Type::Float => self.call_rt(Rt::StrFromFloat),
            Type::Bool => self.call_rt(Rt::StrFromBool),
            // `str(obj)` and `{obj}`: its `__repr__` (DESIGN §3.11).
            Type::Struct(class) => self.class_repr(ty, class.into()),
            Type::Enum(id) => self.class_repr(ty, id.into()),
            // Not reachable: sema only lets a `str`, `int`, `float` or `bool`

            // into a hole. Mirror the native backend, which renders anything
            // else as the empty string.
            _ => {
                self.drop_value(ty);
                self.push_string("");
            }
        }
    }

    // -- printing ----------------------------------------------------------

    /// Writes a literal run of bytes to stdout, for the punctuation around a
    /// container.
    pub(crate) fn print_raw(&mut self, text: &str) {
        let (global, len) = self.raw_bytes(text);
        self.ins(Instruction::GlobalGet(global));
        self.ins(Instruction::I32Const(len as i32));
        self.call_rt(Rt::PrintStr);
    }

    /// Writes one spilled value the way `print` does (DESIGN §4.6).
    ///
    /// `quoted` is set inside a container, where a `str` prints as its repr —
    /// `["a", "b"]` — instead of verbatim.
    pub(crate) fn print_value(&mut self, ty: TypeId, value: &[u32], quoted: bool) {
        let ctx = if quoted {
            crate::PrintContext::Repr
        } else {
            crate::PrintContext::Stdout
        };
        self.print_value_in(ty, value, ctx);
    }

    /// Writes one spilled value in `ctx`, suspending any open capture buffer
    /// around a struct's `__repr__` when inside `repr` or `eprint`
    /// (RFC-0010 §4.2 #2).
    pub(crate) fn print_value_in(&mut self, ty: TypeId, value: &[u32], ctx: crate::PrintContext) {
        match self.types.get(ty) {
            Type::Int => {
                self.ins(Instruction::LocalGet(value[0]));
                self.call_rt(Rt::PrintInt);
            }
            Type::Float => {
                self.ins(Instruction::LocalGet(value[0]));
                self.call_rt(Rt::PrintFloat);
            }
            Type::Bool => {
                self.ins(Instruction::LocalGet(value[0]));
                self.call_rt(Rt::PrintBool);
            }
            Type::Str if ctx.is_quoted() => {
                self.ins(Instruction::LocalGet(value[0]));
                self.call_rt(Rt::PrintStrRepr);
            }
            Type::Str => {
                self.str_parts(value[0]);
                self.call_rt(Rt::PrintStr);
            }
            Type::Bytes => self.print_bytes_value(value[0]),
            Type::List(elem) => self.print_list(elem, value[0]),
            Type::Dict(key, value_ty) => self.print_dict(key, value_ty, value[0]),
            Type::Set(elem) => self.print_set(elem, value[0]),
            Type::Result(..) => self.print_result(ty, value),
            Type::Opaque(typhoon_sema::types::OpaqueKind::IoError) => {
                self.ins(Instruction::LocalGet(value[0]));
                self.call_rt(Rt::PrintIoError);
            }
            Type::Tuple(_) => {
                let members = self.layout.tuple_members(ty);
                self.print_raw("(");
                let mut start = 0;
                for (index, member) in members.iter().enumerate() {
                    if index > 0 {
                        self.print_raw(", ");
                    }
                    let width = self.flat(*member).len();
                    let slice: Vec<u32> = value[start..start + width].to_vec();
                    self.print_value(*member, &slice, true);
                    start += width;
                }
                // Python spells a one-member tuple `(1,)`.
                if members.len() == 1 {
                    self.print_raw(",");
                }
                self.print_raw(")");
            }
            // The value, or `None` (DESIGN §4.6).
            Type::Optional(inner) => {
                let payload = usize::from(self.types.is_tagged_optional(ty));
                let inner_value = value[payload..].to_vec();
                self.optional_present(ty, value);
                self.open_if(BlockType::Empty);
                self.print_value_in(inner, &inner_value, ctx);
                self.else_();
                self.print_raw("None");
                self.end();
            }
            Type::Struct(class) => self.print_class(ty, class.into(), value, ctx),
            Type::Enum(id) => self.print_class(ty, id.into(), value, ctx),
            _ => {}
        }
    }

    /// Writes a class instance or an enum value: whatever its `__repr__`
    /// returns, verbatim (DESIGN §3.11). Inside a container or `eprint` a
    /// capture is open: the method's own `print`s go to stdout, not into the
    /// capture buffer.
    fn print_class(&mut self, ty: TypeId, class: Nominal, value: &[u32], ctx: crate::PrintContext) {
        let user = ctx.in_capture() && self.program.protocols.repr_of(class).is_some();
        if user {
            self.call_rt(Rt::ReprSuspend);
        }
        self.push_locals(value);
        self.class_repr(ty, class);
        if user {
            self.call_rt(Rt::ReprResume);
        }
        let text = self.scratch(ValType::I32);
        self.ins(Instruction::LocalSet(text));
        self.str_parts(text);
        self.call_rt(Rt::PrintStr);
    }

    /// `[1, 2]`: an inline loop writing the elements with `, ` between them.
    fn print_list(&mut self, elem: TypeId, list: u32) {
        self.print_raw("[");

        let len = self.scratch(ValType::I64);
        self.list_len(list);
        self.ins(Instruction::LocalSet(len));
        let cursor = self.scratch(ValType::I64);
        self.ins(Instruction::I64Const(0));
        self.ins(Instruction::LocalSet(cursor));

        let done = self.open_block(BlockType::Empty);
        let head = self.open_loop(BlockType::Empty);

        self.ins(Instruction::LocalGet(cursor));
        self.ins(Instruction::LocalGet(len));
        self.ins(Instruction::I64LtS);
        self.ins(Instruction::I32Eqz);
        self.br_if(done);

        self.ins(Instruction::LocalGet(cursor));
        self.ins(Instruction::I64Const(0));
        self.ins(Instruction::I64Ne);
        self.open_if(BlockType::Empty);
        self.print_raw(", ");
        self.end();

        let data = self.list_data(list);
        let slot = self.elem_slot(data, elem, cursor);
        self.load_value(slot, elem, 0);
        let value = self.spill(elem);
        self.ins(Instruction::LocalGet(cursor));
        self.ins(Instruction::I64Const(1));
        self.ins(Instruction::I64Add);
        self.ins(Instruction::LocalSet(cursor));
        self.print_value(elem, &value, true);
        self.br(head);

        self.end();
        self.end();

        self.print_raw("]");
    }
}
