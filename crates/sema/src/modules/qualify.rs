//! Qualified names, `alias.Item` (RFC-0005 §4.3 #4–#5).
//!
//! Before the checker runs, every qualified name of a module is looked up and
//! replaced by a plain name whose text is the item's key, so that the checker
//! never sees a module alias. A name that cannot be resolved becomes an error
//! node, or the poisoned [`UNRESOLVED`] name where the tree has no error
//! node, after one diagnostic; so does every use of a name whose import
//! failed, which was reported with the import.

use std::collections::HashSet;

use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};

use super::qualify_reflect::QualifyReflect;
use super::{Binding, ItemKind, ModuleId, ModuleInfo, UNRESOLVED};
use crate::check::Checker;
use crate::ffi::{NativeOnlyForm, NativeOnlyKind, NativeOnlyUse};
use crate::generics::is_builtin_type;

/// Classified native-only target of an `import` statement.
struct NativeOnlyImportHit {
    display: String,
    source: String,
    kind: NativeOnlyKind,
    form: NativeOnlyForm,
}

/// Classified native-only target of a name-resolvable call expression.
struct NativeOnlyCallHit {
    display: String,
    source: String,
    kind: NativeOnlyKind,
}

/// The walk over one module's tree.
pub(crate) struct Qualify<'q, 'a> {
    pub(super) checker: &'q mut Checker<'a>,
    module: ModuleId,
    /// Module aliases or extern block names a local of the function being
    /// walked was declared with; that was reported, and the name reads as the
    /// local from then on.
    pub(super) shadowed: HashSet<String>,
    /// Local variable and parameter names currently in scope inside a function
    /// body, so local variables shadowing imported `std` items do not count as
    /// name-resolvable native-only calls (RFC-0012 §4.6 #3).
    pub(super) locals: HashSet<String>,
    /// Active reflection descriptor and type-pattern binder stacks (RFC-0016).
    pub(super) reflect: QualifyReflect,
    /// Whether the walk is currently inside a function or method body, where
    /// C calls count as native-only uses (RFC-0007 §4.10 #1).
    in_fn_body: bool,
}

impl<'q, 'a> Qualify<'q, 'a> {
    pub(crate) fn new(checker: &'q mut Checker<'a>, module: ModuleId) -> Self {
        Qualify {
            checker,
            module,
            shadowed: HashSet::new(),
            locals: HashSet::new(),
            reflect: QualifyReflect::default(),
            in_fn_body: false,
        }
    }

    /// Rewrites every qualified name of `module`.
    pub(crate) fn module(&mut self, module: &mut ast::Module) {
        self.record_native_only_std_imports(&module.imports);
        for item in &mut module.items {
            match item {
                ast::Item::Fn(decl) => self.function(decl),
                ast::Item::Struct(decl) => {
                    self.generics(&mut decl.generics);
                    for field in &mut decl.fields {
                        self.ty(&mut field.ty);
                        if let Some(default) = &mut field.default {
                            self.expr(default);
                        }
                    }
                }
                ast::Item::Impl(decl) => {
                    self.generics(&mut decl.generics);
                    if let Some(name) = &mut decl.trait_name {
                        self.path(name);
                    }
                    self.path(&mut decl.target_name);
                    for arg in &mut decl.target_args {
                        self.ty(arg);
                    }
                    for method in &mut decl.methods {
                        self.function(method);
                    }
                }
                ast::Item::Trait(decl) => {
                    for method in &mut decl.methods {
                        self.function(&mut method.decl);
                    }
                }
                ast::Item::Const(decl) => {
                    self.ty(&mut decl.ty);
                    self.expr(&mut decl.value);
                }
                ast::Item::Enum(decl) => {
                    self.generics(&mut decl.generics);
                    for variant in &mut decl.variants {
                        match &mut variant.payload {
                            ast::VariantPayload::Unit => {}
                            ast::VariantPayload::Tuple(types) => {
                                for ty in types {
                                    self.ty(ty);
                                }
                            }
                            ast::VariantPayload::Named(fields) => {
                                for field in fields {
                                    self.ty(&mut field.ty);
                                }
                            }
                        }
                    }
                }
                ast::Item::Extern(_) => {}
            }
        }
    }

