//! The type table: every type the checker knows is interned into a
//! [`TypeId`] (DESIGN §6.1, "类型经 interning 表示为 `TypeId`").
//!
//! M2 adds the data types of DESIGN §4.1 to M1's scalars: `list<T>`,
//! `tuple<A, B, …>` and user classes; M3 adds `T | None` for every `T`
//! (DESIGN §3.8, §3.10) and `Result<T, E>` (RFC-0004). Composite types stay
//! [`Copy`] by referring to side tables:
//!
//! * a `tuple` holds a [`TupleId`] into [`TypeTable::tuple_members`];
//! * a class holds a [`StructId`] into [`TypeTable::class`].
//! * an enum holds an [`EnumId`] into [`TypeTable::enum_info`] (RFC-0008).

use std::collections::HashMap;

mod enums;
mod opaque;

pub use enums::{
    EnumBacking, EnumId, EnumInfo, EnumKind, EnumLayout, InlineLayout, SlotClass, TargetLayout,
    VariantInfo, VariantShape,
};
pub use opaque::OpaqueKind;

/// A structural type, the key the [`TypeTable`] interns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Type {
    /// A type that could not be determined; a diagnostic was already emitted.
    ///
    /// Every operation on an `Error` operand silently yields `Error` again, so
    /// one mistake produces exactly one diagnostic instead of a cascade.
    Error,
    /// The unit type, written `None` (DESIGN §4.1).
    Unit,
    /// `int`, a wrapping 64-bit signed integer.
    Int,
    /// `float`, an IEEE-754 binary64.
    Float,
    /// `bool`, `True` or `False`, with no truthiness conversions.
    Bool,
    /// `str`, an immutable UTF-8 string on the GC heap.
    Str,
    /// `bytes`, a mutable growable sequence of bytes on the GC heap (RFC-0009).
    Bytes,
    /// `list<T>`, a growable array of `T` on the GC heap (DESIGN §4.1).
    List(TypeId),
    /// `tuple<A, B, …>`, a fixed-length value aggregate.
    Tuple(TupleId),
    /// An instance of a user class, a GC reference (DESIGN §3.8).
    Struct(StructId),
    /// `T | None`: a `T` that may be absent, narrowed by `is None`
    /// (DESIGN §3.8, §3.10). The payload is never `None` itself nor another
    /// optional.
    ///
    /// No boxing either way: when `T` is a reference (`str`, `list<T>`, a
    /// class) `None` is the null pointer, so `T | None` has the layout of `T`;
    /// otherwise (`int`, `float`, `bool`, a tuple) it is a `{ tag, T }` pair
    /// passed by value — see [`TypeTable::is_tagged_optional`].
    Optional(TypeId),
    /// `dict<K, V>`, an insertion-ordered hash table on the GC heap
    /// (DESIGN §4.1). `K` is [`TypeTable::is_hashable`] or a class that
    /// implements `Hash` (DESIGN §3.11).
    Dict(TypeId, TypeId),
    /// `set<T>`, the same table without values. `T` is a valid key type.
    Set(TypeId),
    /// `Result<T, E>`: an `Ok` holding a `T` or an `Err` holding an `E`
    /// (RFC-0004). Either payload may be `None` (unit). A value aggregate of
    /// a tag and both payloads, the inactive one zero-filled; parallel to,
    /// not built on, [`Type::Optional`].
    Result(TypeId, TypeId),
    /// An opaque runtime-owned reference type, such as `std.io.IoError`
    /// (RFC-0006 §4.5 #1). Uses the null-pointer niche in `T | None`.
    Opaque(OpaqueKind),
    /// `c_ptr`: an opaque pointer-sized C pointer (RFC-0007 §4.3 #3).
    /// Uses the null-pointer niche in `c_ptr | None`, is pointer-free for the
    /// garbage collector, and has no operators or built-in traits.
    CPtr,
    /// A value of a user enum (RFC-0008), represented per its frozen
    /// [`EnumLayout`].
    Enum(EnumId),
}

/// A handle into a [`TypeTable`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TypeId(pub u32);

/// A handle to one tuple's member list inside a [`TypeTable`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TupleId(pub u32);

