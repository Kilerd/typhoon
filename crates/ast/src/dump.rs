//! A deterministic, compact pretty-printer for the AST, used by snapshot tests.
//!
//! Every node is printed on its own line as
//!
//! ```text
//! <indent><label ><Kind> <detail> @<start>..<end>
//! ```
//!
//! where the indentation shows nesting, `label` names the slot the child sits
//! in (`cond`, `body`, `lhs`, ...) and is omitted for positional children, and
//! the span is the node's byte range. A [`Span::dummy`] prints as `@?`.
//!
//! ```
//! # use typhoon_ast::*;
//! # use typhoon_diag::{FileId, Span};
//! let span = Span::new(FileId(0), 0, 1);
//! let expr = Expr::new(ExprKind::Int(1), span);
//! assert_eq!(dump_expr(&expr), "Int 1 @0..1");
//! ```

mod enums;
mod reflect;

use std::fmt::Write as _;

use typhoon_diag::Span;

use crate::nodes::*;
use crate::ops::Variant;

/// Pretty-prints a whole module.
pub fn dump(module: &Module) -> String {
    let mut d = Dumper::new();
    d.module(module);
    d.finish()
}

/// Pretty-prints a single expression.
pub fn dump_expr(expr: &Expr) -> String {
    let mut d = Dumper::new();
    d.expr("", expr);
    d.finish()
}

/// Pretty-prints a single statement.
pub fn dump_stmt(stmt: &Stmt) -> String {
    let mut d = Dumper::new();
    d.stmt(stmt);
    d.finish()
}

/// Pretty-prints a single type expression.
pub fn dump_type(ty: &TypeExpr) -> String {
    let mut d = Dumper::new();
    d.ty("", ty);
    d.finish()
}

struct Dumper {
    out: String,
    depth: usize,
}

impl Dumper {
    fn new() -> Dumper {
        Dumper {
            out: String::new(),
            depth: 0,
        }
    }

    fn finish(mut self) -> String {
        while self.out.ends_with('\n') {
            self.out.pop();
        }
        self.out
    }

    fn line(&mut self, label: &str, body: &str, span: Span) {
        for _ in 0..self.depth {
            self.out.push_str("  ");
        }
        if !label.is_empty() {
            self.out.push_str(label);
            self.out.push(' ');
        }
        self.out.push_str(body);
        if span.is_dummy() {
            self.out.push_str(" @?");
        } else {
            let _ = write!(self.out, " @{}..{}", span.start, span.end);
        }
        self.out.push('\n');
    }

    fn nested(&mut self, f: impl FnOnce(&mut Dumper)) {
        self.depth += 1;
        f(self);
        self.depth -= 1;
    }

    fn module(&mut self, module: &Module) {
        self.line("", "Module", module.span);
        self.nested(|d| {
            for import in &module.imports {
                let alias = match &import.alias {
                    Some(alias) => format!(" as `{}`", alias.name),
                    None => String::new(),
                };
                d.line(
                    "",
                    &format!("ImportDecl `{}`{alias}", import.path),
                    import.span,
                );
            }
            for item in &module.items {
                d.item(item);
            }
        });
    }

    fn item(&mut self, item: &Item) {
        match item {
            Item::Fn(decl) => self.fn_decl("", decl),
            Item::Struct(decl) => self.struct_decl(decl),
            Item::Enum(decl) => self.enum_decl(decl),
            Item::Impl(decl) => self.impl_decl(decl),
            Item::Const(decl) => self.const_decl(decl),
            Item::Trait(decl) => self.trait_decl(decl),
            Item::Extern(decl) => self.extern_decl(decl),
        }
    }

    fn generic_params(&mut self, generics: &[GenericParam]) {
        for g in generics {
            self.line("generic", &format!("`{}`", g.name.name), g.span);
            self.nested(|d| {
                for bound in &g.bounds {
                    d.line("bound", &format!("`{bound}`"), bound.span());
                }
            });
        }
    }

