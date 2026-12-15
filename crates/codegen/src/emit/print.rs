//! Printing: `print` and `eprint`, f-strings, and the writers and formatters
//! behind them, one per type (DESIGN §4.6, RFC-0010 §4.2 #2).

use std::fmt::Write;

use typhoon_sema::hir;
use typhoon_sema::types::{Nominal, Type, TypeId};

use super::{Emitter, Tbaa};

impl<'p> Emitter<'p> {
    // -- print and formatting ------------------------------------------

    /// `print(a, b)` / `eprint(a, b)`: every argument is evaluated first, then
    /// written with a single space between them and a newline at the end
    /// (DESIGN section 4.6, RFC-0010 §4.2 #2, §4.12 #4).
    pub(super) fn print(&mut self, func: &'p hir::Function, args: &[hir::Expr], stderr: bool) {
        let values: Vec<(TypeId, String)> = args
            .iter()
            .map(|arg| (arg.ty, self.expr(func, arg)))
            .collect();
        if stderr {
            self.decls
                .insert("declare void @ty_eprint_begin() nounwind");
            self.emit("call void @ty_eprint_begin()");
        }
        for (index, (ty, value)) in values.iter().enumerate() {
            if index > 0 {
                self.decls.insert("declare void @ty_print_sep() nounwind");
                self.emit("call void @ty_print_sep()");
            }
            // A container holding class instances is rendered first, so that
            // what their `__repr__`s print comes before it (DESIGN §3.11).
            if self.types.prints_with_user_code(*ty) {
                let text = self.capture_repr(*ty, value);
                self.print_value(TypeId::STR, &text, false);
                continue;
            }
            self.print_value_in(*ty, value, super::PrintContext::top_level(stderr));
        }
        if stderr {
            self.decls.insert("declare void @ty_eprint_end() nounwind");
            self.emit("call void @ty_eprint_end()");
        } else {
            self.decls.insert("declare void @ty_print_end() nounwind");
            self.emit("call void @ty_print_end()");
        }
    }

    /// What `print` writes for `value` inside a container, captured into a
    /// fresh `str`: `repr(x)` (DESIGN §3.11).
    pub(super) fn capture_repr(&mut self, ty: TypeId, value: &str) -> String {
        self.capture_begin();
        self.print_value(ty, value, true);
        self.capture_end()
    }

    /// Starts redirecting what `print` writes into a capture buffer.
    pub(super) fn capture_begin(&mut self) {
        self.decls.insert("declare void @ty_repr_begin() nounwind");
        self.decls
            .insert("declare noalias ptr @ty_repr_end() nounwind");
        self.emit("call void @ty_repr_begin()");
    }

    /// Ends the capture [`Emitter::capture_begin`] started, returning its text
    /// as a fresh `str`.
    pub(super) fn capture_end(&mut self) -> String {
        let out = self.fresh();
        self.emit(&format!("{out} = call ptr @ty_repr_end()"));
        out
    }

    pub(super) fn concat(&mut self, lhs: &str, rhs: &str) -> String {
        self.decls
            .insert("declare noalias ptr @ty_str_concat(ptr nocapture readonly, ptr nocapture readonly) nounwind");
        let out = self.fresh();
        self.emit(&format!(
            "{out} = call ptr @ty_str_concat(ptr {lhs}, ptr {rhs})"
        ));
        out
    }

    /// An f-string: every hole is converted to a `str` and the pieces are
    /// concatenated left to right (DESIGN section 3.7).
    pub(super) fn fstring(
        &mut self,
        func: &'p hir::Function,
        parts: &[hir::FStringPart],
    ) -> String {
        let mut result: Option<String> = None;
        for part in parts {
            let piece = match part {
                hir::FStringPart::Literal(text) => self.string_literal(text),
                hir::FStringPart::Value { expr, spec } => {
                    let ty = expr.ty;
                    let value = self.expr(func, expr);
                    self.format_value(ty, &value, *spec)
                }
            };
            result = Some(match result {
                Some(left) => self.concat(&left, &piece),
                None => piece,
            });
        }
        result.unwrap_or_else(|| self.string_literal(""))
    }