    /// The module alias or failed import `name` stands for in this module,
    /// unless a local, descriptor, or type binder shadows it.
    pub(super) fn alias(&self, name: &ast::Ident) -> Option<&Binding> {
        let text = name.as_str();
        if self.shadowed.contains(text) || self.is_descriptor(text) || self.is_type_binder(text) {
            return None;
        }
        let binding = self.checker.modules.get(self.module).bindings.get(text)?;
        matches!(binding, Binding::Module { .. } | Binding::Poisoned { .. }).then_some(binding)
    }

    fn function(&mut self, decl: &mut ast::FnDecl) {
        self.shadowed.clear();
        self.locals.clear();
        self.reflect.clear();
        self.generics(&mut decl.generics);
        for param in &mut decl.params {
            if !param.is_self {
                self.declare(&param.name);
            }
            if let Some(ty) = &mut param.ty {
                self.ty(ty);
            }
            if let Some(default) = &mut param.default {
                self.expr(default);
            }
        }
        if let Some(ret) = &mut decl.ret {
            self.ty(ret);
        }
        let saved = self.in_fn_body;
        self.in_fn_body = true;
        self.block(&mut decl.body);
        self.in_fn_body = saved;
        self.shadowed.clear();
        self.locals.clear();
        self.reflect.clear();
    }

    fn generics(&mut self, generics: &mut [ast::GenericParam]) {
        for param in generics {
            self.declare(&param.name);
            for bound in &mut param.bounds {
                self.path(bound);
            }
        }
    }

    /// Reports a local, parameter or type parameter named like a module
    /// alias (§4.3 #4) or an extern block (RFC-0007 §4.2 #5) of this module.
    fn declare(&mut self, name: &ast::Ident) {
        if let Some(Binding::Module { module, .. }) = self.alias(name) {
            let path = self.checker.modules.get(*module).path.clone();
            let text = name.as_str();
            self.checker.error(
                Diagnostic::error(format!(
                    "the name `{text}` already refers to the module `{path}`"
                ))
                .with_label(name.span, format!("`{text}` is imported as a module"))
                .with_help(
                    "rename the variable, or import the module under another name with `as`",
                ),
            );
            self.shadowed.insert(text.to_string());
            return;
        }
        if let Some(block_name) = self.local_extern_block(name) {
            let text = name.as_str();
            self.checker.error(
                Diagnostic::error(format!(
                    "the name `{text}` already refers to the extern block `{block_name}`"
                ))
                .with_label(name.span, format!("`{text}` names an extern block"))
                .with_help("pick another name"),
            );
            self.shadowed.insert(text.to_string());
        }
        self.locals.insert(name.as_str().to_string());
    }

    /// The bare name of the extern block bound to `name` in `self.module`
    /// (declared here or imported as an item), unless shadowed in this scope.
    pub(super) fn local_extern_block(&self, name: &ast::Ident) -> Option<String> {
        let text = name.as_str();
        if self.shadowed.contains(text) {
            return None;
        }
        let info = self.checker.modules.get(self.module);
        if info
            .items
            .get(text)
            .is_some_and(|item| item.kind == ItemKind::Extern)
        {
            return Some(text.to_string());
        }
        if let Some(Binding::Item { key, .. }) = info.bindings.get(text) {
            return self
                .checker
                .modules
                .extern_block_name_of_key(key)
                .map(str::to_string);
        }
        None
    }

    /// The bare name of the extern block referenced by `ident` (either a local
    /// or imported binding, or a rewritten `mod.Block` key).
    fn extern_block_of_ident(&self, ident: &ast::Ident) -> Option<String> {
        let text = ident.as_str();
        if text.contains('.') {
            return self
                .checker
                .modules
                .extern_block_name_of_key(text)
                .map(str::to_string);
        }
        self.local_extern_block(ident)
    }

    pub(super) fn block(&mut self, block: &mut ast::Block) {
        let saved_locals = self.locals.clone();
        for stmt in &mut block.stmts {
            self.stmt(stmt);
        }
        if let Some(tail) = &mut block.tail {
            self.expr(tail);
        }
        self.locals = saved_locals;
    }

    /// The condition and branches of an `if` statement or expression.
    fn if_chain(
        &mut self,
        cond: &mut ast::Expr,
        then: &mut ast::Block,
        elifs: &mut [ast::ElifBranch],
        else_: Option<&mut ast::Block>,
    ) {
        self.expr(cond);
        self.block(then);
        for elif in elifs {
            self.expr(&mut elif.cond);
            self.block(&mut elif.body);
        }
        if let Some(block) = else_ {
            self.block(block);
        }
    }

