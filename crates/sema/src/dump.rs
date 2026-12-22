//! A compact textual dump of the typed IR, used by tests to pin down what the
//! checker produced.

use std::fmt::Write;

use crate::hir::{
    Block, Expr, ExprKind, FStringPart, FloatOp, FormatSpec, FuncId, Function, IntOp, IterKind,
    MinMax, NumberKind, Program, Stmt, Variant,
};
use crate::types::{EnumId, EnumKind, EnumLayout, Nominal, SlotClass, StructId, VariantShape};

/// Renders a whole program as indented text.
///
/// ```
/// use typhoon_diag::{Diagnostics, SourceMap};
///
/// let src = "fn main() {\n    let x = 1;\n}\n";
/// let mut sources = SourceMap::new();
/// let file = sources.add("main.ty", src);
/// let mut diags = Diagnostics::new();
/// let module = typhoon_parser::parse_module(file, src, &mut diags);
/// let program = typhoon_sema::check_module(&module, file, &mut diags).unwrap();
/// assert!(typhoon_sema::dump_program(&program).contains("x: int"));
/// ```
pub fn dump_program(program: &Program) -> String {
    let mut out = String::new();
    dump_types(&mut out, program);
    for (idx, func) in program.functions.iter().enumerate() {
        dump_function(&mut out, program, idx, func);
    }
    out
}

/// Renders declared structs, unions, and enums in deterministic instance order
/// with their module and layout tier summary.
fn dump_types(out: &mut String, program: &Program) {
    for (idx, info) in program.types.classes().iter().enumerate() {
        let name = program.types.qualified_struct_name(StructId(idx as u32));
        let module = if info.path.module.is_empty() {
            "<entry>"
        } else {
            info.path.module.as_str()
        };
        let fields: Vec<String> = info
            .fields
            .iter()
            .map(|f| format!("{}: {}", f.name, program.types.name(f.ty)))
            .collect();
        let _ = writeln!(
            out,
            "struct #{idx} {name} [mod={module}, layout=Heap, pointers={}] {{ {} }}",
            info.has_pointers,
            fields.join(", ")
        );
    }
    for (idx, info) in program.types.enums().iter().enumerate() {
        let kind = match info.kind {
            EnumKind::Pure => "enum",
            EnumKind::Union => "union",
        };
        let name = program
            .types
            .qualified_nominal_name(Nominal::Enum(EnumId(idx as u32)));
        let module = if info.path.module.is_empty() {
            "<entry>"
        } else {
            info.path.module.as_str()
        };
        let layout = format_enum_layout(&info.layout, info.is_recursive);
        let _ = writeln!(out, "{kind} #{idx} {name} [mod={module}, layout={layout}]");
    }
}

/// Renders an enum or tagged union's frozen layout tier summary.
fn format_enum_layout(layout: &EnumLayout, is_recursive: bool) -> String {
    match layout {
        EnumLayout::Unit => "Tier1(Unit)".to_string(),
        EnumLayout::Inline(inline) => {
            let slots: Vec<&str> = inline
                .slots
                .iter()
                .map(|slot| match slot {
                    SlotClass::I8 => "i8",
                    SlotClass::I32 => "i32",
                    SlotClass::Ptr => "ptr",
                    SlotClass::I64 => "i64",
                    SlotClass::F64 => "f64",
                })
                .collect();
            format!("Tier2(Inline({}))", slots.join(","))
        }
        EnumLayout::Heap if is_recursive => "Tier3(Heap, recursive)".to_string(),
        EnumLayout::Heap => "Tier3(Heap)".to_string(),
    }
}

/// Extracts the declaring module identifier from a mangled HIR function symbol.
fn symbol_module(symbol: &str) -> String {
    if symbol.starts_with("ty_builtin_") {
        return "<builtin>".to_string();
    }
    let body = if let Some(rest) = symbol.strip_prefix("ty_method_") {
        let head = rest.split(".L").next().unwrap_or(rest);
        head.rsplit_once('.').map_or(head, |(owner, _)| owner)
    } else if let Some(rest) = symbol.strip_prefix("ty_user_") {
        rest.split(".L").next().unwrap_or(rest)
    } else {
        return "<entry>".to_string();
    };
    match body.rsplit_once('$') {
        Some((module, _)) => module.replace('$', "."),
        None => "<entry>".to_string(),
    }
}

