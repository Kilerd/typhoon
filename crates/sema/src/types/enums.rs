//! Enum types (RFC-0008 §4.2, §4.7): the variants of every enum, and the
//! layout tier each one is frozen into before any function body is checked.
//!
//! The tier is computed once, from canonical 64-bit sizes, so both backends
//! read the same [`EnumLayout`] and never classify an enum themselves.

use std::borrow::Cow;
use std::collections::HashMap;

pub use typhoon_ast::EnumKind;

use super::{FieldInfo, Nominal, StructPath, Type, TypeId, TypeTable};

/// A handle to one enum inside a [`TypeTable`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EnumId(pub u32);

impl EnumId {
    /// The raw index.
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

impl From<EnumId> for Nominal {
    fn from(id: EnumId) -> Self {
        Nominal::Enum(id)
    }
}

/// What one variant carries (RFC-0008 §4.10 #1).
#[derive(Debug, Clone)]
pub enum VariantShape {
    /// No payload: `Red`.
    Unit,
    /// Positional fields: `Lit(int)`.
    Tuple(Vec<TypeId>),
    /// Named fields, in declaration order: `Bin(op: BinOp, lhs: Expr)`.
    Named(Vec<FieldInfo>),
}

impl VariantShape {
    /// The payload field types, in declaration order.
    pub fn field_types(&self) -> Vec<TypeId> {
        match self {
            VariantShape::Unit => Vec::new(),
            VariantShape::Tuple(types) => types.clone(),
            VariantShape::Named(fields) => fields.iter().map(|f| f.ty).collect(),
        }
    }
}

/// One variant of an enum; its index in [`EnumInfo::variants`] is its tag.
#[derive(Debug, Clone)]
pub struct VariantInfo {
    /// The variant name as written.
    pub name: String,
    /// What it carries.
    pub shape: VariantShape,
}

/// How the values of one enum are represented (RFC-0008 §4.7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnumLayout {
    /// Tier 1: every variant is a unit variant, and a value is its `i32`
    /// tag.
    Unit,
    /// Tier 2: an inline aggregate of the `i32` tag and typed slots.
    Inline(InlineLayout),
    /// Tier 3: a pointer to a heap object `{ i32 tag, fields... }` sized to
    /// its own variant; unit variants are shared read-only singletons.
    Heap,
}

/// The storage class of one slot of a Tier 2 enum (RFC-0008 §4.7 #3), in
/// the canonical order of the slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SlotClass {
    /// `bool` and the tag of a `T | None` or a `Result`.
    I8,
    /// A Tier 1 enum, and the tag of a nested enum.
    I32,
    /// A heap reference, or a `c_ptr`.
    Ptr,
    /// `int`.
    I64,
    /// `float`.
    F64,
}

impl SlotClass {
    /// Size and alignment in bytes with 64-bit pointers.
    fn canonical_size(self) -> u64 {
        match self {
            SlotClass::I8 => 1,
            SlotClass::I32 => 4,
            SlotClass::Ptr | SlotClass::I64 | SlotClass::F64 => 8,
        }
    }
}

/// The slots of a Tier 2 enum. A value is the aggregate of the `i32` tag
/// followed by [`InlineLayout::slots`]; the slots a variant does not use
/// are zero.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineLayout {
    /// The slots after the tag, sorted by class.
    pub slots: Vec<SlotClass>,
    /// For each variant, for each of its payload fields, where each leaf
    /// of the field ([`TypeTable::leaves`]) is stored: an index into
    /// [`InlineLayout::slots`].
    pub fields: Vec<Vec<Vec<u32>>>,
}

/// The canonical inline size up to which an enum is Tier 2.
const MAX_INLINE_BYTES: u64 = 32;

/// Compile-time backing values of a backed pure `enum`
/// (RFC-0018 §4.4 #2, §4.9 #1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnumBacking {
    /// `: int` backing values, one per member in declaration order.
    Int(Vec<i64>),
    /// `: str` backing values, one per member in declaration order.
    Str(Vec<String>),
}

