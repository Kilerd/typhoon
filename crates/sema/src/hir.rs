//! The typed high-level IR that `sema` hands to `codegen`.
//!
//! The HIR is what is left of the AST after name resolution, type checking and
//! desugaring:
//!
//! * every name is resolved — locals are [`LocalId`]s, calls carry a
//!   [`FuncId`], top-level constants are folded into literals;
//! * every expression carries its [`TypeId`], and every operator is already
//!   split per operand type (`IntBin` / `FloatBin` / …), so `codegen` never
//!   has to ask "what type is this?";
//! * `elif` chains become nested [`Stmt::If`]s, `for x in range(...)` becomes
//!   [`Stmt::ForRange`], `print(...)` becomes [`ExprKind::Print`], keyword and
//!   defaulted call arguments are reordered into parameter order.
//!
//! `codegen` consumes this and nothing else (DESIGN §6.1).

use typhoon_diag::Span;

use std::collections::HashSet;

use crate::types::{EnumId, StructId, TypeId};

pub use crate::bytes_api::BytesMethod;
pub use crate::ffi::{
    ExternAbi, ExternCall, ExternRet, ExternType, LinkInput, LinkKind, NativeOnlyForm,
    NativeOnlyKind, NativeOnlyUse,
};
pub use crate::stdlib::{NetFn, ProcessFn, StdFn};
pub use typhoon_ast::Variant;

mod bytes;
mod kinds;
mod protocols;

pub use bytes::BytesExpr;
pub use kinds::{NumberKind, PropagateKind, StrMethod};
pub use protocols::Protocols;

/// Index of a function in [`Program::functions`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FuncId(pub u32);

impl FuncId {
    /// The raw index.
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

/// Index of a local variable in [`Function::locals`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LocalId(pub u32);

impl LocalId {
    /// The raw index.
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

/// A whole type-checked program.
#[derive(Debug, Clone)]
pub struct Program {
    /// The type table every [`TypeId`] in this program refers to.
    pub types: crate::types::TypeTable,
    /// Every user function, in source order.
    pub functions: Vec<Function>,
    /// The `main` function (DESIGN §3.3).
    pub main: FuncId,
    /// The `__eq__` / `__repr__` of the classes whose instances are compared
    /// or printed *inside* a container, an optional or a tuple (DESIGN §3.11).
    pub protocols: Protocols,
    /// `@link(...)` attributes collected from every `extern` block in module
    /// order then source order (RFC-0007 §4.4 #3). Active only when
    /// [`Program::native_only_uses`] is non-empty (§4.4 #6).
    pub links: Vec<LinkInput>,
    /// Native-only uses collected during name resolution, in module order then
    /// source order (RFC-0007 §4.10 #1). Empty for portable programs.
    pub native_only_uses: Vec<NativeOnlyUse>,
}

impl Program {
    /// Looks a function up by id.
    pub fn function(&self, id: FuncId) -> &Function {
        &self.functions[id.index()]
    }
}

/// One user function.
#[derive(Debug, Clone)]
pub struct Function {
    /// The name as written in the source.
    pub name: String,
    /// The mangled symbol name — `ty_user_<name>` for a function,
    /// `ty_method_<class>.<name>` for a method, `ty_builtin_…` for a helper
    /// the checker writes — so that user code can never collide with a C
    /// symbol, and no two user functions collide with each other.
    pub symbol: String,
    /// The dotted declaring module path (`""` for the entry module,
    /// `"<builtin>"` for compiler-synthesized helpers).
    pub module: String,
    /// The parameters, as locals, in declaration order.
    pub params: Vec<LocalId>,
    /// The return type; [`TypeId::UNIT`] for a function without `->`.
    pub ret: TypeId,
    /// Every local of the function, parameters first.
    pub locals: Vec<Local>,
    /// The body.
    pub body: Block,
    /// Span of the declaration.
    pub span: Span,
    /// The wasm locals the decision trees of its `match`es take, as the
    /// checker counted them toward its bound (RFC-0008 §4.8 #2). A tree's
    /// subject is the hidden `match.tree`, the other locals it declares are
    /// `match.field`, `match.case` and `match.arm`, and each arm body in
    /// it is one [`Stmt::Group`]: the rest is its own code.
    pub tree_slots: usize,
}

impl Function {
    /// A distinct name per local, indexed by [`LocalId`], for the stack slots
    /// of the native backend (RFC-0003 §4.5 #1).
    ///
    /// Block scopes and shadowing give one function several locals with the
    /// same source name. The first one keeps its name, a later one is
    /// `<name>-<index>`. No identifier and no hidden local
    /// (`<prefix>.<index>`) contains a `-`, and the index is unique, so no
    /// two names are equal.
    pub fn slot_names(&self) -> Vec<String> {
        let mut seen = HashSet::new();
        self.locals
            .iter()
            .enumerate()
            .map(|(index, local)| {
                if seen.insert(local.name.as_str()) {
                    local.name.clone()
                } else {
                    format!("{}-{index}", local.name)
                }
            })
            .collect()
    }