/// Formats a non-canonical argument evaluation order suffix, or empty when
/// arguments evaluate strictly left-to-right (`0..len`).
fn format_eval_order(len: usize, eval_order: &[u32]) -> String {
    let canonical = eval_order.len() == len
        && eval_order
            .iter()
            .enumerate()
            .all(|(i, &slot)| slot as usize == i);
    if canonical {
        return String::new();
    }
    let items: Vec<String> = eval_order.iter().map(u32::to_string).collect();
    format!(" [eval={}]", items.join(","))
}

fn dump_function(out: &mut String, program: &Program, idx: usize, func: &Function) {
    let params: Vec<String> = func
        .params
        .iter()
        .map(|id| {
            let local = &func.locals[id.index()];
            format!("{}: {}", func.slot_name(*id), program.types.name(local.ty))
        })
        .collect();
    let module = symbol_module(&func.symbol);
    let _ = writeln!(
        out,
        "fn {}({}) -> {} [id={idx}, sym={}, mod={module}]",
        func.name,
        params.join(", "),
        program.types.name(func.ret),
        func.symbol,
    );
    let names = func.slot_names();
    for (local, name) in func.locals.iter().zip(&names).filter(|(l, _)| !l.is_param) {
        let _ = writeln!(out, "  local {name}: {}", program.types.name(local.ty));
    }
    dump_block(out, program, func, &func.body, 1);
}

fn dump_block(out: &mut String, program: &Program, func: &Function, block: &Block, depth: usize) {
    for stmt in &block.stmts {
        dump_stmt(out, program, func, stmt, depth);
    }
}

fn dump_stmt(out: &mut String, program: &Program, func: &Function, stmt: &Stmt, depth: usize) {
    let pad = "  ".repeat(depth);
    match stmt {
        Stmt::Assign { local, value } => {
            let _ = writeln!(
                out,
                "{pad}{} = {}",
                func.slot_name(*local),
                dump_expr(program, func, value)
            );
        }
        Stmt::Expr(expr) => {
            let _ = writeln!(out, "{pad}{}", dump_expr(program, func, expr));
        }
        Stmt::If { cond, then, else_ } => {
            let _ = writeln!(out, "{pad}if {}:", dump_expr(program, func, cond));
            dump_block(out, program, func, then, depth + 1);
            if let Some(else_) = else_ {
                let _ = writeln!(out, "{pad}else:");
                dump_block(out, program, func, else_, depth + 1);
            }
        }
        Stmt::While { cond, body } => {
            let _ = writeln!(out, "{pad}while {}:", dump_expr(program, func, cond));
            dump_block(out, program, func, body, depth + 1);
        }
        Stmt::ForRange { .. } => dump_for_range(out, program, func, stmt, depth),
        Stmt::ForEach { .. } => dump_for_each(out, program, func, stmt, depth),
        Stmt::Switch {
            scrutinee,
            cases,
            default,
        } => dump_switch(out, program, func, scrutinee, cases, default, depth),
        Stmt::SetIndex {
            list: target,
            index: key,
            value,
        }
        | Stmt::SetByte {
            bytes: target,
            index: key,
            value,
        }
        | Stmt::DictSet {
            dict: target,
            key,
            value,
        } => IndexedAssign { target, key, value }.dump(out, program, func, &pad),
        Stmt::SetField {
            obj,
            class,
            field,
            value,
        } => {
            let _ = writeln!(
                out,
                "{pad}{}.{} = {}",
                dump_expr(program, func, obj),
                program.types.class(*class).fields[*field as usize].name,
                dump_expr(program, func, value)
            );
        }
        Stmt::Group(block) => {
            dump_block(out, program, func, block, depth);
        }
        Stmt::Return(None) => {
            let _ = writeln!(out, "{pad}return");
        }
        Stmt::Return(Some(value)) => {
            let _ = writeln!(out, "{pad}return {}", dump_expr(program, func, value));
        }
        Stmt::Panic(message) => {
            let _ = writeln!(out, "{pad}panic({})", dump_expr(program, func, message));
        }
        Stmt::ProcessExit(code) => {
            let _ = writeln!(
                out,
                "{pad}std.process.exit({})",
                dump_expr(program, func, code)
            );
        }
        Stmt::Break => {
            let _ = writeln!(out, "{pad}break");
        }
        Stmt::Continue => {
            let _ = writeln!(out, "{pad}continue");
        }
    }
}