    fn stmt(&mut self, stmt: &mut ast::Stmt) {
        match &mut stmt.kind {
            ast::StmtKind::Expr(expr) | ast::StmtKind::Return(Some(expr)) => self.expr(expr),
            ast::StmtKind::Assign { target, value }
            | ast::StmtKind::AugAssign { target, value, .. } => {
                self.expr(target);
                self.expr(value);
            }
            ast::StmtKind::Let { pattern, ty, value } => {
                if let Some(ty) = ty {
                    self.ty(ty);
                }
                if let Some(value) = value {
                    self.expr(value);
                }
                for elem in pattern.elems() {
                    self.declare(&elem.name);
                }
            }
            ast::StmtKind::If {
                cond,
                then,
                elifs,
                else_,
            } => self.if_chain(cond, then, elifs, else_.as_mut()),
            ast::StmtKind::While { cond, body } => {
                self.expr(cond);
                self.block(body);
            }
            ast::StmtKind::For {
                var, iter, body, ..
            } => {
                self.expr(iter);
                self.declare(var);
                self.block(body);
            }
            ast::StmtKind::Return(None) | ast::StmtKind::Break | ast::StmtKind::Continue => {}
            ast::StmtKind::Match { subject, arms, .. } => self.match_parts(subject, arms),
            ast::StmtKind::Reflect(reflect) => self.reflect_stmt(reflect),
        }
    }

    /// The subject and the arms of a `match`; each arm body sees the names
    /// its pattern binds.
    fn match_parts(&mut self, subject: &mut ast::Expr, arms: &mut [ast::MatchArm]) {
        self.expr(subject);
        for arm in arms {
            let saved_locals = self.locals.clone();
            self.pattern(&mut arm.pattern);
            self.block(&mut arm.body);
            self.locals = saved_locals;
        }
    }

    /// Rewrites the `mod.Enum` of a variant pattern into its key, and
    /// declares the names a pattern binds (RFC-0008 §4.4 #2).
    fn pattern(&mut self, pattern: &mut ast::Pattern) {
        match &mut pattern.kind {
            ast::PatternKind::Binding { name, .. } => self.declare(name),
            ast::PatternKind::Result { inner, .. } => self.pattern(inner),
            ast::PatternKind::Tuple(items) | ast::PatternKind::Or(items) => {
                for item in items {
                    self.pattern(item);
                }
            }
            ast::PatternKind::Variant {
                type_path, args, ..
            } => {
                self.path(type_path);
                match args {
                    ast::VariantPatArgs::Unit => {}
                    ast::VariantPatArgs::Tuple(items) => {
                        for item in items {
                            self.pattern(item);
                        }
                    }
                    ast::VariantPatArgs::Named { fields, .. } => {
                        for (_, item) in fields {
                            self.pattern(item);
                        }
                    }
                }
            }
            ast::PatternKind::Wildcard
            | ast::PatternKind::Int(_)
            | ast::PatternKind::Bool(_)
            | ast::PatternKind::Str(_)
            | ast::PatternKind::None
            | ast::PatternKind::Error => {}
        }
    }

