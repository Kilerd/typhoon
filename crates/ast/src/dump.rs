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

use std::fmt::Write as _;

use typhoon_diag::Span;

use crate::nodes::*;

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

    fn block(&mut self, label: &str, block: &Block) {
        self.line(label, "Block", block.span);
        self.nested(|d| {
            for stmt in &block.stmts {
                d.stmt(stmt);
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
            } => {
                self.line("", "If", stmt.span);
                self.nested(|d| {
                    d.expr("cond", cond);
                    d.block("then", then);
                    for elif in elifs {
                        d.line("elif", "ElifBranch", elif.span);
                        d.nested(|d| {
                            d.expr("cond", &elif.cond);
                            d.block("body", &elif.body);
                        });
                    }
                    if let Some(else_) = else_ {
                        d.block("else", else_);
                    }
                });
            }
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
        }
    }

    fn expr(&mut self, label: &str, expr: &Expr) {
        match &expr.kind {
            ExprKind::Int(v) => self.line(label, &format!("Int {v}"), expr.span),
            ExprKind::Float(v) => self.line(label, &format!("Float {v:?}"), expr.span),
            ExprKind::Str(v) => self.line(label, &format!("Str {v:?}"), expr.span),
            ExprKind::Bool(v) => {
                let v = if *v { "True" } else { "False" };
                self.line(label, &format!("Bool {v}"), expr.span);
            }
            ExprKind::None => self.line(label, "None", expr.span),
            ExprKind::Name(name) => self.line(label, &format!("Name `{}`", name.name), expr.span),
            ExprKind::FString(parts) => {
                self.line(label, "FString", expr.span);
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
            ExprKind::Attribute { base, attr } => {
                self.line(label, &format!("Attribute `{}`", attr.name), expr.span);
                self.nested(|d| d.expr("base", base));
            }
            ExprKind::Call {
                callee,
                type_args,
                args,
            } => {
                self.line(label, "Call", expr.span);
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
            ExprKind::AssocCall(call) => self.assoc_call(label, call, expr.span),
            ExprKind::Index { base, index } => {
                self.line(label, "Index", expr.span);
                self.nested(|d| {
                    d.expr("base", base);
                    d.expr("index", index);
                });
            }
            ExprKind::Slice { base, start, stop } => {
                self.line(label, "Slice", expr.span);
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
            ExprKind::Unary {
                op,
                op_span,
                expr: operand,
            } => {
                self.line(label, &format!("Unary {op}"), expr.span);
                self.nested(|d| {
                    d.line("op", "Op", *op_span);
                    d.expr("", operand);
                });
            }
            ExprKind::Binary {
                op,
                op_span,
                lhs,
                rhs,
            } => {
                self.line(label, &format!("Binary {op}"), expr.span);
                self.nested(|d| {
                    d.line("op", "Op", *op_span);
                    d.expr("lhs", lhs);
                    d.expr("rhs", rhs);
                });
            }
            ExprKind::BoolOp {
                op,
                op_span,
                lhs,
                rhs,
            } => {
                self.line(label, &format!("BoolOp {op}"), expr.span);
                self.nested(|d| {
                    d.line("op", "Op", *op_span);
                    d.expr("lhs", lhs);
                    d.expr("rhs", rhs);
                });
            }
            ExprKind::Compare { left, tail } => {
                self.line(label, "Compare", expr.span);
                self.nested(|d| {
                    d.expr("left", left);
                    for t in tail {
                        d.line("cmp", &format!("`{}`", t.op), t.op_span);
                        d.nested(|d| d.expr("", &t.rhs));
                    }
                });
            }
            ExprKind::List(items) => {
                self.line(label, "List", expr.span);
                self.nested(|d| {
                    for item in items {
                        d.expr("", item);
                    }
                });
            }
            ExprKind::ListComp { elem, clauses } => {
                self.line(label, "ListComp", expr.span);
                self.nested(|d| {
                    d.expr("elem", elem);
                    for clause in clauses {
                        match clause {
                            CompClause::For { var, iter, span } => {
                                d.line("for", &format!("`{}`", var.name), *span);
                                d.nested(|d| d.expr("in", iter));
                            }
                            CompClause::If { cond, span } => {
                                d.line("if", "If", *span);
                                d.nested(|d| d.expr("", cond));
                            }
                        }
                    }
                });
            }
            ExprKind::DictComp {
                key,
                value,
                clauses,
            } => {
                self.line(label, "DictComp", expr.span);
                self.nested(|d| {
                    d.expr("key", key);
                    d.expr("value", value);
                    d.comp_clauses(clauses);
                });
            }
            ExprKind::SetComp { elem, clauses } => {
                self.line(label, "SetComp", expr.span);
                self.nested(|d| {
                    d.expr("elem", elem);
                    d.comp_clauses(clauses);
                });
            }
            ExprKind::Set(items) => {
                self.line(label, "Set", expr.span);
                self.nested(|d| {
                    for item in items {
                        d.expr("", item);
                    }
                });
            }
            ExprKind::Tuple(items) => {
                self.line(label, "Tuple", expr.span);
                self.nested(|d| {
                    for item in items {
                        d.expr("", item);
                    }
                });
            }
            ExprKind::Dict(entries) => {
                self.line(label, "Dict", expr.span);
                self.nested(|d| {
                    for (k, v) in entries {
                        d.expr("key", k);
                        d.expr("value", v);
                    }
                });
            }
            ExprKind::ResultCtor { variant, value } => {
                self.line(label, &format!("ResultCtor {variant}"), expr.span);
                self.nested(|d| d.expr("", value));
            }
            ExprKind::Propagate(value) => {
                self.line(label, "Propagate", expr.span);
                self.nested(|d| d.expr("", value));
            }
            ExprKind::IsVariant {
                value,
                variant,
                negated,
            } => {
                let op = if *negated { "is not" } else { "is" };
                self.line(label, &format!("IsVariant `{op}` {variant}"), expr.span);
                self.nested(|d| d.expr("", value));
            }
            ExprKind::Error => self.line(label, "Error", expr.span),
        }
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

/// `pub ` for a public declaration; nothing otherwise, so that the dump of
/// a program without `pub` stays as it was (RFC-0005).
fn vis(is_pub: bool) -> &'static str {
    if is_pub { "pub " } else { "" }
}
