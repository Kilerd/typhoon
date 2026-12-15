//! Allocation-free `str`-slice key lowering for `dict<str, V>` and `set<str>`.
//!
//! Two general forms avoid materializing a slice `str` on lookup/update hits:
//!
//! 1. **Direct slice keys** (`d.get(s[a:b], default)`, `d[s[a:b]] = v`,
//!    `s[a:b] in d`, `d[s[a:b]]`, `d.pop(s[a:b], ...)`, `set.add/remove/discard`):
//!    `s`, `a`, `b` are evaluated in source order and passed straight to
//!    `ty_dict_*_str_slice`.
//! 2. **Slice-only locals** (`let k = s[a:b]` followed only by `dict<str, V>` /
//!    `set<str>` key uses): when a non-parameter `str` local is assigned
//!    exactly once to a `StrSlice`, read at least once as a `str`-keyed table
//!    key, and read nowhere else, it is stored as three entry-block allocas
//!    `(base_ptr, start_i64, stop_i64)` snapshotted at the assignment site so
//!    side effects and subsequent reassignments of `s`/`a`/`b` behave
//!    identically to materializing the slice.

use std::fmt::Write;
use std::ops::Index;

use typhoon_sema::hir;
use typhoon_sema::types::TypeId;

use super::Emitter;

/// Three entry-block allocas representing a deferred `s[start:stop]` local.
#[derive(Debug, Clone)]
pub(super) struct SliceSlots {
    pub(super) base: String,
    pub(super) start: String,
    pub(super) stop: String,
}

/// Per-function local stack slots: regular value addresses plus optional
/// deferred slice triples for locals that are only ever used as `str` dict/set
/// keys.
#[derive(Default)]
pub(super) struct LocalSlots {
    addrs: Vec<String>,
    slices: Vec<Option<SliceSlots>>,
}

/// A `TyDict` key-lookup operation supported by both owned-key and `str`-slice
/// runtime entry points.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TableOp {
    Find,
    Get,
    Insert,
    Remove,
    Pop,
}

impl TableOp {
    pub(super) fn symbol(self) -> &'static str {
        match self {
            Self::Find => "ty_dict_find",
            Self::Get => "ty_dict_get",
            Self::Insert => "ty_dict_insert",
            Self::Remove => "ty_dict_remove",
            Self::Pop => "ty_dict_pop",
        }
    }

    pub(super) fn decl(self) -> &'static str {
        match self {
            Self::Find => "declare ptr @ty_dict_find(ptr, i64) nounwind",
            Self::Get => "declare ptr @ty_dict_get(ptr, i64) nounwind",
            Self::Insert => "declare ptr @ty_dict_insert(ptr, i64) nounwind",
            Self::Remove => "declare ptr @ty_dict_remove(ptr, i64) nounwind",
            Self::Pop => "declare ptr @ty_dict_pop(ptr, i64) nounwind",
        }
    }

    pub(super) fn slice_decl(self) -> &'static str {
        match self {
            Self::Find => {
                "declare ptr @ty_dict_find_str_slice(ptr, ptr readonly, i64, i64) nounwind"
            }
            Self::Get => "declare ptr @ty_dict_get_str_slice(ptr, ptr readonly, i64, i64) nounwind",
            Self::Insert => {
                "declare ptr @ty_dict_insert_str_slice(ptr, ptr readonly, i64, i64) nounwind"
            }
            Self::Remove => {
                "declare ptr @ty_dict_remove_str_slice(ptr, ptr readonly, i64, i64) nounwind"
            }
            Self::Pop => "declare ptr @ty_dict_pop_str_slice(ptr, ptr readonly, i64, i64) nounwind",
        }
    }
}

/// The evaluated operands of a deferred `s[start:stop]` key, as the
/// `ty_dict_*_str_slice` entry points take them.
pub(super) struct SliceArgs {
    /// The base `str` (`ptr`).
    base: String,
    /// The start bound (`i64`), unclamped.
    start: String,
    /// The stop bound (`i64`), unclamped.
    stop: String,
}