impl TupleId {
    /// The raw index.
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

/// A handle to one user class inside a [`TypeTable`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StructId(pub u32);

impl StructId {
    /// The raw index.
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

/// A type declared by name with members of its own (DESIGN §3.8). Its
/// methods, the traits it implements and the protocol functions codegen
/// calls on it are filed under it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Nominal {
    /// A struct, or an instance of a generic struct.
    Struct(StructId),
    /// An enum (RFC-0008).
    Enum(EnumId),
}

impl From<StructId> for Nominal {
    fn from(class: StructId) -> Self {
        Nominal::Struct(class)
    }
}

impl TypeId {
    /// The error type; always interned first.
    pub const ERROR: TypeId = TypeId(0);
    /// The unit type `None`.
    pub const UNIT: TypeId = TypeId(1);
    /// `int`.
    pub const INT: TypeId = TypeId(2);
    /// `float`.
    pub const FLOAT: TypeId = TypeId(3);
    /// `bool`.
    pub const BOOL: TypeId = TypeId(4);
    /// `str`.
    pub const STR: TypeId = TypeId(5);
    /// `bytes` (RFC-0009).
    pub const BYTES: TypeId = TypeId(6);

    /// The raw index of this type inside its table.
    pub fn index(self) -> usize {
        self.0 as usize
    }

    /// Built-in non-generic scalar/reference type by source name, if any.
    pub fn builtin_named(name: &str) -> Option<TypeId> {
        match name {
            "int" => Some(TypeId::INT),
            "float" => Some(TypeId::FLOAT),
            "bool" => Some(TypeId::BOOL),
            "str" => Some(TypeId::STR),
            "bytes" => Some(TypeId::BYTES),
            _ => None,
        }
    }
}

/// One field of a user class, in declaration order.
#[derive(Debug, Clone)]
pub struct FieldInfo {
    /// The field name as written.
    pub name: String,
    /// The field type.
    pub ty: TypeId,
}

/// The layout and members of one user class (DESIGN §3.8).
#[derive(Debug, Clone)]
pub struct StructInfo {
    /// The class name as run-time text spells it: the bare name, with the
    /// bare names of its type arguments (`Stack<Point>`), whatever module
    /// declares it (RFC-0005 §4.3 #7).
    pub name: String,
    /// The fields, in declaration order; the generated keyword constructor
    /// takes exactly these.
    pub fields: Vec<FieldInfo>,
    /// Whether any field can hold a GC pointer. An instance whose fields are
    /// all pointer-free is allocated with `ty_alloc_atomic` and never scanned
    /// (DESIGN §5.1).
    pub has_pointers: bool,
    /// Where the class is declared and what it instantiates; see
    /// [`StructPath`].
    pub path: StructPath,
}

/// The parts of a class name that depend on who reads it (RFC-0005 §4.3 #7,
/// §4.6 #3).
#[derive(Debug, Clone, Default)]
pub struct StructPath {
    /// The dotted path of the declaring module; empty for the entry module.
    pub module: String,
    /// The bare name of the class, or of its template.
    pub base: String,
    /// The type arguments of a generic instance; empty otherwise.
    pub args: Vec<TypeId>,
}

/// How [`TypeTable::render`] spells a class.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Spelling {
    /// For a diagnostic: bare in the display module and the entry module,
    /// qualified elsewhere (`geo.Point`).
    Display,
    /// As the entry module reads it: qualified outside the entry module.
    Qualified,
    /// For run-time text: always bare.
    Bare,
    /// For a symbol: qualified with `$` outside the entry module
    /// (`geo$Point`).
    Symbol,
}

/// The interning table mapping [`Type`]s to [`TypeId`]s and back.
///
/// The scalar types are pre-interned in a fixed order, so the associated
/// constants of [`TypeId`] are valid for every table:
///
/// ```
/// use typhoon_sema::types::{Type, TypeId, TypeTable};
///
/// let mut types = TypeTable::new();
/// assert_eq!(types.intern(Type::Int), TypeId::INT);
/// assert_eq!(types.get(TypeId::STR), Type::Str);
/// assert_eq!(types.name(TypeId::FLOAT), "float");
///
/// let ints = types.list_of(TypeId::INT);
/// assert_eq!(types.name(ints), "list<int>");
/// let pair = types.tuple_of(&[TypeId::INT, TypeId::STR]);
/// assert_eq!(types.name(pair), "tuple<int, str>");
/// ```
#[derive(Debug, Clone)]
pub struct TypeTable {
    types: Vec<Type>,
    index: HashMap<Type, TypeId>,
    tuples: Vec<Vec<TypeId>>,
    tuple_index: HashMap<Vec<TypeId>, TupleId>,
    classes: Vec<StructInfo>,
    enums: Vec<EnumInfo>,
    /// Whether the collection-batch enum layouts are frozen
    /// ([`TypeTable::freeze_layouts`]); until then a struct's `has_pointers`
    /// waits for them.
    frozen: bool,
    /// Prefix of `enums` whose layouts are already frozen (RFC-0008 §4.2 #3).
    frozen_enums: usize,
    /// Prefix of `classes` whose `has_pointers` is already computed.
    frozen_structs: usize,
    /// Nesting depth of active generic struct/enum instantiations; on-demand
    /// batches freeze when this returns to 0 after collection has ended.
    batch_depth: u32,
    /// The module whose classes [`TypeTable::name`] spells bare, besides
    /// the entry module's.
    display: String,
}