    fn trait_decl(&mut self, decl: &TraitDecl) {
        let header = format!("{}TraitDecl `{}`", vis(decl.is_pub), decl.name.name);
        self.line("", &header, decl.span);
        self.nested(|d| {
            for m in &decl.methods {
                let label = if m.has_body { "default" } else { "required" };
                d.fn_decl(label, &m.decl);
            }
        });
    }

    fn fn_decl(&mut self, label: &str, decl: &FnDecl) {
        let header = format!("{}FnDecl `{}`", vis(decl.is_pub), decl.name.name);
        self.line(label, &header, decl.span);
        self.nested(|d| {
            d.generic_params(&decl.generics);
            for p in &decl.params {
                let flag = if p.is_self { " (self)" } else { "" };
                let mutable = if p.mutable { "mut " } else { "" };
                d.line(
                    "param",
                    &format!("{mutable}`{}`{flag}", p.name.name),
                    p.span,
                );
                d.nested(|d| {
                    if let Some(ty) = &p.ty {
                        d.ty("type", ty);
                    }
                    if let Some(default) = &p.default {
                        d.expr("default", default);
                    }
                });
            }
            if let Some(ret) = &decl.ret {
                d.ty("ret", ret);
            }
            d.block("body", &decl.body);
        });
    }

    fn struct_decl(&mut self, decl: &StructDecl) {
        let header = format!("{}StructDecl `{}`", vis(decl.is_pub), decl.name.name);
        self.line("", &header, decl.span);
        self.nested(|d| {
            for t in &decl.derives {
                d.line("derive", &format!("`{}`", t.name), t.span);
            }
            d.generic_params(&decl.generics);
            for f in &decl.fields {
                d.line("field", &format!("`{}`", f.name.name), f.span);
                d.nested(|d| {
                    d.ty("type", &f.ty);
                    if let Some(default) = &f.default {
                        d.expr("default", default);
                    }
                });
            }
        });
    }

    fn impl_decl(&mut self, decl: &ImplDecl) {
        let header = match &decl.trait_name {
            Some(t) => format!("ImplDecl `{t}` for `{}`", decl.target_name),
            None => format!("ImplDecl `{}`", decl.target_name),
        };
        self.line("", &header, decl.span);
        self.nested(|d| {
            d.generic_params(&decl.generics);
            for arg in &decl.target_args {
                d.ty("targetarg", arg);
            }
            for m in &decl.methods {
                d.fn_decl("fn", m);
            }
        });
    }

    fn const_decl(&mut self, decl: &ConstDecl) {
        let header = format!("{}ConstDecl `{}`", vis(decl.is_pub), decl.name.name);
        self.line("", &header, decl.span);
        self.nested(|d| {
            d.ty("type", &decl.ty);
            d.expr("value", &decl.value);
        });
    }

    fn extern_decl(&mut self, decl: &ExternDecl) {
        let header = format!("{}ExternDecl `{}`", vis(decl.is_pub), decl.name.name);
        self.line("", &header, decl.span);
        self.nested(|d| {
            for link in &decl.links {
                d.line("link", &format!("{:?}", link.value), link.span);
            }
            for func in &decl.fns {
                d.line("fn", &format!("`{}`", func.name.name), func.span);
                d.nested(|d| {
                    for (name, ty) in &func.params {
                        d.line(
                            "param",
                            &format!("`{}`", name.name),
                            name.span.merge(ty.span),
                        );
                        d.nested(|d| d.ty("type", ty));
                    }
                    if let Some(ret) = &func.ret {
                        d.ty("ret", ret);
                    }
                });
            }
        });
    }

    /// A block; the empty fields of RFC-0015 (no tail, not open-ended) are
    /// left out, so a block without them dumps as it did before.
    fn block(&mut self, label: &str, block: &Block) {
        let header = if block.open_end {
            "Block (open end)"
        } else {
            "Block"
        };
        self.line(label, header, block.span);
        self.nested(|d| {
            for stmt in &block.stmts {
                d.stmt(stmt);
            }
            if let Some(tail) = &block.tail {
                d.expr("tail", tail);
            }
        });
    }

