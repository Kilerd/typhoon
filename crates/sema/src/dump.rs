//! A compact textual dump of the typed IR, used by tests to pin down what the
//! checker produced.

use std::fmt::Write;

use crate::hir::{
    Block, Expr, ExprKind, FStringPart, FloatOp, FormatSpec, Function, IntOp, IterKind, MinMax,
    NumberKind, Program, Stmt, Variant,
};

/// Renders a whole program as indented text.
///
/// ```
/// use typhoon_diag::{Diagnostics, SourceMap};
///
/// let src = "fn main() {\n    let x = 1\n}\n";
/// let mut sources = SourceMap::new();
/// let file = sources.add("main.ty", src);
/// let mut diags = Diagnostics::new();
/// let module = typhoon_parser::parse_module(file, src, &mut diags);
/// let program = typhoon_sema::check_module(&module, file, &mut diags).unwrap();
/// assert!(typhoon_sema::dump_program(&program).contains("x: int"));
/// ```
pub fn dump_program(program: &Program) -> String {
    let mut out = String::new();
    for func in &program.functions {
        dump_function(&mut out, program, func);
    }
    out
}

fn dump_function(out: &mut String, program: &Program, func: &Function) {
    let params: Vec<String> = func
        .params
        .iter()
        .map(|id| {
            let local = &func.locals[id.index()];
            format!("{}: {}", func.slot_name(*id), program.types.name(local.ty))
        })
        .collect();
    let _ = writeln!(
        out,
        "fn {}({}) -> {}",
        func.name,
        params.join(", "),
        program.types.name(func.ret)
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
        Stmt::ForEach {
            var,
            iter,
            over,
            body,
        } => {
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
        } => {
            dump_indexed_assign(
                out,
                program,
                func,
                &pad,
                IndexedAssign { target, key, value },
            );
        }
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

/// Borrowed parts of an indexed assignment statement (`target[key] = value`).
struct IndexedAssign<'a> {
    target: &'a Expr,
    key: &'a Expr,
    value: &'a Expr,
}

/// Renders an indexed assignment statement.
fn dump_indexed_assign(
    out: &mut String,
    program: &Program,
    func: &Function,
    pad: &str,
    assign: IndexedAssign<'_>,
) {
    let _ = writeln!(
        out,
        "{pad}{}[{}] = {}",
        dump_expr(program, func, assign.target),
        dump_expr(program, func, assign.key),
        dump_expr(program, func, assign.value)
    );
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
        ExprKind::Call { func: id, args, .. } => {
            format!("{}({})", program.function(*id).name, list(args))
        }
        ExprKind::IntToFloat(v) => format!("float({})", e(v)),
        ExprKind::FloatToInt(v) => format!("int({})", e(v)),
        ExprKind::FloatFence(v) => format!("fence({})", e(v)),
        ExprKind::IntAbs(v) | ExprKind::FloatAbs(v) => format!("abs({})", e(v)),
        ExprKind::IntMinMax { op, lhs, rhs } | ExprKind::FloatMinMax { op, lhs, rhs } => {
            let name = match op {
                MinMax::Min => "min",
                MinMax::Max => "max",
            };
            format!("{name}({}, {})", e(lhs), e(rhs))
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
        } => {
            let op = if *negated { "not in" } else { "in" };
            format!("({} {op} {})", e(needle), e(haystack))
        }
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
        ExprKind::DictNew { entries, .. } => {
            let inner: Vec<String> = entries
                .iter()
                .map(|(k, v)| format!("{}: {}", e(k), e(v)))
                .collect();
            format!("{{{}}}", inner.join(", "))
        }
        ExprKind::SetNew { items, .. } => {
            let inner: Vec<String> = items.iter().map(e).collect();
            format!("set({{{}}})", inner.join(", "))
        }
        ExprKind::DictGet { dict, key } => format!("{}[{}]", e(dict), e(key)),
        ExprKind::DictGetOr { dict, key, default } => {
            format!("{}.get({}, {})", e(dict), e(key), e(default))
        }
        ExprKind::DictPop { dict, key, default } => match default {
            Some(default) => format!("{}.pop({}, {})", e(dict), e(key), e(default)),
            None => format!("{}.pop({})", e(dict), e(key)),
        },
        ExprKind::HashContains {
            table,
            key,
            negated,
        } => {
            let op = if *negated { "not in" } else { "in" };
            format!("({} {op} {})", e(key), e(table))
        }
        ExprKind::HashLen(v) => format!("len({})", e(v)),
        ExprKind::HashKeys(v) => format!("keys({})", e(v)),
        ExprKind::DictValues(v) => format!("{}.values()", e(v)),
        ExprKind::DictItems(v) => format!("{}.items()", e(v)),
        ExprKind::SetAdd { set, value } => format!("{}.add({})", e(set), e(value)),
        ExprKind::SetRemove { set, value, strict } => {
            let name = if *strict { "remove" } else { "discard" };
            format!("{}.{name}({})", e(set), e(value))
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
    format!("{body}:{}", program.types.name(expr.ty))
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

fn dump_new(
    program: &Program,
    func: &Function,
    class: crate::types::StructId,
    fields: &[Expr],
) -> String {
    let info = program.types.class(class);
    let args: Vec<String> = info
        .fields
        .iter()
        .zip(fields)
        .map(|(f, value)| format!("{}={}", f.name, dump_expr(program, func, value)))
        .collect();
    format!("{}({})", info.name, args.join(", "))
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