    /// The name [`Function::slot_names`] gives the local `id`.
    pub fn slot_name(&self, id: LocalId) -> String {
        let name = &self.locals[id.index()].name;
        let shadows = self.locals[..id.index()].iter().any(|l| &l.name == name);
        if shadows {
            format!("{name}-{}", id.index())
        } else {
            name.clone()
        }
    }
}

/// One local variable (or parameter) of a function.
#[derive(Debug, Clone)]
pub struct Local {
    /// The name as written in the source; several locals of a function may
    /// share it (see [`Function::slot_names`]).
    pub name: String,
    /// Its type, fixed by its declaration (DESIGN §3.4, RFC-0003).
    pub ty: TypeId,
    /// Span of the declaration.
    pub span: Span,
    /// Whether this local is a parameter.
    pub is_param: bool,
    /// Whether a member of the tuple it holds is read where the local holds
    /// it rather than from a copy of the whole tuple. Only the hidden locals
    /// of a lowered `match` set it (RFC-0008 §4.8 #2), whose arms may read
    /// every member of a wide tuple; a backend that copies a tuple to read
    /// one member does so for every other local, as before.
    pub members_in_place: bool,
}

/// A sequence of statements.
#[derive(Debug, Clone, Default)]
pub struct Block {
    /// The statements.
    pub stmts: Vec<Stmt>,
}

/// A statement of the typed IR.
#[derive(Debug, Clone)]
pub enum Stmt {
    /// Store into a local. The local's type always equals the value's type.
    Assign {
        /// The assigned local.
        local: LocalId,
        /// The value.
        value: Expr,
    },
    /// An expression evaluated for its side effects.
    Expr(Expr),
    /// `if cond: then else: else_`; `elif` chains are nested in `else_`.
    If {
        /// The condition, always of type `bool`.
        cond: Expr,
        /// The taken branch.
        then: Block,
        /// The `else` branch, if any.
        else_: Option<Block>,
    },
    /// `while cond: body`.
    While {
        /// The condition, always of type `bool`.
        cond: Expr,
        /// The body.
        body: Block,
    },
    /// `for var in range(start, stop, step): body`, a counting loop that
    /// allocates nothing (DESIGN §3.5).
    ForRange {
        /// The loop variable, an ordinary `int` local.
        var: LocalId,
        /// First value.
        start: Expr,
        /// Exclusive bound.
        stop: Expr,
        /// Increment; must not be zero (checked at runtime when it is not a
        /// literal).
        step: Expr,
        /// The body.
        body: Block,
    },
    /// `for var in <list or str>: body` (DESIGN §3.5).
    ForEach {
        /// The loop variable, a normal local of the element type.
        var: LocalId,
        /// The iterated `list<T>` or `str`.
        iter: Expr,
        /// What is being iterated.
        over: IterKind,
        /// The body.
        body: Block,
    },
    /// `xs[i] = value`, with the bounds check of DESIGN §4.3.
    SetIndex {
        /// The indexed `list<T>`.
        list: Expr,
        /// The index; negative counts from the end.
        index: Expr,
        /// The stored value, of the element type.
        value: Expr,
    },
    /// `b[i] = value` on `bytes`, with bounds and `0..256` checks (RFC-0009 §4.3).
    SetByte {
        /// The indexed `bytes`.
        bytes: Expr,
        /// The index; negative counts from the end.
        index: Expr,
        /// The stored byte (`int`, checked to be in `0..256`).
        value: Expr,
    },
    /// `d[k] = value`: inserts the key when it is absent; an existing key
    /// keeps its place in the iteration order.
    DictSet {
        /// The `dict<K, V>`.
        dict: Expr,
        /// The key, of type `K`.
        key: Expr,
        /// The stored value, of type `V`.
        value: Expr,
    },
    /// `obj.field = value`.
    SetField {
        /// The receiver.
        obj: Expr,
        /// Its class.
        class: StructId,
        /// Index of the field in the class's declaration order.
        field: u32,
        /// The stored value.
        value: Expr,
    },
    /// Several statements standing in for one source statement; produced by
    /// tuple unpacking (`a, b = t` evaluates `t` once into a temporary).
    Group(Block),
    /// `return` or `return value`.
    Return(Option<Expr>),
    /// `panic(msg)`: flushes stdout, writes `panic: <msg>` to stderr and
    /// exits with code 101; never falls through (RFC-0004 §4.6 #2).
    Panic(Expr),
    /// `std.process.exit(code)`: flushes stdout and exits with `code` in
    /// `0..=255`, panicking otherwise; never falls through (RFC-0010 §4.3).
    ProcessExit(Expr),
    /// Runs the case whose value equals the `int` scrutinee, or `default`
    /// (RFC-0008 §4.8 #1); no case falls into the next.
    Switch {
        /// The tested value, an `int`: an [`ExprKind::EnumTag`], or any
        /// `int` a `match` tests for literals or its arm index.
        scrutinee: Expr,
        /// Distinct values, each with its body; tags of an enum are in
        /// `0..N`.
        cases: Vec<(i64, Block)>,
        /// The body when no case matches.
        default: Block,
    },
    /// `break`.
    Break,
    /// `continue`.
    Continue,
}

/// What a [`Stmt::ForEach`] walks over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IterKind {
    /// A `list<T>`; the loop variable has type `T`.
    List,
    /// A `str`; the loop variable is a length-1 `str` holding one code point
    /// (DESIGN §3.5, §4.3).
    Str,
    /// A `bytes`; the loop variable is an `int` in `0..=255` (RFC-0009 §4.3 #5).
    Bytes,
}

/// A typed expression.
#[derive(Debug, Clone)]
pub struct Expr {
    /// What it computes.
    pub kind: ExprKind,
    /// Its type.
    pub ty: TypeId,
    /// Where it was written.
    pub span: Span,
}

/// Arithmetic and bitwise operations on `int` (DESIGN §4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntOp {
    /// Wrapping `+`.
    Add,
    /// Wrapping `-`.
    Sub,
    /// Wrapping `*`.
    Mul,
    /// `//`, flooring; panics on a zero divisor.
    FloorDiv,
    /// `%`, flooring; panics on a zero divisor.
    Mod,
    /// `**`, via `ty_int_pow`; panics on a negative exponent.
    Pow,
    /// `&`.
    BitAnd,
    /// `|`.
    BitOr,
    /// `^`.
    BitXor,
    /// `<<`; panics on a negative shift, yields 0 past 63 bits.
    Shl,
    /// `>>`, arithmetic; panics on a negative shift.
    Shr,
}