    fn stmt(&mut self, stmt: &Stmt) {
        match &stmt.kind {
            StmtKind::Expr(e) => {
                self.line("", "ExprStmt", stmt.span);
                self.nested(|d| d.expr("", e));
            }
            StmtKind::Assign { target, value } => {
                self.line("", "Assign", stmt.span);
                self.nested(|d| {
                    d.expr("target", target);
                    d.expr("value", value);
                });
            }
            StmtKind::AugAssign {
                target,
                op,
                op_span,
                value,
            } => {
                self.line("", &format!("AugAssign {op}="), stmt.span);
                self.nested(|d| {
                    d.line("op", "Op", *op_span);
                    d.expr("target", target);
                    d.expr("value", value);
                });
            }
            StmtKind::Let { pattern, ty, value } => {
                self.line("", &format!("Let {}", let_pattern(pattern)), stmt.span);
                self.nested(|d| {
                    if let Some(ty) = ty {
                        d.ty("type", ty);
                    }
                    if let Some(value) = value {
                        d.expr("value", value);
                    }
                });
            }
            StmtKind::Return(value) => {
                self.line("", "Return", stmt.span);
                if let Some(value) = value {
                    self.nested(|d| d.expr("", value));
                }
            }
            StmtKind::If {
                cond,
                then,
                elifs,
                else_,
            } => self.if_chain("", "If", stmt.span, (cond, then, elifs, else_.as_ref())),
            StmtKind::While { cond, body } => {
                self.line("", "While", stmt.span);
                self.nested(|d| {
                    d.expr("cond", cond);
                    d.block("body", body);
                });
            }
            StmtKind::For {
                var,
                mutable,
                iter,
                body,
            } => {
                let mutable = if *mutable { "mut " } else { "" };
                self.line("", &format!("For {mutable}`{}`", var.name), stmt.span);
                self.nested(|d| {
                    d.expr("iter", iter);
                    d.block("body", body);
                });
            }
            StmtKind::Break => self.line("", "Break", stmt.span),
            StmtKind::Continue => self.line("", "Continue", stmt.span),
            StmtKind::Match {
                subject,
                arms,
                span,
            } => self.match_node("", "Match", stmt.span, (*span, subject, arms)),
            StmtKind::Reflect(reflect) => self.reflect_stmt(reflect, stmt.span),
        }
    }

    /// An `if` statement or expression, whose node `kind` names.
    fn if_chain(&mut self, label: &str, kind: &str, span: Span, parts: IfParts<'_>) {
        let (cond, then, elifs, else_) = parts;
        self.line(label, kind, span);
        self.nested(|d| {
            d.expr("cond", cond);
            d.block("then", then);
            d.elif_branches(elifs);
            if let Some(else_) = else_ {
                d.block("else", else_);
            }
        });
    }

    /// The `else if` (or `else const if`) branches of an `if` chain.
    fn elif_branches(&mut self, elifs: &[ElifBranch]) {
        for elif in elifs {
            self.line("elif", "ElifBranch", elif.span);
            self.nested(|d| {
                d.expr("cond", &elif.cond);
                d.block("body", &elif.body);
            });
        }
    }