/// Evaluated dict/set key: either a deferred slice or an ordinary evaluated
/// key value.
pub(super) enum KeyEval {
    Slice(SliceArgs),
    Value(String),
}

impl LocalSlots {
    pub(super) fn slice(&self, id: hir::LocalId) -> Option<&SliceSlots> {
        self.slices.get(id.index()).and_then(Option::as_ref)
    }

    pub(super) fn init(
        &mut self,
        func: &hir::Function,
        names: &[String],
        layouts: &[(String, u32)],
        allocas: &mut String,
    ) {
        let eligible = analyze_slice_locals(func);
        self.addrs.clear();
        self.slices.clear();
        self.addrs.reserve(func.locals.len());
        self.slices.reserve(func.locals.len());
        for (index, (name, (ty, align))) in names.iter().zip(layouts).enumerate() {
            let addr = format!("%{name}.addr");
            if eligible[index] {
                let slots = SliceSlots {
                    base: format!("%{name}.slice.s"),
                    start: format!("%{name}.slice.a"),
                    stop: format!("%{name}.slice.b"),
                };
                let _ = writeln!(allocas, "  {} = alloca ptr, align 8", slots.base);
                let _ = writeln!(allocas, "  {} = alloca i64, align 8", slots.start);
                let _ = writeln!(allocas, "  {} = alloca i64, align 8", slots.stop);
                self.addrs.push(addr);
                self.slices.push(Some(slots));
            } else {
                let _ = writeln!(allocas, "  {addr} = alloca {ty}, align {align}");
                self.addrs.push(addr);
                self.slices.push(None);
            }
        }
    }
}

impl Index<usize> for LocalSlots {
    type Output = String;

    fn index(&self, idx: usize) -> &String {
        &self.addrs[idx]
    }
}

#[derive(Clone, Copy, Default)]
struct LocalStats {
    assigns: u32,
    slice_assign: bool,
    key_uses: u32,
    other_uses: bool,
    disqualified: bool,
}

/// Returns a bit-vector indexed by `LocalId` marking locals eligible for
/// deferred slice-key representation.
fn analyze_slice_locals(func: &hir::Function) -> Vec<bool> {
    let mut stats: Vec<LocalStats> = func
        .locals
        .iter()
        .map(|local| LocalStats {
            disqualified: local.is_param || local.ty != TypeId::STR,
            ..LocalStats::default()
        })
        .collect();
    let mut analyzer = Analyzer { stats: &mut stats };
    analyzer.visit_block(&func.body);
    stats
        .iter()
        .map(|s| {
            !s.disqualified && s.assigns == 1 && s.slice_assign && !s.other_uses && s.key_uses > 0
        })
        .collect()
}

struct Analyzer<'a> {
    stats: &'a mut [LocalStats],
}