    pub(super) fn expr(&mut self, expr: &mut ast::Expr) {
        if let Some(kind) = self.qualified(expr) {
            expr.kind = kind;
            return;
        }
        let span = expr.span;
        match &mut expr.kind {
            ast::ExprKind::Name(name) => {
                if let Some(replacement) = self.qualify_name(name) {
                    expr.kind = replacement;
                }
            }
            ast::ExprKind::Attribute { base, .. } => self.expr(base),
            ast::ExprKind::Call {
                callee,
                type_args,
                args,
            } => self.qualify_call(callee, type_args, args, span),
            ast::ExprKind::FString(parts) => {
                for part in parts {
                    if let ast::FStringPart::Expr { expr, .. } = part {
                        self.expr(expr);
                    }
                }
            }
            ast::ExprKind::Index { base, index } => {
                self.expr(base);
                self.expr(index);
            }
            ast::ExprKind::Slice { base, start, stop } => {
                self.expr(base);
                for bound in [start, stop].into_iter().flatten() {
                    self.expr(bound);
                }
            }
            ast::ExprKind::Unary { expr, .. }
            | ast::ExprKind::Propagate(expr)
            | ast::ExprKind::ResultCtor { value: expr, .. }
            | ast::ExprKind::IsVariant { value: expr, .. } => self.expr(expr),
            ast::ExprKind::Binary { lhs, rhs, .. } | ast::ExprKind::BoolOp { lhs, rhs, .. } => {
                self.expr(lhs);
                self.expr(rhs);
            }
            ast::ExprKind::Compare { left, tail } => {
                self.expr(left);
                for link in tail {
                    self.expr(&mut link.rhs);
                }
            }
            ast::ExprKind::List(items)
            | ast::ExprKind::Set(items)
            | ast::ExprKind::Tuple(items) => items.iter_mut().for_each(|item| self.expr(item)),
            ast::ExprKind::AssocCall(_)
            | ast::ExprKind::AssocValue(_)
            | ast::ExprKind::Dict(_)
            | ast::ExprKind::ListComp { .. }
            | ast::ExprKind::SetComp { .. }
            | ast::ExprKind::DictComp { .. }
            | ast::ExprKind::If { .. }
            | ast::ExprKind::Match { .. } => self.qualify_composite(expr),
            ast::ExprKind::Reflect(reflect) => self.reflect_expr(reflect, span),
            ast::ExprKind::Int(_)
            | ast::ExprKind::Float(_)
            | ast::ExprKind::Str(_)
            | ast::ExprKind::Bytes(_)
            | ast::ExprKind::Bool(_)
            | ast::ExprKind::None
            | ast::ExprKind::Error => {}
        }
    }

    /// Qualifies associated type-arg expressions, dict literals,
    /// comprehensions, and `if` / `match` expressions.
    fn qualify_composite(&mut self, expr: &mut ast::Expr) {
        let span = expr.span;
        match &mut expr.kind {
            ast::ExprKind::AssocCall(call) => {
                self.record_native_only_assoc_call(call, span);
                self.path(&mut call.target);
                call.type_args.iter_mut().for_each(|ty| self.ty(ty));
                self.args(&mut call.args);
            }
            ast::ExprKind::AssocValue(val) => {
                self.path(&mut val.target);
                val.type_args.iter_mut().for_each(|ty| self.ty(ty));
            }
            ast::ExprKind::Dict(pairs) => {
                pairs.iter_mut().for_each(|(k, v)| {
                    self.expr(k);
                    self.expr(v);
                });
            }
            ast::ExprKind::ListComp { elem, clauses }
            | ast::ExprKind::SetComp { elem, clauses } => {
                self.clauses(clauses);
                self.expr(elem);
            }
            ast::ExprKind::DictComp {
                key,
                value,
                clauses,
            } => {
                self.clauses(clauses);
                self.expr(key);
                self.expr(value);
            }
            ast::ExprKind::If {
                cond,
                then,
                elifs,
                else_,
            } => self.if_chain(cond, then, elifs, else_.as_deref_mut()),
            ast::ExprKind::Match { subject, arms, .. } => self.match_parts(subject, arms),
            _ => {}
        }
    }

    /// Rejects bare module aliases used in value position.
    fn qualify_name(&mut self, name: &ast::Ident) -> Option<ast::ExprKind> {
        match self.alias(name)? {
            Binding::Module { .. } => {
                let text = name.as_str();
                self.checker.error(
                    Diagnostic::error(format!("module `{text}` is not a value"))
                        .with_label(name.span, "a module cannot be used as a value")
                        .with_help(format!("access an item with `{text}.name`")),
                );
                Some(ast::ExprKind::Error)
            }
            _ => Some(ast::ExprKind::Error),
        }
    }

    /// Returns `module`'s metadata when it is a native-only source-written
    /// standard library module (excluding virtual `std` modules).
    fn native_only_source(&self, module: ModuleId) -> Option<&ModuleInfo> {
        let info = self.checker.modules.get(module);
        (info.is_std && info.native_only && !crate::stdlib::has_module(&info.path)).then_some(info)
    }

    /// Returns `module`'s metadata when it is a native-only source `std` module
    /// declaring struct `name`.
    fn native_only_source_struct(&self, module: ModuleId, name: &str) -> Option<&ModuleInfo> {
        let info = self.native_only_source(module)?;
        info.items
            .get(name)
            .is_some_and(|item| item.kind == ItemKind::Struct)
            .then_some(info)
    }