/// Arithmetic on `float` (DESIGN §4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FloatOp {
    /// `+`.
    Add,
    /// `-`.
    Sub,
    /// `*`.
    Mul,
    /// `/`, IEEE-754, no panic on zero.
    Div,
    /// `//`, `floor(a / b)`.
    FloorDiv,
    /// `%`, `a - b * floor(a / b)`.
    Mod,
    /// `**`, via `ty_float_pow`.
    Pow,
}

/// The comparison operators that survive into the HIR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CmpOp {
    /// `==`
    Eq,
    /// `!=`
    Ne,
    /// `<`
    Lt,
    /// `<=`
    Le,
    /// `>`
    Gt,
    /// `>=`
    Ge,
}

/// `min` / `max` (DESIGN §4.6), two arguments only in M1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MinMax {
    /// `min(a, b)`
    Min,
    /// `max(a, b)`
    Max,
}

/// One piece of an f-string after lowering.
#[derive(Debug, Clone)]
pub enum FStringPart {
    /// Literal text.
    Literal(String),
    /// An interpolated value, rendered with `spec`.
    Value {
        /// The value.
        expr: Expr,
        /// How to render it.
        spec: FormatSpec,
    },
}

/// The subset of Python's format mini-language typhoon accepts (DESIGN §3.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormatSpec {
    /// No spec, or a spec that only restates the natural rendering
    /// (`d` for `int`, `s` for `str`): the value is printed as `print` would.
    Display,
    /// `.Nf`: a `float` with exactly `N` digits after the decimal point.
    Fixed(u32),
}