impl Analyzer<'_> {
    fn visit_block(&mut self, block: &hir::Block) {
        for stmt in &block.stmts {
            self.visit_stmt(stmt);
        }
    }

    fn visit_stmt(&mut self, stmt: &hir::Stmt) {
        match stmt {
            hir::Stmt::Assign { local, value } => {
                let entry = &mut self.stats[local.index()];
                entry.assigns = entry.assigns.saturating_add(1);
                if let hir::ExprKind::StrSlice {
                    string,
                    start,
                    stop,
                } = &value.kind
                {
                    entry.slice_assign = true;
                    self.visit_expr(string);
                    self.visit_expr(start);
                    self.visit_expr(stop);
                } else {
                    entry.disqualified = true;
                    self.visit_expr(value);
                }
            }
            hir::Stmt::Expr(expr) | hir::Stmt::Panic(expr) | hir::Stmt::ProcessExit(expr) => {
                self.visit_expr(expr)
            }
            hir::Stmt::Return(Some(expr)) => self.visit_expr(expr),
            hir::Stmt::Return(None) | hir::Stmt::Break | hir::Stmt::Continue => {}
            hir::Stmt::If { cond, then, else_ } => {
                self.visit_expr(cond);
                self.visit_block(then);
                if let Some(else_) = else_ {
                    self.visit_block(else_);
                }
            }
            hir::Stmt::While { cond, body } => {
                self.visit_expr(cond);
                self.visit_block(body);
            }
            hir::Stmt::ForRange {
                var,
                start,
                stop,
                step,
                body,
            } => {
                self.stats[var.index()].disqualified = true;
                self.visit_expr(start);
                self.visit_expr(stop);
                self.visit_expr(step);
                self.visit_block(body);
            }
            hir::Stmt::ForEach {
                var, iter, body, ..
            } => {
                self.stats[var.index()].disqualified = true;
                self.visit_expr(iter);
                self.visit_block(body);
            }
            hir::Stmt::SetIndex { list, index, value } => self.visit_triple(list, index, value),
            hir::Stmt::SetByte {
                bytes,
                index,
                value,
            } => self.visit_triple(bytes, index, value),
            hir::Stmt::DictSet { dict, key, value } => {
                self.visit_expr(dict);
                self.visit_str_key_expr(key);
                self.visit_expr(value);
            }
            hir::Stmt::SetField { obj, value, .. } => self.visit_pair(obj, value),
            hir::Stmt::Group(block) => self.visit_block(block),
            hir::Stmt::Switch {
                scrutinee,
                cases,
                default,
            } => self.visit_switch(scrutinee, cases, default),
        }
    }

    fn visit_switch(
        &mut self,
        scrutinee: &hir::Expr,
        cases: &[(i64, hir::Block)],
        default: &hir::Block,
    ) {
        self.visit_expr(scrutinee);
        for (_, block) in cases {
            self.visit_block(block);
        }
        self.visit_block(default);
    }

    fn visit_str_key_expr(&mut self, key: &hir::Expr) {
        if key.ty == TypeId::STR
            && let hir::ExprKind::Local(id) = key.kind
        {
            let entry = &mut self.stats[id.index()];
            entry.key_uses = entry.key_uses.saturating_add(1);
            return;
        }
        self.visit_expr(key);
    }

    fn visit_pair(&mut self, a: &hir::Expr, b: &hir::Expr) {
        self.visit_expr(a);
        self.visit_expr(b);
    }

    fn visit_triple(&mut self, a: &hir::Expr, b: &hir::Expr, c: &hir::Expr) {
        self.visit_expr(a);
        self.visit_expr(b);
        self.visit_expr(c);
    }

    fn visit_recv_args(&mut self, recv: &hir::Expr, args: &[hir::Expr]) {
        self.visit_expr(recv);
        self.visit_exprs(args);
    }

    fn visit_exprs(&mut self, exprs: &[hir::Expr]) {
        for expr in exprs {
            self.visit_expr(expr);
        }
    }

    fn visit_table_key(&mut self, table: &hir::Expr, key: &hir::Expr) {
        self.visit_expr(table);
        self.visit_str_key_expr(key);
    }

    fn visit_fstring(&mut self, parts: &[hir::FStringPart]) {
        for part in parts {
            if let hir::FStringPart::Value { expr, .. } = part {
                self.visit_expr(expr);
            }
        }
    }

    fn visit_entries(&mut self, entries: &[(hir::Expr, hir::Expr)]) {
        for (k, v) in entries {
            self.visit_pair(k, v);
        }
    }

    fn visit_opt(&mut self, expr: Option<&hir::Expr>) {
        if let Some(expr) = expr {
            self.visit_expr(expr);
        }
    }

    fn visit_expr(&mut self, expr: &hir::Expr) {
        use hir::ExprKind as K;
        match &expr.kind {
            K::Int(_) | K::Float(_) | K::Bool(_) | K::Str(_) | K::Unit | K::NoneRef => {}
            K::Local(id) => self.stats[id.index()].other_uses = true,
            // One operand.
            K::IntNeg(a) | K::IntNot(a) | K::IntSquare(a) | K::IntAbs(a) => self.visit_expr(a),
            K::FloatNeg(a) | K::FloatSqrt(a) | K::FloatSquare(a) => self.visit_expr(a),
            K::FloatAbs(a) | K::FloatFence(a) | K::FloatToInt(a) => self.visit_expr(a),
            K::IntToFloat(a) | K::Not(a) | K::Repr(a) | K::Hash(a) => self.visit_expr(a),
            K::StrLen(a) | K::StrFrom(a) | K::ParseNumber { text: a, .. } => self.visit_expr(a),
            K::ListLen(a) | K::ListPop(a) | K::ListClear(a) | K::Sorted(a) => self.visit_expr(a),
            K::ListWithCapacity { cap: a, .. } | K::TupleGet { tuple: a, .. } => self.visit_expr(a),
            K::GetField { obj: a, .. } | K::IsNone { value: a, .. } => self.visit_expr(a),
            K::OptionalSome(a) | K::OptionalValue(a) | K::HashLen(a) => self.visit_expr(a),
            K::HashKeys(a) | K::DictValues(a) | K::DictItems(a) => self.visit_expr(a),
            K::EnumTag(a) | K::EnumField { value: a, .. } => self.visit_expr(a),
            K::ResultCtor { value: a, .. } | K::IsVariant { value: a, .. } => self.visit_expr(a),
            K::ResultPayload { value: a, .. } | K::Propagate { value: a, .. } => self.visit_expr(a),
            K::Bytes(b) => self.visit_bytes_expr(b),
            // Two operands.
            K::IntBin { lhs, rhs, .. } | K::IntDiv { lhs, rhs } => self.visit_pair(lhs, rhs),
            K::IntCmp { lhs, rhs, .. } | K::And { lhs, rhs } => self.visit_pair(lhs, rhs),
            K::IntMinMax { lhs, rhs, .. } | K::Or { lhs, rhs } => self.visit_pair(lhs, rhs),
            K::FloatBin { lhs, rhs, .. } | K::StrConcat { lhs, rhs } => self.visit_pair(lhs, rhs),
            K::FloatCmp { lhs, rhs, .. } | K::ListConcat { lhs, rhs } => self.visit_pair(lhs, rhs),
            K::FloatMinMax { lhs, rhs, .. } => self.visit_pair(lhs, rhs),
            K::BoolCmp { lhs, rhs, .. } | K::StrCmp { lhs, rhs, .. } => self.visit_pair(lhs, rhs),
            K::RefEq { lhs, rhs, .. } | K::StructEq { lhs, rhs, .. } => self.visit_pair(lhs, rhs),
            K::ListGet { list, index } => self.visit_pair(list, index),
            K::ListAppend { list, value } => self.visit_pair(list, value),
            K::Contains {
                haystack, needle, ..
            } => self.visit_pair(haystack, needle),
            K::TableKey { table, pos } => self.visit_pair(table, pos),
            K::ResultUnwrapOr { value, default } => self.visit_pair(value, default),
            K::Call { args, .. }
            | K::Print { args, .. }
            | K::ListNew { items: args, .. }
            | K::TupleNew(args)
            | K::New { fields: args, .. }
            | K::SetNew { items: args, .. }
            | K::EnumCtor { args, .. }
            | K::StdCall { args, .. } => self.visit_exprs(args),
            K::ExternCall(call) => self.visit_exprs(&call.args),
            K::FString(parts) => self.visit_fstring(parts),
            K::StrMethod { recv, args, .. } => self.visit_recv_args(recv, args),
            K::ListInsert { list, index, value } => self.visit_triple(list, index, value),
            K::TableProbe { table, hash, after } => self.visit_triple(table, hash, after),
            K::StrSlice {
                string,
                start,
                stop,
            } => self.visit_triple(string, start, stop),
            K::Seq { stmts, value } => {
                self.visit_block(stmts);
                self.visit_expr(value);
            }
            K::DictNew { entries, .. } => self.visit_entries(entries),
            K::DictGet { dict, key } => self.visit_table_key(dict, key),
            K::HashContains { table, key, .. } => self.visit_table_key(table, key),
            K::SetAdd { set, value } => self.visit_table_key(set, value),
            K::SetRemove { set, value, .. } => self.visit_table_key(set, value),
            K::DictGetOr { dict, key, default } => {
                self.visit_table_key(dict, key);
                self.visit_expr(default);
            }
            K::DictPop { dict, key, default } => {
                self.visit_table_key(dict, key);
                self.visit_opt(default.as_deref());
            }
            K::ResultUnwrap { value, message, .. } => {
                self.visit_expr(value);
                self.visit_opt(message.as_deref());
            }
        }
    }

    fn visit_bytes_expr(&mut self, expr: &hir::BytesExpr) {
        use hir::BytesExpr as B;
        match expr {
            B::Literal(_) => {}
            B::Len(a) | B::Ord(a) | B::Chr(a) | B::FloatToBits(a) | B::FloatFromBits(a) => {
                self.visit_expr(a);
            }
            B::Get { bytes: a, index: b }
            | B::Concat { lhs: a, rhs: b }
            | B::Eq { lhs: a, rhs: b, .. } => self.visit_pair(a, b),
            B::Slice { bytes, start, stop } => self.visit_triple(bytes, start, stop),
            B::Method { recv, args, .. } => self.visit_recv_args(recv, args),
        }
    }
}