    /// Returns the home module metadata when `name` is an unshadowed imported
    /// struct from a native-only source `std` module.
    fn native_only_imported_struct(&self, name: &str) -> Option<&ModuleInfo> {
        if self.locals.contains(name) {
            return None;
        }
        let Binding::Item { key, .. } = self.checker.modules.get(self.module).bindings.get(name)?
        else {
            return None;
        };
        let (home, bare) = self.checker.modules.split_key(key);
        self.native_only_source_struct(home, bare)
    }

    /// Records imports of native-only standard modules or items, both virtual
    /// and source-written (RFC-0007 §4.10 #1, RFC-0010 §4.5 #6, RFC-0012 §4.6
    /// #2–#3, RFC-0013 §4.8 #1).
    fn record_native_only_std_imports(&mut self, imports: &[ast::ImportDecl]) {
        let entry_import = self.checker.modules.entry_import_of(self.module);
        for import in imports {
            if let Some(hit) = self.native_only_import_target(import) {
                self.checker.record_native_only(
                    self.module,
                    NativeOnlyUse {
                        display: hit.display,
                        source: hit.source,
                        span: import.path.span(),
                        entry_import,
                        kind: hit.kind,
                        form: hit.form,
                    },
                );
            }
        }
    }

    /// Classifies `import` if it names a native-only virtual or source `std`
    /// module or item.
    fn native_only_import_target(&self, import: &ast::ImportDecl) -> Option<NativeOnlyImportHit> {
        match import.kind {
            ast::ImportKind::Module => {
                let full = import.path.text();
                let target = self.checker.modules.by_path(&full)?;
                let info = self.native_only_source(target)?;
                return Some(NativeOnlyImportHit {
                    display: full,
                    source: info.path.clone(),
                    kind: NativeOnlyKind::StdSource,
                    form: NativeOnlyForm::ModuleImport,
                });
            }
            ast::ImportKind::Item => {
                let full = import.path.text();
                let parent = full.rsplit_once('.').map_or(full.as_str(), |(p, _)| p);
                let target = self.checker.modules.by_path(parent)?;
                let info = self.native_only_source(target)?;
                return Some(NativeOnlyImportHit {
                    display: full,
                    source: info.path.clone(),
                    kind: NativeOnlyKind::StdSource,
                    form: NativeOnlyForm::ItemImport,
                });
            }
            ast::ImportKind::Std | ast::ImportKind::Unresolved => {}
        }
        let segments: Vec<&str> = import.path.segments.iter().map(|s| s.as_str()).collect();
        match segments.as_slice() {
            ["std", module_name] => {
                let mod_path = format!("std.{module_name}");
                crate::stdlib::is_native_only_module(&mod_path).then(|| NativeOnlyImportHit {
                    display: mod_path.clone(),
                    source: mod_path,
                    kind: NativeOnlyKind::StdVirtual,
                    form: NativeOnlyForm::ModuleImport,
                })
            }
            ["std", module_name, item_name] => {
                let mod_path = format!("std.{module_name}");
                crate::stdlib::lookup_item(&mod_path, item_name)
                    .filter(|item| item.targets == crate::stdlib::Targets::NativeOnly)
                    .map(|_| NativeOnlyImportHit {
                        display: format!("{mod_path}.{item_name}"),
                        source: mod_path,
                        kind: NativeOnlyKind::StdVirtual,
                        form: NativeOnlyForm::ItemImport,
                    })
            }
            _ => None,
        }
    }

    /// Records a name-resolvable call to a native-only standard library item
    /// (virtual or source-written) before qualification rewrites `alias.item`
    /// into its program-wide key (RFC-0010 §4.5 #6, RFC-0012 §4.6 #3, RFC-0013
    /// §4.8 #1).
    fn record_native_only_std_call(&mut self, callee: &ast::Expr, span: Span) {
        if !self.in_fn_body {
            return;
        }
        let hit = match &callee.kind {
            ast::ExprKind::Attribute { base, attr } => {
                self.native_only_attr_callee(base, attr.as_str())
            }
            ast::ExprKind::Name(ident) => self.native_only_name_callee(ident.as_str()),
            _ => None,
        };
        if let Some(hit) = hit {
            let entry_import = self.checker.modules.entry_import_of(self.module);
            self.checker.record_native_only(
                self.module,
                NativeOnlyUse {
                    display: hit.display,
                    source: hit.source,
                    span,
                    entry_import,
                    kind: hit.kind,
                    form: NativeOnlyForm::Call,
                },
            );
        }
    }