    fn expr(&mut self, label: &str, expr: &Expr) {
        let span = expr.span;
        match &expr.kind {
            ExprKind::Int(v) => self.line(label, &format!("Int {v}"), span),
            ExprKind::Float(v) => self.line(label, &format!("Float {v:?}"), span),
            ExprKind::Str(v) => self.line(label, &format!("Str {v:?}"), span),
            ExprKind::Bytes(v) => self.line(label, &format!("Bytes {v:?}"), span),
            ExprKind::Bool(v) => self.line(label, bool_node(*v), span),
            ExprKind::None => self.line(label, "None", span),
            ExprKind::Name(name) => self.line(label, &format!("Name `{}`", name.name), span),
            ExprKind::FString(parts) => self.fstring(label, parts, span),
            ExprKind::Attribute { base, attr } => self.attribute(label, base, attr, span),
            ExprKind::Call {
                callee,
                type_args,
                args,
            } => self.call(label, callee, type_args.as_deref(), args, span),
            ExprKind::AssocCall(call) => self.assoc_call(label, call, span),
            ExprKind::AssocValue(value) => self.assoc_value(label, value, span),
            ExprKind::Index { base, index } => self.index(label, base, index, span),
            ExprKind::Slice { base, start, stop } => {
                self.slice(label, base, start.as_deref(), stop.as_deref(), span);
            }
            ExprKind::Unary {
                op,
                op_span,
                expr: operand,
            } => self.unary(label, &format!("Unary {op}"), *op_span, operand, span),
            ExprKind::Binary {
                op,
                op_span,
                lhs,
                rhs,
            } => self.binary(label, &format!("Binary {op}"), *op_span, lhs, rhs, span),
            ExprKind::BoolOp {
                op,
                op_span,
                lhs,
                rhs,
            } => self.binary(label, &format!("BoolOp {op}"), *op_span, lhs, rhs, span),
            ExprKind::Compare { left, tail } => self.compare(label, left, tail, span),
            ExprKind::List(items) => self.items(label, "List", items, span),
            ExprKind::ListComp { elem, clauses } => {
                self.comprehension(label, "ListComp", elem, clauses, span);
            }
            ExprKind::DictComp {
                key,
                value,
                clauses,
            } => self.dict_comp(label, key, value, clauses, span),
            ExprKind::SetComp { elem, clauses } => {
                self.comprehension(label, "SetComp", elem, clauses, span);
            }
            ExprKind::Set(items) => self.items(label, "Set", items, span),
            ExprKind::Tuple(items) => self.items(label, "Tuple", items, span),
            ExprKind::Dict(entries) => self.dict(label, entries, span),
            ExprKind::ResultCtor { variant, value } => {
                self.result_ctor(label, *variant, value, span);
            }
            ExprKind::Propagate(value) => self.propagate(label, value, span),
            ExprKind::IsVariant {
                value,
                variant,
                negated,
            } => self.is_variant(label, value, *variant, *negated, span),
            ExprKind::If {
                cond,
                then,
                elifs,
                else_,
            } => self.if_chain(label, "IfExpr", span, (cond, then, elifs, else_.as_deref())),
            ExprKind::Match {
                subject,
                arms,
                span: keyword,
            } => self.match_node(label, "MatchExpr", span, (*keyword, subject, arms)),
            ExprKind::Reflect(reflect) => self.reflect_expr(label, reflect, span),
            ExprKind::Error => self.line(label, "Error", span),
        }
    }

    /// `f"...{expr:spec}..."`: the literal runs and the holes, in order.
    fn fstring(&mut self, label: &str, parts: &[FStringPart], span: Span) {
        self.line(label, "FString", span);
        self.nested(|d| {
            for part in parts {
                match part {
                    FStringPart::Literal { value, span } => {
                        d.line("literal", &format!("{value:?}"), *span);
                    }
                    FStringPart::Expr {
                        expr,
                        spec,
                        spec_span,
                        span,
                    } => {
                        d.line("hole", "Hole", *span);
                        d.nested(|d| {
                            d.expr("", expr);
                            if let Some(spec) = spec {
                                d.line(
                                    "spec",
                                    &format!("{spec:?}"),
                                    spec_span.unwrap_or(Span::dummy()),
                                );
                            }
                        });
                    }
                }
            }
        });
    }

    /// `base.attr`.
    fn attribute(&mut self, label: &str, base: &Expr, attr: &Ident, span: Span) {
        self.line(label, &format!("Attribute `{}`", attr.name), span);
        self.nested(|d| d.expr("base", base));
    }