impl<'p> Emitter<'p> {
    /// Stores a deferred slice local's operands, evaluated at its assignment,
    /// into its three entry-block slots.
    pub(super) fn store_slice_local(&mut self, slots: &SliceSlots, args: &SliceArgs) {
        let SliceArgs { base, start, stop } = args;
        self.emit(&format!("store ptr {base}, ptr {}, align 8", slots.base));
        self.emit(&format!("store i64 {start}, ptr {}, align 8", slots.start));
        self.emit(&format!("store i64 {stop}, ptr {}, align 8", slots.stop));
    }

    /// Evaluates a `str` key expression into its slice operands without
    /// allocating a slice string when `key` is either a direct `StrSlice` or
    /// a deferred slice-only local.
    pub(super) fn eval_str_slice_key(
        &mut self,
        func: &'p hir::Function,
        key: &hir::Expr,
    ) -> Option<SliceArgs> {
        if key.ty != TypeId::STR {
            return None;
        }
        match &key.kind {
            hir::ExprKind::StrSlice {
                string,
                start,
                stop,
            } => {
                let base = self.expr(func, string);
                let start = self.expr(func, start);
                let stop = self.expr(func, stop);
                Some(SliceArgs { base, start, stop })
            }
            hir::ExprKind::Local(id) => {
                let slots = self.slots.slice(*id)?.clone();
                let base = self.fresh();
                let start = self.fresh();
                let stop = self.fresh();
                self.emit(&format!("{base} = load ptr, ptr {}, align 8", slots.base));
                self.emit(&format!("{start} = load i64, ptr {}, align 8", slots.start));
                self.emit(&format!("{stop} = load i64, ptr {}, align 8", slots.stop));
                Some(SliceArgs { base, start, stop })
            }
            _ => None,
        }
    }