    pub(super) fn format_value(
        &mut self,
        ty: TypeId,
        value: &str,
        spec: hir::FormatSpec,
    ) -> String {
        if let hir::FormatSpec::Fixed(precision) = spec {
            self.decls
                .insert("declare noalias ptr @ty_str_from_float_fixed(double, i64) nounwind");
            let out = self.fresh();
            self.emit(&format!(
                "{out} = call ptr @ty_str_from_float_fixed(double {value}, i64 {precision})"
            ));
            return out;
        }
        match self.types.get(ty) {
            Type::Optional(inner) => {
                // `"None"`, or the payload formatted, chosen through a slot.
                let slot = self.scratch("ptr", 8);
                let none = self.string_literal("None");
                self.emit(&format!("store ptr {none}, ptr {slot}, align 8"));
                let present = self.optional_present(ty, value);
                let some = self.fresh_label("fmt.some");
                let end = self.fresh_label("fmt.end");
                self.cond_br(&present, &some, &end);
                self.start_block(&some);
                let payload = self.optional_payload(ty, value);
                let text = self.format_value(inner, &payload, spec);
                self.emit(&format!("store ptr {text}, ptr {slot}, align 8"));
                self.br(&end);
                self.start_block(&end);
                let out = self.fresh();
                self.emit(&format!("{out} = load ptr, ptr {slot}, align 8"));
                out
            }
            Type::Str => value.to_string(),
            Type::Int => {
                self.decls
                    .insert("declare noalias ptr @ty_str_from_int(i64) nounwind");
                let out = self.fresh();
                self.emit(&format!("{out} = call ptr @ty_str_from_int(i64 {value})"));
                out
            }
            Type::Float => {
                self.decls
                    .insert("declare noalias ptr @ty_str_from_float(double) nounwind");
                let out = self.fresh();
                self.emit(&format!(
                    "{out} = call ptr @ty_str_from_float(double {value})"
                ));
                out
            }
            Type::Bool => {
                self.decls
                    .insert("declare noalias ptr @ty_str_from_bool(i8) nounwind");
                let byte = self.fresh();
                self.emit(&format!("{byte} = zext i1 {value} to i8"));
                let out = self.fresh();
                self.emit(&format!("{out} = call ptr @ty_str_from_bool(i8 {byte})"));
                out
            }
            // `str(obj)` and `{obj}`: its `__repr__` (DESIGN §3.11).
            Type::Struct(class) => self.class_repr(ty, class.into(), value),
            Type::Enum(id) => self.class_repr(ty, id.into(), value),
            _ => self.string_literal(""),
        }
    }

    // -- printing ----------------------------------------------------------

    /// Writes a literal run of bytes to stdout, for the punctuation around a
    /// container.
    pub(super) fn print_raw(&mut self, text: &str) {
        self.decls
            .insert("declare void @ty_print_str(ptr, i64) nounwind");
        let (global, len) = self.raw_bytes(text);
        self.emit(&format!("call void @ty_print_str(ptr {global}, i64 {len})"));
    }

    /// Writes one value the way `print` does (DESIGN §4.6).
    ///
    /// `quoted` is set inside a container, where a `str` prints as its repr —
    /// `["a", "b"]` — instead of verbatim.
    pub(super) fn print_value(&mut self, ty: TypeId, value: &str, quoted: bool) {
        let ctx = if quoted {
            super::PrintContext::Repr
        } else {
            super::PrintContext::Stdout
        };
        self.print_value_in(ty, value, ctx);
    }