/// What an [`Expr`] computes.
#[derive(Debug, Clone)]
pub enum ExprKind {
    /// An `int` literal.
    Int(i64),
    /// A `float` literal.
    Float(f64),
    /// A `bool` literal.
    Bool(bool),
    /// A `str` literal.
    Str(String),
    /// A `bytes`, `ord`/`chr`, or `float` bit-conversion expression (RFC-0009).
    Bytes(Box<BytesExpr>),
    /// The unit value `None`.
    Unit,
    /// Reading a local variable.
    Local(LocalId),
    /// Wrapping integer negation.
    IntNeg(Box<Expr>),
    /// Bitwise `~`.
    IntNot(Box<Expr>),
    /// Float negation.
    FloatNeg(Box<Expr>),
    /// Logical `not` on a `bool`.
    Not(Box<Expr>),
    /// An `int` binary operation.
    IntBin {
        /// The operation.
        op: IntOp,
        /// Left operand.
        lhs: Box<Expr>,
        /// Right operand.
        rhs: Box<Expr>,
    },
    /// `int ** 2`, lowered to a multiplication.
    IntSquare(Box<Expr>),
    /// A `float` binary operation.
    FloatBin {
        /// The operation.
        op: FloatOp,
        /// Left operand.
        lhs: Box<Expr>,
        /// Right operand.
        rhs: Box<Expr>,
    },
    /// `x ** 0.5`, lowered to `llvm.sqrt.f64`.
    FloatSqrt(Box<Expr>),
    /// `x ** 2.0`, lowered to a multiplication.
    FloatSquare(Box<Expr>),
    /// `int / int`, which yields a `float` (DESIGN §3.6); panics on a zero
    /// divisor.
    IntDiv {
        /// Left operand.
        lhs: Box<Expr>,
        /// Right operand.
        rhs: Box<Expr>,
    },
    /// Comparison of two `int`s.
    IntCmp {
        /// The operator.
        op: CmpOp,
        /// Left operand.
        lhs: Box<Expr>,
        /// Right operand.
        rhs: Box<Expr>,
    },
    /// Comparison of two `float`s, with ordered predicates (NaN compares
    /// false, except for `!=`).
    FloatCmp {
        /// The operator.
        op: CmpOp,
        /// Left operand.
        lhs: Box<Expr>,
        /// Right operand.
        rhs: Box<Expr>,
    },
    /// `==` / `!=` on `bool`.
    BoolCmp {
        /// The operator.
        op: CmpOp,
        /// Left operand.
        lhs: Box<Expr>,
        /// Right operand.
        rhs: Box<Expr>,
    },
    /// `==` / `!=` on `str`, via `ty_str_eq`.
    StrCmp {
        /// The operator.
        op: CmpOp,
        /// Left operand.
        lhs: Box<Expr>,
        /// Right operand.
        rhs: Box<Expr>,
    },
    /// `str + str`, via `ty_str_concat`.
    StrConcat {
        /// Left operand.
        lhs: Box<Expr>,
        /// Right operand.
        rhs: Box<Expr>,
    },
    /// Short-circuiting `and`.
    And {
        /// Left operand.
        lhs: Box<Expr>,
        /// Right operand.
        rhs: Box<Expr>,
    },
    /// Short-circuiting `or`.
    Or {
        /// Left operand.
        lhs: Box<Expr>,
        /// Right operand.
        rhs: Box<Expr>,
    },
    /// A call to a user function.
    Call {
        /// The callee.
        func: FuncId,
        /// The arguments, in *parameter* order, defaults already substituted.
        args: Vec<Expr>,
        /// Indices into `args` in source evaluation order (DESIGN §3.2:
        /// keyword arguments are matched by name but evaluated as written).
        eval_order: Vec<u32>,
    },
    /// `float(x)` on an `int`: `sitofp`.
    IntToFloat(Box<Expr>),
    /// `int(x)` on a `float`: a saturating `fptosi`.
    FloatToInt(Box<Expr>),
    /// `float(x)` on a `float`: an explicit conversion (preserved as an
    /// arithmetic fence in LLVM IR; contraction is disabled per DESIGN §4.3).
    FloatFence(Box<Expr>),
    /// `abs(x)` on an `int` (wrapping: `abs(-2**63)` is `-2**63`).
    IntAbs(Box<Expr>),
    /// `abs(x)` on a `float`.
    FloatAbs(Box<Expr>),
    /// `min` / `max` of two `int`s.
    IntMinMax {
        /// Which one.
        op: MinMax,
        /// Left operand.
        lhs: Box<Expr>,
        /// Right operand.
        rhs: Box<Expr>,
    },
    /// `min` / `max` of two `float`s.
    FloatMinMax {
        /// Which one.
        op: MinMax,
        /// Left operand.
        lhs: Box<Expr>,
        /// Right operand.
        rhs: Box<Expr>,
    },
    /// `print(...)` / `eprint(...)`: the arguments separated by single spaces,
    /// then a newline, directed to stdout (`stderr == false`) or stderr
    /// (`stderr == true`, RFC-0010 §4.2 #2).
    Print {
        /// The formatted arguments.
        args: Vec<Expr>,
        /// Whether output goes to standard error (`eprint`).
        stderr: bool,
    },
    /// An f-string.
    FString(Vec<FStringPart>),