impl Default for TypeTable {
    fn default() -> Self {
        Self::new()
    }
}

impl TypeTable {
    /// Creates a table with the built-in types already interned.
    pub fn new() -> TypeTable {
        let mut table = TypeTable {
            types: Vec::new(),
            index: HashMap::new(),
            tuples: Vec::new(),
            tuple_index: HashMap::new(),
            classes: Vec::new(),
            enums: Vec::new(),
            frozen: false,
            frozen_enums: 0,
            frozen_structs: 0,
            batch_depth: 0,
            display: String::new(),
        };
        for ty in [
            Type::Error,
            Type::Unit,
            Type::Int,
            Type::Float,
            Type::Bool,
            Type::Str,
            Type::Bytes,
        ] {
            table.intern(ty);
        }
        table
    }

    /// Interns `ty`, returning the existing id when it is already known.
    pub fn intern(&mut self, ty: Type) -> TypeId {
        if let Some(id) = self.index.get(&ty) {
            return *id;
        }
        let id = TypeId(self.types.len() as u32);
        self.types.push(ty);
        self.index.insert(ty, id);
        id
    }

    /// The type behind `id`.
    ///
    /// # Panics
    ///
    /// Panics if `id` does not come from this table.
    pub fn get(&self, id: TypeId) -> Type {
        self.types[id.index()]
    }

    /// Number of interned types.
    pub fn len(&self) -> usize {
        self.types.len()
    }

    /// Whether the table is empty; never true for a table from [`TypeTable::new`].
    pub fn is_empty(&self) -> bool {
        self.types.is_empty()
    }

    // -- composite types ---------------------------------------------------

    /// Interns `list<elem>`.
    pub fn list_of(&mut self, elem: TypeId) -> TypeId {
        self.intern(Type::List(elem))
    }

    /// Interns `tuple<members…>`.
    ///
    /// # Panics
    ///
    /// Panics if `members` is empty; M2 has no unit tuple (`()` is rejected by
    /// the checker before this point).
    pub fn tuple_of(&mut self, members: &[TypeId]) -> TypeId {
        assert!(!members.is_empty(), "M2 has no zero-length tuple");
        let id = match self.tuple_index.get(members) {
            Some(id) => *id,
            None => {
                let id = TupleId(self.tuples.len() as u32);
                self.tuples.push(members.to_vec());
                self.tuple_index.insert(members.to_vec(), id);
                id
            }
        };
        self.intern(Type::Tuple(id))
    }

    /// The member types of a tuple.
    pub fn tuple_members(&self, id: TupleId) -> &[TypeId] {
        &self.tuples[id.index()]
    }

    /// The member types of `ty` when it is a tuple.
    pub fn as_tuple(&self, ty: TypeId) -> Option<&[TypeId]> {
        match self.get(ty) {
            Type::Tuple(id) => Some(self.tuple_members(id)),
            _ => None,
        }
    }

    /// The element type of `ty` when it is a `list<T>`.
    pub fn as_list(&self, ty: TypeId) -> Option<TypeId> {
        match self.get(ty) {
            Type::List(elem) => Some(elem),
            _ => None,
        }
    }

    /// Interns `dict<key, value>`, together with the `tuple<key, value>`
    /// its `items()` produce.
    pub fn dict_of(&mut self, key: TypeId, value: TypeId) -> TypeId {
        self.tuple_of(&[key, value]);
        self.intern(Type::Dict(key, value))
    }

    /// Interns `set<elem>`.
    pub fn set_of(&mut self, elem: TypeId) -> TypeId {
        self.intern(Type::Set(elem))
    }

    /// The key and value types of `ty` when it is a `dict<K, V>`.
    pub fn as_dict(&self, ty: TypeId) -> Option<(TypeId, TypeId)> {
        match self.get(ty) {
            Type::Dict(key, value) => Some((key, value)),
            _ => None,
        }
    }

    /// The element type of `ty` when it is a `set<T>`.
    pub fn as_set(&self, ty: TypeId) -> Option<TypeId> {
        match self.get(ty) {
            Type::Set(elem) => Some(elem),
            _ => None,
        }
    }