    /// Classifies `base.attr(...)` for native-only virtual or source `std`
    /// calls: `alias.f(...)`, `Item.f(...)`, and `alias.Item.f(...)`.
    fn native_only_attr_callee(&self, base: &ast::Expr, attr: &str) -> Option<NativeOnlyCallHit> {
        match &base.kind {
            ast::ExprKind::Name(first) => {
                if let Some(Binding::Module { module, .. }) = self.alias(first) {
                    let info = self.checker.modules.get(*module);
                    if let Some(item) = crate::stdlib::lookup_item(&info.path, attr) {
                        return (item.targets == crate::stdlib::Targets::NativeOnly).then(|| {
                            NativeOnlyCallHit {
                                display: format!("{}.{attr}", first.as_str()),
                                source: info.path.clone(),
                                kind: NativeOnlyKind::StdVirtual,
                            }
                        });
                    }
                    return (info.is_std && info.native_only && info.items.contains_key(attr))
                        .then(|| NativeOnlyCallHit {
                            display: format!("{}.{attr}", first.as_str()),
                            source: info.path.clone(),
                            kind: NativeOnlyKind::StdSource,
                        });
                }
                let home_info = self.native_only_imported_struct(first.as_str())?;
                Some(NativeOnlyCallHit {
                    display: format!("{}.{attr}", first.as_str()),
                    source: home_info.path.clone(),
                    kind: NativeOnlyKind::StdSource,
                })
            }
            ast::ExprKind::Attribute {
                base: inner,
                attr: item_name,
            } => {
                let ast::ExprKind::Name(alias) = &inner.kind else {
                    return None;
                };
                let Binding::Module { module, .. } = self.alias(alias)? else {
                    return None;
                };
                let info = self.native_only_source_struct(*module, item_name.as_str())?;
                Some(NativeOnlyCallHit {
                    display: format!("{}.{}.{attr}", alias.as_str(), item_name.as_str()),
                    source: info.path.clone(),
                    kind: NativeOnlyKind::StdSource,
                })
            }
            _ => None,
        }
    }

    /// Classifies a bare imported-item call `f(...)` for native-only virtual or
    /// source `std` items.
    fn native_only_name_callee(&self, name: &str) -> Option<NativeOnlyCallHit> {
        if self.shadowed.contains(name) || self.locals.contains(name) {
            return None;
        }
        let Binding::Item { key, .. } = self.checker.modules.get(self.module).bindings.get(name)?
        else {
            return None;
        };
        if let Some(item) = crate::stdlib::lookup_key(key) {
            return (item.targets == crate::stdlib::Targets::NativeOnly).then(|| {
                NativeOnlyCallHit {
                    display: key.strip_prefix("std.").unwrap_or(key).to_string(),
                    source: item.module.to_string(),
                    kind: NativeOnlyKind::StdVirtual,
                }
            });
        }
        let (home, _) = self.checker.modules.split_key(key);
        let home_info = self.native_only_source(home)?;
        Some(NativeOnlyCallHit {
            display: key.strip_prefix("std.").unwrap_or(key).to_string(),
            source: home_info.path.clone(),
            kind: NativeOnlyKind::StdSource,
        })
    }

    /// Records an associated call with explicit type arguments (`Item<T>.f(...)`
    /// or `alias.Item<T>.f(...)`) targeting a native-only source `std` struct
    /// (RFC-0012 §4.6 #3).
    fn record_native_only_assoc_call(&mut self, call: &ast::AssocCall, span: Span) {
        if !self.in_fn_body {
            return;
        }
        let method = call.method.as_str();
        let hit = match call.target.segments.as_slice() {
            [item] => self
                .native_only_imported_struct(item.as_str())
                .map(|info| (format!("{}.{method}", item.as_str()), info.path.clone())),
            [alias, item] => self.alias(alias).and_then(|binding| match binding {
                Binding::Module { module, .. } => self
                    .native_only_source_struct(*module, item.as_str())
                    .map(|info| {
                        (
                            format!("{}.{}.{method}", alias.as_str(), item.as_str()),
                            info.path.clone(),
                        )
                    }),
                _ => None,
            }),
            _ => None,
        };
        if let Some((display, source)) = hit {
            let entry_import = self.checker.modules.entry_import_of(self.module);
            self.checker.record_native_only(
                self.module,
                NativeOnlyUse {
                    display,
                    source,
                    span,
                    entry_import,
                    kind: NativeOnlyKind::StdSource,
                    form: NativeOnlyForm::Call,
                },
            );
        }
    }