    // -- str ---------------------------------------------------------------
    /// `len(s)`, the number of code points, read from the string header.
    StrLen(Box<Expr>),
    /// One of the `str` methods of DESIGN §4.6.
    StrMethod {
        /// Which method.
        op: StrMethod,
        /// The receiver.
        recv: Box<Expr>,
        /// The arguments, already checked against the method's signature.
        args: Vec<Expr>,
    },
    /// `str(x)` on an `int`, `float` or `bool` (or a `T | None` of one), and
    /// on a class instance with a `__repr__` (DESIGN §3.11), which codegen
    /// finds in [`Program::protocols`].
    StrFrom(Box<Expr>),
    /// `repr(x)`: the text `print` writes for `x` inside a container — a `str`
    /// quoted, a class through its `__repr__` — as a fresh `str`
    /// (DESIGN §3.11, §4.6).
    Repr(Box<Expr>),
    /// The hash of a `bool` or a `str` (an `int` hashes to itself and needs no
    /// node; tuples, optionals and classes are lowered by the checker),
    /// DESIGN §3.11.
    Hash(Box<Expr>),

    // -- list --------------------------------------------------------------
    /// A list literal; `elem` is the element type even when `items` is empty.
    ListNew {
        /// The element type.
        elem: TypeId,
        /// The elements, in order.
        items: Vec<Expr>,
    },
    /// `xs[i]`, with the bounds check of DESIGN §4.3.
    ListGet {
        /// The list.
        list: Box<Expr>,
        /// The index; negative counts from the end.
        index: Box<Expr>,
    },
    /// `len(xs)`, read from the list header.
    ListLen(Box<Expr>),
    /// `xs.append(v)`.
    ListAppend {
        /// The list.
        list: Box<Expr>,
        /// The appended value.
        value: Box<Expr>,
    },
    /// `xs.pop()`; panics on an empty list.
    ListPop(Box<Expr>),
    /// `xs.insert(i, v)`, with Python's index clamping.
    ListInsert {
        /// The list.
        list: Box<Expr>,
        /// Where to insert.
        index: Box<Expr>,
        /// The inserted value.
        value: Box<Expr>,
    },
    /// `xs.clear()`.
    ListClear(Box<Expr>),
    /// `xs + ys`, a fresh list.
    ListConcat {
        /// Left operand.
        lhs: Box<Expr>,
        /// Right operand.
        rhs: Box<Expr>,
    },
    /// An empty `list<elem>` with room for `cap` elements, so that the loop of
    /// a list comprehension whose length is known up front never regrows it.
    /// A negative `cap` is treated as zero.
    ListWithCapacity {
        /// The element type.
        elem: TypeId,
        /// The capacity, an `int`.
        cap: Box<Expr>,
    },
    /// Runs `stmts`, then yields `value`: statements inside an expression.
    ///
    /// A comparison chain uses it to evaluate a middle operand exactly once
    /// into a temporary, and a list comprehension is a loop that appends to a
    /// fresh list and then yields it (DESIGN §3.6, §3.10). The statements never
    /// contain `return`, `break` or `continue`.
    Seq {
        /// The statements, run first.
        stmts: Block,
        /// The value of the whole expression.
        value: Box<Expr>,
    },
    /// `v in xs` / `v in s` (and their `not in` forms).
    Contains {
        /// The `list<T>` or `str` searched.
        haystack: Box<Expr>,
        /// The element or substring looked for.
        needle: Box<Expr>,
        /// Whether the operator was `not in`.
        negated: bool,
    },

