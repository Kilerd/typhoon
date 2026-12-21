# RFC-0003: Explicit Variable Bindings (`let` and `let mut`)

- **RFC Number**: 0003
- **Title**: Explicit Variable Bindings (`let` and `let mut`)
- **Status**: Accepted
- **Start Date**: 2026-12-11
- **Decision Date**: 2026-12-11
- **Depends on**: RFC-0002 (Accepted, [#54](https://github.com/Kilerd/typhoon/pull/54)), RFC-0001 (Accepted, [#55](https://github.com/Kilerd/typhoon/pull/55))
- **Tracking**: [#57](https://github.com/Kilerd/typhoon/pull/57)

## 1. Summary

This RFC replaces Typhoon's Python-style implicit declare-on-first-assignment variables with explicit `let` and `let mut` declarations, lexical block scoping, Rust-style shadowing, and explicit top-level `const` declarations:

1. **Explicit local bindings**: Every local variable is introduced with `let` (immutable by default) or `let mut` (rebindable), with optional type annotation (`let x = 1`, `let x: float = 2.0`, `let mut total = 0`). Bare assignment (`x = 1`) only updates an already-declared variable and rejects undeclared names at compile time.
2. **Lexical block scope, shadowing, and deferred initialization**: Every `{ ... }` block (`fn`, `if`/`else`, `while`, `for`) opens a lexical scope. New `let` bindings may shadow earlier bindings in the same or enclosing scopes, and deferred `let [mut] x: T` declarations are verified by single-assignment definite-assignment analysis.
3. **Honest shallow binding-level immutability**: `let` freezes the variable's binding slot and everything stored inline in it—scalars (including fixed-width numerics), immutable `str`, `T | None` slots, `tuple` structure, and the direct fields of future inline `@value struct`s. For default GC heap references (`struct`, `list`, `dict`, `set`), `let` fixes which object the variable refers to but does not freeze that object: in-place mutation remains allowed, whether the object is reached directly or through a tuple element or struct field.
4. **Consistent binding syntax across constructs**: Tuple destructuring uses `let (a, mut b) = pair` while simultaneous reassignment keeps `a, b = b, a`; `for [mut] x in xs` and `fn f([mut] x: T)` default to immutable bindings; comprehension variables are immutable; top-level constants adopt `const NAME: T = expr` while top-level `let`/`let mut` remain forbidden. Companion design axes are evaluated in §6, and the accepted choices are recorded in §8.

## 2. Motivation

Typhoon combines Python-like readability with Rust-like strong static typing, a `struct`-oriented data model, fast AOT compilation to a single native binary, and Go-competitive single-threaded performance.

With brace-delimited blocks (`RFC-0002`) and `struct`/`impl` (`RFC-0001`) establishing Typhoon's core visual grammar, retaining Python's implicit variable model (`docs/DESIGN.md` §3.4) creates three concrete problems:

1. **Silent typo-declarations**: When first assignment implicitly creates a variable, misspelling a local name on the left-hand side (`totla = total + x`) silently declares a fresh variable instead of failing to compile. Requiring `let` turns every assignment typo into an immediate compile error.
2. **Hidden mutability intent**: In typical Typhoon programs, the majority of local bindings are assigned once and never rebound. Making `let` immutable by default and marking rebindable state explicitly with `let mut` clarifies control flow at a glance without giving up local type inference or semicolon-free ergonomics.
3. **Scope mismatch with `{ ... }` blocks**: Under function-level scoping, `for i in range(n) { ... }` leaks `i` past the closing `}` in a half-initialized state, sibling `if`/`for` blocks collide whenever they reuse a short name like `tmp` or `x` with different types, and sequential same-type `for` loops silently share one function-level slot. Pairing `{ ... }` with `let` aligns scope lifetime directly with block structure and unlocks ergonomic Rust-style shadowing (freezing mutable accumulators after setup, type-transforming pipelines, and locking narrowed `T | None` values to concrete `T`).

## 3. Guide-level explanation

All examples below use `RFC-0002` brace-delimited blocks (`{ ... }`, `else if`, no semicolons, no `pass`) and `RFC-0001` `struct`/`impl`/`@derive` syntax, following the recommended options detailed in §4.

### 3.1 `let`, `let mut`, explicit annotations, and immutability checks

`let` introduces an immutable binding; `let mut` allows reassignment. Types are inferred from the initializer or supplied explicitly with `: T` (needed for empty container literals such as `[]` or `{}`):

```typhoon
fn main() {
    let base = 10                   # immutable; inferred as int
    let scale: float = 2.5          # immutable with explicit type
    let mut total = 0               # mutable; can be reassigned

    total = total + base
    total = total + 5
    # base = 20                     # error: cannot assign twice to immutable variable `base`
    # count = 1                     # error: cannot assign to undeclared variable `count`

    let empty: list<int> = []       # annotation supplies element type for empty literal
    print(base, scale, total, empty)
}
```

Expected output:

```text
10 2.5 15 []
```

### 3.2 Lexical block scope, Rust-style shadowing, and `T | None` narrowing

Every `{ ... }` block creates a lexical scope; bindings introduced inside it do not leak past `}`. A new `let` may shadow a previous binding in the same or an enclosing scope—changing its type or freezing its mutability—with the right-hand side always evaluated in the outer/previous scope first. Shadowing also pairs naturally with flow-sensitive `T | None` narrowing to lock a narrowed value into a concrete non-optional `T`:

```typhoon
fn find_index(xs: list<int>, target: int) -> int | None {
    for i in range(len(xs)) {
        if xs[i] == target {
            return i
        }
    }
    return None
}

fn describe_hit(xs: list<int>, target: int) -> str {
    let hit = find_index(xs, target)
    if hit is None {
        return "missing"
    }
    let mut hit = hit               # RHS reads narrowed `int`; new `hit` has static type `int`
    while hit < 5 {
        hit = hit + 1               # valid `int` update; never reverts to `int | None`
    }
    return f"bumped={hit}"
}

fn main() {
    let outer = "outer"
    if len(outer) > 0 {
        let outer = 42              # shadows `outer` inside this block only
        print(outer)
    }
    print(outer)                    # outer binding is restored

    # Same-block shadowing: transform types and freeze mutability
    let raw = "  typhoon  "
    let raw = raw.strip()
    let raw = len(raw)

    let mut acc = 1
    acc = acc + 2
    let acc = acc                   # frozen via shadowing
    # acc = 4                       # error: cannot assign twice to immutable variable `acc`

    print(raw, acc, describe_hit([10, 20, 30], 20), describe_hit([10, 20], 99))
}
```

Expected output:

```text
42
outer
7 3 bumped=5 missing
```

### 3.3 Deferred initialization with definite single-assignment

> **Note**: [RFC-0015](0015-semicolons-and-block-values.md) adds `if` expressions in whole-statement positions (§4.6 there), so `let v = if c { a } else { b };` is the shorter form of the example below; deferred initialization is kept as a feature and lowers to the same kinds of statements (RFC-0015 §4.1, §4.11 #2). Statements now end with `;`, which the examples of this RFC predate.

Because Typhoon's `if` is a statement rather than an expression, an annotated local may omit its initializer (`let v: T`) and receive its value across mutually exclusive branches. The compiler proves that every path reaching a read initializes `v`, and for immutable `let` proves that `v` is initialized at most once:

```typhoon
@derive(Repr)
struct Point {
    x: float
    y: float
}

fn choose_origin(centered: bool) -> Point {
    let origin: Point               # immutable, initialized once on every path
    if centered {
        origin = Point(x=0.0, y=0.0)
    } else {
        origin = Point(x=1.0, y=1.0)
    }
    # origin = Point(x=2.0, y=2.0)  # error: cannot assign twice to immutable variable `origin`
    return origin
}

fn main() {
    print(choose_origin(True))
    print(choose_origin(False))
}
```

Expected output:

```text
Point(x=0.0, y=0.0)
Point(x=1.0, y=1.0)
```

Reading `origin` before all paths assign it, assigning an outer immutable `let` inside a loop, or assigning it again after a branch that may already have initialized it are all compile-time errors.

### 3.4 Binding immutability across value types and GC heap references

`let` freezes the variable's **binding slot** (shallow immutability). For scalars (`int`, `float`, `bool`, fixed-width numerics), immutable `str`, and the inline structure of `tuple` and `T | None`, `let` prevents replacing the slot or its inline components. For default GC heap reference types (`struct`, `list`, `dict`, `set`), `let` guarantees that the binding always refers to the same heap object (rebinding is rejected), while still allowing in-place mutation of that heap object's contents—including when reached through a `tuple` element or `struct` field:

```typhoon
@derive(Repr)
struct Point {
    x: float
    y: float
}

impl Point {
    fn translate(self, dx: float, dy: float) {
        self.x = self.x + dx
        self.y = self.y + dy
    }
}

fn main() {
    # Value types and immutable `str`: `let` freezes the slot and inline structure
    let pair = (1, "ok")
    let name = "typhoon"
    # pair = (2, "no")              # error: cannot assign twice to immutable variable `pair`
    # pair[0] = 2                   # error: tuples are immutable values
    # name[0] = "T"                 # error: `str` is immutable

    # GC heap references: `let` freezes the binding, not the referenced heap object
    let p = Point(x=1.0, y=2.0)
    p.x = 3.0
    p.translate(1.0, 2.0)
    # p = Point(x=0.0, y=0.0)       # error: cannot assign twice to immutable variable `p`

    let xs = [1, 2]
    xs.append(3)
    xs[0] = 10
    # xs = [9]                      # error: cannot assign twice to immutable variable `xs`

    let counts: dict<str, int> = {"a": 1}
    counts["b"] = 2

    print(pair, name, p, xs, counts)
}
```

Expected output:

```text
(1, "ok") typhoon Point(x=4.0, y=4.0) [10, 2, 3] {"a": 1, "b": 2}
```

When a future RFC introduces opt-in inline value structs (`@value struct`, planned by `RFC-0001`), their direct inline fields will live inside the variable's slot—so the same shallow binding-slot rule will forbid mutating direct fields of a `@value struct` through an immutable `let` binding (while any GC heap objects referenced by those fields remain mutable), mirroring Swift's `struct` vs. `class` model.

### 3.5 Tuple destructuring declarations and simultaneous reassignment

Declaring new bindings from a tuple uses parenthesized `let (a, mut b) = ...` with per-element `mut` modifiers, optional whole-tuple annotation, and multi-line layout. Updating existing `let mut` variables or indexed elements keeps Python's simultaneous assignment `a, b = b, a`:

```typhoon
fn divmod(n: int, d: int) -> tuple<int, int> {
    return n // d, n % d
}

fn main() {
    let (quot, mut rem) = divmod(17, 5)
    rem = rem + 1
    let (
        tag,
        code,
    ): tuple<str, int> = ("ok", 200)
    let (only,) = (99,)

    let mut lo = 10
    let mut hi = 3
    if lo > hi {
        lo, hi = hi, lo             # simultaneous swap of existing `let mut` locals
    }
    let xs = [1, 2]
    xs[0], xs[1] = xs[1], xs[0]     # list element swap remains valid

    print(quot, rem, tag, code, only, lo, hi, xs)
}
```

Expected output:

```text
3 3 ok 200 99 3 10 [2, 1]
```

### 3.6 `for` loop bindings and comprehensions

A `for` loop introduces a fresh immutable binding scoped strictly to the loop body, allowing sibling loops to reuse `i` cleanly; `for mut x in xs` opts into rebinding inside the body. Comprehension variables remain immutable and scoped strictly to the comprehension:

```typhoon
fn main() {
    let mut sum = 0
    for i in range(4) {             # `i` is immutable and scoped to this loop
        sum = sum + i
    }
    for i in range(2) {             # sibling loop cleanly reuses `i`
        sum = sum + i * 10
    }

    let adjusted: list<int> = []
    for mut v in [1, 2, 3] {        # opt-in mutable loop variable
        v = v * 2
        adjusted.append(v)
    }

    let i = 100                     # unaffected by earlier `for i` loops
    let squares = [i * i for i in range(1, 4)]  # comprehension `i` is immutable and local
    print(sum, adjusted, i, squares)
}
```

Expected output:

```text
16 [2, 4, 6] 100 [1, 4, 9]
```

### 3.7 Function parameters and top-level `const`

Function parameters default to immutable local bindings; prefixing a parameter with `mut` permits rebinding it inside the function body without changing the external function or `trait` signature. Module-level constants use `const NAME: T = expr` (mutable top-level `let`/`let mut` globals remain forbidden):

```typhoon
const TAX_RATE: float = 0.1
const MAX_STEPS: int = 3

fn countdown_sum(mut n: int) -> int {
    let mut acc = 0
    while n > 0 {
        acc = acc + n
        n = n - 1                   # `mut` allows rebinding local parameter `n`
    }
    return acc
}

fn with_tax(price: float) -> float {
    # price = 0.0                   # error: cannot assign to immutable parameter `price`
    return price * (1.0 + TAX_RATE)
}

fn main() {
    print(countdown_sum(MAX_STEPS), f"{with_tax(20.0):.2f}")
}
```

Expected output:

```text
6 22.00
```

## 4. Reference-level design

> This section specifies the **recommended** option for each design axis in §6–§7.

### 4.1 Lexical changes and exact EBNF

1. **New keywords (`crates/lexer`)**: Add `TokenKind::Let` (`"let"`), `TokenKind::Mut` (`"mut"`), and `TokenKind::Const` (`"const"`). None conflict with existing identifiers across the repository.
2. **Grammar (EBNF)**: Aligned verbatim with `RFC-0002` (`module`, `block`) and `RFC-0001` (`item`):

```ebnf
module        ::= NEWLINE* (item (NEWLINE+ item)* NEWLINE*)? EOF
item          ::= fn_decl | struct_decl | impl_decl | trait_decl | const_decl
const_decl    ::= 'const' IDENT ':' type_expr '=' expr

block         ::= '{' NEWLINE* (stmt (NEWLINE+ stmt)* NEWLINE*)? '}'
let_stmt      ::= 'let' let_binding (':' type_expr)? ('=' expr_or_tuple)?
let_binding   ::= 'mut'? IDENT
                | '(' let_elem (',' let_elem)+ ','? ')'
                | '(' let_elem ',' ')'
let_elem      ::= 'mut'? IDENT
expr_or_tuple ::= expr (',' expr)* ','?

for_stmt      ::= 'for' 'mut'? IDENT 'in' expr block
param         ::= 'self' | 'mut'? IDENT ':' type_expr ('=' expr)?
```

3. **Grammar constraints and delimiter handling**:
   - **Initializer requirement**: A single-identifier `let_stmt` must provide at least one of `: type_expr` or `= expr_or_tuple` (bare `let x` or `let mut x` is rejected). A tuple `let_binding` **must** provide `= expr_or_tuple` (deferred initialization is not supported for destructuring patterns).
   - **Tuple pattern rules**: A parenthesized `let_binding` requires at least one `,` (supporting 1-tuples via `let (only,) = one` and optional trailing commas); an optional `: type_expr` must resolve to a `tuple<...>` of matching arity and propagates as the bidirectional type hint for the initializer (so `let (xs, n): tuple<list<int>, int> = ([], 0)` infers `[]` cleanly). Duplicate binding names in the same tuple pattern (`let (x, x) = pair`) are compile-time errors; nested tuple patterns and wildcard `_` discard patterns are deferred to a future pattern-matching RFC.
   - **Line continuations (`expr_delim_depth`)**: Entering `(` in a tuple `let_binding` increments `Parser::expr_delim_depth` (`RFC-0002` §4.2) and decrements it on `)` (or unexpected `}` recovery), so multi-line destructuring `let (\n a,\n mut b,\n) = pair` ignores interior `NEWLINE` tokens cleanly. Trailing `:` and `=` continue across `NEWLINE` per `RFC-0002` §4.3, and `expr_or_tuple` follows `parse_expr_or_bare_tuple` (a single expression without `,` yields that expression; one or more `,` yields a tuple, stopping before `NEWLINE`, `'}'`, `EOF`, or `'='`).
   - **Comprehension `for` clauses**: `[expr for x in iter ...]` (and dict/set comprehensions) do not accept `mut`; comprehension variables are always immutable.
   - **Top-level restrictions and recovery anchors**: `let` and `let mut` are forbidden at top-level `module` scope (`item` permits only `const_decl`), preserving `docs/DESIGN.md` §3.3's prohibition on mutable module-level globals. `sync_to_item` adds `TokenKind::Const` as a top-level anchor while retaining line-start `IDENT ':'` (aligned with `RFC-0001` §4.3 #3) so error recovery still reaches legacy `NAME: T = expr` declarations and emits §4.6 #4's migration diagnostic. `RFC-0002` §4.4 #2's leading-`{` control-flow header recovery (`for <ident> in`) extends to `for 'mut'? <ident> in`.
   - **AST changes (`crates/ast`)**: Remove `StmtKind::AnnAssign`. Add `StmtKind::Let { pattern: LetPattern, ty: Option<TypeExpr>, value: Option<Expr> }` where `LetPattern` is `Single { name: Ident, mutable: bool }` or `Tuple(Vec<LetElem>)`. Add `mutable: bool` to `StmtKind::For` and `Param`.

### 4.2 Scope, name resolution, and shadowing

1. **Lexical block scope**: Every `fn` body, `if` / `else if` / `else` branch, `while` body, and `for` body pushes a lexical scope frame on entry and restores the prior bindings on exit. Following `RFC-0002` §8, standalone `{ ... }` block statements remain forbidden.
2. **Evaluation order and shadowing**: In `let_stmt`, the initializer `expr_or_tuple` (if present) is type-checked completely in the **existing** scope before introducing any new `LocalId` into the current scope. A new `let` binding may shadow an existing local, parameter, or top-level `const` in either the same block or an enclosing block, with an independent type and mutability.
3. **`for` and comprehension scopes**: `for [mut] x in iter { body }` evaluates `iter` in the outer scope, then opens a fresh scope containing only the new `LocalId` for `x` (initialized, with `mutable` from `mut` or `false`) for `body`. Rebinding a `for mut` variable inside `body` updates only `x`'s local slot for the current iteration and does **not** alter the iteration sequence (codegen stores the next induction value or element into `x`'s slot at the start of each iteration). After the closing `}`, `x` is out of scope and any shadowed outer binding is restored. Comprehension `for` clauses follow the same rule with `mutable = false`.
4. **Name lookup precedence on assignment**: Resolving a target `IDENT` in `x = rhs` checks the lexical local `scope` first; only if no local `x` is in scope does `sema` check top-level `consts` (reporting `` cannot assign to the constant `x` ``), and otherwise emits the undeclared-variable diagnostic (§4.6). Thus a local `let mut LIMIT = 1` cleanly shadows a top-level `const LIMIT: int = 10` for both reads and writes.
5. **Reassignment tuple unpacking**: `a, b = rhs` and `(a, b) = rhs` remain `StmtKind::Assign` (`check_unpack_assign`). Every target name must already be declared in scope and assignable under §4.3–§4.4; bare tuple assignment never introduces new locals.

### 4.3 Mutability boundary

1. **Shallow binding-slot semantics**: `let` forbids reassigning the binding slot itself (`x = ...` or `x` as a target in `x, y = ...`), once initialized (§4.4), freezing the slot and everything stored inline inside it:
   - **Scalars, `str`, `T | None`, `tuple`, and future inline `@value struct`**: Scalars (`int`, `float`, `bool`, and fixed-width numeric types) and immutable `str` have no mutable interior. For `tuple<...>`, `T | None`, and future inline `@value struct` types, `let` freezes the inline slot structure (tuple elements cannot be replaced and direct inline `@value struct` fields will not be writable), while GC heap objects referenced through a tuple element, optional payload, or field remain mutable (for example, after `let pair = (Point(x=1.0, y=2.0), [1])`, both `pair[0].x = 9.0` and `pair[1].append(2)` are valid).
   - **Default GC heap references**: For `struct` (`RFC-0001`), `list<T>`, `dict<K, V>`, and `set<T>`, `let` freezes the reference binding (the variable always points to the same heap object), while allowing in-place mutation of the referenced object (`p.x = ...`, `xs[i] = ...`, `d[k] = ...`, container mutators such as `append`/`pop`/`add`, and method calls such as `p.translate(...)`).
2. **Function parameters and `self`**:
   - Parameters default to `mutable = false`. Marking `fn f(mut x: T)` sets `mutable = true` on that local parameter binding inside the function body only.
   - Parameter `mut` is **not** part of the external function type, call-site contract, or `trait` / `impl` signature comparison; `mut` is rejected on bodiless required `trait` method signatures (`help: remove 'mut' from the trait signature; implementations may mark local parameters 'mut' independently`).
   - On default GC heap structs under this RFC, `self` is always an immutable binding (`mutable = false`), and `mut self` is rejected (`'self' cannot be marked 'mut'`; `help: heap struct fields can be modified through 'self' directly; to rebind a local copy, use 'let mut cur = self'`). Whether inline `@value struct` methods later introduce `mut self` is left to the opt-in value-struct RFC (§4.9).

### 4.4 Deferred initialization and definite single-assignment

`sema` extends its per-local tracking (`assigned: Vec<bool>`) with `may_assigned: Vec<bool>`, `mutable: bool`, and `decl_loop_depth: u32`:

1. **Initialization on declaration**:
   - **Pre-initialized bindings**: Function parameters, `self`, `for [mut] x` loop variables, comprehension variables, and initialized `let` declarations (`let [mut] x [: T] = rhs` and `let (...) [: T] = rhs`) all start with `assigned[id] = true`, `may_assigned[id] = true`, and `decl_loop_depth = self.loop_depth` at their binding site (`0` for parameters/`self`; current loop depth for `for`/comprehensions). Initializing a `T | None` binding with a non-`None` `T` expression updates `self.narrowed` identically to #3 below.
   - **Deferred `let [mut] x: T` (no initializer)**: Starts with `assigned[id] = false`, `may_assigned[id] = false`, and `decl_loop_depth = self.loop_depth`.
   - **Error-recovery locals**: Poisoned locals synthesized by `declare_poisoned_local` (type `ERROR`, §4.6 #1) and parser-recovered legacy `x: T = v` locals (§4.6 #2) are marked `mutable = true` (or exempt from #3's immutability checks) to prevent cascading immutability errors on subsequent lines.
2. **Read check**: Every read of `id` requires `assigned[id] == true` (otherwise `use of possibly-uninitialized variable 'x'`).
3. **Write check on `x = rhs`** (including each name target in tuple unpack assignment): `rhs` is checked before `x` is marked assigned (so a deferred `let x: int` followed by `x = x + 1` is rejected as an uninitialized read), and then:
   - If `!mutable`:
     - If `may_assigned[id]` is `true`: emit a binding-kind-specific canonical diagnostic with a secondary label on the declaration:
       - `let` binding: `cannot assign twice to immutable variable '<name>'` (`help: consider making this binding mutable: 'let mut <name>'`)
       - Function parameter: `cannot assign to immutable parameter '<name>'` (`help: consider making this parameter mutable: 'mut <name>: <T>'`)
       - `for` loop variable: `cannot assign to immutable loop variable '<name>'` (`help: consider making this binding mutable: 'for mut <name> in ...'`)
       - `self`: `cannot assign to 'self'`
     - Else if `self.loop_depth > decl_loop_depth`: error `cannot initialize outer immutable variable '<name>' inside a loop` with help `declare 'let mut <name>' before the loop or initialize '<name>' outside the loop`.
   - Set `assigned[id] = true` and `may_assigned[id] = true`, and update `narrowed` for `id` (narrowing if `rhs` widens non-`None` `T` to `T | None`, otherwise clearing `id` from `narrowed`).
4. **Control-flow joins**:
   - Across `if` / `else if` / `else`, non-diverging branches intersect `assigned` (`a && b`, existing `merge_branches`) and **union** `may_assigned` (`a || b`), ignoring branches with `Flow::Diverges` (`return`, `break`, `continue`). When **all** branches diverge, both `assigned` and `may_assigned` produce the unreachable fallback (`false`, matching `merge_branches`). Thus an early-return branch (`if c` assigning `x = 1` and returning, followed by `x = 2` after the `if`) leaves `may_assigned[x] == false` on the fall-through path, whereas a non-diverging partial branch (`if c` assigning `x = 1` with no `else`) leaves `assigned[x] == false` and `may_assigned[x] == true`, rejecting both subsequent reads and a second write.
   - Across `while` / `for`, `assigned` reverts to loop-entry state (body may run zero times), and outer immutable `let` bindings cannot be written inside the loop (`loop_depth > decl_loop_depth`), preserving `may_assigned` cleanly. A deferred `let x: T` declared **inside** a loop has `decl_loop_depth == self.loop_depth` and may be single-assigned per iteration.

### 4.5 Compiler and dual-backend constraints

1. **LLVM IR `alloca` slot disambiguation (`crates/codegen/src/emit.rs`)**: `emit_function` currently formats every local's stack slot as `%{local.name}.addr`. With block scoping and shadowing, a single `hir::Function` may contain multiple `hir::Local` entries sharing the same source name (including a local shadowing a parameter). Furthermore, `sema` already names compiler-generated hidden locals `<prefix>.<LocalId>` (such as comprehension variable `i.1`, `unpack.N`, `chain.N`, `key.N`, `iter.N`, and `needle.N`), so a naive `.1` counter suffix would collide with `%i.1.addr` when a comprehension is followed by two `for i` loops. Therefore `hir::Local.name` stays the source name for diagnostics, while `emit_function` (and `sema/src/dump.rs` for HIR dumps) tracks already-used slot names per function:
   - The first local with a given `local.name` keeps `%{local.name}.addr` (preserving all existing LLVM IR snapshots unchanged).
   - Any subsequent local whose `%{local.name}.addr` is already taken emits `%{local.name}-{id}.addr` using `-` (valid in LLVM IR local identifiers and never present in Typhoon identifiers or `sema` hidden names) together with its unique `LocalId` index, asserting slot uniqueness across `self.slots`. `clang -O2` `mem2reg` promotes these allocas to SSA registers identically.
   - Implementation must include a codegen snapshot test covering a comprehension variable (`[i * i for i in range(3)]`) followed by two shadowing/sibling `for i` bindings to guard against slot collisions.
2. **Scope-aware `LocalId` loop narrowing invalidation (`crates/sema/src/check.rs`)**: `forget_narrowing_assigned_in` currently collects syntactic variable names via `assigned_names(body, &mut names)` and removes every narrowed local with a matching `local.name`. Under block scoping and shadowing, matching by name across nested loops would wrongly drop an outer narrowed `x` whenever an inner `while`/`for` assigns an inner shadowing `let mut x`. Instead:
   - `assigned_names(body, shadowed, out)` tracks locally shadowed names per block: `StmtKind::Let` adds its bound names to `shadowed` (never recording the `let` itself as an outer assignment); nested `StmtKind::For` scans its body with its loop variable in `shadowed`; `StmtKind::Assign` adds a target `Name(n)` to `out` only when `n` is not in `shadowed`; nested `if`/`while` blocks restore `shadowed` on exit so an inner `let x` never masks a subsequent assignment to an outer `x`.
   - For `for [mut] v in iter { body }`, the top-level pre-scan of `body` seeds `shadowed` with `{v}` (since `v` is a fresh loop-scoped `LocalId`, never an outer local).
   - `forget_narrowing_assigned_in` resolves each collected name `n` in `out` through `self.scope.get(n)` **at the loop header** to a concrete `hir::LocalId` and removes **only those resolved `LocalId`s** from `self.narrowed`. At an inner loop header, `self.scope.get("x")` resolves to the inner `x`'s `LocalId`, leaving any outer shadowed `x`'s narrowing intact while remaining 100% sound for outer `let mut` reassignments.
3. **Zero changes to downstream production crates**: `crates/codegen-wasm` assigns sequential numeric WebAssembly local indices (`0..`) with no name table and requires zero production changes; `crates/runtime`, `crates/driver`, and `crates/cli` likewise require zero production logic changes.

### 4.6 Migration diagnostics and error recovery

1. **Undeclared bare assignment (`x = 1`, `sema`)**: Diagnosed in `sema` (because `x = 1` is syntactically valid for declared `let mut x`) with `cannot assign to undeclared variable 'x'` and help `declare it with 'let x = ...' or 'let mut x = ...'`. `sema` calls `declare_poisoned_local` (with `mutable = true`, §4.4 #1) to suppress cascading unknown-name and immutability errors on subsequent lines.
2. **Legacy annotated local (`x: T = v` inside a function, `parser`)**: `parse_stmt_after_expr` emits `expected 'let' to declare local variable 'x'` (`help: write 'let x: T = ...' or 'let mut x: T = ...'`) and recovers by constructing a `StmtKind::Let` node marked `mutable = true` (§4.4 #1).
3. **Malformed `let` forms (`parser`)**:
   - Unparenthesized destructuring (`let a, b = pair`): `tuple destructuring requires parentheses` (`help: write 'let (a, b) = ...'`).
   - Leading `mut` before tuple (`let mut (a, b) = pair`): `'mut' applies to individual bindings inside the tuple` (`help: write 'let (mut a, mut b) = ...'`).
   - Single-name parentheses without comma (`let (a) = x`): `expected ',' in tuple destructuring pattern` (`help: write 'let a = ...' or 'let (a,) = ...' for a 1-tuple`).
   - Bare `let x` / `let mut x` without `: T` or `= expr`: `expected ':' or '=' in 'let' declaration`.
4. **Top-level `let`, legacy `const`, and nested `const` (`parser`)**:
   - Top-level `let` / `let mut`: `top-level 'let' declarations are not allowed` (`help: declare a compile-time constant with 'const NAME: T = ...' or move 'let' inside 'fn main() {}'`), synchronizing via `sync_to_item()`.
   - Top-level `NAME: T = expr` without `const`: `expected 'const' before top-level constant 'NAME'` (`help: write 'const NAME: T = ...'`), recovering as `Item::Const`.
   - `const` inside a function body: `'const' declarations are only allowed at top level` (`help: use 'let' for an immutable local variable or move 'const' to top level`), recovering to the end of the statement.

### 4.7 Migration principles

- **Sequencing**: `RFC-0003` lands after `RFC-0002` (brace blocks) and `RFC-0001` (`struct`/`impl`) so all three syntax transitions complete cleanly in order before `RFC-0004` (error handling) and `RFC-0005` (modules).
- **Deterministic corpus migration**: Migrate `.ty` tests, examples, benchmarks, playground (`web/main.js` keyword table + fallback source), inline Rust fixtures, and snapshots in one atomic PR using a two-pass lexical-scope script (distinguishing single-assignment `let` from rebound `let mut`, converting tuple declarations to `let (...)`, marking reassigned function parameters with `mut` and reassigned loop variables with `for mut`, and rewriting legacy `for`-leakage tests to block-scoped tests).
- **Verification gate**: Full CI (`fmt`, `clippy`, native + wasmtime differential tests), playground build (`web/build.sh`), and all Go-comparison benchmarks (`bench/run.sh`) must pass with zero semantic drift or performance regression.

### 4.8 Superseded decisions in `docs/DESIGN.md` and `RFC-0002`

This RFC supersedes six prior decisions across `docs/DESIGN.md` and `RFC-0002`:

- **`docs/DESIGN.md` §3.2 (Function parameter mutability)**: Parameters change from freely rebindable to immutable by default (`fn f([mut] x: T)`).
- **`docs/DESIGN.md` §3.3 (Top-level constants without keyword)**: `PI: float = 3.14159` is replaced by `const PI: float = 3.14159`, giving top-level constants an explicit declaration keyword symmetrical with `fn`, `struct`, `impl`, and `trait`.
- **`docs/DESIGN.md` §3.4 (Implicit declaration, function scope, and no-shadowing)**: Replaces declare-on-first-assignment, Python function-level scoping, and the blanket ban on local shadowing with explicit `let`/`let mut`, lexical `{ ... }` block scope, Rust-style shadowing, and single-assignment definite-assignment analysis.
- **`docs/DESIGN.md` §3.5 (`for` loop variable scoping and mutability)**: Replaces function-scoped, freely rebindable `for` variables (which leaked past loop exit) with loop-body lexical scope and default immutability (`for [mut] x in ...`).
- **`docs/DESIGN.md` §3.8 (`for` loop variable discarding outer `T | None` narrowing)**: Using a name as a `for` loop variable no longer discards an outer narrowed `T | None` binding, because `for` introduces a fresh loop-scoped `LocalId` (§4.5 #2).
- **`docs/DESIGN.md` §3.10 (Comprehension shadowing as sole exception)** and **`RFC-0002` §4.7(3) / §5 #5 / §6.7a (Function-level scope assumption)**: Comprehension variables remain immutable and locally scoped, now aligned with general lexical block shadowing. `RFC-0002`'s notes attributing the absence of shadowing and standalone blocks to function-level scoping are superseded; standalone `{ ... }` block statements **remain forbidden** because statement-start `{` still conflicts syntactically with dict/set literals (`RFC-0002` §4.5 #2).

Upon acceptance, `docs/DESIGN.md` (§3.2, §3.3, §3.4, §3.5, §3.8, §3.10, plus code snippets across §3), `README.md`, and `bench/README.md` must be updated synchronously.

### 4.9 Interactions with other RFCs

- **`RFC-0002` (Brace-Delimited Blocks, Accepted [#54](https://github.com/Kilerd/typhoon/pull/54))**: Builds directly on `expr_delim_depth`, semicolon-free termination, non-call expression-statement rejection, and the ban on standalone `{ ... }` statements (reconciled in §4.8), while extending §4.4 #2's `for` header recovery to `for 'mut'? <ident> in`.
- **`RFC-0001` (`struct` Replaces `class`, Accepted [#55](https://github.com/Kilerd/typhoon/pull/55))**: Default GC heap `struct` methods keep plain `self` (no `mut self` signature split). As anticipated by `RFC-0001` §4.7 and §4.10 #5, because this RFC adopts binding-level immutability (Option M1), the three redundant `let mut` bindings in `RFC-0001` §3.2 (`let mut p` before `p.translate`) and §3.5 (`let mut ints` and `let mut words` before `.push`, including the prose reference in §3.5) have been calibrated to `let`.
- **Planned `@value struct` RFC (`RFC-0001` §6.3 Option C)**: Shallow binding-slot immutability (§4.3) establishes the foundation for freezing direct inline fields of `@value struct` under `let`, while `mut self` receiver syntax (revisiting §4.3 #2's rejection) and container lvalue projection (such as `xs[0].x = ...` on `list<@value>`) will be designed explicitly in that follow-up RFC.
- **`RFC-0004` (Error Handling)**: Caught error bindings (e.g., `except E as e { ... }`) or `Result` pattern bindings will follow §4.2–§4.3 (immutable block-scoped bindings by default).
- **`RFC-0005` (Modules & `import`)**: Explicit `const` declarations give module-level exports (`pub const` or equivalent) a uniform keyword anchor alongside `fn`, `struct`, and `trait`.

## 5. Drawbacks

1. **More syntax ceremony than Python**: Writing `let` or `let mut` on every local declaration adds visual weight compared to Python's bare `x = 1`, especially in short scripts and mathematical kernels.
2. **Surface divergence from Rust on GC heap references**: Developers coming from Rust may initially expect mutating a `let` list or struct in place (`let xs = [1]` followed by `xs.append(2)`, or `let p = Point(x=1.0, y=2.0)` followed by `p.x = 3.0`) to fail—indeed, `RFC-0001` §3.2 and §3.5 originally wrote `let mut` on `p`, `ints`, and `words` solely for `.translate()` and `.push()` calls. Under binding-level immutability, `let` matches Kotlin `val`, Swift class `let`, and JavaScript `const` rather than Rust's ownership-enforced deep immutability.
3. **Same-block shadowing can mask typos in long functions**: Allowing `let x = ...` to shadow an earlier `x` in the same block means accidentally typing `let total = total + 1` inside a loop or long block declares a fresh local instead of updating an outer `let mut total` (though a future unused-variable / dead-shadow warning will catch most such mistakes).
4. **Third full-corpus migration wave**: Updating all `.ty` files, inline Rust fixtures, snapshots, and tests that previously relied on `for`-variable leakage or parameter/loop-variable rebinding adds another mechanical migration pass after `RFC-0002` and `RFC-0001`.

## 6. Alternatives

The design axes below are independent except that **§6.2 (Shadowing: W1/W2/W3) applies only when S1 (lexical block scope) is chosen in §6.1** (under S2 function-level scope there are no inner block scopes, so W2 collapses into W3).

### 6.1 Scoping model

- **Option S1 (Recommended): Lexical block scope**. Every `{ ... }` block (`fn`, `if`/`else`, `while`, `for`) opens a lexical scope; `for` variables do not leak out. *Strengths*: Matches `{ ... }` + `let` intuition across Rust, Go, Swift, and Kotlin; eliminates half-initialized `for` variable leakage; lets sibling blocks and sequential `for i` loops reuse names cleanly with independent types. *Trade-offs*: Requires a small undo stack in `sema`, LLVM `alloca` slot disambiguation (§4.5 #1), and rewriting legacy `for`-leakage tests.
- **Option S2: Retain Python function-level scope**. Local bindings introduced inside `if`/`for` remain visible for the rest of the function (guarded by definite assignment). *Strengths*: Zero change to `sema`'s flat scope map and zero changes to legacy `for`-leakage tests. *Trade-offs*: Clashes sharply with `{ ... }` blocks—sibling `if`/`for` blocks collide when reusing a name with different types (unless same-function shadowing is permitted), and `let` bindings unexpectedly escape closing braces.

### 6.2 Variable shadowing *(applies under S1 only)*

- **Option W1 (Recommended): Allow same-block and inner-block shadowing (Rust style)**. `let` may rebind an existing name in the same or an enclosing block with a new type or mutability. *Strengths*: Matches Rust's `let`/`let mut` idioms (freezing mutable state via `let acc = acc`, linear type-transforming pipelines, and locking narrowed `T | None` values via `let mut hit = hit`). *Trade-offs*: A mistyped `let x = ...` in a long block shadows instead of erroring (§5 #3).
- **Option W2: Allow inner-block shadowing only; forbid same-block redeclaration (Go/C style)**. Inner `{ ... }` blocks and comprehensions may shadow outer names, while redeclaring `let x` in the same block (or shadowing a parameter at function top level) is an error. *Strengths*: Catches accidental same-block duplicate declarations while still permitting short names (`i`, `tmp`) inside nested blocks. *Trade-offs*: Disallows same-block mutability freezing (`let acc = acc`) and same-block type transformation (`let raw = len(raw)`).
- **Option W3: Forbid all local shadowing (Zig style)**. No local may reuse any outer local or parameter name (except comprehension variables). *Strengths*: Every name in a function refers to exactly one binding. *Trade-offs*: Forces `i2`/`tmp2` in nested blocks and leaves comprehensions as an inconsistent exception.

### 6.3 Mutability boundary on GC heap references

> On scalars (`int`, `float`, `bool`, fixed-width numerics) and immutable `str`, all options behave identically. The divergence applies to GC heap references (`struct`, `list`, `dict`, `set`)—including heap objects reached through a `tuple`, `T | None`, or `struct` field.

- **Option M1 (Recommended): Shallow binding-level immutability in `RFC-0003`, reserving inline field immutability for future `@value struct` (Swift `struct` vs. `class` model)**. `let` freezes the variable slot and its inline structure (scalars, `str`, `tuple` structure, `T | None` slot, and direct inline fields of future `@value struct`), while keeping GC heap references non-rebindable without blocking in-place heap mutation. *Strengths*: 100% honest with zero aliasing loopholes—the compiler promises only what it can strictly enforce without a borrow checker; requires zero signature changes to `RFC-0001` (no `mut self` split across `impl`/`trait`); avoids noisy `let mut` annotations on single-bound containers; and grounds future `@value struct` field immutability in physical inline storage. *Trade-offs*: Differs from Rust's surface feel on `let xs = [1]` followed by `xs.append(2)` or `let p = Point(...)` followed by `p.x = 2.0`.
- **Option M2: Shallow/transitive receiver mutability (`let mut` + `mut self`)**. Require `let mut` for `p.x = ...`, `xs[i] = ...`, `d[k] = ...`, container mutators (`append`/`pop`/`add`), and calling `mut self` methods; require a `mut` root binding for chained writes (`a.b.c = 1`). *Strengths*: Closely matches Rust's local syntax feel and catches accidental direct mutation of a `let` list or struct at the binding site. *Trade-offs*: Without a borrow checker (`docs/DESIGN.md` §5.3), GC aliasing easily bypasses the check (binding `let a = Box(v=1)` then `let mut b = a` and writing `b.v = 9`, passing `a` to `fn bump(mut b: Box)`, or placing `a` in `let mut xs = [a]` and writing `xs[0].v = 9`). Closing those loopholes forces mutability into the **type system** (`Box` vs. `mut Box`, plus variance rules for `list<Box>` vs. `list<mut Box>`), adding borrow-checker-grade complexity; and it requires reworking `RFC-0001` to split `fn f(mut self)` vs. `fn f(self)` in every `impl` and `trait`.
- **Option M3: Enforce `let mut` on built-in containers only (`list`/`dict`/`set`), not user `struct`s**. *Strengths*: Avoids adding `mut self` to `RFC-0001` while making `let xs = [1]` followed by `xs.append(2)` an error. *Trade-offs*: Creates an inconsistent language rule where built-in `list<T>` requires `let mut` to `append`, yet a thin user wrapper `Stack<T>` allows `let s = Stack.empty()` followed by `s.push(1)`—and still suffers from the same GC aliasing loopholes as Option M2.

### 6.4 Deferred initialization

- **Option D1 (Recommended): Allow `let [mut] x: T` with definite single-assignment analysis (§4.4)**. *Strengths*: Cleanly supports conditional initialization of immutable bindings (especially structs without cheap sentinel values) without adding `if` expressions; reuses `sema`'s existing `assigned` tracking with minimal `may_assigned` + `decl_loop_depth` additions. *Trade-offs*: Slightly more control-flow state to maintain in `sema`.
- **Option D2: Require `= expr` on every `let`**. *Strengths*: Simplest rule and lets `sema` delete definite-assignment tracking for locals. *Trade-offs*: Forces every conditionally initialized binding to become `let mut v = dummy` or `let mut v: T | None = None` until `if` expressions exist.

### 6.5 Tuple destructuring parentheses

- **Option T1 (Recommended): Require parentheses (`let (a, mut b) = pair`)**. *Strengths*: Unambiguously attaches an optional whole-tuple type annotation (`let (a, b): tuple<int, str> = pair`), cleanly supports per-element `mut`, 1-tuples `let (only,) = one`, and multi-line formatting via `expr_delim_depth`, and preserves a single canonical spelling. *Trade-offs*: Two extra characters compared to `let a, b = pair`.
- **Option T2: Allow unparenthesized `let a, b = pair` when unannotated**. *Strengths*: Closer to Python's `a, b = pair`. *Trade-offs*: Creates two spellings for the same construct and introduces an awkward cliff as soon as a type annotation is added (`let a, b: tuple<int, int> = ...` is ambiguous with per-element annotations).

### 6.6 Function parameter and `for` loop variable `mut`

- **Option P1a (Recommended): Allow `fn f(mut x: T)` and `for mut x in xs` as local binding modifiers**. Parameter `mut` affects only the function body (never external or `trait` signatures); `for mut` allows rebinding the loop variable within the current iteration (§4.2 #3). *Strengths*: Mirrors Rust's parameter and loop binding ergonomics (`fn gcd(mut a: int, mut b: int)`) without affecting callers or trait conformance. *Trade-offs*: Minor parser/AST addition and requires explaining why `mut` is disallowed on bodiless `trait` method signatures and on `self`.
- **Option P1b: Keep all function parameters and `for` loop variables strictly immutable**. Rebinding requires shadowing inside the body (`let mut n = n`). *Strengths*: Simplifies function and `for` headers and keeps `mut` strictly inside `let` statements. *Trade-offs*: Adds a one-line `let mut x = x` boilerplate in loops and algorithms that naturally mutate a local copy.

### 6.7 Top-level constant keyword

- **Option C-top1 (Recommended): Introduce `const NAME: T = expr`**. *Strengths*: Once local `x: T = v` is replaced by `let x: T = v`, top-level `NAME: T = expr` would remain the sole keyword-less declaration in the language; `const` completes the uniform `fn`/`struct`/`impl`/`trait`/`const` top-level set and adds a clear keyword anchor to `sync_to_item`. *Trade-offs*: Expands RFC-0003 slightly beyond local bindings and requires migrating top-level constant declarations.
- **Option C-top2: Keep `NAME: T = expr` unchanged**. *Strengths*: Strictly limits this RFC to local variable declarations with zero churn on top-level constants. *Trade-offs*: Leaves top-level declarations syntactically inconsistent with every other item and relies solely on `IDENT ':'` lookahead in parser recovery.

## 7. Unresolved questions

All design questions below were resolved on 2026-12-11 (see §8; trade-offs in §6):

1. **Scoping model (§6.1)**: S1 lexical block scope (Recommended) vs. S2 function-level scope?
2. **Variable shadowing (§6.2, applies under S1 only)**: W1 same-block + inner-block shadowing (Recommended) vs. W2 inner-block only vs. W3 forbid all local shadowing?
3. **GC heap reference mutability boundary (§6.3)**: Option M1 shallow binding-level immutability + reserve inline field immutability for future `@value struct` (Recommended) vs. Option M2 receiver mutability + `mut self` vs. Option M3 built-in containers only?
4. **Deferred initialization (§6.4)**: D1 allow `let [mut] x: T` with definite single-assignment analysis (Recommended) vs. D2 require `= expr` on every `let`?
5. **Tuple destructuring syntax (§6.5)**: T1 require parentheses `let (a, mut b) = pair` (Recommended) vs. T2 allow unparenthesized `let a, b = pair`?
6. **Function parameter and `for` loop variable `mut` (§6.6)**: P1a allow `fn f(mut x: T)` and `for mut x in xs` as local modifiers (Recommended) vs. P1b keep all parameters and `for` variables strictly immutable?
7. **Top-level constant keyword (§6.7)**: C-top1 adopt `const NAME: T = expr` (Recommended) vs. C-top2 keep `NAME: T = expr`?

## 8. Decision record

| Field | Value |
|---|---|
| **Date** | 2026-12-11 |
| **Status** | Accepted |
| **Outcome** | Accepted with all seven recommended options: (1) lexical block scope for every `{ ... }` block, with `for` variables scoped to the loop body (§6.1 Option S1); (2) Rust-style same-block and inner-block shadowing (§6.2 Option W1); (3) shallow binding-level immutability, with immutability of direct inline fields reserved for the planned opt-in `@value struct` RFC (§6.3 Option M1); (4) deferred `let [mut] x: T` declarations verified by definite single-assignment analysis (§6.4 Option D1); (5) mandatory parentheses for tuple destructuring declarations, `let (a, mut b) = pair` (§6.5 Option T1); (6) immutable-by-default function parameters and `for` loop variables with opt-in `fn f(mut x: T)` and `for mut x in xs` (§6.6 Option P1a); (7) top-level `const NAME: T = expr`, with top-level `let` / `let mut` forbidden (§6.7 Option C-top1). |
| **Decision rationale** | The project maintainer required Rust-style `let` and `let mut` variable declarations and approved all seven recommended choices specified in §4 and §6. Explicit declarations turn assignment typos into compile errors, lexical block scope aligns binding lifetimes with `RFC-0002` brace blocks, and binding-level immutability keeps `let` honest on GC heap references without a borrow checker or a `mut self` split in `RFC-0001`, while leaving field-level immutability to the planned opt-in `@value struct` RFC. |