    /// Evaluates a dict/set key: defers `str` slices without materializing,
    /// and otherwise evaluates the key expression normally.
    pub(super) fn eval_dict_key(&mut self, func: &'p hir::Function, key: &hir::Expr) -> KeyEval {
        if let Some(slice) = self.eval_str_slice_key(func, key) {
            KeyEval::Slice(slice)
        } else {
            KeyEval::Value(self.expr(func, key))
        }
    }

    /// Dispatches an evaluated key to either `ty_dict_*_str_slice` or `key_slot`.
    pub(super) fn emit_key_slot(
        &mut self,
        op: TableOp,
        table: &str,
        key_ty: TypeId,
        key: &KeyEval,
    ) -> String {
        match key {
            KeyEval::Slice(slice) => self.str_slice_slot(op, table, slice),
            KeyEval::Value(value) => self.key_slot(op, table, key_ty, value),
        }
    }

    /// Calls a `ty_dict_*_str_slice` runtime entry point with `(table, s, a, b)`.
    pub(super) fn str_slice_slot(&mut self, op: TableOp, table: &str, slice: &SliceArgs) -> String {
        self.decls.insert(op.slice_decl());
        let SliceArgs { base, start, stop } = slice;
        let sym = op.symbol();
        let out = self.fresh();
        self.emit(&format!(
            "{out} = call ptr @{sym}_str_slice(ptr {table}, ptr {base}, i64 {start}, i64 {stop})"
        ));
        out
    }
}