    // -- tuple -------------------------------------------------------------
    /// A tuple literal, a value aggregate (DESIGN §4.2).
    TupleNew(Vec<Expr>),
    /// `t[k]`, where `k` is a constant checked against the arity.
    TupleGet {
        /// The tuple.
        tuple: Box<Expr>,
        /// The member index.
        index: u32,
    },

    // -- class -------------------------------------------------------------
    /// `C(field=…)`: the generated keyword constructor (DESIGN §3.8).
    New {
        /// The class.
        class: StructId,
        /// One initializer per field, in declaration order, defaults filled in.
        fields: Vec<Expr>,
        /// Indices into `fields` in source evaluation order: the constructor
        /// matches by name but evaluates as written (DESIGN §3.2). Field
        /// defaults are constants and are not listed.
        eval_order: Vec<u32>,
    },
    /// `obj.field`.
    GetField {
        /// The receiver.
        obj: Box<Expr>,
        /// Its class.
        class: StructId,
        /// Index of the field in the class's declaration order.
        field: u32,
    },
    /// The `None` of a `T | None` (the expression's type): a null reference
    /// when `T` is a reference, otherwise a `{ tag, T }` pair with a clear tag
    /// and a zeroed payload.
    NoneRef,
    /// `x is None` / `x is not None` on a `T | None` (or a plain class
    /// reference): a null test, or a test of the tag.
    IsNone {
        /// The tested value.
        value: Box<Expr>,
        /// Whether the operator was `is not`.
        negated: bool,
    },
    /// A `T` widened to a *tagged* `T | None` (see
    /// [`TypeTable::is_tagged_optional`](crate::types::TypeTable::is_tagged_optional)):
    /// `{ 1, value }`. A reference `T` needs no node — it is the same pointer
    /// and the checker just retypes it.
    OptionalSome(Box<Expr>),
    /// The payload of a tagged `T | None` that the control flow has proved is
    /// not `None` (DESIGN §3.8); the operand has the optional type, the node
    /// has type `T`.
    OptionalValue(Box<Expr>),
    /// `a is b` / `a is not b` on two class references: pointer identity.
    RefEq {
        /// Left operand.
        lhs: Box<Expr>,
        /// Right operand.
        rhs: Box<Expr>,
        /// Whether the operator was `is not`.
        negated: bool,
    },
    /// `==` / `!=` on two lists or two tuples, compared member by member.
    StructEq {
        /// The operator.
        op: CmpOp,
        /// Left operand.
        lhs: Box<Expr>,
        /// Right operand.
        rhs: Box<Expr>,
    },