impl EnumBacking {
    /// The backing value [`TypeId`] (`int` or `str`).
    pub fn ty(&self) -> TypeId {
        match self {
            EnumBacking::Int(_) => TypeId::INT,
            EnumBacking::Str(_) => TypeId::STR,
        }
    }
}

/// Target pointer layout passed to [`TypeTable::table_key_desc`], so a
/// `KEY_VALUE` descriptor packs the key's exact byte size and alignment on
/// the target backend (RFC-0008 §4.6 #3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TargetLayout {
    /// Size of a pointer in bytes (`8` on 64-bit native, `4` on wasm32).
    pub ptr_size: u8,
    /// Alignment of a pointer in bytes (`8` on 64-bit native, `4` on wasm32).
    pub ptr_align: u8,
}

impl TargetLayout {
    /// 64-bit native targets (LLVM backend).
    pub const PTR64: Self = Self {
        ptr_size: 8,
        ptr_align: 8,
    };
    /// 32-bit WebAssembly target (`wasm32`).
    pub const WASM32: Self = Self {
        ptr_size: 4,
        ptr_align: 4,
    };
}

/// The layout and variants of one enum or tagged union.
#[derive(Debug, Clone)]
pub struct EnumInfo {
    /// Whether this was declared with `union` or `enum` (RFC-0018).
    pub kind: EnumKind,
    /// Optional compile-time backing values of a pure `enum` (RFC-0018 §4.4 #2).
    pub backing: Option<EnumBacking>,
    /// Whether a `: <type>` backing annotation was written but failed validation,
    /// suppressing cascading "has no backing type" diagnostics on `.value` / `from_value`.
    pub backing_invalid: bool,
    /// The name as run-time text spells it: always bare (RFC-0005 §4.3 #7).
    pub name: String,
    /// Where it is declared.
    pub path: StructPath,
    /// The variants or members, in declaration order.
    pub variants: Vec<VariantInfo>,
    /// Whether the type contains itself by value, directly or through other
    /// unions (RFC-0008 §4.2 #3).
    pub is_recursive: bool,
    /// Whether both `Eq` and `Hash` are compiler-derived for this type
    /// (allowing Tier 1 unit keys to use the zero-callback `KEY_I32 = 6`
    /// fast path, RFC-0008 §4.6 #3).
    pub derived_eq_hash: bool,
    /// The tier, frozen by [`TypeTable::freeze_layouts`]; `Heap` until then.
    pub layout: EnumLayout,
}

impl EnumInfo {
    /// The backing value type (`TypeId::INT` or `TypeId::STR`), if backed.
    pub fn backing_type(&self) -> Option<TypeId> {
        self.backing.as_ref().map(EnumBacking::ty)
    }

    /// Whether this enum qualifies for the zero-callback `KEY_I32 = 6`
    /// table fast path: Tier 1 (`EnumLayout::Unit`) with compiler-derived
    /// `Eq` and `Hash` (including pure `enum`, RFC-0008 §4.6 #3, RFC-0018 §4.5 #1).
    pub fn is_derived_unit(&self) -> bool {
        self.layout == EnumLayout::Unit && (self.derived_eq_hash || self.kind == EnumKind::Pure)
    }
}

/// A type being measured by [`TypeTable::leaf_count`]: the types whose
/// leaves follow its own, the next of them to add, and its leaves so far.
struct LeafFrame<'t> {
    ty: TypeId,
    parts: Cow<'t, [TypeId]>,
    next: usize,
    sum: usize,
}