    /// The runtime key descriptor of `ty`: one 4-bit kind per member, first
    /// member in the lowest nibble — `1` int, `2` float, `3` bool, `4` str
    /// (`crates/runtime/src/dict.rs` decodes it and derives every offset
    /// from it).
    ///
    /// Defined for the scalars `int`, `float`, `bool`, `str` and for flat
    /// tuples of up to 16 of them; `None` for anything else. Both dict keys
    /// and `sorted` elements are described this way.
    ///
    /// ```
    /// use typhoon_sema::types::{TypeId, TypeTable};
    ///
    /// let mut types = TypeTable::new();
    /// assert_eq!(types.key_desc(TypeId::STR), Some(4));
    /// let pair = types.tuple_of(&[TypeId::INT, TypeId::STR]);
    /// assert_eq!(types.key_desc(pair), Some(0x41));
    /// ```
    pub fn key_desc(&self, ty: TypeId) -> Option<u64> {
        fn scalar(ty: Type) -> Option<u64> {
            match ty {
                Type::Int => Some(1),
                Type::Float => Some(2),
                Type::Bool => Some(3),
                Type::Str => Some(4),
                _ => None,
            }
        }
        match self.get(ty) {
            Type::Tuple(id) => {
                let members = self.tuple_members(id);
                if members.len() > 16 {
                    return None;
                }
                let mut desc = 0u64;
                for (i, member) in members.iter().enumerate() {
                    desc |= scalar(self.get(*member))? << (4 * i);
                }
                Some(desc)
            }
            other => scalar(other),
        }
    }

    /// Whether the runtime can hash and compare `ty` itself as a dict key or
    /// a set element: `int`, `bool`, `str`, or a flat tuple of those. A class
    /// is a key too when it implements `Hash` (DESIGN §3.11), which only the
    /// checker can tell; a `float` never is.
    pub fn is_hashable(&self, ty: TypeId) -> bool {
        let Some(mut desc) = self.key_desc(ty) else {
            return false;
        };
        while desc != 0 {
            if desc & 0xF == 2 {
                return false;
            }
            desc >>= 4;
        }
        true
    }

    /// The descriptor `ty_dict_new` takes for the key type `ty` on `target`:
    /// its [`TypeTable::key_desc`], `5` (`KEY_CLASS`) for a struct or Tier 3
    /// union, `6` (`KEY_I32`) for a Tier 1 derived union/enum, or a packed `7`
    /// (`KEY_VALUE`) descriptor for a Tier 2 or hand-written Tier 1 union
    /// (DESIGN §3.11, RFC-0008 §4.6 #3).
    pub fn table_key_desc(&self, ty: TypeId, target: TargetLayout) -> Option<u64> {
        match self.get(ty) {
            Type::Struct(_) => Some(5),
            Type::Enum(id) => Some(self.enum_table_key_desc(id, target)),
            _ => self.key_desc(ty),
        }
    }

    /// Whether the runtime's `sorted` orders a `list<ty>` itself: a scalar
    /// or a flat tuple of `int`, `float`, `bool` and `str`. Other `Ord`
    /// element types are sorted by a synthesized merge sort (DESIGN §3.11).
    pub fn is_sortable(&self, ty: TypeId) -> bool {
        self.key_desc(ty).is_some()
    }

    // -- classes -----------------------------------------------------------

    /// Registers a class by name with no fields yet, returning its id and the
    /// [`TypeId`] of instances of it.
    ///
    /// Field types are filled in afterwards with [`TypeTable::set_fields`], so
    /// that classes may refer to each other and to themselves.
    pub fn declare_class(&mut self, name: &str) -> (StructId, TypeId) {
        self.declare_struct(StructPath {
            module: String::new(),
            base: name.to_string(),
            args: Vec::new(),
        })
    }

    /// [`TypeTable::declare_class`] for a class of the module `path.module`,
    /// or an instance of a template with `path.args` (RFC-0005 §4.6 #2).
    pub fn declare_struct(&mut self, path: StructPath) -> (StructId, TypeId) {
        let id = StructId(self.classes.len() as u32);
        let name = self.render_struct(&path, Spelling::Bare);
        self.classes.push(StructInfo {
            name,
            fields: Vec::new(),
            has_pointers: false,
            path,
        });
        let ty = self.intern(Type::Struct(id));
        (id, ty)
    }