    /// `callee(args)` or `callee<T, ...>(args)`.
    fn call(
        &mut self,
        label: &str,
        callee: &Expr,
        type_args: Option<&[TypeExpr]>,
        args: &[Arg],
        span: Span,
    ) {
        self.line(label, "Call", span);
        self.nested(|d| {
            d.expr("callee", callee);
            if let Some(type_args) = type_args {
                for ty in type_args {
                    d.ty("typearg", ty);
                }
            }
            d.args(args);
        });
    }

    /// `base[index]`.
    fn index(&mut self, label: &str, base: &Expr, index: &Expr, span: Span) {
        self.line(label, "Index", span);
        self.nested(|d| {
            d.expr("base", base);
            d.expr("index", index);
        });
    }

    /// `base[start:stop]`, either bound optional.
    fn slice(
        &mut self,
        label: &str,
        base: &Expr,
        start: Option<&Expr>,
        stop: Option<&Expr>,
        span: Span,
    ) {
        self.line(label, "Slice", span);
        self.nested(|d| {
            d.expr("base", base);
            if let Some(start) = start {
                d.expr("start", start);
            }
            if let Some(stop) = stop {
                d.expr("stop", stop);
            }
        });
    }

    /// `-x`, `not x`, ...: `header` names the node and the operator.
    fn unary(&mut self, label: &str, header: &str, op_span: Span, operand: &Expr, span: Span) {
        self.line(label, header, span);
        self.nested(|d| {
            d.line("op", "Op", op_span);
            d.expr("", operand);
        });
    }

    /// `lhs + rhs`, `lhs and rhs`, ...: `header` names the node and the
    /// operator.
    fn binary(
        &mut self,
        label: &str,
        header: &str,
        op_span: Span,
        lhs: &Expr,
        rhs: &Expr,
        span: Span,
    ) {
        self.line(label, header, span);
        self.nested(|d| {
            d.line("op", "Op", op_span);
            d.expr("lhs", lhs);
            d.expr("rhs", rhs);
        });
    }

    /// `left < a <= b ...`: a chain of comparisons.
    fn compare(&mut self, label: &str, left: &Expr, tail: &[CompareTail], span: Span) {
        self.line(label, "Compare", span);
        self.nested(|d| {
            d.expr("left", left);
            for t in tail {
                d.line("cmp", &format!("`{}`", t.op), t.op_span);
                d.nested(|d| d.expr("", &t.rhs));
            }
        });
    }

    /// A list, set or tuple display: `kind` names the node.
    fn items(&mut self, label: &str, kind: &str, items: &[Expr], span: Span) {
        self.line(label, kind, span);
        self.nested(|d| {
            for item in items {
                d.expr("", item);
            }
        });
    }

    /// `{k: v, ...}`.
    fn dict(&mut self, label: &str, entries: &[(Expr, Expr)], span: Span) {
        self.line(label, "Dict", span);
        self.nested(|d| {
            for (k, v) in entries {
                d.expr("key", k);
                d.expr("value", v);
            }
        });
    }

    /// A list or set comprehension: `kind` names the node.
    fn comprehension(
        &mut self,
        label: &str,
        kind: &str,
        elem: &Expr,
        clauses: &[CompClause],
        span: Span,
    ) {
        self.line(label, kind, span);
        self.nested(|d| {
            d.expr("elem", elem);
            d.comp_clauses(clauses);
        });
    }

    /// `{k: v for ...}`.
    fn dict_comp(
        &mut self,
        label: &str,
        key: &Expr,
        value: &Expr,
        clauses: &[CompClause],
        span: Span,
    ) {
        self.line(label, "DictComp", span);
        self.nested(|d| {
            d.expr("key", key);
            d.expr("value", value);
            d.comp_clauses(clauses);
        });
    }

    /// `Ok(value)` or `Err(value)`.
    fn result_ctor(&mut self, label: &str, variant: Variant, value: &Expr, span: Span) {
        self.line(label, &format!("ResultCtor {variant}"), span);
        self.nested(|d| d.expr("", value));
    }

    /// `value?`.
    fn propagate(&mut self, label: &str, value: &Expr, span: Span) {
        self.line(label, "Propagate", span);
        self.nested(|d| d.expr("", value));
    }