    // -- enum --------------------------------------------------------------
    /// `E.V`, `E.V(...)`: a value of the variant `variant_idx` of the enum
    /// (RFC-0008 §4.8 #1), represented per its frozen tier.
    EnumCtor {
        /// The enum.
        enum_id: EnumId,
        /// The variant, which is also its tag.
        variant_idx: u32,
        /// One value per payload field, in declaration order.
        args: Vec<Expr>,
        /// Indices into `args` in source evaluation order: named fields may
        /// be written in any order, and evaluate as written (DESIGN §3.2).
        eval_order: Vec<u32>,
    },
    /// The tag of an enum value, as an `int` in `0..N`.
    EnumTag(Box<Expr>),
    /// The payload field `field_idx` of the variant `variant_idx`, which
    /// `value` must be.
    EnumField {
        /// The enum value.
        value: Box<Expr>,
        /// Its enum.
        enum_id: EnumId,
        /// The variant it holds.
        variant_idx: u32,
        /// The field, in declaration order.
        field_idx: u32,
    },

    // -- dict and set ------------------------------------------------------
    /// A dict literal, `{}` included; the types are known even when it is
    /// empty. Entries are evaluated and inserted left to right, so a repeated
    /// key keeps its first position and its last value, as in Python.
    DictNew {
        /// The key type.
        key: TypeId,
        /// The value type.
        value: TypeId,
        /// The `key: value` pairs, in order.
        entries: Vec<(Expr, Expr)>,
    },
    /// A set literal, or `set()`.
    SetNew {
        /// The element type.
        elem: TypeId,
        /// The elements, in order.
        items: Vec<Expr>,
    },
    /// `d[k]`; panics with `key not found` when the key is absent
    /// (DESIGN §4.3).
    DictGet {
        /// The dict.
        dict: Box<Expr>,
        /// The key.
        key: Box<Expr>,
    },
    /// `d.get(k, default)`; `default` is evaluated whether or not it is used,
    /// as in Python.
    DictGetOr {
        /// The dict.
        dict: Box<Expr>,
        /// The key.
        key: Box<Expr>,
        /// The value when the key is absent.
        default: Box<Expr>,
    },
    /// `d.pop(k)` (panics when absent) or `d.pop(k, default)`.
    DictPop {
        /// The dict.
        dict: Box<Expr>,
        /// The key.
        key: Box<Expr>,
        /// The value when the key is absent; `None` makes absence a panic.
        default: Option<Box<Expr>>,
    },
    /// `k in d` / `x in s` (and their `not in` forms).
    HashContains {
        /// The `dict<K, V>` or `set<K>`.
        table: Box<Expr>,
        /// The key looked for.
        key: Box<Expr>,
        /// Whether the operator was `not in`.
        negated: bool,
    },
    /// `len(d)` / `len(s)`, read from the table header.
    HashLen(Box<Expr>),
    /// `d.keys()`, or the elements of a set: a fresh `list<K>` in insertion
    /// order. `for k in d` and `for x in s` iterate this snapshot.
    HashKeys(Box<Expr>),
    /// `d.values()`: a fresh `list<V>` in insertion order.
    DictValues(Box<Expr>),
    /// `d.items()`: a fresh `list<tuple<K, V>>` in insertion order.
    DictItems(Box<Expr>),
    /// `s.add(x)`.
    SetAdd {
        /// The set.
        set: Box<Expr>,
        /// The added element.
        value: Box<Expr>,
    },
    /// `s.remove(x)` (panics when absent) or `s.discard(x)` (does not).
    SetRemove {
        /// The set.
        set: Box<Expr>,
        /// The removed element.
        value: Box<Expr>,
        /// Whether absence is a panic (`remove`) rather than a no-op
        /// (`discard`).
        strict: bool,
    },

    /// One step of a class-key lookup (DESIGN §3.11), `ty_dict_probe`: the
    /// index position of the next entry of `table` whose hash is `hash` — the
    /// key's `__hash__` — after the position `after` (-1 starts the probe
    /// sequence), or -1 when there is none. Only the probe functions of
    /// [`Protocols::key_probe`] use it.
    TableProbe {
        /// The `dict<C, V>` or `set<C>`.
        table: Box<Expr>,
        /// The key's `__hash__`, an `int`.
        hash: Box<Expr>,
        /// Where to continue, an `int`.
        after: Box<Expr>,
    },
    /// The key stored at a position [`ExprKind::TableProbe`] has just
    /// returned (`ty_dict_probe_key` for reference keys, `ty_dict_probe_key_ptr`
    /// plus an inline load for `KEY_VALUE` keys); the expression has the key
    /// type.
    TableKey {
        /// The `dict<C, V>` or `set<C>`.
        table: Box<Expr>,
        /// The position, an `int`.
        pos: Box<Expr>,
    },