impl TypeTable {
    /// Registers an enum with no variants yet, returning its id and the
    /// [`TypeId`] of its values.
    pub fn declare_enum(&mut self, path: StructPath) -> (EnumId, TypeId) {
        let id = EnumId(self.enums.len() as u32);
        self.enums.push(EnumInfo {
            kind: EnumKind::Union,
            backing: None,
            backing_invalid: false,
            name: path.base.clone(),
            path,
            variants: Vec::new(),
            is_recursive: false,
            derived_eq_hash: false,
            layout: EnumLayout::Heap,
        });
        let ty = self.intern(Type::Enum(id));
        (id, ty)
    }

    /// Sets the [`EnumKind`] of an enum declared by [`TypeTable::declare_enum`].
    pub fn set_enum_kind(&mut self, id: EnumId, kind: EnumKind) {
        self.enums[id.index()].kind = kind;
    }

    /// Sets the optional [`EnumBacking`] of a pure `enum`.
    pub fn set_enum_backing(&mut self, id: EnumId, backing: Option<EnumBacking>) {
        self.enums[id.index()].backing = backing;
    }

    /// Marks a pure `enum` whose `: <type>` backing annotation failed validation.
    pub(crate) fn set_enum_backing_invalid(&mut self, id: EnumId) {
        self.enums[id.index()].backing_invalid = true;
    }

    /// Records whether both `Eq` and `Hash` are compiler-derived on `id`.
    pub(crate) fn set_enum_derived_eq_hash(&mut self, id: EnumId, derived: bool) {
        self.enums[id.index()].derived_eq_hash = derived;
    }

    /// The `ty_dict_new` descriptor for the enum `id` on `target`
    /// (RFC-0008 §4.6 #3):
    /// * Tier 1 with compiler-derived `Eq` and `Hash` -> `KEY_I32 = 6`,
    /// * Tier 3 (`Heap`) -> `KEY_CLASS = 5`,
    /// * Tier 2 (`Inline`) or Tier 1 with hand-written `Eq`/`Hash` ->
    ///   `KEY_VALUE = 7` packed with target `size`, `align`, and `has_pointers`.
    pub(super) fn enum_table_key_desc(&self, id: EnumId, target: TargetLayout) -> u64 {
        const KEY_CLASS: u64 = 5;
        const KEY_I32: u64 = 6;
        const KEY_VALUE: u64 = 7;

        let info = self.enum_info(id);
        match &info.layout {
            EnumLayout::Unit if info.is_derived_unit() => KEY_I32,
            EnumLayout::Unit => KEY_VALUE | (4u64 << 4) | (4u64 << 12),
            EnumLayout::Heap => KEY_CLASS,
            EnumLayout::Inline(inline) => {
                let (size, align) = inline_target_size_align(inline, target);
                let has_pointers = u64::from(inline.slots.contains(&SlotClass::Ptr));
                KEY_VALUE | (u64::from(size) << 4) | (u64::from(align) << 12) | (has_pointers << 16)
            }
        }
    }

    /// Fills in the variants of an enum declared by
    /// [`TypeTable::declare_enum`].
    pub fn set_variants(&mut self, id: EnumId, variants: Vec<VariantInfo>) {
        self.enums[id.index()].variants = variants;
    }

    /// The enum behind `id`.
    pub fn enum_info(&self, id: EnumId) -> &EnumInfo {
        &self.enums[id.index()]
    }