    /// `value is Ok` or `value is not Err`.
    fn is_variant(
        &mut self,
        label: &str,
        value: &Expr,
        variant: Variant,
        negated: bool,
        span: Span,
    ) {
        let op = if negated { "is not" } else { "is" };
        self.line(label, &format!("IsVariant `{op}` {variant}"), span);
        self.nested(|d| d.expr("", value));
    }

    /// `Name<T, ...>.f(args)`.
    fn assoc_call(&mut self, label: &str, call: &AssocCall, span: Span) {
        let header = format!("AssocCall `{}`.`{}`", call.target, call.method.name);
        self.line(label, &header, span);
        self.nested(|d| {
            for ty in &call.type_args {
                d.ty("typearg", ty);
            }
            d.args(&call.args);
        });
    }

    /// `Name<T, ...>.Variant`.
    fn assoc_value(&mut self, label: &str, value: &AssocValue, span: Span) {
        let header = format!("AssocValue `{}`.`{}`", value.target, value.member.name);
        self.line(label, &header, span);
        self.nested(|d| {
            for ty in &value.type_args {
                d.ty("typearg", ty);
            }
        });
    }

    /// The arguments of a call, positional or keyword.
    fn args(&mut self, args: &[Arg]) {
        for arg in args {
            match &arg.name {
                Some(name) => self.line("arg", &format!("`{}`=", name.name), arg.span),
                None => self.line("arg", "positional", arg.span),
            }
            self.nested(|d| d.expr("", &arg.value));
        }
    }

    /// The `for` / `if` clauses of a dict or set comprehension.
    fn comp_clauses(&mut self, clauses: &[CompClause]) {
        for clause in clauses {
            match clause {
                CompClause::For { var, iter, span } => {
                    self.line("for", &format!("`{}`", var.name), *span);
                    self.nested(|d| d.expr("in", iter));
                }
                CompClause::If { cond, span } => {
                    self.line("if", "If", *span);
                    self.nested(|d| d.expr("", cond));
                }
            }
        }
    }

    fn ty(&mut self, label: &str, ty: &TypeExpr) {
        match &ty.kind {
            TypeExprKind::Named { name, args } => {
                self.line(label, &format!("Named `{name}`"), ty.span);
                self.nested(|d| {
                    for arg in args {
                        d.ty("arg", arg);
                    }
                });
            }
            TypeExprKind::Union(members) => {
                self.line(label, "Union", ty.span);
                self.nested(|d| {
                    for m in members {
                        d.ty("", m);
                    }
                });
            }
            TypeExprKind::None => self.line(label, "NoneType", ty.span),
            TypeExprKind::Error => self.line(label, "ErrorType", ty.span),
        }
    }
}

/// The condition, the branch, the `else if` arms, and the `else` of an `if`.
type IfParts<'a> = (&'a Expr, &'a Block, &'a [ElifBranch], Option<&'a Block>);

/// `mut `x`` or `(`a`, mut `b`)`: the names a `let` binds, as written.
fn let_pattern(pattern: &LetPattern) -> String {
    let elem = |e: &LetElem| {
        let mutable = if e.mutable { "mut " } else { "" };
        format!("{mutable}`{}`", e.name.name)
    };
    match pattern {
        LetPattern::Single(e) => elem(e),
        LetPattern::Tuple(elems) => {
            let list: Vec<String> = elems.iter().map(elem).collect();
            let trailing = if elems.len() == 1 { "," } else { "" };
            format!("({}{trailing})", list.join(", "))
        }
    }
}

impl std::fmt::Display for Module {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&dump(self))
    }
}

/// The node of the literal `True` or `False`.
fn bool_node(value: bool) -> &'static str {
    if value { "Bool True" } else { "Bool False" }
}

/// `pub ` for a public declaration; nothing otherwise, so that the dump of
/// a program without `pub` stays as it was (RFC-0005).
fn vis(is_pub: bool) -> &'static str {
    if is_pub { "pub " } else { "" }
}