    /// Qualifies a call expression and records native-only `extern` and
    /// standard library calls.
    fn qualify_call(
        &mut self,
        callee: &mut ast::Expr,
        type_args: &mut Option<Vec<ast::TypeExpr>>,
        args: &mut [ast::Arg],
        span: Span,
    ) {
        self.record_native_only_std_call(callee, span);
        self.expr(callee);
        if self.in_fn_body
            && let ast::ExprKind::Attribute { base, attr } = &callee.kind
            && let ast::ExprKind::Name(block_ident) = &base.kind
            && let Some(block_name) = self.extern_block_of_ident(block_ident)
        {
            let display = format!("{block_name}.{}", attr.as_str());
            let entry_import = self.checker.modules.entry_import_of(self.module);
            self.checker.record_native_only(
                self.module,
                crate::ffi::NativeOnlyUse {
                    display,
                    source: block_name,
                    span,
                    entry_import,
                    kind: crate::ffi::NativeOnlyKind::ExternCall,
                    form: crate::ffi::NativeOnlyForm::Call,
                },
            );
        }
        for ty in type_args.iter_mut().flatten() {
            self.ty(ty);
        }
        self.args(args);
    }

    fn args(&mut self, args: &mut [ast::Arg]) {
        for arg in args {
            self.expr(&mut arg.value);
        }
    }

    fn clauses(&mut self, clauses: &mut [ast::CompClause]) {
        for clause in clauses {
            match clause {
                ast::CompClause::For { var, iter, .. } => {
                    self.expr(iter);
                    self.declare(var);
                }
                ast::CompClause::If { cond, .. } => self.expr(cond),
            }
        }
    }

    /// What `alias.Item` becomes: the item's key as a plain name, or an
    /// error node after a diagnostic; `None` for any other expression.
    fn qualified(&mut self, expr: &ast::Expr) -> Option<ast::ExprKind> {
        let ast::ExprKind::Attribute { base, attr } = &expr.kind else {
            return None;
        };
        let ast::ExprKind::Name(alias) = &base.kind else {
            return None;
        };
        let key = match self.alias(alias)?.clone() {
            Binding::Module { module, .. } => self.item(module, attr, expr.span),
            _ => None,
        };
        Some(match key {
            Some(key) => ast::ExprKind::Name(ast::Ident::new(key, expr.span)),
            None => ast::ExprKind::Error,
        })
    }

    /// The key of the item `name` of `module`, written in this module at
    /// `at`; `None` after reporting an item that does not exist. A private
    /// item is reported and still resolved, which keeps its uses quiet.
    fn item(&mut self, module: ModuleId, name: &ast::Ident, at: Span) -> Option<String> {
        let info = self.checker.modules.get(module);
        let Some(item) = info.items.get(name.as_str()).copied() else {
            self.checker.no_such_item(module, name, name.span);
            return None;
        };
        if !item.is_pub && module != self.module {
            self.checker.private_item(item, name, module, at);
        }
        Some(self.checker.modules.key(module, name.as_str()))
    }

    pub(super) fn ty(&mut self, ty: &mut ast::TypeExpr) {
        match &mut ty.kind {
            ast::TypeExprKind::Named { name, args } => {
                for arg in args.iter_mut() {
                    self.ty(arg);
                }
                if self.is_descriptor_type_proj(name) {
                    return;
                }
                let qualified = if name.as_ident().is_none() {
                    Some((name.to_string(), name.span()))
                } else {
                    None
                };
                let resolved = match name.as_ident() {
                    Some(ident) => self.plain_type(ident),
                    None => self.resolve(name),
                };
                if !resolved {
                    ty.kind = ast::TypeExprKind::Error;
                } else if let Some((display, span)) = qualified
                    && let Some(ident) = name.as_ident()
                {
                    self.record_native_only_type_ref(ident.as_str(), display, span);
                }
            }
            ast::TypeExprKind::Union(members) => {
                for member in members {
                    self.ty(member);
                }
            }
            ast::TypeExprKind::None | ast::TypeExprKind::Error => {}
        }
    }