/// Renders a `for ... in range(...)` statement.
///
/// The caller guarantees `stmt` is [`Stmt::ForRange`].
fn dump_for_range(out: &mut String, program: &Program, func: &Function, stmt: &Stmt, depth: usize) {
    let Stmt::ForRange {
        var,
        start,
        stop,
        step,
        body,
    } = stmt
    else {
        // Caller guarantees `stmt` is `Stmt::ForRange` (only invoked from
        // `dump_stmt`'s `Stmt::ForRange` arm).
        return;
    };
    let pad = "  ".repeat(depth);
    let _ = writeln!(
        out,
        "{pad}for {} in range({}, {}, {}):",
        func.slot_name(*var),
        dump_expr(program, func, start),
        dump_expr(program, func, stop),
        dump_expr(program, func, step)
    );
    dump_block(out, program, func, body, depth + 1);
}

/// Renders a `for ... in` loop over a list, a `str` or a `bytes`.
///
/// The caller guarantees `stmt` is [`Stmt::ForEach`].
fn dump_for_each(out: &mut String, program: &Program, func: &Function, stmt: &Stmt, depth: usize) {
    let Stmt::ForEach {
        var,
        iter,
        over,
        body,
    } = stmt
    else {
        // Caller guarantees `stmt` is `Stmt::ForEach` (only invoked from
        // `dump_stmt`'s `Stmt::ForEach` arm).
        return;
    };
    let pad = "  ".repeat(depth);
    let what = match over {
        IterKind::List => "list",
        IterKind::Str => "str",
        IterKind::Bytes => "bytes",
    };
    let _ = writeln!(
        out,
        "{pad}for {} in {what} {}:",
        func.slot_name(*var),
        dump_expr(program, func, iter)
    );
    dump_block(out, program, func, body, depth + 1);
}

/// Renders a [`Stmt::Switch`]: one `case` per tag value, then `default`.
fn dump_switch(
    out: &mut String,
    program: &Program,
    func: &Function,
    scrutinee: &Expr,
    cases: &[(i64, Block)],
    default: &Block,
    depth: usize,
) {
    let pad = "  ".repeat(depth);
    let _ = writeln!(out, "{pad}switch {}:", dump_expr(program, func, scrutinee));
    for (value, block) in cases {
        let _ = writeln!(out, "{pad}  case {value}:");
        dump_block(out, program, func, block, depth + 2);
    }
    let _ = writeln!(out, "{pad}  default:");
    dump_block(out, program, func, default, depth + 2);
}

/// Borrowed parts of an indexed assignment statement (`target[key] = value`).
struct IndexedAssign<'a> {
    target: &'a Expr,
    key: &'a Expr,
    value: &'a Expr,
}

impl IndexedAssign<'_> {
    /// Renders this indexed assignment statement.
    fn dump(self, out: &mut String, program: &Program, func: &Function, pad: &str) {
        let _ = writeln!(
            out,
            "{pad}{}[{}] = {}",
            dump_expr(program, func, self.target),
            dump_expr(program, func, self.key),
            dump_expr(program, func, self.value)
        );
    }
}

