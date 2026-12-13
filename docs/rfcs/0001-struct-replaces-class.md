# RFC-0001: Struct Replaces Class

- **RFC Number**: 0001
- **Title**: Struct Replaces Class
- **Status**: Accepted
- **Start Date**: 2026-12-11
- **Decision Date**: 2026-12-11
- **Depends on**: RFC-0002 (Brace-Delimited Blocks, Accepted [#54](https://github.com/Kilerd/typhoon/pull/54)); RFC-0003 (Explicit Variable Bindings, Accepted [#57](https://github.com/Kilerd/typhoon/pull/57))
- **Tracking**: [#55](https://github.com/Kilerd/typhoon/pull/55)

## 1. Summary

This RFC replaces Typhoon's `class` declaration with a data-oriented `struct` model paired with standalone `impl` blocks and a `@derive(...)` attribute, using the brace-delimited block syntax defined in `RFC-0002`:

1. **Remove `class`, introduce `struct`**: `struct` becomes Typhoon's sole user-defined record declaration. `class` is removed from declaration syntax and emits a dedicated parser diagnostic pointing to `struct` (mirroring `def` -> `fn`).
2. **Separate data layout from behavior**: A `struct` body contains only typed field declarations (with optional compile-time constant defaults), or is empty (`struct Marker {}`). Methods and `self`-less associated functions live in `impl S { ... }` blocks; manual trait implementations live in `impl Trait for S { ... }` blocks.
3. **Explicit derivation via `@derive(...)`**: Replace the parenthesized trait list (`class Point(Eq, Repr):`) with `@derive(Eq, Ord, Hash, Repr)` for compiler-generated field-wise implementations, decoupling compiler synthesis from hand-written `impl Trait for S { ... }` blocks.
4. **Preserve GC heap reference semantics now, plan opt-in value structs next**: In this RFC, `struct` instances retain Typhoon's GC-managed heap reference representation, `ty_alloc_atomic` fast path for pointer-free structs, zero-tag null-pointer layout for `S | None`, static dispatch, monomorphized generics, and C runtime ABI. To support contiguous value layouts (analogous to Go's `[]Point`) without burdening default `struct` ergonomics, a dedicated follow-up RFC will design opt-in value structs (such as `@value struct`).

## 2. Motivation

Typhoon targets Python-like readability, Rust-like strong static typing, a `struct`-oriented data model rather than `class`-based OOP, fast AOT compilation to a single native binary, and single-threaded performance competitive with Go.

The existing M2/M3 `class` design exhibits three concrete tensions with those goals:

1. **Wrong mental model (`class` implies OOP)**: To developers arriving from Python, Java, or C++, `class` signals inheritance, runtime dispatch, dynamic attributes, and `__init__` constructors—all of which Typhoon explicitly rejects (`docs/DESIGN.md` §1.4, §3.8, §3.11). Just as Typhoon chose `fn` over `def` (§3.2) to signal compile-time static functions, choosing `struct` over `class` immediately signals a fixed-layout, inheritance-free record type.
2. **Ambiguous parenthesized trait syntax and silent typos**: The legacy `class Point(Eq, Repr):` syntax visually resembles Python base-class inheritance and conflates compiler derivation with manual trait implementation. Under `docs/DESIGN.md` §3.11, declaring `class Point(Eq):` and misspelling `__eq__` as `__qe__` silently falls back to a compiler-derived field-wise `__eq__` instead of reporting an error.
3. **Conflated data layout and behavior**: Mixing fields, inherent methods, and trait methods in one block obscures record layout, forces every in-body `fn` to take `self` (blocking associated constructors such as `Point.origin()`), allows misspelled trait methods to register silently as inherent methods, and provides no syntactic anchor for future conditional generic trait implementations (`impl<T: Eq> Eq for Box<T> { ... }`) or cross-module coherence rules.

Adopting Rust's structural separation (`struct` + `impl` + `@derive`) with brace-delimited blocks (`RFC-0002`) while keeping Typhoon's GC heap reference semantics as the default resolves these tensions without introducing lifetimes, `&mut self`, or `Box<T>` ceremony, and preserves the exact runtime layout behind existing benchmarks (`binary_trees` ~1.06x Go, `k_nucleotide` ~0.91–1.07x Go).

## 3. Guide-level explanation

All examples below use Typhoon's brace-delimited block syntax (`RFC-0002`): blocks use `{ ... }` with no semicolons and no `pass` or `elif` (`else if` is used instead), while colons remain for type annotations, dictionary literals, slices, f-string format specs, and generic bounds. Examples also use `let` / `let mut` local bindings as specified by Accepted `RFC-0003` ([#57](https://github.com/Kilerd/typhoon/pull/57)), which defines their exact mutability, binding, and scoping semantics.

### 3.1 Pure-data `struct`, keyword constructors, and default fields

A `struct` declares only fields (with optional compile-time constant defaults), separated by newlines or commas (with an optional trailing comma, enabling both multi-line layouts and compact one-liners such as `struct Point { x: float, y: float }`). A zero-field marker struct uses an empty body `{}`. Every `struct` gets an auto-generated **keyword-only** constructor accepting arguments in any order.

```typhoon
struct Config {
    host: str
    port: int = 8080
    tls: bool = False
}

struct Marker {}

fn main() {
    let c1 = Config(host="localhost")
    let c2 = Config(port=443, host="example.com", tls=True)
    let m = Marker()
    print(c1.host, c1.port, c1.tls)
    print(c2.host, c2.port, c2.tls)
    print(m is Marker())
}
```

Expected output:

```text
localhost 8080 False
example.com 443 True
False
```

### 3.2 Inherent `impl S { ... }` blocks and associated functions

In `impl S { ... }`, a `fn` whose first parameter is `self` is an **instance method** (`p.dist()`); a `fn` without `self` is an **associated function** (`Point.origin()`). Inside any `impl` block, `Self` names the target struct in both type annotations and constructor / associated-function calls.

```typhoon
struct Point {
    x: float
    y: float
}

impl Point {
    fn origin() -> Self {
        return Self(x=0.0, y=0.0)
    }

    fn from_xy(x: float, y: float) -> Self {
        return Self(x=x, y=y)
    }

    fn dist(self) -> float {
        return (self.x * self.x + self.y * self.y) ** 0.5
    }

    fn translate(self, dx: float, dy: float) {
        self.x = self.x + dx
        self.y = self.y + dy
    }
}

fn main() {
    let p = Point.origin()
    p.translate(3.0, 4.0)
    print(f"({p.x}, {p.y}) dist={p.dist():.2f}")

    let q = Point.from_xy(1.0, 2.0)
    print(q.x, q.y)
}
```

Expected output:

```text
(3.0, 4.0) dist=5.00
1.0 2.0
```

Because `struct` instances use reference semantics, `p.translate(3.0, 4.0)` mutates `p` in place; an immutable `let` binding fixes only which object `p` refers to, not the object's fields (`RFC-0003` §4.3).

### 3.3 Compiler-derived traits with `@derive(...)`

Built-in derivable traits (`Eq`, `Ord`, `Hash`, `Repr`) are enabled via `@derive(...)` directly above a `struct` (see §4.5.5 for prerequisites and field rules).

```typhoon
@derive(Eq, Ord, Hash, Repr)
struct Coord {
    x: int
    y: int
}

fn main() {
    let a = Coord(x=1, y=2)
    let b = Coord(x=1, y=2)
    let c = Coord(x=0, y=9)
    print(a)
    print(a == b, a != c, c < a)
    print(hash(a) == hash(b))

    let seen: set<Coord> = {a, b, c}
    print(len(seen), c in seen)
    print(sorted(seen))

    let labels: dict<Coord, str> = {a: "start", c: "corner"}
    print(labels[b])
}
```

Expected output:

```text
Coord(x=1, y=2)
True True True
True
2 True
[Coord(x=0, y=9), Coord(x=1, y=2)]
start
```

### 3.4 Manual trait implementations and default method overrides

Manual trait conformance uses `impl Trait for S { ... }`. Required methods in a `trait` omit `{ ... }`, while default methods carry a `{ ... }` body and are inherited unless overridden; unknown method names inside an `impl Trait for S` block are rejected immediately.

```typhoon
trait Shape {
    fn area(self) -> float
    fn name(self) -> str
    fn describe(self) -> str {
        return f"{self.name()} of area {self.area():.2f}"
    }
}

struct Circle {
    r: float
}

impl Shape for Circle {
    fn area(self) -> float {
        return 3.14159 * self.r * self.r
    }

    fn name(self) -> str {
        return "circle"
    }
}

struct Square {
    side: float
}

impl Shape for Square {
    fn area(self) -> float {
        return self.side * self.side
    }

    fn name(self) -> str {
        return "square"
    }

    fn describe(self) -> str {
        return f"square(side={self.side:.1f}, area={self.area():.2f})"
    }
}

fn main() {
    print(Circle(r=2.0).describe())
    print(Square(side=3.0).describe())
}
```

Expected output:

```text
circle of area 12.57
square(side=3.0, area=9.00)
```

When a trait has only default methods (or no methods at all, e.g., `trait Marker {}`) and a struct adopts every default unchanged, the `impl` body is empty `{}`:

```typhoon
trait Printable {
    fn label(self) -> str {
        return "item"
    }
}

struct Label {}

impl Printable for Label {}

fn main() {
    print(Label().label())  # prints: item
}
```

### 3.5 Generic structs, generic `impl` blocks, and bounded generics

Generic structs and their `impl` blocks declare type parameters in `<>`. Associated functions infer type arguments from call arguments or expected types (`let ints: Stack<int> = Stack.empty()`), or accept explicit arguments on the struct name (`Stack<str>.empty()`). Bounded generics (`fn total_area<T: Shape>`) remain checked once at definition and monomorphized.

```typhoon
trait Shape {
    fn area(self) -> float
}

struct Circle {
    r: float
}

impl Shape for Circle {
    fn area(self) -> float {
        return 3.14159 * self.r * self.r
    }
}

struct Stack<T> {
    items: list<T>
}

impl<T> Stack<T> {
    fn empty() -> Self {
        let empty_items: list<T> = []
        return Self(items=empty_items)
    }

    fn push(self, value: T) {
        self.items.append(value)
    }

    fn pop(self) -> T {
        return self.items.pop()
    }

    fn size(self) -> int {
        return len(self.items)
    }
}

fn total_area<T: Shape>(xs: list<T>) -> float {
    let mut total = 0.0
    for item in xs {
        total = total + item.area()
    }
    return total
}

fn main() {
    let ints: Stack<int> = Stack.empty()
    ints.push(10)
    ints.push(20)
    print(ints.size(), ints.pop(), ints.pop())

    let words = Stack<str>.empty()
    words.push("typhoon")
    print(words.pop())

    let circles = [Circle(r=1.0), Circle(r=2.0)]
    print(f"total={total_area(circles):.5f}")
}
```

Expected output:

```text
2 20 10
typhoon
total=15.70795
```

### 3.6 Self-recursive structs and `Node | None` narrowing

Heap reference semantics allow direct self-recursive structs with zero-tag null pointers (`Node | None` is 8 bytes on 64-bit native, 4 bytes on wasm32; 16 bytes per `Node` matching Go's `*Node` in `binary_trees`):

```typhoon
struct Node {
    left: Node | None
    right: Node | None
}

impl Node {
    fn bottom_up(depth: int) -> Self {
        if depth > 0 {
            return Self(
                left=Self.bottom_up(depth - 1),
                right=Self.bottom_up(depth - 1),
            )
        }
        return Self(left=None, right=None)
    }

    fn item_check(self) -> int {
        let left = self.left
        if left is None {
            return 1
        }
        let right = self.right
        if right is None {
            return 1
        }
        return 1 + left.item_check() + right.item_check()
    }
}

fn main() {
    let tree = Node.bottom_up(4)
    print(tree.item_check())
}
```

Expected output:

```text
31
```

### 3.7 Identity (`is`) vs. value equality (`==`) and operator overloading

`is` / `is not` compare heap identity (pointer equality) on `struct` instances regardless of `Eq`, while `==` / `!=` dispatch to `__eq__`. Homogeneous operators **may** be implemented in `impl Trait for S { ... }` (required when `S` must satisfy a generic bound such as `T: Add`); heterogeneous concrete-type operators (such as `Vec2 * float -> Vec2`) are written as dunder methods in an inherent `impl S { ... }` block.

```typhoon
@derive(Eq, Repr)
struct Vec2 {
    x: float
    y: float
}

impl Add for Vec2 {
    fn __add__(self, other: Self) -> Self {
        return Self(x=self.x + other.x, y=self.y + other.y)
    }
}

impl Neg for Vec2 {
    fn __neg__(self) -> Self {
        return Self(x=-self.x, y=-self.y)
    }
}

impl Vec2 {
    fn __mul__(self, k: float) -> Self {
        return Self(x=self.x * k, y=self.y * k)
    }
}

fn sum_pair<T: Add>(a: T, b: T) -> T {
    return a + b
}

fn main() {
    let a = Vec2(x=1.0, y=2.0)
    let b = Vec2(x=1.0, y=2.0)
    let alias = a

    print(a == b, a is b, a is alias)
    print(a + b, -a, a * 3.0)
    print(sum_pair(a, b))
}
```

Expected output:

```text
True False True
Vec2(x=2.0, y=4.0) Vec2(x=-1.0, y=-2.0) Vec2(x=3.0, y=6.0)
Vec2(x=2.0, y=4.0)
```

## 4. Reference-level design

This section specifies the accepted design (standalone `impl` blocks, `@derive(...)`, GC heap reference semantics with a planned follow-up RFC for opt-in value structs, and `RFC-0002` brace-delimited blocks; see §4.10 for explicit dependencies on `RFC-0002` and `RFC-0003`).

### 4.1 Lexer changes

Building on `RFC-0002` (Accepted, [#54](https://github.com/Kilerd/typhoon/pull/54)), which removes `TokenKind::Indent` and `TokenKind::Dedent` and retires `elif`/`pass` by keeping `TokenKind::Elif` and `TokenKind::Pass` as rejected reserved tokens rather than unreserving them (see `RFC-0002` §4.1 and §4.10 below), `crates/lexer` makes the following changes:

1. Replace `TokenKind::Class` with `TokenKind::Struct` (keyword `"struct"`).
2. Add `TokenKind::Impl` (keyword `"impl"`).
3. Add `TokenKind::At` for `@`.
4. `for` is already `TokenKind::For`.
5. **Unreserving `"class"`**: While `crates/lexer/src/token.rs` reserves planned Typhoon keywords from day one, `"class"` is no longer a Typhoon keyword and is deliberately unreserved (lexing as `TokenKind::Ident("class")`, identical to `"def"`). This allows `"class"` as a local variable, constant, or field name while letting the parser emit a targeted migration diagnostic when `"class"` introduces a declaration (§4.3).

### 4.2 Grammar (EBNF)

Aligned with the `RFC-0002` brace-delimited block contract:

```ebnf
module          ::= NEWLINE* (item (NEWLINE+ item)* NEWLINE*)? EOF
item            ::= fn_decl | struct_decl | impl_decl | trait_decl | const_decl

derive_attr     ::= '@' 'derive' '(' ident_list ')' NEWLINE
ident_list      ::= IDENT (',' IDENT)* ','?

struct_decl     ::= derive_attr? 'struct' IDENT generic_params? '{' struct_body '}'
struct_body     ::= NEWLINE* (field_decl (field_sep field_decl)* ','? NEWLINE*)?
field_decl      ::= IDENT ':' type_expr ('=' expr)?
field_sep       ::= ',' NEWLINE* | NEWLINE+

impl_decl       ::= 'impl' generic_params? (IDENT 'for')? impl_target '{' impl_body '}'
impl_target     ::= IDENT ('<' type_arg_list '>')?
impl_body       ::= NEWLINE* (fn_decl (NEWLINE+ fn_decl)* NEWLINE*)?

trait_decl      ::= 'trait' IDENT '{' trait_body '}'
trait_body      ::= NEWLINE* (trait_method (NEWLINE+ trait_method)* NEWLINE*)?
trait_method    ::= 'fn' IDENT generic_params? '(' param_list? ')' ('->' type_expr)? block?

generic_params  ::= '<' generic_param (',' generic_param)* ','? '>'
generic_param   ::= IDENT (':' trait_bounds)?
trait_bounds    ::= IDENT ('+' IDENT)*
type_arg_list   ::= type_expr (',' type_expr)* ','?

primary         ::= ... | assoc_call
assoc_call      ::= IDENT '<' type_arg_list '>' '.' IDENT '(' arg_list? ')'
```

Grammar constraints:

- At most one `@derive(...)` line may immediately precede a `struct`; stacked `@derive` lines, empty `@derive()`, unknown `@attr(...)` names, or `@derive` before any non-`struct` item produce dedicated syntax diagnostics. *(Update: Accepted `RFC-0007` adds `@link("...")` as a second known attribute, valid only above an `extern` block where multiple `@link` lines may stack; unknown-attribute help names both `@derive` and `@link`, and `@derive` before an `extern` block remains an error, `RFC-0007` §4.1 #3.)*
- Empty `{}` bodies are valid for `struct` (zero-field marker struct), `impl` (adopting all trait defaults unchanged), and `trait` (marker trait); `pass` is not used.
- **Separator design**: `impl_body` and `trait_body` hold `fn` declarations and require `NEWLINE+` between members, consistent with `module` and `RFC-0002`'s semicolon-free one-declaration-per-line rule. `struct_body` intentionally allows either commas or newlines (`field_sep`) with an optional trailing comma so compact single-line records (`struct Point { x: float, y: float }`) work alongside multi-line newline-separated fields.
- In `trait_method`, `{` immediately following the signature parses a default method `block` (`has_body = true`); `NEWLINE` or `}` terminates a required method signature (`has_body = false`).
- `assoc_call` is a `primary` expression and applies **only** when the receiver before `<` is a bare `IDENT` (e.g., `Stack<int>.empty()`, not chained attributes such as `a.B<int>.f()`). Because it produces a `primary`, standard postfix operations chain naturally after it (e.g., `Stack<int>.empty().size()`). Uninstantiated calls (`Point.origin()`, `Stack.empty()`) and generic function/constructor calls (`max<float>(...)`, `Stack<int>(items=[])`) continue to parse through existing postfix call rules.

### 4.3 Parser disambiguation and error recovery

1. **`impl<T> Trait for Type { ... }` vs. `impl<T> Type { ... }` (LL(2), zero backtracking)**: Because traits take no type parameters (`docs/DESIGN.md` §3.11), after consuming `impl` and optional `generic_params`:
   - If `kind()` is `Ident(_)` and `kind_at(1)` is `For`, parse a trait impl (`trait_name`, `for`, `impl_target`).
   - Otherwise parse an inherent impl (`impl_target`). If `For` immediately follows `impl_target` (e.g., `impl<T> Into<T> for Foo { ... }`), report `generic traits are not supported` and recover through the trailing target.
2. **`Name<T>.assoc_fn(...)` in expressions**: Extend `try_type_args` (`crates/parser/src/exprs.rs`), which already uses `eat_type_args_close()` to split `>>` and `>=`, so when the base expression is a bare `ExprKind::Name`, `<type_arg_list>` succeeds when followed by either `(` or `.` + `IDENT` + `(`. Because `.` cannot start the right-hand operand of `>`, this adds zero ambiguity with comparison chains.
3. **`sync_to_item` anchors**: Synchronize at **brace depth 0** (`{` increments, `}` decrements), line start, on `Fn`, `Struct`, `Impl`, `Trait`, `At`, `Ident(_)` followed by `Colon`, line-start `Ident("def")`, and line-start `Ident("class")` followed by `Ident` so a file with multiple legacy declarations reports a diagnostic for each instead of skipping past them.
4. **Targeted migration diagnostics**:
   - `class` followed by `Ident` at top level (`items.rs`) or nested (`stmts.rs`): ``unknown keyword `class` `` / ``help: use `struct` to declare a data type; typhoon has no inheritance``. Because lookahead requires a following `Ident`, top-level constants (`class: int = 1`) and local variables (`let class = 1`) are not misdiagnosed.
   - `fn` inside a `struct` body: ``methods cannot be declared inside a `struct` body`` / ``help: move methods into an `impl Name { ... }` block``, recovering by skipping the method block.
   - Parenthesized list after `struct Name<T>(...)`: ``a `struct` header does not take a trait or base-class list`` / ``help: use `@derive(...)` for derivable traits or `impl Trait for Name { ... }` for trait implementations``.
   - Colon headers (`struct Name:`, `impl Name:`, `trait Name:`, or a `trait` method followed by `:`): reuse `RFC-0002`'s `expect_lbrace` migration diagnostic (`typhoon uses brace blocks '{ ... }', not ':' and indentation`).
   - `struct`, `impl`, `trait`, and `@` inside function bodies report top-level-only errors.

### 4.4 AST representation

In `crates/ast`:

- Replace `Item::Class(ClassDecl)` with `Item::Struct(StructDecl)` holding `derives: Vec<Ident>`, `name: Ident`, `generics: Vec<GenericParam>`, `fields: Vec<Field>`, and `span: Span`.
- Add `Item::Impl(ImplDecl)` holding `generics: Vec<GenericParam>`, `trait_name: Option<Ident>`, `target_name: Ident`, `target_args: Vec<TypeExpr>`, `methods: Vec<FnDecl>`, and `span: Span`.
- Add `ExprKind::AssocCall { target: Ident, type_args: Vec<TypeExpr>, method: Ident, args: Vec<Arg> }` for explicitly instantiated associated calls such as `Stack<int>.empty()` (matching the bare-`IDENT` base in §4.2; uninstantiated `Point.origin()` / `Stack.empty()` continue to parse as `ExprKind::Call` over `ExprKind::Attribute`). In `sema`, `ExprKind::AssocCall` is included alongside `ExprKind::Call` in `RFC-0002`'s expression-statement call whitelist so unit-returning associated calls (such as `Registry<int>.reset()`) are valid standalone statements.

### 4.5 Semantics and type system rules

#### 4.5.1 Value representation and memory semantics

- `struct` types have `is_reference == true`; assignment and parameter passing alias the GC heap pointer, and field writes mutate in place.
- `StructInfo.has_pointers` selects `ty_alloc_atomic` when `false` and `ty_alloc` when `true`.
- `S | None` uses an unboxed nullable pointer (8B native, 4B wasm32) with existing `is None` / `is not None` narrowing (`docs/DESIGN.md` §3.8, §3.10).
- Zero-field structs (`struct Marker {}`) allocate `size.max(1)` bytes so distinct instances never compare equal under `is`.
- Keyword-only constructors evaluate arguments in source order followed by compile-time constant defaults.

#### 4.5.2 `impl` target validation and `Self` binding

- `impl` targets must name a user-defined `struct` in the current module (retroactive impls on built-ins such as `impl Shape for int { ... }` remain rejected).
- A non-generic `struct S` requires zero `impl` generic parameters and zero target type arguments.
- A generic `struct S<T1, ..., Tn>` requires `impl<A1, ..., An> ... S<A1, ..., An>` applying those exact parameters in positional order, with matching trait bounds on each corresponding parameter. If an `impl` omits a bound declared on its `struct`, the diagnostic places its **primary label on the `impl` header** and a **secondary label on the `struct` header**. Specialized impls (`impl Stack<int> { ... }`) and conditional impls with extra bounds beyond `struct S` (`impl<T: Eq> Eq for Box<T> { ... }`) are out of scope for RFC-0001 and rejected with a dedicated diagnostic.
- **`Self` binding**: Inside `impl` blocks, `Self` binds to the target struct in type positions and—**new in this RFC**—in expression positions for construction (`Self(...)`) and associated calls (`Self.origin()`). Inside `trait` default bodies, `Self` remains an opaque type (`Self(...)` is rejected). Outside `impl` or `trait`, `Self` is out of scope and cannot be declared as a user identifier.

#### 4.5.3 Methods, associated functions, and member namespaces

- Inherent `impl S { ... }` blocks may declare instance methods (first parameter is untyped `self`) and associated functions (no `self`, all parameters typed). `self` in any non-first position and generic methods (`fn f<U>`) remain errors.
- **Calling rules**:
  - Instance methods must be called on values (`p.dist()`); `Point.dist(p)` is an error (`help: call 'p.dist()' on an instance`).
  - Associated functions must be called on types (`Point.origin()`, `Stack<int>.empty()`, or `let s: Stack<int> = Stack.empty()` via first-order matching against arguments or expected return type; if neither constrains a type parameter, e.g., `let s = Stack.empty()`, inference fails and requests a type annotation or explicit `Stack<int>.empty()`). Calling an associated function on an instance (`p.origin()`) is an error.
  - Using a struct name as a bare value (`let x = Point`) continues to be a compile-time error, whose diagnostic **becomes** `struct 'Point' is a type, not a value` (replacing today's `cannot find value 'Point' in this scope`).
- **Member namespace uniqueness (including unoverridden trait defaults)**:
  - All fields, inherent methods, associated functions, `@derive` methods, explicit trait methods, and **unoverridden default trait methods** of a struct `S` share one flat member namespace and must have distinct names.
  - This intentionally changes `docs/DESIGN.md` §3.11's silent-skip behavior (`expand_trait_defaults` previously skipped copying a default method if a same-named method already existed). Concrete conflict cases:
    - Defining `fn describe(self) -> str` in `impl S { ... }` while also writing `impl Shape for S {}` (which adopts `Shape`'s default `describe`) is a compile-time error (`help: move 'describe' into 'impl Shape for S { ... }' to override the default`).
    - Implementing two traits `A` and `B` that both define a default (or required) method `label` on the same struct `S` is a compile-time error.
  - Multiple inherent `impl S { ... }` blocks in the same module are allowed and merged before uniqueness checks.

#### 4.5.4 Trait implementation (`impl Trait for S { ... }`) rules

- `Trait` must resolve to a user trait or built-in trait (`Eq`, `Ord`, `Hash`, `Repr`, `Add`, `Sub`, `Mul`, `Div`, `FloorDiv`, `Mod`, `Neg`).
- Duplicate `impl Trait for S` blocks for the same `(Trait, S)` are errors.
- Every `fn` in `impl Trait for S` must take `self` as its first parameter, name a method declared on `Trait` (unknown names error immediately), and match the trait signature after substituting `Self -> S` (parameter names and defaults are not compared).
- All required methods of `Trait` must be present; unoverridden default methods are expanded into `S` subject to §4.5.3 uniqueness.
- **Prerequisite rule**: Implementing `Ord` or `Hash` (whether via `impl` or `@derive`) requires `S` to implement `Eq` (via either `@derive(Eq)` or `impl Eq for S`).

#### 4.5.5 `@derive(...)` rules

- Only `Eq`, `Ord`, `Hash`, and `Repr` are derivable; any other trait or unknown name errors and directs the author to `impl Trait for S { ... }`.
- Duplicate entries in `@derive(Eq, Eq)` are errors.
- **Mutual exclusion**: `@derive(T)` conflicts with `impl T for S` and with an inherent definition of `T`'s dunder method (e.g., `@derive(Eq)` + inherent `fn __eq__`).
- Prerequisites follow §4.5.4 (`Ord`/`Hash` require `Eq`; mixing derived and manual `Eq`/`Hash` leaves `a == b => hash(a) == hash(b)` to the programmer).
- Synthesized semantics, concrete-type operator resolution (both inherent and trait dunders work on concrete values; generic bounds and `dict`/`set` keys require nominal `@derive` or `impl Trait for S`), container `is` short-circuiting, and rejection of `__ne__` and reflected operators remain identical to `docs/DESIGN.md` §3.11.

#### 4.5.6 Checked vs. template generics

Unchanged from `docs/DESIGN.md` §3.9 and §3.11: generic items with at least one bound are checked once at definition with opaque parameters; unbounded generic items use template monomorphization. Internal `sema` types (`Type::Class`, `ClassId`, `ClassInfo`, `ClassTemplate`, `ClassEntry`) rename to `Struct*`, and user-facing diagnostics refer to `"struct"`.

### 4.6 Codegen, WebAssembly, runtime, and ABI impact

- **C Runtime ABI (`crates/runtime`)**: Zero breaking changes. Only the internal constant `KEY_CLASS = 5` in `crates/runtime/src/dict.rs` renames to `KEY_STRUCT = 5`.
- **Symbol mangling**: Existing `ty_method_<Type>.<method>` (with `.L`/`.G`/`.C`/`.U` generic escaping) needs no change and covers associated functions without collision (`ty_method_Point.origin`, `ty_method_Stack.Lint.G.empty`).
- **LLVM IR & WebAssembly**: Allocation (`ty_alloc` / `ty_alloc_atomic`), 1-byte minimum size, field offsets, and null-pointer `S | None` layouts are unchanged. Internal LLVM names (`%C.<idx>` -> `%S.<idx>`, `!"class.field"` -> `!"struct.field"`) and snapshot fixtures update accordingly.
- **Missing-key panic fallback**: Both `crates/codegen/src/emit/dict.rs` and `crates/codegen-wasm/src/emit/dict.rs` keep `<Name object>` for keys lacking `__repr__` and must stay byte-for-byte identical.

**Implementation note.** The implementation deliberately did not carry out the three internal renames listed above: the LLVM struct type names stay `%C.<idx>`, the TBAA type descriptor stays `!"class.field"`, and the runtime's dict key kind stays `KEY_CLASS = 5`. None of them is visible to a Typhoon program. Keeping the two LLVM names leaves the IR of every existing program byte-for-byte identical, which is how the migration from `class` to `struct` was verified; `KEY_CLASS` only names the descriptor kind that the generated code passes as the integer `5`, so renaming it would change nothing a program can observe. `docs/DESIGN.md` §3.11 records the same decision.

### 4.7 Tooling and migration principles

- **Web playground**: Register `struct`, `trait`, `impl`, and `@derive` in the custom brace-aware tokenizer/indenter introduced by `RFC-0002` in `web/main.js`, and verify `web/build.sh`.
- **Sequencing with `RFC-0002` / `RFC-0003` and atomic migration**: `RFC-0002` (Accepted, [#54](https://github.com/Kilerd/typhoon/pull/54)) lands brace-delimited blocks first; `RFC-0001` then migrates the compiler crates, snapshots, `.ty` golden tests, examples, benchmarks, playground, and documentation from `class` to `struct` + `impl` + `@derive` in one atomic PR. Examples in §3 use `let` / `let mut` per Accepted `RFC-0003` (`Explicit Variable Bindings`, [#57](https://github.com/Kilerd/typhoon/pull/57)) and have been calibrated to its binding-level immutability (Option M1).
- **Verification gate**: Full CI (native + wasmtime differential tests), playground build, and all 8 Go-comparison benchmarks (`bench/run.sh`) must pass with zero performance regression.

### 4.8 Superseded decisions in `docs/DESIGN.md`

This RFC supersedes the `2026-10-12` decision in `docs/DESIGN.md` §3.11 to model trait conformance syntax on Mojo ("another Python-flavored, high-performance language with nominal traits", using parenthesized trait lists `class C(T1, T2):` and in-body methods). Moving Typhoon to a `struct`-first, brace-delimited model makes that syntax a poor fit: parentheses still read like Python inheritance, derivation and manual implementation are conflated (allowing silent typo fallback), and standalone `impl` blocks give associated functions and future conditional/cross-module trait impls a clean syntactic home.

Upon acceptance, a full repository sweep will update every `class` reference across documentation—including, but not limited to:

- **`docs/DESIGN.md` §1.2**: Replace `class` with `struct` in the language overview.
- **`docs/DESIGN.md` §3.3** and **`crates/parser/src/items.rs:58`**: Update allowed top-level declarations (`fn`, `struct`, `impl`, `trait`, constants; remove `class`) and the top-level diagnostic hint (`only 'fn', 'struct', 'impl', 'trait' and constant declarations may appear here`).
- **`docs/DESIGN.md` §3.7**: Update f-string container prose ("classes in containers" -> "structs in containers").
- **`docs/DESIGN.md` §3.8**: Replace `class` specification with `struct` + `impl` + associated functions.
- **`docs/DESIGN.md` §3.9**: Update the `Stack<T>` generic example to `struct` + `impl<T>`.
- **`docs/DESIGN.md` §3.10**: Update `T | None` reference-type wording, `dict`/`set` struct-key rules, and `<Point object>` fallback note.
- **`docs/DESIGN.md` §3.11**: Replace Mojo-style parenthesized trait lists, in-body trait methods, and silent default-method skipping with `@derive(...)`, `impl Trait for S { ... }`, and §4.5.3 uniqueness.
- **`docs/DESIGN.md` §4.2, §4.5, §4.6, §8**: Update the value/reference table, name-mangling wording, print/repr wording, and M2 roadmap references from `class` to `struct`.
- **`README.md` and `bench/README.md`**: Update overview text, examples, and benchmark notes to `struct`.

### 4.9 Interactions with future RFCs

- **Variable bindings and mutability (`RFC-0003`, Accepted [#57](https://github.com/Kilerd/typhoon/pull/57))**: An immutable `let` binding freezes only the reference to a heap-allocated `struct`, so direct field mutation (for example, writing `p.x = 3.0` after `let p = Point(x=1.0, y=2.0)`) and calling field-mutating methods do not require `let mut`; methods keep plain `self`, and `mut self` is not introduced (`RFC-0003` §4.3, Option M1).
- **Error handling (`RFC-0004`, `docs/DESIGN.md` §3.10, §9.2)**: Without class inheritance, future error handling cannot rely on subclass hierarchies (`except BaseError`); it will instead match concrete `struct` error types, an error `enum`, or a `Result<T, E>` / trait-based design.
- **Modules, visibility, and orphan rules (`RFC-0005`)**: This RFC scopes `impl` targets to the current module; `RFC-0005` will define field/constructor visibility (e.g., private fields vs. public associated constructors) and coherence/orphan rules for cross-module `impl Trait for S`.
  *Update (`RFC-0005`, Accepted, [#60](https://github.com/Kilerd/typhoon/pull/60))*: §4.2 and §4.3 #2 (`assoc_call` on a bare identifier) and §4.3 #1 (`impl` headers) extend to dotted paths, §4.3 #3's `sync_to_item` anchors gain `Pub`, `Import`, and `From`, and §4.4's single-`Ident` names become `Path`s. The requirement of §4.5.2 that `impl` targets be structs of the current module now applies to inherent impls only; trait impls follow the orphan rule (`RFC-0005` §4.5 #2). Fields take the visibility of their struct. The statement of §4.6 that symbol mangling needs no change holds for the entry module only: items of other modules get `$`-qualified symbols (`RFC-0005` §4.6 #3).
- **`enum` / sum types and `match` (`docs/DESIGN.md` §9.7)**: `struct` covers product types only; a future sum-type / pattern-matching RFC can attach `impl` and `@derive` to `enum` types cleanly without disturbing `struct`.
- **Opt-in value structs (`@value struct`)**: Per §6.3 Option C, a dedicated follow-up RFC will define opt-in by-value structs (contiguous `list<Point>` storage and copy/mutation rules) without breaking default reference `struct` semantics.
- **Trait objects**: Static dispatch remains the only dispatch mechanism here; `impl Trait for S { ... }` stays forward-compatible if vtable-based trait objects are added later.

### 4.10 Dependencies on `RFC-0002` and `RFC-0003`

This RFC builds on four contracts satisfied by **Accepted `RFC-0002`** ([Brace-Delimited Blocks](0002-brace-delimited-blocks.md), [#54](https://github.com/Kilerd/typhoon/pull/54)) and aligns with **Accepted `RFC-0003`** (`Explicit Variable Bindings`, [#57](https://github.com/Kilerd/typhoon/pull/57)):

1. **Declaration-block `NEWLINE` preservation (`RFC-0002`, satisfied)**: `struct`, `impl`, and `trait` `{ ... }` bodies are parsed as declaration blocks (resetting `expr_delim_depth = 0`) so `NEWLINE` tokens remain visible inside them—required by newline-separated `struct` fields, `NEWLINE+` method separators in `impl`/`trait` bodies, required `trait_method` termination, and `sync_to_item` line-start recovery. Only expression-level `{ ... }` (`dict`/`set` literals and comprehensions) and parenthesized/bracketed constructs (including `@derive(...)`) ignore interior `NEWLINE`s.
2. **Expression-statement call whitelist (`RFC-0002`, satisfied)**: `ExprKind::AssocCall` (§4.4) is accepted alongside `ExprKind::Call` in `RFC-0002`'s expression-statement call check, so standalone associated calls such as `Registry<int>.reset()` do not trigger `"value is not used"`.
3. **Accepted `RFC-0002` companion choices (satisfied)**: All examples, empty `{}` bodies, `expect_lbrace` colon-header diagnostics, and playground tokenizer hooks in this RFC match `RFC-0002`'s accepted choices (`else if` replacing `elif` and `{}` replacing `pass`, with `elif`/`pass` kept as rejected reserved tokens; no semicolons).
4. **Acceptance ordering (`RFC-0002`, satisfied)**: `RFC-0002` reached `Accepted` in [#54](https://github.com/Kilerd/typhoon/pull/54) prior to `RFC-0001`'s acceptance.
5. **Alignment with `RFC-0003` (`Explicit Variable Bindings`, Accepted, satisfied)**: Examples in §3 use `let` / `let mut` local bindings as specified by `RFC-0003`. Mutability rules for `let` bindings on `struct` fields and method receivers are governed by `RFC-0003` (§4.9), and the examples in §3 have been calibrated to its binding-level immutability: bindings that are never reassigned use `let`.

## 5. Drawbacks

1. **One-time migration churn**: Rewriting `class` declarations, in-body methods, and parenthesized trait lists across the compiler, golden suite, and docs is more invasive than a pure keyword rename.
2. **Behavior spread across multiple blocks**: Splitting `struct S { ... }`, `impl S { ... }`, and `impl Trait for S { ... }` scatters a single type's definition across multiple top-level blocks, making small types less compact to read than Python classes or an in-body method style.
3. **Reference-semantic `struct` layout and GC cost**: Unlike Go's default by-value `struct` (where `[]Point` is contiguous inline memory), Typhoon's `list<Point>` is an array of heap pointers: each element is separately allocated on the GC heap, iteration incurs pointer chasing, and the GC must trace pointer arrays. Planned M5 escape analysis only stack-allocates non-escaping locals and **cannot** eliminate heap allocations for structs stored inside containers (`list`, `dict`, `set`) or embedded as fields of other heap structs. This cost is mitigated—not eliminated in RFC-0001—by the committed follow-up RFC for opt-in value structs (§6.3 Option C). It also differs from Rust/Swift/C# value-`struct` expectations.
4. **No `mut self` / immutability boundary in this RFC**: Because this RFC does not introduce borrow or receiver-mutability syntax (`docs/DESIGN.md` §5.3), any method taking `self` may currently mutate fields, and mutating a struct already stored as a `dict` key remains a runtime logic error (memory-safe, like Python/Java). Accepted `RFC-0003` keeps this boundary: `let` / `let mut` constrain only rebinding, not field mutation, and no `mut self` receiver is introduced (§4.9).
5. **No multi-trait same-method-name disambiguation**: Because all methods on a struct share one flat namespace (§4.5.3) with no qualified-call syntax, a struct cannot implement two traits that declare a method with the same name.
6. **Deferred `impl` capabilities**: Conditional generic impls, specialized impls, and retroactive impls are deferred to later RFCs.

## 6. Alternatives

### 6.1 Fate of the `class` keyword

- **Option A (Selected direction): Remove `class` from declaration syntax with a targeted migration diagnostic** (mirroring `def` -> `fn`). Zero external users exist; an atomic migration avoids split docs, diagnostics, and highlighting.
- **Option B: Keep `class` temporarily as a deprecated alias for `struct`**. Adds dual-syntax parser and test maintenance with no compatibility payoff before a public release.

### 6.2 Method organization

- **Option A (Selected direction): Pure-data `struct` + standalone `impl S { ... }` and `impl Trait for S { ... }` blocks**. Keeps record layout uncluttered, cleanly separates inherent APIs from trait implementations, catches misspelled trait methods, aligns with Rust's structural model, and provides a single uniform `impl` construct for future conditional impls and module coherence. Trade-off: a type's definition spans multiple blocks (§5 #2).
- **Option B: Keep methods inside `struct` bodies** (paired with `@derive(...)` for derivation and `self`-less `fn` inside `struct` for associated functions). *Strengths*: Compact single-block readability for small types and smallest migration diff; `@derive(...)` alone already fixes the typo-to-derive bug, and `self`-less `fn` can work in-body. *Trade-offs*: Data layout and behavior remain coupled in long blocks, methods belonging to different traits are interleaved with inherent methods without explicit grouping, and there is no standalone `impl` header for future conditional generic impls or cross-module trait conformance.
- **Option C (Hybrid): Inherent methods and associated functions inside `struct` body + `@derive(...)` + standalone `impl Trait for S { ... }` blocks**. *Strengths*: Preserves single-block reading for a type's core data and inherent API while gaining explicit trait grouping, compile-time typo catching on trait methods, and a path to future conditional and cross-module trait impls. *Trade-offs*: Splits method declaration syntax across two locations (in-body for inherent, `impl` for traits) and still interleaves record fields with inherent method bodies.

### 6.3 Default `struct` memory semantics

- **Option A: Retain GC heap reference semantics permanently (plus M5 escape analysis for non-escaping locals)**. Keeps self-recursive structs (`Node`) trivial with 16B layout (`binary_trees` ~1.06x Go), preserves zero-tag 8B/4B `S | None`, allows in-place `self.x = ...` and `xs[0].x = ...` without `&mut self` or lvalue projection (`docs/DESIGN.md` §5.3), keeps `is` and pointer-width `dict` keys intact, and avoids GC scanning on scalar structs via `ty_alloc_atomic`. Trade-off: provides no path to contiguous `list<Point>` value arrays (§5 #3).
- **Option B: Default by-value copy semantics + explicit heap indirection (`Box<T>` / `ref T`)**. *Strengths*: Matches Go's default value `struct` model—`list<Point>` (like Go's `[]Point`) stores structs contiguously inline for cache locality, zero per-element heap allocation, and zero GC scanning, and embedded structs flatten without pointer indirection. *Trade-offs*: Self-recursive structs require cycle checking plus `Box<T>` syntax and dereferencing; `S | None` loses the null-pointer niche and bloats into `{ i8, %S }`; field mutation (`self.last = ...`, `xs[0].x = 1`) silently mutates copies unless `&mut self` and lvalue index projection are added (conflicting with `docs/DESIGN.md` §5.3); `is` disappears on structs and `dict.rs` needs variable-width keys; `binary_trees` still allocates 202M boxed nodes.
- **Option C (Selected direction): Keep GC heap reference semantics as the default in RFC-0001, and commit to a dedicated follow-up RFC for opt-in value structs (e.g., `@value struct Point { ... }`)**. Preserves ergonomic default reference semantics, zero-ceremony recursion, and unchanged RFC-0001 implementation scope today, while explicitly committing to a future opt-in value-struct mechanism (potentially unified with `tuple`'s by-value ABI) for Go-parity contiguous `list<Point>` layouts once value mutation and copy semantics are designed carefully.

### 6.4 Trait conformance and derive syntax

- **Option A (Selected direction): `@derive(Eq, Ord, Hash, Repr)` + `impl Trait for S { ... }`**. Separates compiler synthesis from manual conformance, removes Python inheritance confusion, eliminates silent typo-to-derive fallback, and fits Python-style `@` attribute syntax.
- **Option B: Keep parenthesized trait list `struct Point(Eq, Shape) { ... }`**. Retains inheritance confusion and the silent typo-to-derive bug.
- **Option C: Rust-style `#[derive(...)]`**. Lexically impossible because `#` introduces line comments in Typhoon (`docs/DESIGN.md` §3.1).

### 6.5 Memory management model boundary

This RFC keeps Boehm GC and the M5 escape-analysis / GC-study roadmap (`docs/DESIGN.md` §5). Replacing GC with Rust-style ownership and lifetimes is a separate architectural decision that belongs in a dedicated future Memory Management RFC if ever pursued.

## 7. Unresolved questions

All design questions for `RFC-0001` have been resolved upon acceptance (§8):

- **Core design choices**: §6.1 Option A (remove `class` with migration diagnostic), §6.2 Option A (pure-data `struct` + standalone `impl` blocks), §6.3 Option C (GC heap reference default + committed follow-up RFC for opt-in `@value struct`), §6.4 Option A (`@derive(...)` + `impl Trait for S { ... }`), and brace-delimited syntax aligned with Accepted `RFC-0002` ([#54](https://github.com/Kilerd/typhoon/pull/54)).
- **Minor details**: Keep `<Name object>` as the missing-key fallback when a struct lacks `__repr__` across both native and wasm backends (§4.6), and allow multiple inherent `impl S { ... }` blocks per struct in the same module (§4.5.3).

Cross-RFC follow-ups remain out of scope for `RFC-0001` and are tracked in their own RFCs: variable-binding / receiver mutability (`RFC-0003`, §4.9) and opt-in value structs (`@value struct`, §6.3 Option C).

## 8. Decision record

| Field | Value |
|---|---|
| **Date** | 2026-12-11 |
| **Status** | Accepted |
| **Outcome** | Accepted with all recommended options: (1) remove `class` with a targeted migration diagnostic (§6.1 Option A); (2) pure-data `struct` with standalone `impl S { ... }` and `impl Trait for S { ... }` blocks (§6.2 Option A); (3) retain GC heap reference semantics as the default in `RFC-0001` with a committed follow-up RFC for opt-in value structs such as `@value struct` (§6.3 Option C); (4) `@derive(Eq, Ord, Hash, Repr)` replacing parenthesized trait lists, paired with `impl Trait for S { ... }` (§6.4 Option A); (5) full brace-delimited syntax aligned with Accepted `RFC-0002` ([#54](https://github.com/Kilerd/typhoon/pull/54)); (6) keep `<Name object>` for missing-key fallback without `__repr__` across both backends (§4.6) and allow multiple inherent `impl S { ... }` blocks per struct in the same module (§4.5.3). |
| **Decision rationale** | The project maintainer approved the full `RFC-0001` design and both minor details as recommended, confirming Typhoon's `struct`-over-`class` data model, standalone `impl` blocks, explicit `@derive(...)`, brace-delimited syntax aligned with `RFC-0002`, and GC heap reference semantics as the default alongside a committed follow-up RFC for opt-in value structs to support contiguous container layouts. |
