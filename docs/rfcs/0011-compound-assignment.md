# RFC-0011: Compound Assignment

- **RFC Number**: 0011
- **Title**: Compound Assignment
- **Status**: Accepted
- **Start Date**: 2026-12-13
- **Decision Date**: 2026-12-13
- **Depends on**: RFC-0002 (Accepted, [#54](https://github.com/Kilerd/typhoon/pull/54)), RFC-0003 (Accepted, [#57](https://github.com/Kilerd/typhoon/pull/57)), RFC-0004 (Accepted, [#59](https://github.com/Kilerd/typhoon/pull/59))
- **Related**: RFC-0008 (Enums and Pattern Matching, Accepted, [#72](https://github.com/Kilerd/typhoon/pull/72)), RFC-0009 (Bytes and Growable Buffers, Accepted, [#74](https://github.com/Kilerd/typhoon/pull/74)), RFC-0010 (Standard Library Services, Accepted, [#75](https://github.com/Kilerd/typhoon/pull/75))
- **Implementation Order**: After RFC-0001–RFC-0007 (all implemented); independent of RFC-0008, RFC-0009, and RFC-0010. Scheduled in milestone `H1` of `docs/DESIGN.md` §8; integration cases combining compound assignment with `bytes` or `match` are added by whichever implementation lands second (§4.11).
- **Tracking**: [#78](https://github.com/Kilerd/typhoon/pull/78)

## 1. Summary

This RFC adds statement-level compound assignment operators (`+=`, `-=`, `*=`, `/=`, `//=`, `%=`, `**=`, `&=`, `|=`, `^=`, `<<=`, `>>=`) to Typhoon:

1. **All 12 binary operators**: One compound form for every arithmetic and bitwise operator in `ast::BinOp`, with no logical compound operators (`and=`, `or=`). Compound assignment is always a statement and never an expression.
2. **Single evaluation of the target**: Legal targets are variables (`x`), struct fields (`obj.field`), and indexed slots (`xs[i]`, `d[k]`, and `b[i]` once `RFC-0009` lands); tuple unpacking targets (`a, b += 1, 2`) are rejected. Target sub-expressions are evaluated left to right and **exactly once** before reading the existing value, evaluating the right-hand side, and writing the result back.
3. **Consistent binding mutability, container deferral, and reserved dunders**: Variable targets reuse `RFC-0003`'s `let mut` / `mut param` / `for mut` rules and diagnostics verbatim, while field and index targets on immutable `let` heap references (`p.x += 1`, `xs[0] += 1`, `d[k] += 1`) remain allowed. Under the accepted choice in §7 (Option A3, §6.1), concrete `list<T>` and `bytes` targets (and unconstrained template instantiations) reject `+=` in this version with targeted help pointing to `.append` / `.extend` or explicit `a = a + b`, while checked `<T: Add>` generic instances execute `+=` with allocate-and-rebind semantics (Option A1). User `struct`s dispatch to existing binary dunders (`__add__`–`__mod__`) and the 12 `__i<op>__` method names are reserved so future in-place dunders remain backward compatible (§6.2 Option B1, *Chosen*).
4. **Frontend-only lowering with zero backend diff**: `sema` lowers every compound assignment to existing HIR nodes (`Assign`, `SetField`, `SetIndex`, `DictSet`, `Group`, and hidden locals). Both backends (`codegen` and `codegen-wasm`) and `runtime` require zero changes, and programs that compile both before and after this RFC and do not use compound assignment compile to byte-identical LLVM IR and user WebAssembly modules.

Design options are compared in §6; the decision record is in §8.

## 2. Motivation

Today, `+=`, `-=`, `*=`, and `/=` are lexed only so the parser can reject them with `augmented assignment is not supported yet`, while the other eight forms (`//=`, `%=`, `**=`, `&=`, `|=`, `^=`, `<<=`, `>>=`) split into a binary operator followed by `=`. Every counter increment, running total, bitmask update, field accumulation, and indexed table update must repeat its target on both sides:

```typhoon
counts[key] = counts[key] + 1
state.offset = state.offset + n
flags = flags | MASK_READY
```

Repeating a complex target expression is noisy, error-prone when the index or receiver expression has side effects or involves a call (`table[next_slot()] = table[next_slot()] + 1` evaluates `next_slot()` twice unless manually hoisted into a temporary), and adds friction across protocol parsers, HTTP handlers, and compiler passes (`H1`–`H3` and `B2`–`B4` in `docs/DESIGN.md` §8).

This RFC is strictly about concise, single-evaluation update syntax: it does **not** address O(n²) string concatenation in loops, which remains the responsibility of `list<str>` + `"".join(...)`, `bytes.extend(...)` (`RFC-0009`), and milestone `M4`'s string runtime work (§4.8).

| Goal | Requirement on the design |
|---|---|
| Python-like readability | Familiar Python operator spellings (`+=`, `//=`, `**=`, `<<=`, etc.), statement-only, with no surprise target re-evaluation. |
| Rust-like strong typing | Preserves `RFC-0003` `let` vs. `let mut`, no implicit numeric promotion (`int /= int` rejected rather than silently narrowing), checked generics (`<T: Add>`) work uniformly. |
| `struct`, not `class` | Reuses existing `impl` / trait dunders without doubling the trait hierarchy or pre-committing a `mut self` model, while reserving `__i<op>__` names for future compatibility. |
| Compiled, single binary, fast builds | Small frontend-only change; zero impact on programs that do not use compound assignment; negligible compile-time cost. |
| Performance close to Go | Lowering through hidden locals promotes cleanly under `clang -O2` `mem2reg` with zero extra runtime calls or allocations for scalar updates. |
| Two backends, one behavior | Lowered once in `sema` to existing HIR; native LLVM and WebAssembly match identically (subject only to existing float contraction rules, §4.6 #3). |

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

### 3.3 Strings and mutable containers

On `str`, `+=` is shorthand for `s = s + rhs` and allocates a new immutable string. Under Option A3 (§6.1, §8), concrete `list<T>` and `bytes` values do **not** define `+=` yet, so callers write explicit in-place `.append(...)` / `.extend(...)` or explicit rebinding `xs = xs + ys`:

```typhoon
fn main() {
    let mut msg = "hello"
    msg += ", typhoon"

    let xs = [1, 2]
    xs.append(3)                        # in-place mutation (visible through aliases)

    let mut ys = [1, 2]
    let alias = ys
    ys = ys + [3, 4]                    # explicit allocation and rebinding
    print(msg)
    print(xs, ys, alias)
}
```

Expected output:

```text
hello, typhoon
[1, 2, 3] [1, 2, 3, 4] [1, 2]
```

Building text or byte sequences in a loop should use `list<str>` with `"".join(...)` or `bytes.extend(...)` (`RFC-0009`), not repeated `+=` (§4.8).

### 3.4 User `struct`s and checked generics

Compound assignment on a user `struct` calls its existing binary dunder (`__add__`, `__sub__`, `__mul__`, `__truediv__`, `__floordiv__`, `__mod__`), including heterogeneous right-hand operands such as scaling a vector by a `float`. Checked generics with existing arithmetic bounds always dispatch through the trait's binary operator:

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

    # 8. error: `+=` is not defined for `list<int>` (under Option A3)
    #    (help: use `xs.append(item)` to add one element in place, or `xs = xs + ys` ...)
    # let mut xs = [1]
    # xs += [2]
}
```

Runtime failures follow the underlying read, operator, and write rules: `d["missing"] += 1` panics with `key not found: "missing"` before evaluating the right-hand side, `xs[99] += 1` panics with `list index out of range`, `n //= 0` and `n %= 0` panic with `integer division by zero`, `n **= -1` panics with `negative exponent in integer power`, and `n <<= -1` panics with `negative shift amount` (all uncatchable, exit status 101).

## 4. Reference-level design

> This section specifies the accepted design: Option A3 (§6.1, §8) and the choices in §6.2–§6.5.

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
   - **Recovery on trailing commas**: On a rejected tuple target (`a, b += 1, 2`), the parser consumes the right-hand side with `parse_expr_or_bare_tuple()` before `expect_stmt_end` so the statement reports one diagnostic (`cannot use compound assignment with tuple unpacking`) rather than a second trailing-comma error. On a non-tuple target (`x += 1, 2`), `parse_expr()` stops before `,` and `expect_stmt_end("an assignment")` reports the unexpected `,` as usual.

4. **AST (`crates/ast`)**: Add one statement variant to `StmtKind`:
   ```rust
   AugAssign {
       target: Expr,
       op: BinOp,
       op_span: Span,
       value: Expr,
   }
   ```
   Update `crates/ast/src/dump.rs` and `crates/sema/src/modules/qualify.rs` (walking `target` and `value` identically to `StmtKind::Assign`). `crates/sema/src/narrow.rs` requires no change (§4.6 #2).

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
   - **Concrete `list<T>` and `bytes` targets under Option A3**: Outside definition-checked generic instances (§4.5 #3), `sema` inspects the **read value's type after narrowing (`old.ty`)**—not the declared slot type—so a narrowed `list<T> | None` or `bytes | None` triggers the same rule as a plain `list<T>` or `bytes` target. For **any** compound operator on such a target (whether `let`, `let mut`, parameter, field, or index), `sema` checks operator support before `check_rebind` and suppresses `check_rebind`'s `mut` suggestion: `+=` emits §4.4's targeted deferral diagnostic, and all other compound operators (`-=`, `*=`, etc.) emit the existing unsupported-operator diagnostic, so the compiler never misleads a caller into adding `mut` to a `list` or `bytes` parameter only to fail again (§6.1).
   - **Heap-reference mutability boundary (`RFC-0003` §4.3)**: `p.x += 1`, `xs[0] += 1`, `d[k] += 1`, and (once `RFC-0009` lands) `b[i] += 1` are **allowed** when `p`, `xs`, `d`, or `b` is an immutable `let` binding, because `let` freezes the reference slot, not the heap object's contents. When a later RFC adds inline `@value struct`s, `v.x += 1` on a `let` binding will be rejected by the same shallow-slot rule as `v.x = ...`.

### 4.3 Target single-evaluation and evaluation order

Every sub-expression of `target` is evaluated **exactly once**, strictly **left to right**, before reading the old value, evaluating `rhs`, computing `old op rhs`, and writing back:

1. **Variable (`x op= rhs`)**:
   - Check that `x` is a declared, definitely initialized, rebindable local (subject to §4.2 #2's early check for `list`/`bytes` targets); read `old` (applying `narrowed_read` if `x` is narrowed).
   - Evaluate `rhs` and compute `new_val = old op rhs`.
   - Check assignability of `new_val.ty` to **both** `old.ty` and `x`'s declared type (`old.ty == declared` unless `x` is narrowed; for a narrowed `T | None` local, checking `old.ty == T` rejects an inherent dunder returning `T | None` and proves write-back never stores `None`), update narrowing using `new_val.ty` **before** widening coercion (§4.6 #2), coerce if needed, and emit `hir::Stmt::Assign`.
2. **Struct field (`obj.field op= rhs`)**:
   - Evaluate `obj` once and bind it to a fresh hidden local `__obj` (`declare_hidden("aug", obj.ty, ...)`). Because `obj` can be an arbitrary expression (a function call `get_obj().x += rhs()`, or a chained field `h.p.x += mutate_h(h)` where `mutate_h` reassigns `h.p = other`), unconditionally caching `obj` guarantees single evaluation and ensures write-back targets the original object evaluated on the left.
   - Read `old = __obj.field` into a fresh hidden local `__old`.
   - Evaluate `rhs` and compute `new_val = __old op rhs`.
   - Check assignability to the field's declared type, coerce if needed, and emit `hir::Stmt::SetField { obj: Local(__obj), ... }`.
3. **Indexed slot (`base[index] op= rhs`, for `list<T>`, `dict<K, V>`, and `RFC-0009` `bytes`)**:
   - Evaluate `base` once into hidden local `__base`.
   - Evaluate `index` once into hidden local `__idx` (checking `int` for `list`/`bytes`, or dict key type `K` for `dict`).
   - Read `old = __base[__idx]` into hidden local `__old` (bounds check for `list`/`bytes` or key lookup for `dict` runs **before** `rhs` is evaluated).
   - Evaluate `rhs` and compute `new_val = __old op rhs`.
   - Check assignability to the element/value type (with `bytes` element type `int`), coerce if needed, and emit `SetIndex`, `DictSet`, or `RFC-0009`'s byte index store.

Edge cases governed by this order:

- **Missing dict key (`d[k] += 1`)**: Reading `__base[__idx]` runs before `rhs` and panics with `key not found: <repr(k)>` (`docs/DESIGN.md` §3.10), without evaluating `rhs` and without inserting a default entry.
- **Custom `Hash` keys and dict mutation during `rhs`**: The number of times `d[k] op= rhs` invokes a custom `Hash` key's `__hash__` and `__eq__` methods is **unspecified**—the initial lowering via `DictGet` + `DictSet` probes the table twice (matching Python's `d[k] += v`), while a future single-probe lowering may probe once (§4.12); programs and golden tests must not depend on a specific call count. If `rhs` deletes `k` from `d`, `DictSet` re-inserts `k` at the end of `d`'s insertion order (`docs/DESIGN.md` §3.10, matching Python); if `rhs` grows `d`, `DictSet` safely probes the current table.
- **Container mutation during `rhs`**: Because `__idx` holds the evaluated index value, `xs[-1] += append_and_return(xs)` evaluates `-1` once, reads the original last element, runs `rhs`, and writes to the current `-1` slot (matching Python). If `rhs` shrinks `xs` so `__idx` is now out of range, the write-back bounds check catches it and panics cleanly.
- **Interaction with `?` (`RFC-0004`)**: `?` inside `base`, `index`, or `rhs` propagates `Err`/`None` at the exact point that sub-expression is evaluated. Short-circuiting in `base` or `index` prevents any read or `rhs` evaluation; short-circuiting in `rhs` leaves the target unmodified.

### 4.4 Per-type semantics

All built-in types evaluate `old op rhs` using `sema`'s existing binary-operator rules (`binary_values` in `crates/sema/src/exprs.rs`), with bidirectional type hint `Some(old.ty)` passed to `rhs`:

| Type | Supported operators | Semantics & notes |
|---|---|---|
| `int` | `+=` `-=` `*=` `//=` `%=` `**=` `&=` `\|=` `^=` `<<=` `>>=` | Matches `docs/DESIGN.md` §4.3: 64-bit wrapping overflow (no panic); `//=` and `%=` use floor semantics and panic with `integer division by zero` on zero divisor; `**=` panics with `negative exponent in integer power` on negative exponent (`x **= 2` reuses `IntSquare`); `<<=` and `>>=` panic with `negative shift amount` on negative shift and yield `0` (or the sign bit for `>>=`) at 64 or more. **`/=` is rejected** on `int`: `int / int` yields `float`, which does not assign back to `int`; emit ``mismatched types: expected `int`, found `float` `` with help `` `/` on `int` produces `float`; use `//=` for integer floor division or declare the target as `float` ``. |
| `float` | `+=` `-=` `*=` `/=` `//=` `%=` `**=` | IEEE 754 binary64 per `docs/DESIGN.md` §4.3; `/=` by `0.0` produces `inf`/`-inf`/`nan` (no panic); `x **= 0.5` and `x **= 2.0` reuse `FloatSqrt`/`FloatSquare`. No implicit `int` → `float` promotion (`f += 1` reports the existing error suggesting `float(x)`). Bitwise compound operators with matching `float` operands (`f &= 1.0`) report the existing ``bitwise operators require `int` operands`` (while `f &= 1` reports `mismatched types` first). |
| `str` | `+=` | Pure syntactic sugar for `s = s + rhs` (`rhs: str`), allocating a new immutable `str` and rebinding the target (§4.8). Other operators report the existing unsupported-operator diagnostics. |
| `list<T>` | *(none on concrete container under A3)* | **Option A3 *(Chosen, §6.1, §8)***: Checked against the **read value's type after narrowing (`old.ty`)** outside definition-checked generic instances (§4.5 #3). Any concrete `xs += ys` (including on a narrowed `list<T> | None` local and in unconstrained template instances) is rejected at compile time with `` `+=` is not defined for `list<T>` `` (label: `` `list<T>` has no `+=` operator``; help: ``use `xs.append(item)` to add one element in place, or `xs = xs + ys` to concatenate into a new list``). Note that `list<T>` currently provides `append`, `insert`, `clear`, and `pop` (no `extend` yet, §4.12). Indexed updates `xs[i] op= v` work whenever `T` supports `op=`. |
| `bytes` (`RFC-0009`) | *(none on concrete container under A3)* | **Option A3 *(Chosen, §6.1, §8)***: Checked against `old.ty` after narrowing outside definition-checked generic instances (§4.5 #3). Any concrete `b += c` or `b += "text"` (including on a narrowed `bytes | None` local) is rejected at compile time with `` `+=` is not defined for `bytes` `` (label: `` `bytes` has no `+=` operator``; help: ``use `b.extend(...)` to append in place, or `b = b + c` to concatenate into a new `bytes` value``). Element updates `b[i] += 1` work as `int` addition followed by `RFC-0009`'s range-checked byte store (`panic: byte must be in range(0, 256)`). |
| `dict<K, V>`, `set<T>` | *(none on container)* | Neither `dict` nor `set` defines binary operators today (`d1 \|= d2`, `s1 \|= s2` report the existing unsupported-operator diagnostics). Indexed updates `d[k] op= v` work whenever `V` supports `op=`. |
| `bool`, `tuple`, `enum` | *(none)* | No built-in binary arithmetic/bitwise operators (`bool \|= bool` is rejected); all compound operators report the existing unsupported-operator diagnostics. |
| `T \| None`, `Result<T, E>` | *(narrowed local only)* | Unnarrowed `T \| None` or `Result<T, E>` reports the existing `narrow it first` diagnostic. On a narrowed `let mut x: T \| None` local (`if x is not None { x += 1 }`), reading `x` yields `old` of type `T` (so a narrowed `list<E> \| None` or `bytes \| None` triggers Option A3 above), `old op rhs` must be assignable to `old.ty` (`T`, rejecting any inherent dunder returning `T \| None`), write-back widens `T` to `T \| None`, and **`x` retains `NarrowState::NotNone`** both after straight-line statements and across loops (§4.6 #2). On a narrowed `Result<T, E>`, write-back rejects assigning `T` to `Result<T, E>` because `T` never implicitly wraps in `Ok(...)` (`RFC-0004`). |

Runtime errors during compound assignment (integer division/modulo by zero, negative integer exponent, negative shift amount, out-of-bounds index, missing dict key, out-of-range byte store) are uncatchable panics (`exit 101`), never `Result`s, matching `RFC-0004` and `docs/DESIGN.md` §4.3.

### 4.5 User `struct`s, reserved dunders, and generics

1. **Dispatch to existing dunders (Option B1, *Chosen*, §6.2)**:
   - When `old.ty` is a `struct` (concrete or an opaque bounded generic type parameter), `sema` dispatches `old op rhs` through `class_binary` (`crates/sema/src/dunder.rs`), which resolves the existing dunder method (`__add__`, `__sub__`, `__mul__`, `__truediv__`, `__floordiv__`, `__mod__`) from either an inherent `impl` or a trait `impl`.
   - `rhs` is checked against the dunder's parameter type (supporting heterogeneous operands such as `fn __mul__(self, k: float) -> Vec2` for `v *= 2.0`), and the dunder's return type must be assignable back to the target's slot type (otherwise reporting the standard mismatched-type diagnostic).
   - Operators without overloadable dunders (`**=`, `&=`, `|=`, `^=`, `<<=`, `>>=`) reuse `no_dunder` (``only `+ - * / // %` and unary `-` can be overloaded``).
2. **Reserved `__i<op>__` method names**:
   - To ensure that adding in-place compound-assignment dunders in a later RFC cannot silently change the meaning of any existing program (§6.2), this RFC reserves all 12 method names corresponding to the 12 compound operators:
     `__iadd__`, `__isub__`, `__imul__`, `__itruediv__`, `__ifloordiv__`, `__imod__`, `__ipow__`, `__iand__`, `__ior__`, `__ixor__`, `__ilshift__`, `__irshift__`.
   - Declaring a method with any of these names in any `impl` block (inherent or trait) or `trait` declaration is a compile-time error (checked during method collection before trait-method matching, so `impl Add for S { fn __iadd__(...) }` also reports the reserved-name error):
     - Error: ``method name `<name>` is reserved for future in-place compound assignment``
     - Label on method name: `reserved dunder name`
     - Help (for `__iadd__`–`__imod__`): ``implement `<plain>` instead (compound assignment dispatches to `<plain>`), or pick another method name`` (e.g., `__add__` for `__iadd__`)
     - Help (for `__ipow__`, `__iand__`–`__irshift__`): `pick another method name`
   - Zero files in the repository declare any of these 12 names. Any external program declaring one of them is a migration conflict (§4.6 #4).
3. **Generics**:
   - **Checked generics (`docs/DESIGN.md` §3.11) and Option A3**: `Add`, `Sub`, `Mul`, `Div`, `FloorDiv`, and `Mod` return `Self` (`int` implements `Add`, `Sub`, `Mul`, `FloorDiv`, `Mod`—not `Div`, because `int / int` is `float`; `float` implements all six; `str`, `list<T>`, and `RFC-0009` `bytes` implement `Add`; user structs implement any of the six via `impl`). Because `sema` checks bounded generic functions and methods of bounded generic structs once with opaque type parameters during `check_definitions` (`crates/sema/src/traits.rs`) and later re-checks the AST with concrete type arguments during monomorphization (`crates/sema/src/generics.rs`), `generics::Pending` records a per-instance `checked: bool` flag, which `drain_queues` restores onto `in_checked_instance` (`false` for non-generic functions and during a function's `check_at_definition`):
     - **`checked` is `true` if and only if both conditions hold**: (1) the instance's template (the function itself, or the generic `struct` that owns the method) declares at least one trait bound, **and** (2) this instance is **not** that template's own definition check—neither a function's `check_at_definition` nor the opaque-parameter instance that `check_definitions` constructs to check a bounded generic `struct` and its methods. Other bounded template instances created while checking a different item's definition (such as `sum_all<list<int>>` instantiated inside `fn show<T: Repr>(x: T)` or inside a `trait` default method) still have `checked = true`.
     - During a template's own definition check (`in_checked_instance == false`), any non-type-parameter `list<...>` or `bytes` target in the body—including concrete `list<int>` inside `impl<T: Add> Acc<T>`, `list<T>`, and narrowed `list<T> | None`—is already `Type::List` / `Type::Bytes` and is rejected by Option A3 at definition time.
     - During any other instantiation of a definition-checked template (`in_checked_instance == true`), Option A3's `list`/`bytes` rejection is bypassed. Every target that reaches instantiation as `list<...>` or `bytes` necessarily had a bounded type-parameter type `T: Add` at definition time, so `x += y` lowers to `ListConcat` / `bytes + bytes` (Option A1 allocate-and-rebind semantics), preserving the invariant that checked generics never fail at instantiation time.
     - Consequently, inside a checked generic body (`fn f<T: Add>(mut x: T, y: T) { x += y }`), `x op= y` **always** dispatches through the trait's binary operator (`__add__`–`__mod__`) and assigns the returned `Self` back—even if a future RFC adds in-place dunders or adopts Option A2 for concrete containers (§6.1). (If a checked generic calls an unconstrained template generic, that template generic is still checked with `checked = false` under template rules.)
   - **Template generics**: Unconstrained `fn f<T>(mut x: T, y: T) { x += y }` has `checked = false`, so monomorphizing it checks the compound assignment against each concrete type under §4.4—rejecting `list<T>` and `bytes` under Option A3 with the instantiation stack.

### 4.6 Lowering, loop narrowing, backends, and the zero-diff invariant

1. **HIR lowering (`crates/sema`)**:
   - `x op= rhs` lowers to `hir::Stmt::Assign { local, value: new_val }`.
   - `obj.field op= rhs` lowers to `hir::Stmt::Group([Assign(__obj, obj), Assign(__old, GetField(__obj, class, field)), SetField(__obj, class, field, new_val)])`, where `new_val` computes `Local(__old) op rhs`.
   - `base[index] op= rhs` lowers to `hir::Stmt::Group([Assign(__base, base), Assign(__idx, index), Assign(__old, <get>(__base, __idx)), <store>(__base, __idx, new_val)])`, where `<get>` / `<store>` is `ListGet` / `SetIndex` for `list<T>`, `DictGet` / `DictSet` for `dict<K, V>`, or `RFC-0009`'s `bytes` index read / store, and `new_val` computes `Local(__old) op rhs`.
   - Binding `__old` explicitly makes the evaluation sequence unambiguously `__base` → `__idx` → `__old` → `rhs` → `op` → write-back, even if `rhs` panics, propagates `?`, or mutates heap state, and `clang -O2` `mem2reg` promotes all hidden locals to registers.
2. **Narrowing updates (`crates/sema/src/bindings.rs`, `narrow.rs`)**:
   - **After `x op= rhs` on a narrowed `T | None` local**: `sema` checks `self.assignable(old.ty, new_val.ty)` (rejecting any inherent dunder returning `T | None`, §4.3 #1) and records `pre_coerce_ty = new_val.ty` **before** calling `self.coerce(new_val, declared)`. When `declared` is `Type::Optional(want)` and `pre_coerce_ty == want`, `sema` retains `NarrowState::NotNone` (aligning with `RFC-0003` §4.4 #3 so `if x is not None { x += 1; x += 1 }` compiles cleanly). Plain `x = rhs` (`check_name_assign` in `crates/sema/src/bindings.rs:577-578`, which currently calls `coerce` before `mark_assigned` and therefore drops narrowing) is deliberately left untouched by this RFC so that existing programs keep the strict zero-diff invariant (#4); fixing plain `x = rhs` belongs to a separate bug-fix PR that declares its own diff.
   - **Loops (`crates/sema/src/narrow.rs`)**: `assigned_names` does **not** collect `ast::StmtKind::AugAssign`, so `narrow.rs` requires no changes. This is sound: because §4.3 #1 requires `new_val.ty` to be assignable to both `old.ty` and `declared`, a valid `x op= rhs` on a narrowed `T | None` local can only write a non-`None` `T` back (never `None`), and `x op= rhs` on a narrowed `Result<T, E>` never compiles (`T` is not assignable to `Result<T, E>`). Consequently, `if total is not None { for v in xs { total += v } }` and `while` loops that update `total += v` preserve `NotNone` safely, consistent with straight-line `x += 1; x += 1`. Any plain assignment (`x = None`, `x = opt`) inside the loop is still collected by `assigned_names` and invalidates loop-carried narrowing as before.
3. **Zero backend, runtime, and playground changes**:
   - `crates/codegen`, `crates/codegen-wasm`, and `crates/runtime` require **zero** modifications.
   - `web/main.js` already tokenizes all 12 compound operators as single `"operator"` tokens (lines 207–210), so the playground requires zero changes.
   - Both backends produce identical observable behavior across all integer, string, container, and struct operations. Floating-point compound assignments inherit the existing backend rule (`docs/DESIGN.md` §4.3; `RFC-0009` §4.7 #5, §4.11 #3): native `fadd`/`fsub`/`fmul` carry LLVM's `contract` flag while WebAssembly does not fuse multiply-add, so an expression such as `f += a * b` can differ by rounding between backends; golden cases avoid contracted multiply-add inputs (§4.11).
4. **Zero-diff invariant**:
   - Every program that compiled before this RFC, still compiles after it (i.e., does not declare one of the 12 reserved `__i<op>__` method names of §4.5 #2), and does not use compound assignment compiles to byte-identical LLVM IR and a byte-identical user WebAssembly module. Existing IR and WAT snapshots must show zero diff.

### 4.7 Relationships with `RFC-0008`, `RFC-0009`, and `RFC-0010`

- **`RFC-0008` (Enums and Pattern Matching)**: `match` arm blocks (`Pat => { ... }`) accept compound assignment like any other block; pattern bindings follow `[mut]` (`x` rejects `x += 1`, `mut x` allows it); enum payloads are immutable values so no field compound assignment applies to them. Because `narrow.rs`'s `assigned_names` does not collect `StmtKind::AugAssign` (§4.6 #2), `RFC-0008` needs no `AugAssign` handling inside `assigned_names` for `StmtKind::Match`. Whichever of `RFC-0008` and this RFC lands second adds the integration golden case (§4.11).
- **`RFC-0009` (Bytes and Growable Buffers)**: Under Option A3, `b += c` and `b += "text"` are rejected with help pointing to `b.extend(...)` or `b = b + c` (matching `RFC-0009` §4.16's deferral), while `b[i] += 1` lowers through `RFC-0009`'s byte index read and range-checked write. Whichever of `RFC-0009` and this RFC lands second adds `bytes` compound-assignment integration cases (§4.11).
- **`RFC-0010` (Standard Library Services)**: No compiler interaction; services and CLI tools use compound assignment normally for counters, offsets, and accumulators.

### 4.8 String concatenation in loops and milestone `M4`

`str` is immutable and shared by reference with layout `{ byte_len: i64, char_len: i64, bytes }` (`crates/runtime/src/lib.rs`)—it has no `cap` field—and Boehm GC has no reference counts (`docs/DESIGN.md` §5.1). Therefore Typhoon cannot perform CPython's `refcnt == 1` in-place `realloc` optimization on `s += chunk`.

Accordingly, `s += chunk` has fixed semantics equal to `s = s + chunk` and **does not** eliminate O(n²) allocation in a loop; any future compiler or runtime optimization for string concatenation must remain completely unobservable to programs. Consistent with `RFC-0009` §4.12 #4, the division of labor stays explicit:

- **Compound assignment (`RFC-0011`)**: Concise update syntax; never changes `str`'s representation or ABI, and adds no hidden builder or rope.
- **User code assembling text or bytes in a loop**: Collect pieces in a `list<str>` and finish with `"".join(parts)`, or append into a `bytes` buffer (`buf.extend(chunk)`) and finish with `buf.decode()`.
- **Milestone `M4` string optimization**: Stays inside the runtime and codegen (`join` writing directly into its result, multi-part concatenation in one allocation, f-strings, and `print`).

### 4.9 Summary of differences from Python

| Topic | Python | Typhoon (`RFC-0011`) |
|---|---|---|
| `bool` compound ops | `b \|= True` works (`bool` subclasses `int`) | Rejected (`bool` has no arithmetic/bitwise operators) |
| `int /= int` | Rebinds variable dynamically to `float` | Compile error (`int` slot cannot hold `float`; help suggests `//=`) |
| `list` / `bytes` `+=` | Mutates `list` / `bytearray` in place (`__iadd__`) | Rejected in v1 under Option A3 (help points to `.append` / `.extend` or `a = a + b`) |
| User overload hooks | Separate `__iadd__`–`__irshift__` methods | Dispatches to `__add__`–`__mod__`; `__i<op>__` names reserved for future use |
| `str +=` in loops | CPython may `realloc` in place when `refcnt == 1` | Always allocates a new `str` (`s = s + rhs`); use `join` or `bytes.extend` in loops |

### 4.10 Superseded decisions and documentation updates

Upon acceptance, these documents are updated:

- **`docs/DESIGN.md` §3.4 / §3.6 / §3.9**: Document all 12 compound assignment operators, statement-only position, single-evaluation left-to-right semantics, reserved `__i<op>__` names, and `>>=` splitting in nested type arguments.
- **`docs/DESIGN.md` §8**: The `H1` milestone row links `RFC-0011`.
- **`crates/ast/src/nodes.rs` & `crates/lexer/src/token.rs` doc comments**: Remove notes stating that augmented assignment is unsupported.

### 4.11 Golden tests and verification

Every new golden case must execute in CI on both backends. Because `crates/driver/tests/golden.rs` ignores cases whose `# milestone:` ranks above `CURRENT_MILESTONE` (`"M3"` today) and CI does not set `TYPHOON_MILESTONE`, tagging new cases with `H1` while `CURRENT_MILESTONE` is `"M3"` would silently skip them. As established by `RFC-0008` and `RFC-0009`, the implementation PR must tag every new case with the milestone enforced by `CURRENT_MILESTONE` when it lands (or raise `CURRENT_MILESTONE` in the same PR), and the CI golden summary **must report `0 ignored`**.

1. **This RFC's cases** (added in this RFC's implementation PR; independent of `RFC-0008` and `RFC-0009`):
   - **`tests/run`, scalars & bitwise**: All 11 `int` operators (`+= -= *= //= %= **= &= |= ^= <<= >>=`), all 7 `float` operators (`+= -= *= /= //= %= **=`, avoiding contracted `f += a * b` inputs, §4.6 #3), wrapping `int` overflow, `x **= 2` / `f **= 0.5` / `f **= 2.0`, and `float /= 0.0`.
   - **`tests/run`, targets & evaluation order**: `let mut` local, `mut` parameter, `for mut` variable; struct field on an immutable `let` binding; `list[i]` (including negative indices) and `dict[k]` on immutable `let` bindings; side-effecting `get_obj().x += rhs()`, `get_list()[get_idx()] += rhs()`, and `get_dict()[get_key()] += rhs()` printing traces that prove exact single evaluation and left-to-right order (asserting single evaluation of `get_key()`, not internal `__hash__`/`__eq__` call count); chained field `h.p.x += mutate_h(h)` where `mutate_h` reassigns `h.p = other`, proving write-back updates the original `h.p`; `xs[-1] += append_and_return(xs)`; and `d[k] += delete_k_and_return(d)` proving `k` is re-inserted at the end of insertion order.
   - **`tests/run`, `str`, narrowing, generics, and `>>=`**: `str +=`; consecutive `x += 1; x += 1` inside `if x is not None` and loop accumulation `if total is not None { for v in xs { total += v } }` (and `while`) on a `let mut total: int | None` local (proving `NotNone` is retained in straight-line code and across loops, §4.6 #2); user `struct` with `impl Add` and heterogeneous `__mul__(self, k: float) -> Vec2`; checked generic `<T: Add>` instantiated with `int`, `str`, `list<int>`, and `Vec2` (including a narrowed `T | None` parameter inside `<T: Add>` instantiated with `list<int>`, and `fn show<T: Repr>(x: T)` calling `sum_all<list<int>>`, §4.5 #3); unconstrained template generic instantiated with `int` and `float`; `?` propagation inside `base`, `index`, and `rhs` verifying early return leaves target unchanged; nested generic close `let xs: list<list<int>>=[]`.
   - **Panics** (`tests/run` with `# exit: 101` and `# stderr-exact:`): `d["missing"] += side_effect()` (proving `rhs` does not run before the missing-key panic), `xs[99] += side_effect()`, `n //= 0`, `n %= 0`, `n **= -1`, `n <<= -1`.
   - **`tests/fail`**: Immutable `let`, immutable parameter, immutable `for` variable, `self`, `const`, undeclared variable, uninitialized deferred `let mut x: int; x += 1`; `int /= int` (checking the `//=` help); `float += 1` (no implicit promotion) and `f &= 1.0` (checking ``bitwise operators require `int` operands``); tuple unpacking `a, b += 1, 2` (single error via `# errors: 1`) and `(a, b) += (1, 2)`; trailing comma `x += 1, 2`; non-target `f() += 1`; `s[0] += "a"` and `t[0] += 1`; chained `a += b += 1` and expression position `let y = (x += 1)`; concrete `list<int>` `+=` on `let mut`, immutable `let`, parameter, field, and narrowed `list<int> | None` (under Option A3, checking targeted help and no misleading `mut` suggestion); non-`+=` operator `xs -= [1]` on an immutable `list<int>` parameter (reporting unsupported operator with no misleading `mut` help); unconstrained template generic `fn f<T>(mut x: T, y: T) { x += y }` instantiated with `list<int>` (rejected by A3); checked generic function body containing concrete `let mut xs: list<T> = [x]; xs += [x]` and a method in `impl<T: Add> Acc<T>` writing `+=` on a concrete `list<int>` (both rejected at definition time, §4.5 #3); reserved `__iadd__` and `__ipow__` method declarations in an inherent `impl`, a `trait` declaration, and `impl Add for S` (each asserting the reserved-name error); `struct` without dunder and `struct` with `&=`; inherent `fn __add__(self, other: Foo) -> Foo | None` used in `f += Foo(...)` on a narrowed `Foo | None` local (rejected as mismatched type `expected Foo, found Foo | None`, §4.3 #1); `d1 |= d2` and `bool |= True`; narrowed `Result<int, str>` write-back.
   - **Existing test updates**: Replace `tests/fail/augmented_assignment.ty` (which currently tests the old "not supported yet" error) and update `crates/parser/tests/errors.rs` and `crates/lexer/tests/tokens.rs` snapshots.
2. **Integration cases** (added by whichever implementation lands second):
   - **With `RFC-0009` (`bytes`)**: `b[i] += 1` (including negative index and panic on `> 255`), `<T: Add>` instantiated with `bytes`, and `tests/fail` for `b += b"!"`, `b += "str"`, and narrowed `bytes | None` `b += b"!"` (under Option A3, checking the `b.extend(...)` help).
   - **With `RFC-0008` (`match`)**: compound assignment inside `match` arms and `mut` vs. immutable pattern bindings.
3. **Gate**: Full CI (`fmt`, `clippy`, unit tests, native and `wasmtime` golden suites with `0 ignored`), zero diff on existing LLVM IR and WAT snapshots, `web/build.sh`, and `bench/compile_time.py --check`.

### 4.12 Future possibilities

Each item below is additive and compatible with this RFC:

- **Adopting A1 or A2 for `list` / `bytes` `+=`**: Under Option A3, defining `+=` on concrete `list<T>` and `bytes` later (either as allocate-and-rebind or in-place extend) breaks zero existing programs, while `<T: Add>` checked generics remain allocate-and-rebind via `Add` under either choice (§6.1).
- **`list.extend`**: Adding an in-place `xs.extend(ys)` method to `list<T>` (matching `bytes.extend` in `RFC-0009`) gives O(m) list concatenation without requiring a manual `append` loop.
- **Single-probe dict update**: A dedicated `hir::Stmt::DictUpdate` + runtime helper to avoid probing `d[k] op= v` twice in hot counter loops; compatible because §4.3 leaves custom `__hash__` / `__eq__` call counts unspecified.
- **In-place assignment dunders / traits**: Adding `__iadd__`–`__irshift__` and `AddAssign`–`ShrAssign` if a later `@value struct` RFC introduces `mut self` receivers; compatible because §4.5 #2 reserves all 12 `__i<op>__` names now.
- **Property getters and setters**: If a later RFC introduces computed properties with setters, the evaluation order fixed in §4.3 #2 (`__obj = obj` → getter → `rhs` → `op` → setter) extends directly to property compound assignment.
- **Set and dict binary/compound operators**: Supporting `|=` / `&=` / `-=` / `^=` on `set<T>` or `|=` on `dict<K, V>` if a later RFC defines the corresponding binary operators.
- **Fixed-width numerics**: Once fixed-width integer and float types (`i32`, `u64`, `f32`, etc.) are implemented, compound assignment extends to them directly through `binary_values`.

## 5. Drawbacks

1. **No `+=` shorthand on concrete `list` or `bytes` in v1 (Option A3)**: Writing `xs = xs + ys` (to allocate) or a manual `append` loop (since `list<T>` has no `extend` method yet) / `b.extend(...)` is slightly more verbose than Python's `xs += ys`, until a later RFC adds `list.extend` or decides `list`/`bytes` `+=`.
2. **No in-place overload for user structs (Option B1)**: A user-defined matrix or big-integer `struct` cannot avoid allocating a temporary result on `m += other` until an explicit in-place method (`m.add_assign(other)`) or a future `__iadd__` dunder is used.
3. **Two hash probes on `d[k] op= v` in v1**: Lowering dict compound assignment to `DictGet` + `DictSet` probes the hash table twice (the same number of lookups Python's `d[k] += v` performs) until a future single-probe `DictUpdate` optimization lands.
4. **No tuple compound assignment**: `a, b += 1, 2` is rejected (matching Python and Rust), requiring separate statements.

## 6. Alternatives

§6.1 corresponds to the review question resolved in §7 (`A3` / `A1` / `A2`; decided as **Option A3**, §8). §6.2–§6.5 record choices settled by this RFC (*Chosen*).

### 6.1 Mutable container semantics (`list` and `bytes` `+=`) *(Chosen)*

- **Option A3 *(Chosen)*: Defer `+=` on concrete `list<T>` and `bytes` (while checked `<T: Add>` generics execute as A1)**. Concrete `xs += ys` and `b += c` (checked on narrowed `old.ty`, including in unconstrained template instances) are compile-time errors whose help directs programmers to `xs.append(...)` / `xs = xs + ys` and `b.extend(...)` / `b = b + c` (§4.4), suppressing `check_rebind`'s `mut` suggestion (§4.2 #2); inside a definition-checked `<T: Add>` generic body, `x += y` executes as `x = x + y` via `Add` (Option A1, §4.5 #3).
  - *Strengths*: **Reversible for concrete code**—adopting either A1 or A2 on concrete `list`/`bytes` later is strictly additive and breaks no existing concrete or template program (precedents: Kotlin rejects `+=` on a `var` holding a mutable collection as ambiguous, and Go slices have no `+=`). Eliminates both silent A1 traps below (the parameter `mut` trap and silent O(n²) field copies on `self.buf += chunk`), requires zero runtime or backend changes, and lets real `H2`/`H3` and self-hosting code inform any future concrete-container decision.
  - *Trade-offs*:
    1. No concrete `xs += ys` or `b += c` shorthand in v1; because `list<T>` currently has only `append`, `insert`, `clear`, and `pop` (no `extend` yet), O(m) in-place list extension requires a loop over `append` until `list.extend` is added (§4.12).
    2. **Asymmetry with checked generics and potential permanent divergence**: A3 is not "undefined everywhere"—a checked `<T: Add>` function instantiated with `list<int>` or `bytes` already runs `x += y` with Option A1 (`a = a + b` rebinding) semantics. If a later RFC chooses A1 for concrete code, concrete and generic code unify cleanly; if it chooses **A2** (in-place mutation), concrete `xs += ys` will mutate in place while `<T: Add>` generic `x += y` will permanently remain allocate-and-rebind via `Add`.
- **Option A1: Allocate and rebind (`a = a + b` semantics)**. `xs += ys` and `b += c` compute `a + b` and assign the new object back to the target; existing aliases are unchanged, and rebinding a local requires `let mut`.
  - *Strengths*: Consistent with `RFC-0003`'s binding-level `let mut` and uniform across concrete code, template generics, and `<T: Add>` checked generics; requires zero runtime or backend changes.
  - *Trade-offs*:
    1. **Parameter `mut` trap**: `fn add(xs: list<int>, ys: list<int>) { xs += ys }` fails with `cannot assign to immutable parameter` and suggests `mut xs`; following the compiler's help makes it compile, yet silently leaves the caller's list unchanged—the exact opposite of what Python programmers expect.
    2. **Silent O(n²) field copy trap**: `self.buf += chunk` and `self.items += [x]` are completely valid on immutable `self` with zero warning, yet copy the entire buffer on every iteration and leave other references to the old buffer stale—directly hitting the hottest pattern in HTTP read loops (`H2`) and compiler codegen (`B4`).
    3. **Irreversible**: Once A1 ships, switching to A2 later silently changes observable aliasing behavior in existing programs (`let alias = a; a += [2]`).
    4. **`list` lacks `extend`**: Without `list.extend`, users pushed away from O(n²) `xs += ys` still have to write an explicit `append` loop.
- **Option A2: Mutate `list` and `bytes` in place** (amortized O(m), visible through aliases).
  - *Strengths*: Matches Python `list` and `bytearray` intuition and avoids O(n²) copying on `xs += chunk` / `b += chunk`.
  - *Trade-offs*: Conflicts with `RFC-0003`'s `let` / `let mut` boundary—either `let a = [1]; a += [2]` is permitted (making whether `+=` requires `mut` depend on the target type), or `let mut a` is still required even though `a` is never rebound and aliases are mutated anyway. Permanently diverges from checked `<T: Add>` generics (which dispatch to `Add` / `__add__` and rebind rather than mutating in place). Also requires deciding whether `bytes += str` accepts `str` (like `extend`) or rejects it (like `+`), and requires adding `ty_list_extend` (with self-extend `xs += xs` safety) plus lowering in both `codegen` and `codegen-wasm`.

### 6.2 User `struct` compound assignment dunders *(Chosen)*

- **Option B1 *(Chosen)*: Reuse existing binary dunders (`__add__`–`__mod__`) and reserve `__i<op>__` method names** (§4.5 #1–#2). No new `*Assign` built-in traits are added.
  - *Strengths*: Zero new traits; checked generics using existing `<T: Add>`–`<T: Mod>` bounds gain compound assignment automatically and unconditionally dispatch to `__add__`–`__mod__`; heterogeneous right-hand operands (`v *= 2.0`) work out of the box; avoids pre-committing a `mut self` or in-place mutation trait model before a future `@value struct` RFC (`RFC-0003` §4.9); and reserving the 12 `__i<op>__` names now guarantees that introducing in-place dunders later cannot alter the meaning of any existing program.
  - *Trade-offs*: Structs cannot optimize `x += y` to mutate in place without an explicit method (§5 #2), and the 12 `__i<op>__` names cannot be used as ordinary method names.
- **Option B2: Add `__iadd__`–`__imod__` dunders and `AddAssign`–`ModAssign` traits now**.
  - *Strengths*: Enables zero-allocation in-place updates on mutable structs.
  - *Trade-offs*: Doubles the arithmetic trait surface, forces immediate decisions on `let` vs. `let mut` and `self` vs. `mut self` (mirroring Option A2's conflict with `RFC-0003`), and splits generic bounds between `Add` and `AddAssign`.

### 6.3 Operator set *(Chosen)*

- **Option O1 *(Chosen)*: All 12 `ast::BinOp` operators** (`+= -= *= /= //= %= **= &= |= ^= <<= >>=`), excluding logical `and`/`or`. *Strengths*: 1-to-1 symmetry with `BinOp`; covers bitmask and shift updates needed by parsers, protocols, and the self-hosted compiler without revisiting the lexer later. *Trade-offs*: Adds 8 lexer tokens and one `GtGtEq` split arm in `eat_type_args_close`.
- **Option O2: Arithmetic subset only** (4 or 7 operators). *Trade-offs*: Omits `|=`, `&=`, `^=`, `<<=`, `>>=`, forcing a second lexer/parser pass later.

### 6.4 Target evaluation strategy *(Chosen)*

- **Option E1 *(Chosen)*: Lower in `sema` with hidden locals (`hir::Stmt::Group`)** so every target sub-expression executes once, left to right (§4.3). *Strengths*: Sound with side effects, chained field mutations in `rhs`, and `?`; zero backend changes. *Trade-offs*: Two hash probes on `d[k] op= v` in v1 until a future `DictUpdate` optimization.
- **Option E2: Syntactic AST desugaring (`target = target op rhs`)**. *Trade-offs*: Duplicates side effects in `xs[f()] += 1` and `get_obj().x += 1`; unacceptable.

### 6.5 `str +=` performance strategy *(Chosen)*

- **Option S1 *(Chosen)*: Pure syntactic sugar (`s = s + rhs`)**, leaving loop concatenation to `list<str>` + `"".join(...)`, `bytes.extend`, and milestone `M4` (§4.8). *Strengths*: Preserves `str`'s `{ byte_len, char_len, bytes }` ABI (`RFC-0009` §4.10 #4) and Boehm GC simplicity.
- **Option S2: Add a `cap` field or rope representation to `str`**. *Trade-offs*: Breaks `str`'s fixed layout ABI, complicates every `str` consumer and FFI boundary, and still cannot safely mutate aliased strings without reference counts.

## 7. Unresolved questions

The question below was resolved on 2026-12-13 (see §8; trade-offs in §6):

1. **Mutable container (`list` and `bytes`) `+=` semantics (§6.1)**: **A3 (Recommended, accepted)** defer `+=` on concrete `list<T>` and `bytes` (and unconstrained templates, checked on narrowed `old.ty`) with targeted help pointing to `.append` / `.extend` or `a = a + b`, while checked `<T: Add>` generic instances execute `+=` as A1 (`a = a + b`) vs. **A1** allocate and rebind (`a = a + b`) everywhere vs. **A2** mutate in place like Python?

**To verify during implementation.** The following points have not been tested against the toolchain yet; the implementation PR reports them, and any finding that contradicts this RFC reopens the corresponding detail:

- Exact impact of the 8 new lexer tokens and the `GtGtEq` split in `eat_type_args_close` on existing lexer and parser test snapshots (`crates/lexer/tests/tokens.rs`, `crates/parser/tests/errors.rs`, and `tests/fail/augmented_assignment.ty`).
- Runtime overhead of two hash lookups (`DictGet` + `DictSet`) for `d[k] += 1` in hot counter loops, to gauge whether a follow-up `DictUpdate` optimization is worthwhile.

## 8. Decision record

| Field | Value |
|---|---|
| **Date** | 2026-12-13 |
| **Status** | Accepted |
| **Outcome** | Accepted with **Option A3** for Question 1: defer `+=` on concrete `list<T>` and `bytes` (and unconstrained template instances, checked on narrowed `old.ty`), while checked `<T: Add>` generic instances execute `+=` as allocate-and-rebind via `Add` (§6.1). The choices settled in §6.2–§6.5 stand as written, including **Option B1** for user `struct` dunders (reusing `__add__`–`__mod__` and reserving the 12 `__i<op>__` method names). |
| **Decision rationale** | The project maintainer approved the design with Option A3 for Question 1 because it avoids Option A1's silent parameter-`mut` and `self.buf += chunk` O(n²) field-copy traps, preserves zero runtime and backend changes, and leaves concrete `list`/`bytes` `+=` reversible between A1 (unified with `<T: Add>`) and A2 (with the concrete-vs-generic split explicitly understood) once real usage settles the need. Option B1 (§6.2), settled during drafting to avoid doubling the arithmetic trait surface or pre-committing `mut self` before a future `@value struct` RFC while keeping future in-place dunders compatible via the reserved `__i<op>__` names (§4.5 #2), stood without objection. The points listed under *To verify during implementation* in §7 remain open: the implementation PR reports them, and a result that contradicts this RFC reopens the corresponding detail. |