/// Renders one expression, annotated with its type.
fn dump_expr(program: &Program, func: &Function, expr: &Expr) -> String {
    let e = |inner: &Expr| dump_expr(program, func, inner);
    let list = |items: &[Expr]| items.iter().map(&e).collect::<Vec<_>>().join(", ");
    let body = match &expr.kind {
        ExprKind::Int(v) => v.to_string(),
        ExprKind::Float(v) => format!("{v:?}"),
        ExprKind::Bool(v) => if *v { "True" } else { "False" }.to_string(),
        ExprKind::Str(v) => format!("{v:?}"),
        ExprKind::Unit => "None".to_string(),
        ExprKind::Local(id) => func.slot_name(*id),
        ExprKind::IntNeg(v) => format!("-{}", e(v)),
        ExprKind::IntNot(v) => format!("~{}", e(v)),
        ExprKind::FloatNeg(v) => format!("-{}", e(v)),
        ExprKind::Not(v) => format!("not {}", e(v)),
        ExprKind::IntBin { op, lhs, rhs } => {
            format!("({} {} {})", e(lhs), int_op_str(*op), e(rhs))
        }
        ExprKind::IntSquare(v) => format!("square({})", e(v)),
        ExprKind::FloatBin { op, lhs, rhs } => {
            format!("({} {} {})", e(lhs), float_op_str(*op), e(rhs))
        }
        ExprKind::FloatSqrt(v) => format!("sqrt({})", e(v)),
        ExprKind::FloatSquare(v) => format!("square({})", e(v)),
        ExprKind::IntDiv { lhs, rhs } => format!("({} / {})", e(lhs), e(rhs)),
        ExprKind::IntCmp { op, lhs, rhs }
        | ExprKind::FloatCmp { op, lhs, rhs }
        | ExprKind::BoolCmp { op, lhs, rhs }
        | ExprKind::StrCmp { op, lhs, rhs } => {
            format!("({} {} {})", e(lhs), cmp_op_str(*op), e(rhs))
        }
        ExprKind::StrConcat { lhs, rhs } => format!("({} + {})", e(lhs), e(rhs)),
        ExprKind::And { lhs, rhs } => format!("({} and {})", e(lhs), e(rhs)),
        ExprKind::Or { lhs, rhs } => format!("({} or {})", e(lhs), e(rhs)),
        ExprKind::Call { func: id, args, .. } => dump_call(program, func, *id, args),
        ExprKind::IntToFloat(v) => format!("float({})", e(v)),
        ExprKind::FloatToInt(v) => format!("int({})", e(v)),
        ExprKind::FloatFence(v) => format!("fence({})", e(v)),
        ExprKind::IntAbs(v) | ExprKind::FloatAbs(v) => format!("abs({})", e(v)),
        ExprKind::IntMinMax { op, lhs, rhs } | ExprKind::FloatMinMax { op, lhs, rhs } => {
            dump_min_max(program, func, *op, lhs, rhs)
        }
        ExprKind::Print { args, stderr } => dump_print(program, func, args, *stderr),
        ExprKind::FString(parts) => dump_fstring(program, func, parts),
        ExprKind::StrLen(v) | ExprKind::ListLen(v) => format!("len({})", e(v)),
        ExprKind::StrMethod { op, recv, args } => {
            format!("{}.{}({})", e(recv), op.as_str(), list(args))
        }
        ExprKind::StrFrom(v) => format!("str({})", e(v)),
        ExprKind::Repr(v) => format!("repr({})", e(v)),
        ExprKind::Hash(v) => format!("hash({})", e(v)),
        ExprKind::ListNew { items, .. } => format!("[{}]", list(items)),
        ExprKind::ListGet { list, index } => format!("{}[{}]", e(list), e(index)),
        ExprKind::ListAppend { list, value } => format!("{}.append({})", e(list), e(value)),
        ExprKind::ListPop(list) => format!("{}.pop()", e(list)),
        ExprKind::ListInsert { list, index, value } => {
            format!("{}.insert({}, {})", e(list), e(index), e(value))
        }
        ExprKind::ListClear(list) => format!("{}.clear()", e(list)),
        ExprKind::ListConcat { lhs, rhs } => format!("({} + {})", e(lhs), e(rhs)),
        ExprKind::Contains {
            haystack,
            needle,
            negated,
        } => dump_in(program, func, needle, haystack, *negated),
        ExprKind::TupleNew(items) => format!("({})", list(items)),
        ExprKind::TupleGet { tuple, index } => format!("{}[{index}]", e(tuple)),
        ExprKind::New { class, fields, .. } => dump_new(program, func, *class, fields),
        ExprKind::GetField { obj, class, field } => format!(
            "{}.{}",
            e(obj),
            program.types.class(*class).fields[*field as usize].name
        ),
        ExprKind::NoneRef => "None".to_string(),
        ExprKind::OptionalSome(v) => format!("some({})", e(v)),
        ExprKind::OptionalValue(v) => format!("value({})", e(v)),
        ExprKind::ListWithCapacity { cap, .. } => format!("list(capacity={})", e(cap)),
        ExprKind::Seq { stmts, value } => dump_seq(program, func, stmts, value),
        ExprKind::IsNone { value, negated } => {
            let op = if *negated { "is not" } else { "is" };
            format!("({} {op} None)", e(value))
        }
        ExprKind::RefEq { lhs, rhs, negated } => {
            let op = if *negated { "is not" } else { "is" };
            format!("({} {op} {})", e(lhs), e(rhs))
        }
        ExprKind::StructEq { op, lhs, rhs } => {
            format!("({} {} {})", e(lhs), cmp_op_str(*op), e(rhs))
        }
        ExprKind::EnumCtor {
            enum_id,
            variant_idx,
            args,
            ..
        } => dump_enum_ctor(program, func, *enum_id, *variant_idx, args),
        ExprKind::EnumTag(v) => format!("tag({})", e(v)),
        ExprKind::EnumField {
            value,
            enum_id,
            variant_idx,
            field_idx,
        } => dump_enum_field(program, func, value, *enum_id, *variant_idx, *field_idx),
        ExprKind::DictNew { entries, .. } => dump_dict_new(program, func, entries),
        ExprKind::SetNew { items, .. } => format!("set({{{}}})", list(items)),
        ExprKind::DictGet { dict, key } => format!("{}[{}]", e(dict), e(key)),
        ExprKind::DictGetOr { dict, key, default } => {
            format!("{}.get({}, {})", e(dict), e(key), e(default))
        }
        ExprKind::DictPop { dict, key, default } => {
            dump_dict_pop(program, func, dict, key, default.as_deref())
        }
        ExprKind::HashContains {
            table,
            key,
            negated,
        } => dump_in(program, func, key, table, *negated),
        ExprKind::HashLen(v) => format!("len({})", e(v)),
        ExprKind::HashKeys(v) => format!("keys({})", e(v)),
        ExprKind::DictValues(v) => format!("{}.values()", e(v)),
        ExprKind::DictItems(v) => format!("{}.items()", e(v)),
        ExprKind::SetAdd { set, value } => format!("{}.add({})", e(set), e(value)),
        ExprKind::SetRemove { set, value, strict } => {
            dump_set_remove(program, func, set, value, *strict)
        }
        ExprKind::TableProbe { table, hash, after } => {
            format!("probe({}, {}, {})", e(table), e(hash), e(after))
        }
        ExprKind::TableKey { table, pos } => format!("key_at({}, {})", e(table), e(pos)),
        ExprKind::Sorted(v) => format!("sorted({})", e(v)),
        ExprKind::StrSlice {
            string,
            start,
            stop,
        } => {
            format!("{}[{}:{}]", e(string), e(start), e(stop))
        }
        ExprKind::ResultCtor { variant, value } => format!("{variant}({})", e(value)),
        ExprKind::IsVariant {
            value,
            variant,
            negated,
        } => dump_is_variant(program, func, value, *variant, *negated),
        ExprKind::ResultPayload { value, variant } => format!("{variant}.payload({})", e(value)),
        ExprKind::Propagate { value, .. } => format!("{}?", e(value)),
        ExprKind::ResultUnwrap {
            value,
            expected,
            message,
        } => dump_result_unwrap(program, func, value, *expected, message.as_deref()),
        ExprKind::ResultUnwrapOr { value, default } => {
            format!("{}.unwrap_or({})", e(value), e(default))
        }
        ExprKind::ParseNumber { kind, text } => dump_parse_number(program, func, *kind, text),
        ExprKind::StdCall { func, args } => format!("{}({})", func.qualified_name(), list(args)),
        ExprKind::ExternCall(call) => format!("extern {}({})", call.display, list(&call.args)),
        ExprKind::Bytes(b) => dump_bytes_expr(program, func, b),
    };
    let suffix = eval_order_suffix(&expr.kind);
    format!("{body}:{}{suffix}", program.types.name(expr.ty))
}

