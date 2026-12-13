# RFC-0011: Compound Assignment

- **RFC Number**: 0011
- **Title**: Compound Assignment
- **Status**: Draft
- **Start Date**: 2026-12-13
- **Depends on**: RFC-0002 (Accepted, [#54](https://github.com/Kilerd/typhoon/pull/54)), RFC-0003 (Accepted, [#57](https://github.com/Kilerd/typhoon/pull/57)), RFC-0004 (Accepted, [#59](https://github.com/Kilerd/typhoon/pull/59))
- **Related**: RFC-0008 (Enums and Pattern Matching, Accepted, [#72](https://github.com/Kilerd/typhoon/pull/72)), RFC-0009 (Bytes and Growable Buffers, Accepted, [#74](https://github.com/Kilerd/typhoon/pull/74)), RFC-0010 (Standard Library Services, Accepted, [#75](https://github.com/Kilerd/typhoon/pull/75))
- **Implementation Order**: After RFC-0001–RFC-0007 (all implemented); independent of RFC-0008, RFC-0009, and RFC-0010. Scheduled in milestone `H1` of `docs/DESIGN.md` §8; integration cases combining compound assignment with `bytes` or `match` are added by whichever implementation lands second (§4.10).
- **Tracking**: [#78](https://github.com/Kilerd/typhoon/pull/78)

## 1. Summary

This RFC adds statement-level compound assignment operators (`+=`, `-=`, `*=`, `/=`, `//=`, `%=`, `**=`, `&=`, `|=`, `^=`, `<<=`, `>>=`) to Typhoon:

1. **All 12 binary operators**: One compound form for every arithmetic and bitwise operator in `ast::BinOp`, with no logical compound operators (`and=`, `or=`). Compound assignment is always a statement and never an expression.
2. **Single evaluation of the target**: Legal targets are variables (`x`), struct fields (`obj.field`), and indexed slots (`xs[i]`, `d[k]`, and `b[i]` once `RFC-0009` lands); tuple unpacking targets (`a, b += 1, 2`) are rejected. Target sub-expressions are evaluated left to right and **exactly once** before reading the existing value, evaluating the right-hand side, and writing the result back.
3. **Consistent binding mutability and value semantics**: Variable targets reuse `RFC-0003`'s `let mut` / `mut param` / `for mut` rules and diagnostics verbatim, while field and index targets on immutable `let` heap references (`p.x += 1`, `xs[0] += 1`, `d[k] += 1`) remain allowed. Under the recommended options in §7, `list` and `bytes` `+=` compute `a + b` and assign the new object back rather than mutating aliases in place (Question 1, Option A1), and user `struct`s dispatch to existing binary dunders (`__add__`–`__mod__`) with no new `__iadd__` traits (Question 2, Option B1).
4. **Frontend-only lowering with zero backend diff**: Under Options A1 and B1, `sema` lowers every compound assignment to existing HIR nodes (`Assign`, `SetField`, `SetIndex`, `DictSet`, `Group`, and hidden locals). Both backends (`codegen` and `codegen-wasm`) and `runtime` require zero changes, and programs that do not use compound assignment compile to byte-identical LLVM IR and user WebAssembly modules.

Design options are compared in §6; the two open questions for review are in §7.

## 2. Motivation

Today, `+=`, `-=`, `*=`, and `/=` are lexed only so the parser can reject them with `augmented assignment is not supported yet`, while the other eight forms (`//=`, `%=`, `**=`, `&=`, `|=`, `^=`, `<<=`, `>>=`) split into a binary operator followed by `=`. Every counter increment, running total, bitmask update, field accumulation, and indexed table update must repeat its target on both sides:

```typhoon
counts[key] = counts[key] + 1
state.offset = state.offset + n
flags = flags | MASK_READY
```

Repeating a complex target expression is noisy, error-prone when the index or receiver expression has side effects or involves a call (`table[next_slot()] = table[next_slot()] + 1` evaluates `next_slot()` twice unless manually hoisted into a temporary), and adds friction across protocol parsers, HTTP handlers, and compiler passes (`H1`–`H3` and `B2`–`B4` in `docs/DESIGN.md` §8).

| Goal | Requirement on the design |
|---|---|
| Python-like readability | Familiar Python operator spellings (`+=`, `//=`, `**=`, `<<=`, etc.), statement-only, with no surprise target re-evaluation. |
| Rust-like strong typing | Preserves `RFC-0003` `let` vs. `let mut`, no implicit numeric promotion (`int /= int` rejected rather than silently narrowing), checked generics (`<T: Add>`) work uniformly. |
| `struct`, not `class` | Reuses existing `impl` / trait dunders without doubling the trait hierarchy or pre-committing a `mut self` model. |
| Compiled, single binary, fast builds | Small frontend-only change; zero impact on programs that do not use compound assignment; negligible compile-time cost. |
| Performance close to Go | Lowering through hidden locals promotes cleanly under `clang -O2` `mem2reg` with zero extra runtime calls or allocations for scalar updates. |
| Two backends, one behavior | Lowered once in `sema` to existing HIR; native LLVM and WebAssembly stay identical by construction. |

## 3. Guide-level explanation

All examples use the accepted syntax of `RFC-0001`–`RFC-0010`; only the compound assignment operators are new. Each subsection is a self-contained program followed by its expected standard output (except §3.5, which lists rejected forms and runtime panics).

### 3.1 Arithmetic and bitwise updates

```typhoon
fn main() {
    let mut total = 0
    for i in range(1, 6) {
        total += i
    }

    let mut scale = 1.5
    scale *= 2.0
    scale /= 4.0
    scale **= 2.0

    let mut bits = 1
    bits <<= 4
    bits |= 0x05
    bits ^= 0x01
    bits &= 0x1F
    bits >>= 1

    let mut q = 23
    q //= 5
    q %= 3

    print(total, scale, bits, q)
}
```

Expected output:

```text
15 0.5625 10 1
```

### 3.2 Fields, indices, and single target evaluation

`let` fixes the variable's reference slot (`RFC-0003`), so mutating a field or container element through an immutable `let` binding is allowed. Target sub-expressions are evaluated once, left to right, before the right-hand side:

```typhoon
@derive(Repr)
struct Counter {
    hits: int
    total: float
}

fn pick_index(xs: list<int>) -> int {
    print("pick")
    return 1
}

fn main() {
    let c = Counter(hits=0, total=0.0)
    c.hits += 3
    c.total += 4.5

    let xs = [10, 20, 30]
    xs[pick_index(xs)] += 5             # `pick_index` runs once

    let counts: dict<str, int> = {"a": 1, "b": 2}
    counts["a"] += 10
    counts["b"] *= 3

    print(c, xs, counts)
}
```

Expected output:

```text
pick
Counter(hits=3, total=4.5) [10, 25, 30] {"a": 11, "b": 6}
```

### 3.3 Strings, lists, and aliasing

On `str`, `list<T>`, and (once `RFC-0009` is implemented) `bytes`, `+=` evaluates `a + b` and assigns the resulting new object back to the target (Option A1 in §7). Existing aliases keep seeing the previous container, and rebinding the variable requires `let mut`:

```typhoon
fn main() {
    let mut msg = "hello"
    msg += ", typhoon"

    let mut a = [1, 2]
    let alias = a
    a += [3, 4]                         # creates a new list and rebinds `a`
    print(msg)
    print(a, alias)
}
```

Expected output:

```text
hello, typhoon
[1, 2, 3, 4] [1, 2]
```

Building text or byte sequences in a loop should still use `list<str>` with `"".join(...)` or `bytes.extend(...)` (`RFC-0009`), not repeated `+=` (§4.8).

### 3.4 User `struct`s and checked generics

Compound assignment on a user `struct` calls its existing binary dunder (`__add__`, `__sub__`, `__mul__`, `__truediv__`, `__floordiv__`, `__mod__`, Option B1 in §7), including heterogeneous right-hand operands such as scaling a vector by a `float`. Checked generics with existing arithmetic bounds work automatically:

```typhoon
@derive(Repr)
struct Vec2 {
    x: float
    y: float
}

impl Add for Vec2 {
    fn __add__(self, other: Vec2) -> Vec2 {
        return Vec2(x=self.x + other.x, y=self.y + other.y)
    }
}

impl Vec2 {
    fn __mul__(self, k: float) -> Vec2 {
        return Vec2(x=self.x * k, y=self.y * k)
    }
}

fn sum_all<T: Add>(mut acc: T, xs: list<T>) -> T {
    for x in xs {
        acc += x
    }
    return acc
}

fn main() {
    let mut v = Vec2(x=1.0, y=2.0)
    v += Vec2(x=3.0, y=4.0)
    v *= 0.5
    print(v)
    print(sum_all(0, [1, 2, 3, 4]))
    print(sum_all(Vec2(x=0.0, y=0.0), [Vec2(x=1.0, y=0.0), Vec2(x=0.0, y=2.0)]))
}
```

Expected output:

```text
Vec2(x=2.0, y=3.0)
10
Vec2(x=1.0, y=2.0)
```

### 3.5 What the compiler rejects, and what panics

Each commented statement below is a compile-time error:

```typhoon
const LIMIT: int = 10

fn bad_examples(x: int) {
    # 1. error: cannot assign twice to immutable variable `n`
    # let n = 1
    # n += 1

    # 2. error: cannot assign to immutable parameter `x`
    # x += 1

    # 3. error: cannot assign to immutable loop variable `i`
    # for i in range(3) { i += 1 }

    # 4. error: cannot assign to the constant `LIMIT`
    # LIMIT += 1

    # 5. error: use of possibly-uninitialized variable `u`
    # let mut u: int
    # u += 1

    # 6. error: mismatched types: expected `int`, found `float`
    #    (help: `/` on `int` produces `float`; use `//=` for integer floor division ...)
    # let mut k = 10
    # k /= 2

    # 7. error: cannot use compound assignment with tuple unpacking
    # let mut a = 1
    # let mut b = 2
    # a, b += 1, 2

    # 8. error: cannot assign twice to immutable variable `xs` (under Option A1)
    # let xs = [1]
    # xs += [2]
}
```

Runtime failures follow the underlying read, operator, and write rules: `d["missing"] += 1` panics with `key not found: "missing"` before evaluating the right-hand side, `xs[99] += 1` panics with `list index out of range`, `n //= 0` and `n %= 0` panic with `integer division by zero`, `n **= -1` panics with `negative exponent in integer power`, and `n <<= -1` panics with `negative shift amount` (all uncatchable, exit status 101).

## 4. Reference-level design

> This section specifies the **recommended** options for the review questions in §7 (Option A1 for mutable containers, Option B1 for user `struct` dunders).

### 4.1 Lexical changes, grammar, and AST

1. **Tokens (`crates/lexer`)**: Add 8 compound-operator tokens beside the 4 already scanned (`PlusEq`, `MinusEq`, `StarEq`, `SlashEq`), using maximal munch:

| Source | Token | `ast::BinOp` |
|---|---|---|
| `+=` | `TokenKind::PlusEq` *(existing)* | `BinOp::Add` |
| `-=` | `TokenKind::MinusEq` *(existing)* | `BinOp::Sub` |
| `*=` | `TokenKind::StarEq` *(existing)* | `BinOp::Mul` |
| `/=` | `TokenKind::SlashEq` *(existing)* | `BinOp::Div` |
| `//=` | `TokenKind::SlashSlashEq` | `BinOp::FloorDiv` |
| `%=` | `TokenKind::PercentEq` | `BinOp::Mod` |
| `**=` | `TokenKind::StarStarEq` | `BinOp::Pow` |
| `&=` | `TokenKind::AmpEq` | `BinOp::BitAnd` |
| `\|=` | `TokenKind::PipeEq` | `BinOp::BitOr` |
| `^=` | `TokenKind::CaretEq` | `BinOp::BitXor` |
| `<<=` | `TokenKind::LtLtEq` | `BinOp::Shl` |
| `>>=` | `TokenKind::GtGtEq` | `BinOp::Shr` |

   Logical operators (`and`, `or`) have no compound assignment forms. Maximal munch scans `**=` before `**`, `//=` before `//`, `<<=` before `<<`, and `>>=` before `>>`.

2. **Closing nested type arguments (`crates/parser/src/types.rs`)**: `Parser::eat_type_args_close` already splits `GtGt` (`>>`) into `>` + `Gt` and `GtEq` (`>=`) into `>` + `Eq` (`docs/DESIGN.md` §3.9 #4). Extend it with one arm:
   - `TokenKind::GtGtEq` (`>>=`): consume the leading `>` and patch the remaining span `[span.start + 1, span.end)` to `TokenKind::GtEq`. The enclosing type-argument list then splits `GtEq` into `>` + `Eq`, so `let xs: list<list<int>>=[]` parses cleanly without whitespace. `Parser::rewind` already restores patched tokens when a speculative generic parse backtracks.

3. **Grammar (EBNF)**: Compound assignment is a statement only—never an expression—so it cannot be chained (`a += b += 1`) or embedded in conditions, call arguments, or comprehensions:

```ebnf
aug_assign_stmt ::= assign_target aug_op expr
aug_op          ::= '+=' | '-=' | '*=' | '/=' | '//=' | '%=' | '**='
                  | '&=' | '|=' | '^=' | '<<=' | '>>='
assign_target   ::= IDENT
                  | postfix_expr '.' IDENT
                  | postfix_expr '[' expr ']'
```

   - In `parse_stmt_after_expr` (`crates/parser/src/stmts.rs`), the existing 4-token rejection stub (`augmented assignment is not supported yet`) is replaced by matching all 12 compound tokens.
   - After bumping the operator token, the parser calls `skip_newlines()` (allowing line continuation after `op=`, matching `=` in `RFC-0002` §4.3), parses the right-hand side with `parse_expr()` (not `parse_expr_or_bare_tuple`), and finishes with `expect_stmt_end("an assignment")`.

4. **AST (`crates/ast`)**: Add one statement variant to `StmtKind`:
   ```rust
   AugAssign {
       target: Expr,
       op: BinOp,
       op_span: Span,
       value: Expr,
   }
   ```
   Update `crates/ast/src/dump.rs`, `crates/sema/src/modules/qualify.rs` (walking `target` and `value` identically to `StmtKind::Assign`), and `crates/sema/src/narrow.rs` (`assigned_names` collecting `Name` targets of `StmtKind::AugAssign`, §4.6 #2).

### 4.2 Legal targets, invalid targets, and `RFC-0003` diagnostics

1. **Syntactic target validation (`crates/parser`)**:
   - **Valid targets**: `ExprKind::Name`, `ExprKind::Attribute`, and `ExprKind::Index`. (Because Typhoon's parser does not wrap single parenthesized expressions in a separate AST node, `(x) += 1` parses as `Name` just like `(x) = 1`.)
   - **Tuple targets (`a, b += 1, 2` or `(a, b) += (1, 2)`)**: Rejected at parse time with:
     - Error: `cannot use compound assignment with tuple unpacking`
     - Label on target: ``tuple unpacking is not allowed with `<op>=` ``
     - Help: `update each target on its own line`
   - **Other non-target expressions (`f() += 1`, `(a + b) += 1`, `1 += 2`, `s[0:2] += "x"`)**: Reuse the existing `StmtKind::Assign` diagnostic verbatim:
     - Error: `invalid assignment target`
     - Label on target: `cannot assign to this expression`
     - Help: ``assign to a variable, an attribute (`p.x`) or an index (`xs[0]`)``
   - **Unsupported indexed types (`s[0] += "a"`, `t[0] += 1`, `set_val[0] += 1`)**: Parsed as `Index` and rejected in `sema` with the existing ``cannot assign through an index into `<T>` `` diagnostic and its existing type-specific help (`str`, `tuple`, `set`).

2. **Binding mutability and initialization diagnostics (`crates/sema`, `RFC-0003` §4.2–§4.4)**:
   - Variable targets (`x op= rhs`) look up `x` in lexical `scope` first, then `consts`, reusing `reject_unbound_target`, `check_rebind`, and `check_name`'s definite-assignment check verbatim:
     - Immutable `let` binding: ``cannot assign twice to immutable variable `<name>` `` (help: ``consider making this binding mutable: `let mut <name>` ``).
     - Immutable function parameter: ``cannot assign to immutable parameter `<name>` `` (help: ``consider making this parameter mutable: `mut <name>: <T>` ``).
     - Immutable `for` loop variable: ``cannot assign to immutable loop variable `<name>` `` (help: ``consider making this binding mutable: `for mut <name> in ...` ``).
     - `self`: ``cannot assign to `self` `` (help: ``assign to a field instead, e.g. `self.x = ...` ``).
     - Top-level `const`: ``cannot assign to the constant `<name>` ``.
     - Undeclared name: ``cannot assign to undeclared variable `<name>` `` (help: ``declare it with `let <name> = ...` or `let mut <name> = ...` ``), binding a poisoned local to prevent cascading errors.
     - Uninitialized deferred local (`let [mut] x: T; x += 1`): because `x` is read before it is written, `sema` emits ``use of possibly-uninitialized variable `<name>` `` (and for immutable `let x: T`, compound assignment never serves as an initializing write).
   - **Heap-reference mutability boundary (`RFC-0003` §4.3)**: `p.x += 1`, `xs[0] += 1`, `d[k] += 1`, and (once `RFC-0009` lands) `b[i] += 1` are **allowed** when `p`, `xs`, `d`, or `b` is an immutable `let` binding, because `let` freezes the reference slot, not the heap object's contents. Conversely, `xs += [2]` or `b += b"!"` rebinds the local slot itself (under Option A1) and requires `let mut`. When a later RFC adds inline `@value struct`s, `v.x += 1` on a `let` binding will be rejected by the same shallow-slot rule as `v.x = ...`.

### 4.3 Target single-evaluation and evaluation order

Every sub-expression of `target` is evaluated **exactly once**, strictly **left to right**, before reading the old value, evaluating `rhs`, computing `old op rhs`, and writing back:

1. **Variable (`x op= rhs`)**:
   - Check that `x` is a declared, definitely initialized, rebindable local; read `old` (applying `narrowed_read` if `x` is narrowed).
   - Evaluate `rhs` and compute `new_val = old op rhs`.
   - Check assignability to `x`'s declared type, coerce if needed, update `mark_assigned`, and emit `hir::Stmt::Assign`.
2. **Struct field (`obj.field op= rhs`)**:
   - Evaluate `obj` once and bind it to a fresh hidden local (`declare_hidden("aug", obj.ty, ...)`). Caching `obj` even when `obj` is a local identifier is required for soundness: if `obj` is `let mut p` and `rhs` rebinds `p`, the write-back must still target the original object evaluated on the left.
   - Read `old = __obj.field`.
   - Evaluate `rhs` and compute `new_val = old op rhs`.
   - Check assignability to the field's declared type, coerce if needed, and emit `hir::Stmt::SetField { obj: Local(__obj), ... }`.
3. **Indexed slot (`base[index] op= rhs`, for `list<T>`, `dict<K, V>`, and `RFC-0009` `bytes`)**:
   - Evaluate `base` once into hidden local `__base`.
   - Evaluate `index` once into hidden local `__idx` (checking `int` for `list`/`bytes`, or dict key type `K` for `dict`).
   - Read `old = __base[__idx]` (bounds check for `list`/`bytes` or key lookup for `dict` runs **before** `rhs` is evaluated).
   - Evaluate `rhs` and compute `new_val = old op rhs`.
   - Check assignability to the element/value type (with `bytes` element type `int`), coerce if needed, and emit `SetIndex`, `DictSet`, or `RFC-0009`'s byte index store.

Edge cases governed by this order:

- **Missing dict key (`d[k] += 1`)**: Reading `__base[__idx]` runs before `rhs` and panics with `key not found: <repr(k)>` (`docs/DESIGN.md` §3.10), without evaluating `rhs` and without inserting a default entry.
- **Double table lookup on `dict`**: Lowering `d[k] op= rhs` to `DictGet` + `DictSet` probes the table twice (so for a custom `Hash` struct key, `__hash__` and `__eq__` are called twice). If `rhs` mutates `d` (e.g., deletes `k` or grows the table), `DictSet` re-validates and inserts/updates safely; a single-probe `DictUpdate` optimization is left additive (§4.11).
- **Container mutation during `rhs`**: Because `__idx` holds the evaluated index value, `xs[-1] += append_and_return(xs)` evaluates `-1` once, reads the original last element, runs `rhs`, and writes to the current `-1` slot (matching Python). If `rhs` shrinks `xs` so `__idx` is now out of range, the write-back bounds check catches it and panics cleanly.
- **Interaction with `?` (`RFC-0004`)**: `?` inside `base`, `index`, or `rhs` propagates `Err`/`None` at the exact point that sub-expression is evaluated. Short-circuiting in `base` or `index` prevents any read or `rhs` evaluation; short-circuiting in `rhs` leaves the target unmodified.

### 4.4 Per-type semantics

All built-in types evaluate `old op rhs` using `sema`'s existing binary-operator rules (`binary_values` in `crates/sema/src/exprs.rs`), with bidirectional type hint `Some(old.ty)` passed to `rhs` (so `xs += []` infers `[]` as `list<T>`):

| Type | Supported operators | Semantics & notes |
|---|---|---|
| `int` | `+=` `-=` `*=` `//=` `%=` `**=` `&=` `\|=` `^=` `<<=` `>>=` | Matches `docs/DESIGN.md` §4.3: 64-bit wrapping overflow (no panic); `//=` and `%=` use floor semantics and panic with `integer division by zero` on zero divisor; `**=` panics with `negative exponent in integer power` on negative exponent (`x **= 2` reuses `IntSquare`); `<<=` and `>>=` panic with `negative shift amount` on negative shift and yield `0` (or the sign bit for `>>=`) at 64 or more. **`/=` is rejected** on `int`: `int / int` yields `float`, which does not assign back to `int`; emit ``mismatched types: expected `int`, found `float` `` with help `` `/` on `int` produces `float`; use `//=` for integer floor division or declare the target as `float` ``. |
| `float` | `+=` `-=` `*=` `/=` `//=` `%=` `**=` | IEEE 754 binary64 per `docs/DESIGN.md` §4.3; `/=` by `0.0` produces `inf`/`-inf`/`nan` (no panic); `x **= 0.5` and `x **= 2.0` reuse `FloatSqrt`/`FloatSquare`. No implicit `int` → `float` promotion (`f += 1` reports the existing error suggesting `float(x)`). Bitwise compound operators report the existing ``bitwise operators require `int` operands``. |
| `str` | `+=` | Pure syntactic sugar for `s = s + rhs` (`rhs: str`), allocating a new immutable `str` and rebinding the target (§4.8). Other operators report the existing unsupported-operator diagnostics. |
| `list<T>` | `+=` | **Option A1 (Recommended, §7 Q1)**: evaluates `xs + ys` (`ys: list<T>`, creating a new list) and assigns it back to the target. Existing aliases are unaffected (`let mut a = [1]; let b = a; a += [2]` leaves `b == [1]`), and `let a = [1]; a += [2]` is a compile-time error. Under Option A2, `a += [2]` would instead extend in place so `b` observes `[1, 2]` (§6.1). |
| `bytes` (`RFC-0009`) | `+=` | **Option A1 (Recommended, §7 Q1)**: evaluates `b + c` (`c: bytes`, creating a new `bytes` object) and assigns it back to the target, leaving aliases unaffected (`a is not alias`) and requiring `let mut`. Consistent with `RFC-0009` §4.5 #6 (`b + s` is a type error), `b += "text"` is rejected with the existing mismatched-type diagnostic suggesting `encode()` or `extend()`. Element updates `b[i] += 1` work as `int` addition followed by `RFC-0009`'s range-checked byte store (`panic: byte must be in range(0, 256)`). |
| `dict<K, V>`, `set<T>` | *(none on container)* | Neither `dict` nor `set` defines binary operators today (`d1 \|= d2`, `s1 \|= s2` report the existing unsupported-operator diagnostics). Indexed updates `d[k] op= v` work whenever `V` supports `op=`. |
| `bool`, `tuple`, `enum` | *(none)* | No built-in binary arithmetic/bitwise operators; all compound operators report the existing unsupported-operator diagnostics. |
| `T \| None`, `Result<T, E>` | *(narrowed local only)* | Unnarrowed `T \| None` or `Result<T, E>` reports the existing `narrow it first` diagnostic. On a narrowed `let mut x: T \| None` local (`if x is not None { x += 1 }`), reading `x` yields `T`, `old op rhs` yields `T`, and write-back widens `T` to `T \| None` (narrowing after the statement follows plain `x = ...`, see §4.6 #2 and §7). On a narrowed `Result<T, E>`, write-back rejects assigning `T` to `Result<T, E>` because `T` never implicitly wraps in `Ok(...)` (`RFC-0004`). |

Runtime errors during compound assignment (integer division/modulo by zero, negative integer exponent, negative shift amount, out-of-bounds index, missing dict key, out-of-range byte store) are uncatchable panics (`exit 101`), never `Result`s, matching `RFC-0004` and `docs/DESIGN.md` §4.3.

### 4.5 User `struct`s and generics

1. **Dispatch to existing dunders (Option B1, Recommended, §7 Q2)**:
   - When `old.ty` is a `struct` (concrete or an opaque bounded generic type parameter), `sema` dispatches `old op rhs` through `class_binary` (`crates/sema/src/dunder.rs`), which resolves the existing dunder method (`__add__`, `__sub__`, `__mul__`, `__truediv__`, `__floordiv__`, `__mod__`) from either an inherent `impl` or a trait `impl`.
   - `rhs` is checked against the dunder's parameter type (supporting heterogeneous operands such as `fn __mul__(self, k: float) -> Vec2` for `v *= 2.0`), and the dunder's return type must be assignable back to the target's slot type (otherwise reporting the standard mismatched-type diagnostic).
   - Operators without overloadable dunders (`**=`, `&=`, `|=`, `^=`, `<<=`, `>>=`) reuse `no_dunder` (``only `+ - * / // %` and unary `-` can be overloaded``).
   - No new dunders (`__iadd__`–`__imod__`) and no new built-in traits (`AddAssign`–`ModAssign`) are added, avoiding pre-committing a `mut self` receiver model before a future `@value struct` RFC (§6.2).
2. **Generics**:
   - **Checked generics (`docs/DESIGN.md` §3.11)**: Because `Add`, `Sub`, `Mul`, `Div`, `FloorDiv`, and `Mod` already return `Self` and are implemented by `int`, `float`, `str` (`Add`), `list<T>` (`Add`), `bytes` (`Add`, `RFC-0009` §4.8 #1), and user structs, `fn f<T: Add>(mut x: T, y: T) { x += y }` checks cleanly at definition time and behaves uniformly across every conforming type.
   - **Template generics**: Unconstrained `fn f<T>(mut x: T, y: T) { x += y }` checks the compound assignment at each monomorphized instantiation, matching binary operators.

### 4.6 Lowering, loop narrowing, backends, and the zero-diff invariant

1. **HIR lowering (`crates/sema`)**:
   - `x op= rhs` lowers to `hir::Stmt::Assign { local, value: new_val }`.
   - `obj.field op= rhs` lowers to `hir::Stmt::Group([Assign(__obj, obj), SetField(__obj, class, field, new_val)])`.
   - `base[index] op= rhs` lowers to `hir::Stmt::Group([Assign(__base, base), Assign(__idx, index), <store>(__base, __idx, new_val)])` (where `<store>` is `SetIndex`, `DictSet`, or `RFC-0009`'s `bytes` index store), and `old` inside `new_val` reads `Local(__base)` and `Local(__idx)` (so `old` is evaluated before `rhs` when `binary_values` / `class_binary` emits the left-to-right operands).
   - Note on `int` / `float` evaluation order when `rhs` has side effects: because `old` is a `GetField` / `Index` / `DictGet` (or `RFC-0009` `bytes` index read) expression inside `new_val`'s `lhs` and both backends evaluate binary `lhs` before `rhs`, reading `old` always precedes `rhs`. To make that order explicit and robust even if `new_val` reorders or folds (e.g., if a future optimization inspects `lhs`), `sema` binds `old` to a hidden local when `old` can panic or read mutable heap state (`GetField`, `Index`, `DictGet`, and `RFC-0009` `bytes` index reads), ensuring the sequence is unambiguously `__base` → `__idx` → `__old = __base[__idx]` → `rhs` → `op` → write-back.
2. **Loop narrowing invalidation (`crates/sema/src/narrow.rs`)**:
   - `assigned_names` must handle `ast::StmtKind::AugAssign { target, .. }` alongside `ast::StmtKind::Assign { target, .. }`, calling `target_names(target, shadowed, out)`. Without this, a `while` or `for` body containing `x += 1` on a narrowed outer `let mut x: int | None` would fail to invalidate loop-carried narrowing on `x`.
   - For non-loop statements (`if x is not None { x += 1 }`), `x += 1` calls `mark_assigned` identically to `x = x + 1` (see §7 *To verify during implementation* regarding `coerce` vs. `mark_assigned` ordering).
3. **Zero backend, runtime, and playground changes**:
   - Under Options A1 and B1, `crates/codegen`, `crates/codegen-wasm`, and `crates/runtime` require **zero** modifications.
   - `web/main.js` already tokenizes all 12 compound operators as single `"operator"` tokens (lines 207–210), so the playground requires zero changes.
   - Both backends produce identical observable behavior by construction.
4. **Zero-diff invariant**:
   - Any program that does not use compound assignment produces byte-identical LLVM IR and a byte-identical user WebAssembly module. Existing IR and WAT snapshots must show zero diff.

### 4.7 Relationships with `RFC-0008`, `RFC-0009`, and `RFC-0010`

- **`RFC-0008` (Enums and Pattern Matching)**: `match` arm blocks (`Pat => { ... }`) accept compound assignment like any other block; pattern bindings follow `[mut]` (`x` rejects `x += 1`, `mut x` allows it); enum payloads are immutable values so no field compound assignment applies to them. Whichever of `RFC-0008` and this RFC lands second ensures `narrow.rs`'s `assigned_names` recurses into `StmtKind::Match` arms for `AugAssign` and adds an integration golden case.
- **`RFC-0009` (Bytes and Growable Buffers)**: `b += c` lowers through `RFC-0009`'s `bytes + bytes` (`Add`, §4.8 #1) under Option A1, matching `RFC-0009` §4.16's explicit note; `b[i] += 1` lowers through `RFC-0009`'s byte index read and range-checked write; `b += "text"` stays a compile error. Whichever of `RFC-0009` and this RFC lands second adds `bytes` compound-assignment integration cases (§4.10).
- **`RFC-0010` (Standard Library Services)**: No compiler interaction; services and CLI tools use compound assignment normally for counters, offsets, and accumulators.

### 4.8 String concatenation in loops and milestone `M4`

`str` is immutable and shared by reference with layout `{ byte_len: i64, char_len: i64, bytes }` (`crates/runtime/src/lib.rs`)—it has no `cap` field—and Boehm GC has no reference counts (`docs/DESIGN.md` §5.1). Therefore Typhoon cannot perform CPython's `refcnt == 1` in-place `realloc` optimization on `s += chunk`.

Accordingly, `s += chunk` is strictly syntactic sugar for `s = s + chunk` and **does not** eliminate O(n²) allocation in a loop. Consistent with `RFC-0009` §4.12 #4, the division of labor stays explicit:

- **Compound assignment (`RFC-0011`)**: Concise update syntax; never changes `str`'s representation or ABI, and adds no hidden builder or rope.
- **User code assembling text or bytes in a loop**: Collect pieces in a `list<str>` and finish with `"".join(parts)`, or append into a `bytes` buffer (`buf.extend(chunk)`) and finish with `buf.decode()`.
- **Milestone `M4` string optimization**: Stays inside the runtime and codegen (`join` writing directly into its result, multi-part concatenation in one allocation, f-strings, and `print`).

### 4.9 Superseded decisions and documentation updates

Upon acceptance, these documents are updated:

- **`docs/DESIGN.md` §3.4 / §3.6 / §3.9**: Document all 12 compound assignment operators, statement-only position, single-evaluation left-to-right semantics, and `>>=` splitting in nested type arguments.
- **`docs/DESIGN.md` §8**: The `H1` milestone row links `RFC-0011`.
- **`crates/ast/src/nodes.rs` & `crates/lexer/src/token.rs` doc comments**: Remove notes stating that augmented assignment is unsupported.

### 4.10 Golden tests and verification

Every new golden case must execute in CI on both backends. Because `crates/driver/tests/golden.rs` ignores cases whose `# milestone:` ranks above `CURRENT_MILESTONE` (`"M3"` today) and CI does not set `TYPHOON_MILESTONE`, tagging new cases with `H1` while `CURRENT_MILESTONE` is `"M3"` would silently skip them. As established by `RFC-0008` and `RFC-0009`, the implementation PR must tag every new case with the milestone enforced by `CURRENT_MILESTONE` when it lands (or raise `CURRENT_MILESTONE` in the same PR), and the CI golden summary **must report `0 ignored`**.

1. **This RFC's cases** (added in this RFC's implementation PR; independent of `RFC-0008` and `RFC-0009`):
   - **`tests/run`, scalars & bitwise**: All 11 `int` operators (`+= -= *= //= %= **= &= |= ^= <<= >>=`), all 7 `float` operators (`+= -= *= /= //= %= **=`), wrapping `int` overflow, `x **= 2` / `f **= 0.5` / `f **= 2.0`, and `float /= 0.0`.
   - **`tests/run`, targets & evaluation order**: `let mut` local, `mut` parameter, `for mut` variable; struct field on an immutable `let` binding; `list[i]` (including negative indices) and `dict[k]` on immutable `let` bindings; side-effecting `get_obj().x += rhs()`, `get_list()[get_idx()] += rhs()`, and `get_dict()[get_key()] += rhs()` printing traces that prove exact single evaluation and left-to-right order; `let mut p = a; p.x += rebind_p()` verifying write-back targets the original `p`; and `xs[-1] += append_and_return(xs)`.
   - **`tests/run`, `str`, `list`, aliasing, and generics**: `str +=`; `list +=` including `xs += []` (bidirectional hint) and aliasing check (`let mut a = [1]; let b = a; a += [2]` leaves `b == [1]`); user `struct` with `impl Add` and heterogeneous `__mul__(self, k: float) -> Vec2`; checked generic `<T: Add>` and unconstrained template generic; `?` propagation inside `base`, `index`, and `rhs` verifying early return leaves target unchanged; nested generic close `let xs: list<list<int>>=[]`.
   - **Panics** (`tests/run` with `# exit: 101` and `# stderr-exact:`): `d["missing"] += side_effect()` (proving `rhs` does not run before the missing-key panic), `xs[99] += side_effect()`, `n //= 0`, `n %= 0`, `n **= -1`, `n <<= -1`.
   - **`tests/fail`**: Immutable `let`, immutable parameter, immutable `for` variable, `self`, `const`, undeclared variable, uninitialized deferred `let mut x: int; x += 1`; `int /= int` (checking the `//=` help); `float += 1` (no implicit promotion) and `float &= 1`; tuple unpacking `a, b += 1, 2` and `(a, b) += (1, 2)`; non-target `f() += 1`; `s[0] += "a"` and `t[0] += 1`; chained `a += b += 1` and expression position `let y = (x += 1)`; immutable `let xs = [1]; xs += [2]` (under A1); `struct` without dunder and `struct` with `&=`; `d1 |= d2`; narrowed `Result<int, str>` write-back; loop-carried narrowing invalidated by `x += 1` inside `while`/`for`.
   - **Existing test updates**: Replace `tests/fail/augmented_assignment.ty` (which currently tests the old "not supported yet" error) and update `crates/parser/tests/errors.rs` and `crates/lexer/tests/tokens.rs` snapshots.
2. **Integration cases** (added by whichever implementation lands second):
   - **With `RFC-0009` (`bytes`)**: `b += c` aliasing check (`let mut a = b"hi"; let alias = a; a += b"!"` leaves `alias == b"hi"` and `a is not alias`), `b[i] += 1` (including negative index and panic on `> 255`), and `tests/fail` for `let b = b"hi"; b += b"!"` and `b += "str"`.
   - **With `RFC-0008` (`match`)**: compound assignment inside `match` arms, `mut` vs. immutable pattern bindings, and loop narrowing invalidation when `x += 1` appears inside a `match` arm in a loop.
3. **Gate**: Full CI (`fmt`, `clippy`, unit tests, native and `wasmtime` golden suites with `0 ignored`), zero diff on existing LLVM IR and WAT snapshots, `web/build.sh`, and `bench/compile_time.py --check`.

### 4.11 Future possibilities

Each item below is additive and compatible with this RFC:

- **Single-probe dict update**: A dedicated `hir::Stmt::DictUpdate` + runtime helper to avoid hashing and probing `d[k] op= v` twice when `k` is a `struct` with custom `Hash` or in hot counter loops.
- **In-place assignment dunders / traits**: Adding `__iadd__`–`__imod__` and `AddAssign`–`ModAssign` if a later `@value struct` RFC introduces `mut self` receivers.
- **Set and dict binary/compound operators**: Supporting `|=` / `&=` / `-=` / `^=` on `set<T>` or `|=` on `dict<K, V>` if a later RFC defines the corresponding binary operators.
- **Fixed-width numerics**: Once fixed-width integer and float types (`i32`, `u64`, `f32`, etc.) are implemented, compound assignment extends to them directly through `binary_values`.

## 5. Drawbacks

1. **Non-Python container aliasing under Option A1**: Programmers coming from Python expect `a += [2]` on a `list` (or `bytes`) to mutate `a` in place and be visible through aliases, in amortized O(m) time. Under Option A1, `a += [2]` allocates a new container, copies `a`, and leaves aliases unchanged—making `+=` inside a loop O(n²) unless the programmer uses `.append(...)` or `bytes.extend(...)`.
2. **No in-place overload for user structs under Option B1**: A user-defined matrix or big-integer `struct` cannot avoid allocating a temporary result on `m += other` until an explicit in-place method (`m.add_assign(other)`) or a future `__iadd__` dunder is used.
3. **Double lookup on `d[k] op= v`**: Lowering dict compound assignment to `DictGet` + `DictSet` probes the hash table twice and invokes `__hash__` / `__eq__` twice for custom `Hash` struct keys until a future single-probe optimization lands.
4. **No tuple compound assignment**: `a, b += 1, 2` is rejected (matching Python and Rust), requiring separate statements.

## 6. Alternatives

§6.1–§6.2 correspond to the two open review questions in §7 (`A1`–`A2` and `B1`–`B2`). §6.3–§6.5 record settled choices (*Chosen*) unless reopened during review.

### 6.1 Mutable container semantics (`list` and `bytes` `+=`)

- **Option A1 (Recommended): Allocate and rebind (`a = a + b` semantics)**. `xs += ys` and `b += c` compute `a + b` and assign the new object back to the target; existing aliases are unchanged, and rebinding requires `let mut`.
  - *Strengths*: Completely consistent with `RFC-0003`'s binding-level `let mut`; matches checked generics (`fn f<T: Add>(mut x: T, y: T) { x += y }` behaves identically for `int`, `str`, `list`, `bytes`, and structs); aligns with `RFC-0009` §4.5 #6 (`b + s` is an error, while `b.extend(s)` mutates in place and accepts `str`); requires zero runtime or backend changes (`list` has no `ty_list_extend` today), keeping the implementation small and frontend-only.
  - *Trade-offs*: Diverges from Python's in-place `list.__iadd__` / `bytearray.__iadd__`; repeated `+=` in a loop is O(n²), so builders must call `.append` / `.extend` (§5 #1).
- **Option A2: Mutate `list` and `bytes` in place** (amortized O(m), visible through aliases).
  - *Strengths*: Matches Python `list` and `bytearray` intuition and avoids O(n²) copying on `xs += chunk` / `b += chunk`.
  - *Trade-offs*: Conflicts with `RFC-0003`'s `let` / `let mut` boundary—either `let a = [1]; a += [2]` is permitted (making whether `+=` needs `mut` depend on the target type and breaking uniform `<T: Add>` checking), or `let mut a` is still required even though `a` is never rebound and aliases are mutated anyway; creates a conflict on `bytes += str` (contradicting `b + s` being an error); and requires adding `ty_list_extend` (with self-extend `xs += xs` safety) plus lowering in both `codegen` and `codegen-wasm`.

### 6.2 User `struct` compound assignment dunders

- **Option B1 (Recommended): Reuse existing binary dunders (`__add__`–`__mod__`) only**. No new `__iadd__`–`__imod__` dunders or `AddAssign`–`ModAssign` built-in traits.
  - *Strengths*: Zero new traits; checked generics using existing `<T: Add>`–`<T: Mod>` bounds gain compound assignment automatically; heterogeneous right-hand operands (`v *= 2.0`) work out of the box; avoids committing to a `mut self` or in-place mutation trait design before a future `@value struct` RFC (`RFC-0003` §4.9); adding `__iadd__` later remains backward compatible (§4.11).
  - *Trade-offs*: Structs cannot optimize `x += y` to mutate in place without an explicit method (§5 #2).
- **Option B2: Add `__iadd__`–`__imod__` dunders and `AddAssign`–`ModAssign` traits now**.
  - *Strengths*: Enables zero-allocation in-place updates on mutable structs.
  - *Trade-offs*: Doubles the arithmetic trait surface, forces immediate decisions on `let` vs. `let mut` and `self` vs. `mut self` (mirroring Option A2's conflict with `RFC-0003`), and splits generic bounds between `Add` and `AddAssign`.

### 6.3 Operator set *(Chosen)*

- **Option O1 *(Chosen)*: All 12 `ast::BinOp` operators** (`+= -= *= /= //= %= **= &= |= ^= <<= >>=`), excluding logical `and`/`or`. *Strengths*: 1-to-1 symmetry with `BinOp`; covers bitmask and shift updates needed by parsers, protocols, and the self-hosted compiler without revisiting the lexer later. *Trade-offs*: Adds 8 lexer tokens and one `GtGtEq` split arm in `eat_type_args_close`.
- **Option O2: Arithmetic subset only** (4 or 7 operators). *Trade-offs*: Omits `|=`, `&=`, `^=`, `<<=`, `>>=`, forcing a second lexer/parser pass later.

### 6.4 Target evaluation strategy *(Chosen)*

- **Option E1 *(Chosen)*: Lower in `sema` with hidden locals (`hir::Stmt::Group`)** so every target sub-expression executes once, left to right (§4.3). *Strengths*: Sound with side effects, rebinding in `rhs`, and `?`; zero backend changes. *Trade-offs*: Two hash probes on `d[k] op= v` until a future `DictUpdate` optimization.
- **Option E2: Syntactic AST desugaring (`target = target op rhs`)**. *Trade-offs*: Duplicates side effects in `xs[f()] += 1` and `get_obj().x += 1`; unacceptable.

### 6.5 `str +=` performance strategy *(Chosen)*

- **Option S1 *(Chosen)*: Pure syntactic sugar (`s = s + rhs`)**, leaving loop concatenation to `list<str>` + `"".join(...)`, `bytes.extend`, and milestone `M4` (§4.8). *Strengths*: Preserves `str`'s `{ byte_len, char_len, bytes }` ABI (`RFC-0009` §4.10 #4) and Boehm GC simplicity.
- **Option S2: Add a `cap` field or rope representation to `str`**. *Trade-offs*: Breaks `str`'s fixed layout ABI, complicates every `str` consumer and FFI boundary, and still cannot safely mutate aliased strings without reference counts.

## 7. Unresolved questions

1. **Mutable container (`list` and `bytes`) `+=` semantics (§6.1)**:
   - **A1 (Recommended)**: Allocate and rebind (`a = a + b` semantics; requires `let mut`; aliases unaffected; zero runtime/backend changes; buffers keep using `.append` / `.extend`).
   - **A2**: Mutate in place like Python (amortized O(m), visible through aliases; requires deciding whether `let` bindings allow `+=` and adding `ty_list_extend` + dual-backend lowering).
2. **User `struct` compound assignment dunders (§6.2)**:
   - **B1 (Recommended)**: Dispatch only to existing `__add__`–`__mod__`, with no new `__iadd__` dunders or `*Assign` traits.
   - **B2**: Add `__iadd__`–`__imod__` dunders and `AddAssign`–`ModAssign` built-in traits now.

**To verify during implementation.** The following points have not been tested against the toolchain yet; the implementation PR reports them, and any finding that contradicts this RFC reopens the corresponding detail:

- Exact impact of the 8 new lexer tokens and the `GtGtEq` split in `eat_type_args_close` on existing lexer and parser test snapshots (`crates/lexer/tests/tokens.rs`, `crates/parser/tests/errors.rs`, and `tests/fail/augmented_assignment.ty`).
- Narrowing behavior after assigning a non-`None` `T` into a narrowed `T | None` local: `crates/sema/src/bindings.rs` currently calls `coerce` before `mark_assigned`, so `value.ty` is already `T | None` when `mark_assigned` inspects it (dropping narrowing, whereas `RFC-0003` §4.4 #3 states that widening `T` to `T | None` preserves `NotNone`). Verify how plain `x = x + 1` behaves on a narrowed `int | None` local today and ensure `x += 1` matches it (or align both if `bindings.rs` is fixed separately).
- Runtime overhead of the double hash lookup (`DictGet` + `DictSet`) for `d[k] += 1` in hot counter loops and its practical impact on custom `Hash` struct keys (invoking `__hash__` and `__eq__` twice).

## 8. Decision record

| Field | Value |
|---|---|
| **Date** | TBD |
| **Status** | Draft |
| **Outcome** | Pending review |
| **Decision rationale** | Pending review of the unresolved questions in §7. |