    // -- builtins over containers ---------------------------------------------
    /// `sorted(xs)`: a sorted copy of a `list<T>` (a dict or a set is passed
    /// as its [`ExprKind::HashKeys`]) whose elements the runtime can order
    /// itself; any other `Ord` element type is sorted by a synthesized merge
    /// sort that calls `__lt__` (DESIGN §3.11).
    Sorted(Box<Expr>),
    /// `s[start:stop]` on a `str`, in code points with Python's clamping; an
    /// omitted start is `0` and an omitted stop `i64::MAX`.
    StrSlice {
        /// The string.
        string: Box<Expr>,
        /// The first code point.
        start: Box<Expr>,
        /// The end code point, exclusive.
        stop: Box<Expr>,
    },

    // -- Result (RFC-0004) ---------------------------------------------------
    /// `Ok(value)` / `Err(value)`; the node has the `Result` type, and the
    /// payload of the other variant is zero-filled.
    ResultCtor {
        /// Which variant is built.
        variant: Variant,
        /// The payload, of the variant's payload type.
        value: Box<Expr>,
    },
    /// `r is Ok` / `r is not Err`, and `r.is_ok()` / `r.is_err()`: a test of
    /// the tag.
    IsVariant {
        /// The tested `Result`.
        value: Box<Expr>,
        /// The variant tested for.
        variant: Variant,
        /// Whether the test is negated.
        negated: bool,
    },
    /// The `variant` payload of a `Result` the control flow has proved holds
    /// that variant: the read of a narrowed local (RFC-0004 §4.3).
    ResultPayload {
        /// The `Result`.
        value: Box<Expr>,
        /// Whose payload is read.
        variant: Variant,
    },
    /// `value?`: the `Ok` (or non-`None`) payload of `value`, or an early
    /// return of its `Err` (or of `None`) from the enclosing function, whose
    /// return type the backends know. Never a [`Stmt::Return`], so a
    /// [`ExprKind::Seq`] may contain it.
    Propagate {
        /// The `Result<T, E>` or `T | None` operand.
        value: Box<Expr>,
        /// Which of the two it is.
        kind: PropagateKind,
    },
    /// `r.unwrap()`, `r.expect(msg)` and `r.unwrap_err()`: the `expected`
    /// payload, or a panic whose message ends with the repr of the other
    /// payload (RFC-0004 §4.6 #1).
    ResultUnwrap {
        /// The `Result`.
        value: Box<Expr>,
        /// The variant whose payload is returned.
        expected: Variant,
        /// The `expect` message, a `str`; `None` for `unwrap` / `unwrap_err`.
        message: Option<Box<Expr>>,
    },
    /// `r.unwrap_or(default)`: the `Ok` payload, or `default`, which is
    /// evaluated either way.
    ResultUnwrapOr {
        /// The `Result`.
        value: Box<Expr>,
        /// The fallback, of the `Ok` payload type.
        default: Box<Expr>,
    },
    /// `int.parse(s)` / `float.parse(s)`: a `Result<int, str>` or
    /// `Result<float, str>` (RFC-0004 §4.6 #3).
    ParseNumber {
        /// Which number is parsed.
        kind: NumberKind,
        /// The text, a `str`.
        text: Box<Expr>,
    },
    /// A call to a built-in standard library function or opaque-type method
    /// (RFC-0006 §4.7 #5).
    StdCall {
        /// Which standard function is called.
        func: StdFn,
        /// Positional arguments, in signature order (receiver first for a method).
        args: Vec<Expr>,
    },
    /// A call to a C function declared in an `extern` block (RFC-0007 §4.2, §4.12).
    ExternCall(ExternCall),
}

#[cfg(test)]
#[path = "hir_tests.rs"]
mod tests;