/// Returns the non-canonical evaluation-order suffix for call/constructor nodes.
fn eval_order_suffix(kind: &ExprKind) -> String {
    match kind {
        ExprKind::Call {
            args, eval_order, ..
        }
        | ExprKind::EnumCtor {
            args, eval_order, ..
        } => format_eval_order(args.len(), eval_order),
        ExprKind::New {
            fields, eval_order, ..
        } => format_eval_order(fields.len(), eval_order),
        _ => String::new(),
    }
}

fn dump_print(program: &Program, func: &Function, args: &[Expr], stderr: bool) -> String {
    let name = if stderr { "eprint" } else { "print" };
    let rendered: Vec<String> = args
        .iter()
        .map(|arg| dump_expr(program, func, arg))
        .collect();
    format!("{name}({})", rendered.join(", "))
}

fn dump_seq(program: &Program, func: &Function, stmts: &Block, value: &Expr) -> String {
    let mut inner = String::new();
    dump_block(&mut inner, program, func, stmts, 0);
    let lines: Vec<&str> = inner.lines().map(str::trim).collect();
    format!(
        "{{ {}; {} }}",
        lines.join("; "),
        dump_expr(program, func, value)
    )
}

fn dump_bytes_expr(program: &Program, func: &Function, expr: &crate::hir::BytesExpr) -> String {
    use crate::hir::BytesExpr;
    let e = |x: &Expr| dump_expr(program, func, x);
    let list = |xs: &[Expr]| xs.iter().map(e).collect::<Vec<_>>().join(", ");
    match expr {
        BytesExpr::Literal(v) => format!("bytes({v:?})"),
        BytesExpr::Get { bytes, index } => format!("{}[{}]", e(bytes), e(index)),
        BytesExpr::Len(b) => format!("len({})", e(b)),
        BytesExpr::Slice { bytes, start, stop } => {
            format!("{}[{}:{}]", e(bytes), e(start), e(stop))
        }
        BytesExpr::Concat { lhs, rhs } => format!("({} + {})", e(lhs), e(rhs)),
        BytesExpr::Eq { op, lhs, rhs } => format!("({} {} {})", e(lhs), cmp_op_str(*op), e(rhs)),
        BytesExpr::Method { op, recv, args } => {
            format!("{}.{}({})", e(recv), op.as_str(), list(args))
        }
        BytesExpr::Ord(s) => format!("ord({})", e(s)),
        BytesExpr::Chr(n) => format!("chr({})", e(n)),
        BytesExpr::FloatToBits(x) => format!("{}.to_bits()", e(x)),
        BytesExpr::FloatFromBits(n) => format!("float.from_bits({})", e(n)),
    }
}