    /// Kind-aware display name of `ty`: `"union"` or `"enum"` for `Type::Enum`,
    /// otherwise [`super::type_name`] (RFC-0018 §4.3 #2).
    pub fn type_kind_name(&self, ty: Type) -> &'static str {
        match ty {
            Type::Enum(id) => self.enum_info(id).kind.noun(),
            other => super::type_name(other),
        }
    }

    /// Every declared enum, in declaration order.
    pub fn enums(&self) -> &[EnumInfo] {
        &self.enums
    }

    /// The enum a value of `ty` is, whether or not it may be `None`.
    pub fn enum_of(&self, ty: TypeId) -> Option<EnumId> {
        match self.get(ty) {
            Type::Enum(id) => Some(id),
            Type::Optional(inner) => match self.get(inner) {
                Type::Enum(id) => Some(id),
                _ => None,
            },
            _ => None,
        }
    }

    /// The type of the values of the enum `id`.
    pub fn enum_ty(&mut self, id: EnumId) -> TypeId {
        self.intern(Type::Enum(id))
    }

    /// The tag of the variant `name` of the enum `id`.
    pub fn variant_index(&self, id: EnumId, name: &str) -> Option<u32> {
        self.enum_info(id)
            .variants
            .iter()
            .position(|v| v.name == name)
            .map(|i| i as u32)
    }

    /// Opens an instantiation batch: any enums and structs created before the
    /// matching [`TypeTable::end_instantiation`] freeze together once the
    /// outermost instantiation completes (RFC-0008 §4.2 #3).
    pub fn begin_instantiation(&mut self) {
        self.batch_depth += 1;
    }

    /// Whether an instantiation batch is open.
    pub fn is_instantiating(&self) -> bool {
        self.batch_depth > 0
    }

    /// Closes an instantiation batch, freezing all newly created enums and
    /// updating `has_pointers` for all newly created structs when the
    /// outermost instantiation returns after item collection has finished.
    pub fn end_instantiation(&mut self) {
        debug_assert!(self.batch_depth > 0);
        self.batch_depth -= 1;
        if self.frozen && self.batch_depth == 0 {
            self.freeze_pending();
        }
    }

    /// Classifies every enum and computes what depends on the tiers: the
    /// `has_pointers` of every struct registered so far. Runs once, when
    /// item collection ends (RFC-0008 §4.2 #3); afterwards each outermost
    /// instantiation freezes its own batch before returning.
    pub fn freeze_layouts(&mut self) {
        self.frozen = true;
        self.freeze_pending();
    }

    /// Leaves the layout of every type made from here on to the next
    /// [`TypeTable::freeze_layouts`], as while items are collected: what these
    /// types hold is not known for good when their batch closes.
    pub(crate) fn defer_layouts(&mut self) {
        self.frozen = false;
    }

    /// Whether every enum has a layout for the payloads it has now: `Unit`
    /// for none at all, or one with the slots of each field in it.
    pub(crate) fn layouts_fit(&self) -> bool {
        self.enums.iter().all(|info| match &info.layout {
            EnumLayout::Heap => true,
            EnumLayout::Unit => {
                let mut shapes = info.variants.iter().map(|v| &v.shape);
                shapes.all(|shape| matches!(shape, VariantShape::Unit))
            }
            EnumLayout::Inline(inline) => {
                let mut payloads = info.variants.iter().zip(&inline.fields);
                payloads.all(|(variant, fields)| {
                    let types = variant.shape.field_types();
                    types.len() == fields.len()
                        && types.iter().zip(fields).all(|(ty, stored)| {
                            let slots = stored.iter().map(|&at| inline.slots[at as usize]);
                            self.leaves(*ty).into_iter().eq(slots)
                        })
                })
            }
        })
    }

    /// Freezes every enum in `self.frozen_enums..` with Tarjan's SCC
    /// algorithm, then computes `has_pointers` for every struct in
    /// `self.frozen_structs..`.
    fn freeze_pending(&mut self) {
        let start = self.frozen_enums;
        if start < self.enums.len() {
            for scc in self.containment_sccs_from(start) {
                let cyclic = scc.len() > 1 || scc.iter().any(|id| self.contains_by_value(*id, *id));
                for id in scc {
                    let layout = if cyclic {
                        EnumLayout::Heap
                    } else {
                        self.classify(id)
                    };
                    let info = &mut self.enums[id.index()];
                    info.is_recursive = cyclic;
                    info.layout = layout;
                }
            }
            self.frozen_enums = self.enums.len();
        }
        for index in self.frozen_structs..self.classes.len() {
            self.update_has_pointers(index);
        }
        self.frozen_structs = self.classes.len();
    }

    /// The canonical slots of a value of `ty` inside a Tier 2 enum, in the
    /// order the backends flatten the value: a tuple member by member, a
    /// tagged `T | None` or a `Result` its `i8` tag first, a Tier 2 enum
    /// its `i32` tag and then its slots. A unit payload has none.
    pub fn leaves(&self, ty: TypeId) -> Vec<SlotClass> {
        let mut out = Vec::new();
        self.push_leaves(ty, &mut out);
        out
    }

    fn push_leaves(&self, ty: TypeId, out: &mut Vec<SlotClass>) {
        let (own, parts) = self.leaf_parts(ty);
        out.extend_from_slice(&own);
        for part in parts.iter() {
            self.push_leaves(*part, out);
        }
    }

    /// How many [`TypeTable::leaves`] a value of `ty` has, or `cap + 1` for
    /// any more, without listing them. `counts` keeps the count of each
    /// type measured with the same `cap`, so a type that holds another many
    /// times measures it once. Each type being measured keeps the sum of its
    /// parts so far and the next one to add, and stops at `cap + 1`; the
    /// walk keeps its own stack, so a type nested deep does not deepen the
    /// call stack. A type is built from the types it holds, so the walk
    /// ends.
    pub(crate) fn leaf_count(
        &self,
        ty: TypeId,
        cap: usize,
        counts: &mut HashMap<TypeId, usize>,
    ) -> usize {
        let most = cap.saturating_add(1);
        if let Some(&count) = counts.get(&ty) {
            return count;
        }
        let mut stack = vec![self.leaf_frame(ty)];
        while let Some(top) = stack.last_mut() {
            let part = if top.sum < most {
                top.parts.get(top.next).copied()
            } else {
                None
            };
            if let Some(part) = part {
                top.next += 1;
                match counts.get(&part) {
                    Some(&count) => top.sum = top.sum.saturating_add(count),
                    None => stack.push(self.leaf_frame(part)),
                }
                continue;
            }
            let Some(done) = stack.pop() else {
                break;
            };
            let count = done.sum.min(most);
            counts.insert(done.ty, count);
            if let Some(parent) = stack.last_mut() {
                parent.sum = parent.sum.saturating_add(count);
            }
        }
        counts.get(&ty).copied().unwrap_or(most)
    }

    /// A type to measure in [`TypeTable::leaf_count`], with its own leaves
    /// counted and none of its parts yet.
    fn leaf_frame(&self, ty: TypeId) -> LeafFrame<'_> {
        let (own, parts) = self.leaf_parts(ty);
        LeafFrame {
            ty,
            parts,
            next: 0,
            sum: own.len(),
        }
    }

    /// The leaves of `ty` itself, and the types whose leaves follow them, in
    /// order.
    fn leaf_parts(&self, ty: TypeId) -> (Cow<'_, [SlotClass]>, Cow<'_, [TypeId]>) {
        let none: Cow<'_, [TypeId]> = Cow::Borrowed(&[]);
        match self.get(ty) {
            Type::Error | Type::Unit => (Cow::Borrowed(&[]), none),
            Type::Int => (Cow::Borrowed(&[SlotClass::I64]), none),
            Type::Float => (Cow::Borrowed(&[SlotClass::F64]), none),
            Type::Bool => (Cow::Borrowed(&[SlotClass::I8]), none),
            Type::Str
            | Type::Bytes
            | Type::List(_)
            | Type::Struct(_)
            | Type::Dict(..)
            | Type::Set(_)
            | Type::Opaque(_)
            | Type::CPtr => (Cow::Borrowed(&[SlotClass::Ptr]), none),
            Type::Tuple(id) => (Cow::Borrowed(&[]), Cow::Borrowed(self.tuple_members(id))),
            Type::Optional(inner) if self.is_reference(inner) => {
                (Cow::Borrowed(&[SlotClass::Ptr]), none)
            }
            Type::Optional(inner) => (Cow::Borrowed(&[SlotClass::I8]), Cow::Owned(vec![inner])),
            Type::Result(ok, err) => (Cow::Borrowed(&[SlotClass::I8]), Cow::Owned(vec![ok, err])),
            Type::Enum(id) => match &self.enum_info(id).layout {
                EnumLayout::Unit => (Cow::Borrowed(&[SlotClass::I32]), none),
                EnumLayout::Inline(inline) => {
                    let mut own = Vec::with_capacity(1 + inline.slots.len());
                    own.push(SlotClass::I32);
                    own.extend(inline.slots.iter().copied());
                    (Cow::Owned(own), none)
                }
                EnumLayout::Heap => (Cow::Borrowed(&[SlotClass::Ptr]), none),
            },
        }
    }

    /// The tier of the non-recursive enum `id`, whose by-value parts are
    /// classified already.
    fn classify(&self, id: EnumId) -> EnumLayout {
        let variants = &self.enum_info(id).variants;
        if variants
            .iter()
            .all(|v| matches!(v.shape, VariantShape::Unit))
        {
            return EnumLayout::Unit;
        }
        // Each class gets as many slots as the variant needing most of them;
        // within a variant, the leaves of its fields take the slots of their
        // class in order.
        let mut counts = [0u32; 5];
        let mut per_variant: Vec<Vec<Vec<(SlotClass, u32)>>> = Vec::with_capacity(variants.len());
        for variant in variants {
            let mut used = [0u32; 5];
            let fields = variant
                .shape
                .field_types()
                .into_iter()
                .map(|ty| {
                    self.leaves(ty)
                        .into_iter()
                        .map(|class| {
                            let n = &mut used[class as usize];
                            *n += 1;
                            (class, *n - 1)
                        })
                        .collect()
                })
                .collect();
            for (count, n) in counts.iter_mut().zip(used) {
                *count = (*count).max(n);
            }
            per_variant.push(fields);
        }
        let classes = [
            SlotClass::I8,
            SlotClass::I32,
            SlotClass::Ptr,
            SlotClass::I64,
            SlotClass::F64,
        ];
        let mut first = [0u32; 5];
        let mut slots = Vec::new();
        for class in classes {
            first[class as usize] = slots.len() as u32;
            slots.extend((0..counts[class as usize]).map(|_| class));
        }
        if canonical_size(&slots) > MAX_INLINE_BYTES {
            return EnumLayout::Heap;
        }
        let fields = per_variant
            .into_iter()
            .map(|fields| {
                fields
                    .into_iter()
                    .map(|leaves: Vec<(SlotClass, u32)>| {
                        leaves
                            .into_iter()
                            .map(|(class, n)| first[class as usize] + n)
                            .collect()
                    })
                    .collect()
            })
            .collect();
        EnumLayout::Inline(InlineLayout { slots, fields })
    }

    /// Whether a payload field of `from` holds `to` by value: directly, or
    /// inside a tuple, a `T | None` or a `Result`, but not behind a heap
    /// reference (RFC-0008 §4.2 #3).
    fn contains_by_value(&self, from: EnumId, to: EnumId) -> bool {
        self.contained(from).contains(&to)
    }

    /// The enums a payload field of `id` holds by value.
    fn contained(&self, id: EnumId) -> Vec<EnumId> {
        let mut out = Vec::new();
        for variant in &self.enum_info(id).variants {
            for ty in variant.shape.field_types() {
                self.push_contained(ty, &mut out);
            }
        }
        out
    }

    fn push_contained(&self, ty: TypeId, out: &mut Vec<EnumId>) {
        match self.get(ty) {
            Type::Enum(id) => {
                if !out.contains(&id) {
                    out.push(id);
                }
            }
            Type::Tuple(tuple) => {
                for member in self.tuple_members(tuple) {
                    self.push_contained(*member, out);
                }
            }
            Type::Optional(inner) => self.push_contained(inner, out),
            Type::Result(ok, err) => {
                self.push_contained(ok, out);
                self.push_contained(err, out);
            }
            Type::Error
            | Type::Unit
            | Type::Int
            | Type::Float
            | Type::Bool
            | Type::Str
            | Type::Bytes
            | Type::List(_)
            | Type::Struct(_)
            | Type::Dict(..)
            | Type::Set(_)
            | Type::Opaque(_)
            | Type::CPtr => {}
        }
    }

    /// The strongly connected components of the value-containment graph of
    /// every enum in `start..self.enums.len()`, by Tarjan's algorithm: each
    /// component comes after every component it contains by value. Edges to
    /// already-frozen enums (`< start`) are external and cannot close a cycle.
    fn containment_sccs_from(&self, start: usize) -> Vec<Vec<EnumId>> {
        let n = self.enums.len() - start;
        let edges: Vec<Vec<usize>> = (0..n)
            .map(|i| {
                self.contained(EnumId((start + i) as u32))
                    .into_iter()
                    .filter(|e| e.index() >= start)
                    .map(|e| e.index() - start)
                    .collect()
            })
            .collect();
        let mut index = vec![u32::MAX; n];
        let mut low = vec![0u32; n];
        let mut on_stack = vec![false; n];
        let mut stack: Vec<usize> = Vec::new();
        let mut sccs = Vec::new();
        let mut next = 0u32;
        // An explicit call stack of (node, next edge to visit).
        let mut calls: Vec<(usize, usize)> = Vec::new();
        for root in 0..n {
            if index[root] != u32::MAX {
                continue;
            }
            calls.push((root, 0));
            index[root] = next;
            low[root] = next;
            next += 1;
            stack.push(root);
            on_stack[root] = true;
            while let Some(&(node, edge)) = calls.last() {
                if let Some(&to) = edges[node].get(edge) {
                    if let Some(top) = calls.last_mut() {
                        top.1 += 1;
                    }
                    if index[to] == u32::MAX {
                        index[to] = next;
                        low[to] = next;
                        next += 1;
                        stack.push(to);
                        on_stack[to] = true;
                        calls.push((to, 0));
                    } else if on_stack[to] {
                        low[node] = low[node].min(index[to]);
                    }
                    continue;
                }
                calls.pop();
                if let Some(&(parent, _)) = calls.last() {
                    low[parent] = low[parent].min(low[node]);
                }
                if low[node] == index[node] {
                    let mut scc = Vec::new();
                    while let Some(member) = stack.pop() {
                        on_stack[member] = false;
                        scc.push(EnumId((start + member) as u32));
                        if member == node {
                            break;
                        }
                    }
                    sccs.push(scc);
                }
            }
        }
        sccs
    }
}

/// The canonical byte size of the aggregate of the `i32` tag and `slots`:
/// C layout with 64-bit pointers, rounded up to the largest alignment.
fn canonical_size(slots: &[SlotClass]) -> u64 {
    let mut size = SlotClass::I32.canonical_size();
    let mut align = size;
    for slot in slots {
        let n = slot.canonical_size();
        align = align.max(n);
        size = size.div_ceil(n) * n + n;
    }
    size.div_ceil(align) * align
}

/// The byte size and alignment of a Tier 2 inline enum on `target`.
fn inline_target_size_align(inline: &InlineLayout, target: TargetLayout) -> (u8, u8) {
    let mut size = 4u32;
    let mut align = 4u32;
    for slot in &inline.slots {
        let (s, a) = match slot {
            SlotClass::I8 => (1, 1),
            SlotClass::I32 => (4, 4),
            SlotClass::Ptr => (u32::from(target.ptr_size), u32::from(target.ptr_align)),
            SlotClass::I64 | SlotClass::F64 => (8, 8),
        };
        align = align.max(a);
        size = size.div_ceil(a) * a + s;
    }
    size = size.div_ceil(align) * align;
    (size as u8, align as u8)
}