    /// Fills in the fields of a class declared by [`TypeTable::declare_class`].
    ///
    /// Whether a field holds a pointer may depend on an enum's tier, so
    /// before [`TypeTable::freeze_layouts`] — or while an instantiation batch
    /// is open — `has_pointers` is left for the batch freeze to compute
    /// (RFC-0008 §4.2 #3).
    pub fn set_fields(&mut self, id: StructId, fields: Vec<FieldInfo>) {
        self.classes[id.index()].fields = fields;
        if self.frozen && self.batch_depth == 0 {
            self.update_has_pointers(id.index());
            if id.index() >= self.frozen_structs {
                self.frozen_structs = id.index() + 1;
            }
        }
    }

    /// Computes `has_pointers` of the class at `index` from its fields.
    fn update_has_pointers(&mut self, index: usize) {
        let has_pointers = self.classes[index]
            .fields
            .iter()
            .any(|f| !self.is_pointer_free(f.ty));
        self.classes[index].has_pointers = has_pointers;
    }

    /// The class behind `id`.
    pub fn class(&self, id: StructId) -> &StructInfo {
        &self.classes[id.index()]
    }

    /// Every declared class, in declaration order.
    pub fn classes(&self) -> &[StructInfo] {
        &self.classes
    }

    /// The id of the field named `name`, when the class has one.
    pub fn field_index(&self, id: StructId, name: &str) -> Option<u32> {
        self.class(id)
            .fields
            .iter()
            .position(|f| f.name == name)
            .map(|i| i as u32)
    }

    /// The type instances of `id` have.
    pub fn class_ty(&mut self, id: StructId) -> TypeId {
        self.intern(Type::Struct(id))
    }

    /// The type of `C | None` for the class `id`.
    pub fn optional_ty(&mut self, id: StructId) -> TypeId {
        let class = self.class_ty(id);
        self.optional_of(class)
    }

    /// Interns `inner | None`. `T | None | None` is `T | None`, as in Python.
    ///
    /// # Panics
    ///
    /// Panics if `inner` is the unit type: `None | None` has no values to tell
    /// apart, and the checker rejects it before this point.
    pub fn optional_of(&mut self, inner: TypeId) -> TypeId {
        assert_ne!(inner, TypeId::UNIT, "`None | None` is not a type");
        if let Type::Optional(_) = self.get(inner) {
            return inner;
        }
        self.intern(Type::Optional(inner))
    }

    /// Interns `Result<ok, err>` (RFC-0004).
    pub fn result_of(&mut self, ok: TypeId, err: TypeId) -> TypeId {
        self.intern(Type::Result(ok, err))
    }

    /// Interns an opaque built-in reference type (RFC-0006 §4.5 #1).
    pub fn opaque_ty(&mut self, kind: OpaqueKind) -> TypeId {
        self.intern(Type::Opaque(kind))
    }

    /// Interns `c_ptr` (RFC-0007 §4.3 #3).
    pub fn c_ptr(&mut self) -> TypeId {
        self.intern(Type::CPtr)
    }

    /// The payload types `(T, E)` of `ty` when it is a `Result<T, E>`.
    pub fn as_result(&self, ty: TypeId) -> Option<(TypeId, TypeId)> {
        match self.get(ty) {
            Type::Result(ok, err) => Some((ok, err)),
            _ => None,
        }
    }

    /// The payload type `T` of `ty` when it is a `T | None`.
    pub fn as_optional(&self, ty: TypeId) -> Option<TypeId> {
        match self.get(ty) {
            Type::Optional(inner) => Some(inner),
            _ => None,
        }
    }

    /// Whether `ty` is a `T | None` stored as a `{ tag, T }` pair, i.e. one
    /// whose `T` is not a reference and therefore has no null niche.
    pub fn is_tagged_optional(&self, ty: TypeId) -> bool {
        matches!(self.get(ty), Type::Optional(inner) if !self.is_reference(inner))
    }

    // -- classification ----------------------------------------------------

    /// Whether a value of `ty` can never contain a pointer the GC must trace.
    ///
    /// Pointer-free payloads are allocated with `ty_alloc_atomic`, which the
    /// collector does not scan (DESIGN §5.1).
    pub fn is_pointer_free(&self, ty: TypeId) -> bool {
        // A `T | None` holds a pointer exactly when `T` does.
        if let Type::Optional(inner) = self.get(ty) {
            return self.is_pointer_free(inner);
        }
        match self.get(ty) {
            Type::Error | Type::Unit | Type::Int | Type::Float | Type::Bool | Type::CPtr => true,
            Type::Str
            | Type::Bytes
            | Type::List(_)
            | Type::Struct(_)
            | Type::Optional(_)
            | Type::Dict(..)
            | Type::Set(_)
            | Type::Opaque(_) => false,
            Type::Tuple(id) => self
                .tuple_members(id)
                .iter()
                .all(|m| self.is_pointer_free(*m)),
            // Both payloads are stored side by side (RFC-0004 §4.7).
            Type::Result(ok, err) => self.is_pointer_free(ok) && self.is_pointer_free(err),
            // RFC-0008 §4.2 #3: a Tier 2 enum when it has no `ptr` slot.
            Type::Enum(id) => match &self.enum_info(id).layout {
                EnumLayout::Unit => true,
                EnumLayout::Inline(inline) => !inline.slots.contains(&SlotClass::Ptr),
                EnumLayout::Heap => false,
            },
        }
    }