fn dump_fstring(program: &Program, func: &Function, parts: &[FStringPart]) -> String {
    let items: Vec<String> = parts
        .iter()
        .map(|part| match part {
            FStringPart::Literal(text) => format!("{text:?}"),
            FStringPart::Value { expr, spec } => match spec {
                FormatSpec::Display => format!("{{{}}}", dump_expr(program, func, expr)),
                FormatSpec::Fixed(n) => format!("{{{}:.{n}f}}", dump_expr(program, func, expr)),
            },
        })
        .collect();
    format!("f({})", items.join(", "))
}

fn dump_call(program: &Program, func: &Function, callee: FuncId, args: &[Expr]) -> String {
    let rendered: Vec<String> = args
        .iter()
        .map(|arg| dump_expr(program, func, arg))
        .collect();
    format!("{}({})", program.function(callee).name, rendered.join(", "))
}

fn dump_dict_pop(
    program: &Program,
    func: &Function,
    dict: &Expr,
    key: &Expr,
    default: Option<&Expr>,
) -> String {
    let d = dump_expr(program, func, dict);
    let k = dump_expr(program, func, key);
    match default {
        Some(default) => format!("{d}.pop({k}, {})", dump_expr(program, func, default)),
        None => format!("{d}.pop({k})"),
    }
}

fn dump_set_remove(
    program: &Program,
    func: &Function,
    set: &Expr,
    value: &Expr,
    strict: bool,
) -> String {
    let name = if strict { "remove" } else { "discard" };
    format!(
        "{}.{name}({})",
        dump_expr(program, func, set),
        dump_expr(program, func, value)
    )
}

fn dump_new(program: &Program, func: &Function, class: StructId, fields: &[Expr]) -> String {
    let info = program.types.class(class);
    let args: Vec<String> = info
        .fields
        .iter()
        .zip(fields)
        .map(|(f, value)| format!("{}={}", f.name, dump_expr(program, func, value)))
        .collect();
    format!("{}({})", info.name, args.join(", "))
}

fn dump_min_max(program: &Program, func: &Function, op: MinMax, lhs: &Expr, rhs: &Expr) -> String {
    let name = match op {
        MinMax::Min => "min",
        MinMax::Max => "max",
    };
    let e = |x: &Expr| dump_expr(program, func, x);
    format!("{name}({}, {})", e(lhs), e(rhs))
}

/// `needle in haystack`, or `not in`.
fn dump_in(
    program: &Program,
    func: &Function,
    needle: &Expr,
    haystack: &Expr,
    negated: bool,
) -> String {
    let op = if negated { "not in" } else { "in" };
    let e = |x: &Expr| dump_expr(program, func, x);
    format!("({} {op} {})", e(needle), e(haystack))
}