    /// Records a qualified type annotation targeting a native-only virtual
    /// standard library type (RFC-0017 §4.9 #2). Runs unconditionally across
    /// all type positions (signatures, struct fields, generic arguments), not
    /// gated on `in_fn_body`.
    fn record_native_only_type_ref(&mut self, key: &str, display: String, span: Span) {
        let Some(item) = crate::stdlib::lookup_key(key) else {
            return;
        };
        if item.targets != crate::stdlib::Targets::NativeOnly
            || !matches!(item.kind, crate::stdlib::StdItemKind::Type(_))
        {
            return;
        }
        let entry_import = self.checker.modules.entry_import_of(self.module);
        self.checker.record_native_only(
            self.module,
            NativeOnlyUse {
                display,
                source: item.module.to_string(),
                span,
                entry_import,
                kind: NativeOnlyKind::StdVirtual,
                form: NativeOnlyForm::TypeRef,
            },
        );
    }

    /// Whether the plain type name `name` may stand: a builtin type, which
    /// resolves before any name of the module (§4.3 #3), or a name that is
    /// neither a module alias, which is reported, nor a failed import.
    fn plain_type(&mut self, name: &ast::Ident) -> bool {
        if is_builtin_type(name.as_str())
            || name.as_str() == "Result"
            || self.is_type_binder(name.as_str())
        {
            return true;
        }
        match self.alias(name) {
            Some(Binding::Module { .. }) => {
                let text = name.as_str();
                self.checker.error(
                    Diagnostic::error(format!("module `{text}` is not a type"))
                        .with_label(name.span, "a module cannot be used as a type")
                        .with_help(format!("name a struct of it: `{text}.Name`")),
                );
                false
            }
            Some(_) => false,
            None => true,
        }
    }

    /// Rewrites a qualified trait bound or `impl` path; an unresolved one
    /// becomes the poisoned name.
    fn path(&mut self, path: &mut ast::Path) {
        if path.as_ident().is_none() && !self.resolve(path) {
            *path = ast::Ident::new(UNRESOLVED, path.span()).into();
        }
    }

    /// Rewrites the qualified `path` into its key, returning `false` after
    /// reporting a path that names no item.
    fn resolve(&mut self, path: &mut ast::Path) -> bool {
        let span = path.span();
        let [alias, name, rest @ ..] = path.segments.as_slice() else {
            return true;
        };
        let key = match self.alias(alias).cloned() {
            Some(Binding::Module { module, .. }) => match self.item(module, name, span) {
                Some(_) if !rest.is_empty() => {
                    self.not_a_module(path, name);
                    None
                }
                key => key,
            },
            Some(_) => Some(UNRESOLVED.to_string()),
            None => {
                self.unknown_module(alias);
                None
            }
        };
        match key {
            Some(key) => {
                *path = ast::Ident::new(key, span).into();
                true
            }
            None => false,
        }
    }

    /// Reports `geo.Point.Inner`: a qualified name is exactly `alias.Item`.
    fn not_a_module(&mut self, path: &ast::Path, item: &ast::Ident) {
        self.checker.error(
            Diagnostic::error(format!("cannot find `{path}`"))
                .with_label(
                    item.span,
                    format!("`{}` is an item, not a module", item.as_str()),
                )
                .with_note("a qualified name is `module.Item`"),
        );
    }

    /// Reports the base of a qualified name that is no module alias.
    fn unknown_module(&mut self, alias: &ast::Ident) {
        let text = alias.as_str();
        let info = self.checker.modules.get(self.module);
        let known = info.items.contains_key(text) || info.bindings.contains_key(text);
        let mut diag = Diagnostic::error(format!("cannot find module `{text}`"));
        diag = if known {
            diag.with_label(alias.span, format!("`{text}` is not a module"))
        } else {
            diag.with_label(alias.span, "not an imported module")
                .with_help(format!("import it with `import {text}`"))
        };
        self.checker.error(diag);
    }
}