    /// Whether `print` and `==` are defined for `ty` without any class
    /// protocol method.
    ///
    /// A class instance — and anything containing one — needs its `__repr__`
    /// / `__eq__`, which only the checker can look up (DESIGN §3.11), so this
    /// table-only answer is `false` for it. A `T | None` prints as its value
    /// or `None`, like Python.
    pub fn is_printable(&self, ty: TypeId) -> bool {
        if let Type::Optional(inner) = self.get(ty) {
            return self.is_printable(inner);
        }
        match self.get(ty) {
            Type::Int | Type::Float | Type::Bool | Type::Str | Type::Bytes => true,
            Type::Opaque(kind) => kind.has_repr(),
            Type::List(elem) | Type::Set(elem) => self.is_printable(elem),
            Type::Dict(key, value) => self.is_printable(key) && self.is_printable(value),
            Type::Tuple(id) => self.tuple_members(id).iter().all(|m| self.is_printable(*m)),
            // A unit payload prints as `None`: `Ok(None)`.
            Type::Result(ok, err) => [ok, err]
                .into_iter()
                .all(|p| p == TypeId::UNIT || self.is_printable(p)),
            Type::Error
            | Type::Unit
            | Type::Struct(_)
            | Type::Enum(_)
            | Type::Optional(_)
            | Type::CPtr => false,
        }
    }

    /// Whether `print` writes part of a `ty` value before it runs a class's
    /// `__repr__`: a container — or a `T | None` of one — holding a class
    /// instance at any depth (DESIGN §3.11). The backends render such a value
    /// into a capture buffer first and write it afterwards, so that whatever
    /// the `__repr__` itself prints comes before the container, as in Python.
    pub fn prints_with_user_code(&self, ty: TypeId) -> bool {
        match self.get(ty) {
            Type::Optional(inner) => self.prints_with_user_code(inner),
            Type::Struct(_) | Type::Enum(_) => false,
            _ => self.contains_class(ty),
        }
    }

    /// Whether a value of `ty` may hold a class instance or an enum value,
    /// whose `__repr__` is user code.
    fn contains_class(&self, ty: TypeId) -> bool {
        match self.get(ty) {
            Type::Struct(_) | Type::Enum(_) => true,
            Type::List(elem) | Type::Set(elem) | Type::Optional(elem) => self.contains_class(elem),
            Type::Dict(key, value) | Type::Result(key, value) => {
                self.contains_class(key) || self.contains_class(value)
            }
            Type::Tuple(id) => self
                .tuple_members(id)
                .iter()
                .any(|m| self.contains_class(*m)),
            _ => false,
        }
    }

    /// Whether `ty` is a reference to a GC object, i.e. an LLVM `ptr`.
    ///
    /// A `T | None` is one exactly when `T` is: it then uses the null niche.
    /// So is a Tier 3 enum (RFC-0008 §4.2 #3).
    pub fn is_reference(&self, ty: TypeId) -> bool {
        match self.get(ty) {
            Type::Optional(inner) => return self.is_reference(inner),
            Type::Enum(id) => return self.enum_info(id).layout == EnumLayout::Heap,
            _ => {}
        }
        matches!(
            self.get(ty),
            Type::Str
                | Type::Bytes
                | Type::List(_)
                | Type::Struct(_)
                | Type::Optional(_)
                | Type::Dict(..)
                | Type::Set(_)
                | Type::Opaque(_)
                | Type::CPtr
        )
    }

    /// The class a value of `ty` refers to, whether or not it may be `None`.
    pub fn class_of(&self, ty: TypeId) -> Option<StructId> {
        match self.get(ty) {
            Type::Struct(id) => Some(id),
            Type::Optional(inner) => match self.get(inner) {
                Type::Struct(id) => Some(id),
                _ => None,
            },
            _ => None,
        }
    }