fn dump_dict_new(program: &Program, func: &Function, entries: &[(Expr, Expr)]) -> String {
    let e = |x: &Expr| dump_expr(program, func, x);
    let inner: Vec<String> = entries
        .iter()
        .map(|(k, v)| format!("{}: {}", e(k), e(v)))
        .collect();
    format!("{{{}}}", inner.join(", "))
}

/// `E.V`, `E.V(args)` or `E.V(name=value, ...)`.
fn dump_enum_ctor(
    program: &Program,
    func: &Function,
    enum_id: EnumId,
    variant: u32,
    args: &[Expr],
) -> String {
    let info = program.types.enum_info(enum_id);
    let Some(v) = info.variants.get(variant as usize) else {
        return format!("{}.<variant {variant}>", info.name);
    };
    let e = |x: &Expr| dump_expr(program, func, x);
    let rendered: Vec<String> = match &v.shape {
        VariantShape::Unit => return format!("{}.{}", info.name, v.name),
        VariantShape::Tuple(_) => args.iter().map(e).collect(),
        VariantShape::Named(fields) => fields
            .iter()
            .zip(args)
            .map(|(f, value)| format!("{}={}", f.name, e(value)))
            .collect(),
    };
    format!("{}.{}({})", info.name, v.name, rendered.join(", "))
}

/// `value.V.field`: field `field` of the variant `V` that `value` holds.
fn dump_enum_field(
    program: &Program,
    func: &Function,
    value: &Expr,
    enum_id: EnumId,
    variant: u32,
    field: u32,
) -> String {
    let info = program.types.enum_info(enum_id);
    let Some(v) = info.variants.get(variant as usize) else {
        return format!(
            "{}.<variant {variant}>.{field}",
            dump_expr(program, func, value)
        );
    };
    let field = match &v.shape {
        VariantShape::Named(fields) => fields
            .get(field as usize)
            .map_or_else(|| field.to_string(), |f| f.name.clone()),
        VariantShape::Unit | VariantShape::Tuple(_) => field.to_string(),
    };
    format!("{}.{}.{field}", dump_expr(program, func, value), v.name)
}

fn dump_is_variant(
    program: &Program,
    func: &Function,
    value: &Expr,
    variant: Variant,
    negated: bool,
) -> String {
    let op = if negated { "is not" } else { "is" };
    format!("({} {op} {variant})", dump_expr(program, func, value))
}

fn dump_result_unwrap(
    program: &Program,
    func: &Function,
    value: &Expr,
    expected: Variant,
    message: Option<&Expr>,
) -> String {
    let val = dump_expr(program, func, value);
    match (expected, message) {
        (_, Some(msg)) => format!("{val}.expect({})", dump_expr(program, func, msg)),
        (Variant::Ok, None) => format!("{val}.unwrap()"),
        (Variant::Err, None) => format!("{val}.unwrap_err()"),
    }
}

fn dump_parse_number(program: &Program, func: &Function, kind: NumberKind, text: &Expr) -> String {
    let text = dump_expr(program, func, text);
    match kind {
        NumberKind::Int => format!("int.parse({text})"),
        NumberKind::Float => format!("float.parse({text})"),
    }
}

fn int_op_str(op: IntOp) -> &'static str {
    match op {
        IntOp::Add => "+",
        IntOp::Sub => "-",
        IntOp::Mul => "*",
        IntOp::FloorDiv => "//",
        IntOp::Mod => "%",
        IntOp::Pow => "**",
        IntOp::BitAnd => "&",
        IntOp::BitOr => "|",
        IntOp::BitXor => "^",
        IntOp::Shl => "<<",
        IntOp::Shr => ">>",
    }
}

fn float_op_str(op: FloatOp) -> &'static str {
    match op {
        FloatOp::Add => "+",
        FloatOp::Sub => "-",
        FloatOp::Mul => "*",
        FloatOp::Div => "/",
        FloatOp::FloorDiv => "//",
        FloatOp::Mod => "%",
        FloatOp::Pow => "**",
    }
}

fn cmp_op_str(op: crate::hir::CmpOp) -> &'static str {
    match op {
        crate::hir::CmpOp::Eq => "==",
        crate::hir::CmpOp::Ne => "!=",
        crate::hir::CmpOp::Lt => "<",
        crate::hir::CmpOp::Le => "<=",
        crate::hir::CmpOp::Gt => ">",
        crate::hir::CmpOp::Ge => ">=",
    }
}