    /// Writes one value in `ctx`, suspending any open capture buffer around a
    /// struct's `__repr__` when inside `repr` or `eprint` (RFC-0010 §4.2 #2).
    pub(super) fn print_value_in(&mut self, ty: TypeId, value: &str, ctx: super::PrintContext) {
        match self.types.get(ty) {
            Type::Int => {
                self.decls
                    .insert("declare void @ty_print_int(i64) nounwind");
                self.emit(&format!("call void @ty_print_int(i64 {value})"));
            }
            Type::Float => {
                self.decls
                    .insert("declare void @ty_print_float(double) nounwind");
                self.emit(&format!("call void @ty_print_float(double {value})"));
            }
            Type::Bool => {
                self.decls
                    .insert("declare void @ty_print_bool(i8) nounwind");
                let byte = self.widen(ty, value);
                self.emit(&format!("call void @ty_print_bool(i8 {byte})"));
            }
            Type::Str if ctx.is_quoted() => {
                self.decls
                    .insert("declare void @ty_print_str_repr(ptr) nounwind");
                self.emit(&format!("call void @ty_print_str_repr(ptr {value})"));
            }
            Type::Str => {
                self.decls
                    .insert("declare void @ty_print_str(ptr, i64) nounwind");
                let (bytes, len) = self.str_parts(value);
                self.emit(&format!("call void @ty_print_str(ptr {bytes}, i64 {len})"));
            }
            Type::Bytes => {
                self.decls
                    .insert("declare void @ty_print_bytes(ptr) nounwind");
                self.emit(&format!("call void @ty_print_bytes(ptr {value})"));
            }
            Type::List(elem) => self.print_list(elem, value),
            Type::Result(..) => self.print_result(ty, value),
            Type::Opaque(typhoon_sema::types::OpaqueKind::IoError) => {
                self.decls
                    .insert("declare void @ty_print_io_error(ptr) nounwind");
                self.emit(&format!("call void @ty_print_io_error(ptr {value})"));
            }
            Type::Dict(key, value_ty) => self.print_dict(key, value_ty, value),
            Type::Set(elem) => self.print_set(elem, value),
            Type::Tuple(id) => {
                let members = self.types.tuple_members(id).to_vec();
                let llvm = self.llvm_ty(ty);
                self.print_raw("(");
                for (index, member) in members.iter().enumerate() {
                    if index > 0 {
                        self.print_raw(", ");
                    }
                    let raw = self.fresh();
                    self.emit(&format!("{raw} = extractvalue {llvm} {value}, {index}"));
                    let raw = if self.types.get(*member) == Type::Bool {
                        let out = self.fresh();
                        self.emit(&format!("{out} = trunc i8 {raw} to i1"));
                        out
                    } else {
                        raw
                    };
                    self.print_value(*member, &raw, true);
                }
                // Python spells a one-member tuple `(1,)`.
                if members.len() == 1 {
                    self.print_raw(",");
                }
                self.print_raw(")");
            }
            // The value, or `None` (DESIGN §4.6).
            Type::Optional(inner) => {
                let present = self.optional_present(ty, value);
                let some = self.fresh_label("print.some");
                let none = self.fresh_label("print.none");
                let end = self.fresh_label("print.end");
                self.cond_br(&present, &some, &none);
                self.start_block(&some);
                let payload = self.optional_payload(ty, value);
                self.print_value_in(inner, &payload, ctx);
                self.br(&end);
                self.start_block(&none);
                self.print_raw("None");
                self.br(&end);
                self.start_block(&end);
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
    fn print_class(&mut self, ty: TypeId, class: Nominal, value: &str, ctx: super::PrintContext) {
        let user = ctx.in_capture() && self.program.protocols.repr_of(class).is_some();
        if user {
            self.decls
                .insert("declare void @ty_repr_suspend() nounwind");
            self.emit("call void @ty_repr_suspend()");
        }
        let text = self.class_repr(ty, class, value);
        if user {
            self.decls.insert("declare void @ty_repr_resume() nounwind");
            self.emit("call void @ty_repr_resume()");
        }
        self.decls
            .insert("declare void @ty_print_str(ptr, i64) nounwind");
        let (bytes, len) = self.str_parts(&text);
        self.emit(&format!("call void @ty_print_str(ptr {bytes}, i64 {len})"));
    }

    /// `[1, 2]`: an inline loop writing the elements with `, ` between them.
    fn print_list(&mut self, elem: TypeId, list: &str) {
        self.print_raw("[");
        let len = self.list_len(list);

        self.lbl += 1;
        let cursor = format!("%repr.iv.{}", self.lbl);
        let _ = writeln!(self.allocas, "  {cursor} = alloca i64, align 8");
        self.emit(&format!("store i64 0, ptr {cursor}, align 8"));

        let head = self.fresh_label("repr.cond");
        let body = self.fresh_label("repr.body");
        let sep = self.fresh_label("repr.sep");
        let item = self.fresh_label("repr.item");
        let end = self.fresh_label("repr.end");

        self.br(&head);
        self.start_block(&head);
        let index = self.fresh();
        self.emit(&format!("{index} = load i64, ptr {cursor}, align 8"));
        let more = self.binop("icmp slt", "i64", &index, &len);
        self.cond_br(&more, &body, &end);

        self.start_block(&body);
        let first = self.binop("icmp eq", "i64", &index, "0");
        self.cond_br(&first, &item, &sep);
        self.start_block(&sep);
        self.print_raw(", ");
        self.br(&item);

        self.start_block(&item);
        let data = self.list_data(list);
        let slot = self.elem_slot(&data, elem, &index);
        let value = self.load_slot(&slot, elem, Tbaa::ListData);
        let step = self.binop("add", "i64", &index, "1");
        self.emit(&format!("store i64 {step}, ptr {cursor}, align 8"));
        self.print_value(elem, &value, true);
        self.br(&head);

        self.start_block(&end);
        self.print_raw("]");
    }
}