    /// The nominal type `ty` is, if it is one.
    pub fn nominal_of(&self, ty: TypeId) -> Option<Nominal> {
        match self.get(ty) {
            Type::Struct(id) => Some(Nominal::Struct(id)),
            Type::Enum(id) => Some(Nominal::Enum(id)),
            _ => None,
        }
    }

    /// The nominal type `ty` (or the `T` of `T | None`) is, if it is one.
    pub fn nominal_or_optional(&self, ty: TypeId) -> Option<Nominal> {
        let inner = self.as_optional(ty).unwrap_or(ty);
        self.nominal_of(inner)
    }

    /// The display name of an enum as a pattern writes it — module-qualified
    /// outside its declaring module, without generic type arguments.
    pub fn enum_pattern_name(&self, id: EnumId) -> String {
        match self.enum_pattern_path(id) {
            ("", base) => base.to_string(),
            (module, base) => format!("{module}.{base}"),
        }
    }

    /// The two parts of [`TypeTable::enum_pattern_name`]: the module, empty
    /// where the name is written without one, and the name in it.
    pub(crate) fn enum_pattern_path(&self, id: EnumId) -> (&str, &str) {
        let path = &self.enum_info(id).path;
        if path.module == self.display {
            ("", &path.base)
        } else {
            (&path.module, &path.base)
        }
    }

    /// The type of the values of `nominal`.
    pub fn nominal_ty(&mut self, nominal: Nominal) -> TypeId {
        match nominal {
            Nominal::Struct(id) => self.class_ty(id),
            Nominal::Enum(id) => self.enum_ty(id),
        }
    }

    /// The diagnostic name of `nominal`, as [`TypeTable::struct_name`].
    pub fn nominal_name(&self, nominal: Nominal) -> String {
        self.render_struct(self.nominal_path(nominal), Spelling::Display)
    }

    /// The name of `nominal` as the entry module reads it, as
    /// [`TypeTable::qualified_struct_name`].
    pub fn qualified_nominal_name(&self, nominal: Nominal) -> String {
        self.render_struct(self.nominal_path(nominal), Spelling::Qualified)
    }

    /// The symbol name of `nominal`, as [`TypeTable::struct_symbol`].
    pub fn nominal_symbol(&self, nominal: Nominal) -> String {
        self.render_struct(self.nominal_path(nominal), Spelling::Symbol)
    }

    /// The bare name of `nominal`, as run-time text spells it.
    pub fn nominal_bare_name(&self, nominal: Nominal) -> &str {
        match nominal {
            Nominal::Struct(id) => &self.class(id).name,
            Nominal::Enum(id) => &self.enum_info(id).name,
        }
    }

    /// The canonical bare display spelling of `nominal` (with bare type
    /// arguments for generic instances), for `@type_name(T)` (RFC-0016 §4.9 #1).
    pub fn bare_nominal_text(&self, nominal: Nominal) -> String {
        self.render_struct(self.nominal_path(nominal), Spelling::Bare)
    }

    fn nominal_path(&self, nominal: Nominal) -> &StructPath {
        match nominal {
            Nominal::Struct(id) => &self.class(id).path,
            Nominal::Enum(id) => &self.enum_info(id).path,
        }
    }

    /// The name of `id` as it is spelled in source and in diagnostics: a
    /// class of another module than the display module is qualified
    /// (RFC-0005 §4.3 #7).
    pub fn name(&self, id: TypeId) -> String {
        self.render(id, Spelling::Display)
    }

    /// The name of `id` as the entry module reads it: every class of a
    /// non-entry module qualified, whatever the display module.
    pub fn qualified_name(&self, id: TypeId) -> String {
        self.render(id, Spelling::Qualified)
    }

    /// The name of `id` as a symbol spells it: [`TypeTable::name`] with every
    /// class of a non-entry module qualified by `$` (RFC-0005 §4.6 #3).
    pub fn symbol_name(&self, id: TypeId) -> String {
        self.render(id, Spelling::Symbol)
    }

    /// The diagnostic name of the class `id`, [`TypeTable::name`] of its
    /// type.
    pub fn struct_name(&self, id: StructId) -> String {
        self.render_struct(&self.class(id).path, Spelling::Display)
    }

    /// The name of the class `id` as the entry module reads it, qualified
    /// unless it belongs to the entry module.
    pub fn qualified_struct_name(&self, id: StructId) -> String {
        self.render_struct(&self.class(id).path, Spelling::Qualified)
    }

    /// The symbol name of the class `id`, `geo$Point`.
    pub fn struct_symbol(&self, id: StructId) -> String {
        self.render_struct(&self.class(id).path, Spelling::Symbol)
    }

    /// The name the checker files the class `id` under: the key of its item
    /// (`geo.Point`), with the symbol names of an instance's type arguments
    /// (`collections.Stack<geo$Point>`), so that no two classes share one.
    pub(crate) fn struct_key(&self, id: StructId) -> String {
        let path = &self.class(id).path;
        let mut key = match path.module.as_str() {
            "" => path.base.clone(),
            module => format!("{module}.{}", path.base),
        };
        if !path.args.is_empty() {
            let args: Vec<String> = path.args.iter().map(|a| self.symbol_name(*a)).collect();
            key.push_str(&format!("<{}>", args.join(", ")));
        }
        key
    }

    /// Makes [`TypeTable::name`] spell the classes of `module` bare; the
    /// empty path is the entry module.
    pub fn set_display_module(&mut self, module: &str) {
        if self.display != module {
            self.display = module.to_string();
        }
    }

    fn render(&self, id: TypeId, spelling: Spelling) -> String {
        let name = |ty: TypeId| self.render(ty, spelling);
        match self.get(id) {
            Type::Error => "{unknown}".to_string(),
            Type::Unit => "None".to_string(),
            Type::Int => "int".to_string(),
            Type::Float => "float".to_string(),
            Type::Bool => "bool".to_string(),
            Type::Str => "str".to_string(),
            Type::Bytes => "bytes".to_string(),
            Type::List(elem) => format!("list<{}>", name(elem)),
            Type::Tuple(members) => {
                let inner: Vec<String> = self
                    .tuple_members(members)
                    .iter()
                    .map(|m| name(*m))
                    .collect();
                format!("tuple<{}>", inner.join(", "))
            }
            Type::Struct(c) => self.render_struct(&self.class(c).path, spelling),
            Type::Enum(e) => self.render_struct(&self.enum_info(e).path, spelling),
            Type::Optional(inner) => format!("{} | None", name(inner)),
            Type::Dict(key, value) => format!("dict<{}, {}>", name(key), name(value)),
            Type::Set(elem) => format!("set<{}>", name(elem)),
            Type::Result(ok, err) => format!("Result<{}, {}>", name(ok), name(err)),
            Type::Opaque(kind) => match spelling {
                Spelling::Display | Spelling::Qualified => kind.qualified_name().to_string(),
                Spelling::Bare => kind.name().to_string(),
                Spelling::Symbol => kind.symbol_name().to_string(),
            },
            Type::CPtr => "c_ptr".to_string(),
        }
    }

    fn render_struct(&self, path: &StructPath, spelling: Spelling) -> String {
        let mut out = match spelling {
            _ if path.module.is_empty() => String::new(),
            Spelling::Display if path.module == self.display => String::new(),
            Spelling::Display | Spelling::Qualified => format!("{}.", path.module),
            Spelling::Symbol => format!("{}$", path.module.replace('.', "$")),
            Spelling::Bare => String::new(),
        };
        out.push_str(&path.base);
        if !path.args.is_empty() {
            let args: Vec<String> = path
                .args
                .iter()
                .map(|a| self.render(*a, spelling))
                .collect();
            out.push_str(&format!("<{}>", args.join(", ")));
        }
        out
    }
}

/// The source spelling of a scalar type, used where no table is at hand.
pub fn type_name(ty: Type) -> &'static str {
    match ty {
        Type::Error => "{unknown}",
        Type::Unit => "None",
        Type::Int => "int",
        Type::Float => "float",
        Type::Bool => "bool",
        Type::Str => "str",
        Type::Bytes => "bytes",
        Type::List(_) => "list",
        Type::Tuple(_) => "tuple",
        Type::Struct(_) => "struct",
        Type::Optional(_) => "optional",
        Type::Dict(..) => "dict",
        Type::Set(_) => "set",
        Type::Result(..) => "Result",
        Type::Opaque(kind) => kind.name(),
        Type::CPtr => "c_ptr",
        Type::Enum(_) => "union",
    }
}

/// Whether `name` is a builtin type a type parameter must not hide.
pub(crate) fn is_builtin_type(name: &str) -> bool {
    matches!(
        name,
        "int"
            | "float"
            | "bool"
            | "str"
            | "bytes"
            | "list"
            | "tuple"
            | "dict"
            | "set"
            | "i8"
            | "i16"
            | "i32"
            | "i64"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "f32"
            | "f64"
            | "c_int"
            | "c_str"
            | "c_ptr"
    )
}

#[cfg(test)]
mod tests;
