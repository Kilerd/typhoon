# RFC-0004: Error Handling

- **RFC Number**: 0004
- **Title**: Error Handling
- **Status**: Accepted
- **Start Date**: 2026-12-11
- **Decision Date**: 2026-12-11
- **Depends on**: RFC-0001 (Accepted, [#55](https://github.com/Kilerd/typhoon/pull/55)), RFC-0002 (Accepted, [#54](https://github.com/Kilerd/typhoon/pull/54)), RFC-0003 (Accepted, [#57](https://github.com/Kilerd/typhoon/pull/57))
- **Implementation Order**: After RFC-0001 and RFC-0003 land
- **Tracking**: [#59](https://github.com/Kilerd/typhoon/pull/59)

## 1. Summary

This RFC gives Typhoon recoverable error handling built from ordinary typed values, and keeps `panic` for bugs:

1. **`Result<T, E>` as a built-in value type**: A function that can fail returns `Result<T, E>`, built with the `Ok(value)` and `Err(error)` constructors. Errors are plain values of any type—typically one `@derive(Repr) struct` per domain—so they can be stored, compared, and printed like any other value.
2. **Postfix `?` propagation**: `expr?` yields the success payload or returns the failure from the enclosing function. It applies to `Result<T, E>` (with an identical `E`) and to `T | None` (propagating `None`), never mixing the two.
3. **Flow-sensitive consumption**: `if r is Ok` / `if r is Err` narrow a local to its payload type by extending `T | None` narrowing; six built-in methods (`is_ok`, `is_err`, `unwrap`, `expect`, `unwrap_or`, `unwrap_err`) cover common cases without closures.
4. **Explicit boundaries**: Discarding a `Result` in an expression statement is a compile error; `panic(msg)` exposes the existing uncatchable panic; `fn main()` may return `Result<None, E>`, turning an `Err` into `error: ...` on stderr and exit code 1; `int.parse` and `float.parse` are the first standard APIs that return a `Result`.
5. **No unwinding**: Both backends lower `Result` to a tagged aggregate and `?` to a branch plus a return. Every function stays `nounwind`, and programs that use none of these features compile to byte-identical code.

Design options are compared in §6; the accepted choices are recorded in §8.

## 2. Motivation

Typhoon has no recoverable error mechanism today. `try`, `except`, `finally`, and `raise` are reserved keywords that only report `is not supported yet`. Every failure is either an uncatchable panic (integer division by zero, out-of-range index, missing `dict` key) or an absent value `T | None` that cannot say *why* something failed. The prototype therefore cannot express ordinary, expected failures: parsing input, validating configuration, and—once `RFC-0005` brings modules and an IO library—opening files. Even turning a string into an integer is impossible, because `int(x)` accepts only numbers.

The mechanism must serve each of Typhoon's goals and both of its backends at once:

| Goal | Requirement on error handling |
|---|---|
| Python-like readability | Propagating an error costs almost nothing to write—far less than Go's `if err != nil { return err }`. |
| Rust-like strong typing | Failure modes belong in signatures; forgetting to handle one is a compile error, not a runtime surprise. |
| `struct`, not `class` | With no inheritance (`RFC-0001`), errors cannot form exception class hierarchies (`except BaseError`); they are ordinary `struct` values. |
| Compiled, single binary, fast builds | No unwinder, personality routine, or C++ ABI library to link, and no landing pads for `clang` to optimize. |
| Go-level performance | The cost model of Go's `(T, error)`: one predictable branch on success, a plain return on failure. |
| Native and WebAssembly backends | One mechanism that lowers identically to LLVM IR and to the WebAssembly the wasm backend emits today, which uses no exception-handling instructions. |

Recoverable errors must also stay distinct from `panic`. A panic reports a bug—an invariant the program itself broke—and ends the process with exit code 101 on both backends; making it catchable would require exactly the unwinding machinery ruled out above. A `Result` reports an *expected* outcome that the caller is meant to handle. Keeping them apart keeps both simple: panics stay uncatchable, and recoverable errors are ordinary data flow.

## 3. Guide-level explanation

All examples use `RFC-0002` brace-delimited blocks, `RFC-0001` `struct`/`impl`/`@derive`, and `RFC-0003` `let`/`let mut` bindings, following the accepted design specified in §4.

### 3.1 `Result<T, E>`, `Ok`, `Err`, and domain error types

A fallible function declares `Result<T, E>` as its return type and returns `Ok(value)` or `Err(error)`. The error type is any type; a small `@derive(Repr) struct` per domain is idiomatic. `int.parse` and `float.parse` return `Result<int, str>` and `Result<float, str>`:

```typhoon
@derive(Repr)
struct ParseError {
    line: int
    msg: str
}

fn check_port(n: int, line: int) -> Result<int, ParseError> {
    if n < 1 or n > 65535 {
        return Err(ParseError(line=line, msg="port out of range"))
    }
    return Ok(n)
}

fn main() {
    print(int.parse("8080"), int.parse("-17"), int.parse("+5"))
    print(int.parse(""), int.parse(" 1"), int.parse("99999999999999999999"))
    print(float.parse("2.5"), float.parse("1e3"), float.parse("abc"))
    print(check_port(443, 1))
    print(check_port(70000, 2))
    let fallback: Result<int, str> = Err("no value")   # annotation supplies `T` for `Err(...)`
    print(fallback)
}
```

Expected output:

```text
Ok(8080) Ok(-17) Ok(5)
Err("empty string") Err("invalid digit") Err("out of range")
Ok(2.5) Ok(1000.0) Err("invalid float literal")
Ok(443)
Err(ParseError(line=2, msg="port out of range"))
Err("no value")
```

### 3.2 Propagating errors with `?`

`expr?` unwraps an `Ok` payload or returns the `Err` from the enclosing function, which must return a `Result` with the same error type. A procedure that only succeeds or fails returns `Result<None, E>`, and a call to it may stand alone as `validate(x)?`:

```typhoon
@derive(Repr)
struct ConfigError {
    key: str
    msg: str
}

fn field(key: str, raw: str) -> Result<int, ConfigError> {
    # let n = int.parse(raw)?       # error: `?` cannot convert the error type `str` into `ConfigError`
    let n = int.parse(raw)
    if n is Err {
        return Err(ConfigError(key=key, msg=n))    # `n: str` in this branch (§3.3)
    }
    return Ok(n)                                   # `n: int` after the early return
}

fn validate_port(port: int) -> Result<None, ConfigError> {
    if port < 1 or port > 65535 {
        return Err(ConfigError(key="port", msg="out of range"))
    }
    return Ok(None)
}

fn load(workers_raw: str, port_raw: str) -> Result<tuple<int, int>, ConfigError> {
    let workers = field("workers", workers_raw)?
    let port = field("port", port_raw)?
    validate_port(port)?                           # statement-level `?` on `Result<None, E>`
    return Ok((workers, port))
}

fn main() {
    print(load("4", "8080"))
    print(load("x", "8080"))
    print(load("4", "70000"))
}
```

Expected output:

```text
Ok((4, 8080))
Err(ConfigError(key="workers", msg="invalid digit"))
Err(ConfigError(key="port", msg="out of range"))
```

### 3.3 Consuming results: `is Ok` / `is Err` narrowing and built-in methods

`r is Ok` and `r is Err` test the variant. When `r` is a local, the test narrows it: inside the matching branch—or after an early return—`r` reads as its `Ok` or `Err` payload. `RFC-0003` shadowing gives the narrowed value a new name. Narrowing is one layer deep, so a nested value is bound to a new local before its inner layer is tested. The built-in methods handle the remaining cases:

```typhoon
fn describe(r: Result<int, str>) -> str {
    if r is Ok {
        return f"value {r}"          # `r: int`
    } else {
        return f"error {r}"          # `r: str`
    }
}

fn double_or_zero(raw: str) -> int {
    let r = int.parse(raw)
    if r is Err {
        return 0
    }
    let val = r                      # `r` is narrowed to `int`, so `val: int`
    return val * 2
}

fn port_or(x: Result<int, str> | None, fallback: int) -> int {
    if x is None {
        return fallback
    }
    # if x is Ok { ... }             # error: `is Ok` applies to `Result<T, E>`, found `Result<int, str> | None`
    let inner = x                    # `x` reads as `Result<int, str>`, so `inner` is a `Result`
    if inner is Err {
        return -1
    }
    return inner                     # `inner: int`
}

fn main() {
    print(describe(Ok(3)), describe(Err("bad")))
    print(double_or_zero("21"), double_or_zero("x"))
    print(port_or(None, 80), port_or(Err("bad"), 80), port_or(Ok(8080), 80))

    let good = int.parse("42")
    let bad = int.parse("4 2")
    print(good.is_ok(), good.is_err(), bad.is_err())
    print(good.unwrap(), good.expect("checked above"), bad.unwrap_or(-1))
    print(bad.unwrap_err())
    print(bad.unwrap())              # `Err`: panics
}
```

Expected output (stdout), followed by the panic on stderr and exit code 101:

```text
value 3 error bad
42 0
80 -1 8080
True False True
42 42 -1
invalid digit
```

```text
panic: called unwrap() on an Err value: "invalid digit"
```

### 3.4 `?` on `T | None`

In a function returning `U | None`, `?` also unwraps a `T | None` and propagates `None`, which shortens lookup chains. `?` never converts between `Result` and `T | None`; a conversion is written out:

```typhoon
fn port_of(aliases: dict<str, str>, ports: dict<str, int>, name: str) -> int | None {
    let host = aliases.get(name)?      # `host: str`, or the function returns `None`
    let port = ports.get(host)?        # `port: int`
    return port
}

fn parse_port(raw: str) -> int | None {
    # return int.parse(raw)?          # error: `?` on a `Result` requires a function returning `Result`
    let r = int.parse(raw)
    if r is Err { return None }
    return r
}

fn main() {
    let aliases = {"web": "web-1", "db": "db-1"}
    let ports = {"web-1": 8080}
    print(port_of(aliases, ports, "web"), port_of(aliases, ports, "db"), port_of(aliases, ports, "cache"))
    print(parse_port("80"), parse_port("eighty"))
}
```

Expected output:

```text
8080 None None
80 None
```

### 3.5 Results are first-class values

A `Result` can live in containers, tuples, and fields; it implements `Eq` and `Repr` when both payload types do, and prints as `Ok(...)` / `Err(...)`. Narrowing also applies to `for` and comprehension variables, so filtering by variant changes the element type:

```typhoon
fn main() {
    let results = [int.parse(s) for s in ["1", "two", "3"]]   # list<Result<int, str>>
    print(results)
    print(results[0] == Ok(1), results[1] == Err("invalid digit"), results[2] != Ok(3))

    let oks = [r for r in results if r is Ok]                 # list<int>
    let errs = [r for r in results if r is Err]               # list<str>
    let mut total = 0
    for r in results {
        if r is Ok {
            total = total + r
        }
    }
    print(oks, errs, total, f"first={results[0]}")

    let pairs: list<tuple<str, Result<int, str>>> = [("a", Ok(1)), ("b", Err("bad"))]
    print(pairs)
    # let seen: set<Result<int, str>> = set()   # error: `Result<int, str>` does not implement `Hash`
}
```

Expected output:

```text
[Ok(1), Err("invalid digit"), Ok(3)]
True True False
[1, 3] ["invalid digit"] 4 first=Ok(1)
[("a", Ok(1)), ("b", Err("bad"))]
```

### 3.6 Recoverable errors vs. `panic`

Use `Result` for failures a correct program must expect (bad input, insufficient funds, a missing file). Use `panic(msg)` for bugs—states that mean the program itself is wrong. A panic flushes stdout, prints `panic: <msg>` to stderr, and exits with code 101 on both backends; it cannot be caught. Dropping a `Result` silently is a compile error:

```typhoon
@derive(Repr)
struct Account {
    owner: str
    balance: int
}

@derive(Repr)
struct WithdrawError {
    needed: int
    available: int
}

impl Account {
    fn withdraw(self, amount: int) -> Result<int, WithdrawError> {
        if amount <= 0 {
            panic("withdraw amount must be positive")    # a caller bug, not a business outcome
        }
        if amount > self.balance {
            return Err(WithdrawError(needed=amount, available=self.balance))
        }
        self.balance = self.balance - amount
        return Ok(self.balance)
    }
}

fn main() {
    let acct = Account(owner="ada", balance=100)
    print(acct.withdraw(30))
    print(acct.withdraw(500))
    let left = acct.withdraw(20).expect("balance checked above")
    print(left, acct)
    # acct.withdraw(10)                    # error: unused `Result` value
    let _ = acct.withdraw(10)              # a deliberate discard; `_` is an ordinary name
    print(acct.balance)
    print(acct.withdraw(0))                # panics
}
```

Expected output (stdout), followed by the panic on stderr and exit code 101:

```text
Ok(70)
Err(WithdrawError(needed=500, available=70))
50 Account(owner="ada", balance=50)
40
```

```text
panic: withdraw amount must be positive
```

### 3.7 Returning errors from `main`

`fn main()` may also return `Result<None, E>`, which lets `?` reach the top level. Returning `Ok(None)` exits with code 0; returning `Err(e)` prints `error: <repr(e)>` to stderr and exits with code 1, distinct from a panic's `panic: <msg>` and code 101:

```typhoon
fn main() -> Result<None, str> {
    let base = int.parse("8000")?
    print("base", base)
    let offset = int.parse("80x")?     # `Err("invalid digit")`: `main` returns it
    print("never printed", base + offset)
    return Ok(None)
}
```

Expected output (stdout), followed by the error on stderr and exit code 1:

```text
base 8000
```

```text
error: "invalid digit"
```

## 4. Reference-level design

> This section specifies the **accepted** option for each design axis in §6–§7 (recorded in §8). Each rule is stated once.

### 4.1 Lexical changes and exact EBNF

1. **Tokens (`crates/lexer`)**: Add `TokenKind::Question` for `?` (today `?` is an unknown character). Add keywords `TokenKind::Ok` (`"Ok"`) and `TokenKind::Err` (`"Err"`).
2. **`Ok` and `Err` are reserved keywords, not predefined names** (§6.8 compares shadowable prelude names): Like `None`, `True`, and `False`, they are fixed value-level words, so `let Ok = 1`, `struct Err {}`, and `fn Ok()` are syntax errors, and `r is Ok` can never resolve to a user binding. No identifier `Ok` or `Err` exists in the current corpus. `Result` stays an identifier that resolves as a built-in type name (§4.2 #1).
3. **Grammar** (only changed productions; `type_expr` is unchanged because `Result<T, E>` uses the existing `IDENT '<' type_arg_list '>'` form):

```ebnf
primary       ::= ... | result_ctor
result_ctor   ::= ('Ok' | 'Err') '(' expr ')'
postfix_expr  ::= primary postfix_op*
postfix_op    ::= '(' arg_list? ')' | '[' subscript ']' | '.' IDENT | '?'
comparison    ::= bit_or (comp_op bit_or)*
                | bit_or variant_test
variant_test  ::= 'is' 'not'? ('Ok' | 'Err')
```

4. **Grammar constraints**:
   - **`?` binding and line breaks**: `?` binds like call, index, and attribute access (tightest, left to right): `a.b()?.c` is `((a.b())?).c`, `-x?` is `-(x?)`, and `x ** y?` is `x ** (y?)`. `?` must follow its operand with no `Newline` between them in the raw token stream, even inside `()`, `[]`, or expression `{}` where `RFC-0002` §4.2 skips newlines; otherwise the parser reports ``a `?` must be on the same line as the expression it applies to``. A line can never start with `?`.
   - **`result_ctor`**: Takes exactly one positional argument (`Ok()`, `Ok(a, b)`, and `Ok(value=1)` are errors; help: ``use `Ok(None)` for `Result<None, E>` ``). Its parentheses increment `expr_delim_depth` like any call.
   - **`variant_test`**: Selected when the token after `is` / `is not` is `Ok` or `Err` and the next token is not `(`. It must be the comparison's only tail (`x < r is Ok` and `r is Ok is True` report ``a variant test cannot be chained``). `r is Ok(1)` parses as an ordinary `is` comparison and is rejected in `sema` (help: ``compare payloads with `r == Ok(1)`, or test the variant with `r is Ok` ``). A bare `Ok` / `Err` anywhere else reports ``expected `(` after `Ok` `` (help: ``to test a result, write `r is Ok` ``).
5. **Reserved exception keywords**: `try`, `except`, `finally`, and `raise` remain reserved and rejected. `Parser::unsupported_keyword` changes their note to ``typhoon handles recoverable errors with `Result<T, E>` and `?`, see RFC-0004``, adding for `raise` the help ``return `Err(error)` instead``.
6. **AST (`crates/ast`)**: Add `ExprKind::ResultCtor { variant: Variant, value: Box<Expr> }`, `ExprKind::Propagate(Box<Expr>)` for postfix `?` (named for its meaning, not after the still-reserved `try`), and `ExprKind::IsVariant { value: Box<Expr>, variant: Variant, negated: bool }`, where `Variant` is `Ok | Err`.

### 4.2 Type rules

1. **`Type::Result(ok, err)`**: A new interned type, parallel to—not built on—`Type::Optional`, which stays untouched (so `S | None` keeps its null-pointer niche). `Result` takes exactly two type arguments; either may be `None` (unit). The name is reserved: declaring a `struct`, `trait`, type parameter, function, constant, parameter, or local named `Result` reports ``the name `Result` is reserved for the builtin type``, and using `Result` as a value reports `` `Result` is a type, not a value `` (help: ``construct one with `Ok(...)` or `Err(...)` ``).
2. **Construction is checked against an expected type**: `Ok(e)` checks `e` against `T`, and `Err(e)` checks `e` against `E`, of an expected `Result<T, E>` from any checking context: an annotation; an assignment to an existing local, field, `xs[i]`, or `d[k]`; a parameter or method argument; a `return`; a container element; the other operand of `==` / `!=`; the left operand of `in` / `not in`, checked against the container's element type (`Ok(1) in results`); and the operand of `?`, whose expected type is `Result<T, F>` with `T` the type expected of the `?` expression and `F` the enclosing function's error type. An expected `Result<T, E> | None` targets the inner `Result` and then widens. For a generic parameter `Result<T, E>` whose type parameters are not yet inferred, the payload infers its own side; the other side must come from another argument or explicit type arguments. With no expected `Result` type (`let r = Ok(1)`), the error is ``cannot infer the error type of `Ok(...)` `` (help: ``annotate it, e.g. `let r: Result<int, str> = Ok(1)` ``)—the same rule as `[]`, `{}`, and `set()`. `Ok` / `Err` are not constant expressions, so `const` initializers and parameter or field defaults cannot be `Result` values.
3. **No implicit wrapping or conversion**: A `T` never widens to `Result<T, E>` (unlike `T` to `T | None`); `return 5` in a function returning `Result<int, E>` reports a type mismatch with help ``wrap it: `return Ok(5)` ``. Two `Result` types are equal only when both arguments are equal.
4. **Unit payloads**: `None` is not a value type (`docs/DESIGN.md` §4.1), so a `None` payload cannot be bound: `let x = validate(p)?`, `let v = r.unwrap()`, and binding a narrowed `Result<None, E>` local all report the existing ``cannot declare `x` with type `None` ``. `Ok(None)` is the only `Ok` value of `Result<None, E>`. Otherwise a unit payload follows the existing rules for `None`-typed expressions: it may stand as an expression statement (`validate(p)?`, `r.unwrap()`) or as the operand of `return` in a function returning `None` (`return r.unwrap()`), which must evaluate that operand (today's unit `return` path type-checks its operand and then drops it; this RFC makes it emit the operand first).
5. **Trait implementations**: `Result<T, E>` implements `Eq` when `T` and `E` do, and `Repr` when `T` and `E` do (unit counts as implementing both). `==` compares tags first and then the active payload. `Repr` renders `Ok(<payload>)` / `Err(<payload>)` with the payload in container form (`str` quoted), and `print`, f-string holes, `str(x)`, and `repr(x)` all produce that text. `Result` does not implement `Hash` or `Ord` (like `T | None`), so it cannot be a `dict` key or `set` element, and `sorted` rejects it. `is` / `is not` between two `Result` values is rejected (a value type has no identity).
6. **Generics and layout properties**: Substitution, first-order inference, and the checked-generic rules (`docs/DESIGN.md` §3.11) treat `Type::Result` structurally like `Type::Optional`, including in `generics.rs` substitution. In a checked generic item, `==` on `Result<T, E>` requires `T: Eq` and `E: Eq`. A `Result` is pointer-free exactly when both payloads are, which keeps `list<Result<int, int>>` on the `ty_alloc_atomic` path.

### 4.3 `is Ok` / `is Err` narrowing

1. **State**: `Checker::narrowed` changes from `HashSet<LocalId>` to `HashMap<LocalId, NarrowState>` with `enum NarrowState { NotNone, IsOk, IsErr }`. A local holds at most one state; states never stack. Existing `T | None` narrowing becomes `NotNone` with unchanged behavior.
2. **Operand rule**: `is Ok`, `is Err`, `is not Ok`, and `is not Err` require their operand, after `unnarrowed`, to have exactly a `Result<T, E>` type; otherwise they report `` `is Ok` applies to `Result<T, E>`, found `Result<int, str> | None` `` (for example, `5 is Ok`, or a test on a `Result<T, E> | None`). Fields, index expressions, and calls may be tested but are never narrowed.
3. **Single-layer narrowing**: Narrowing applies only to the outermost layer of a local's *declared* type: `NotNone` only to locals declared `T | None`, and `IsOk` / `IsErr` only to locals declared `Result<T, E>`. A `None` test or variant test on a narrowed local always tests that declared layer, through `unnarrowed`, which is extended to recognize `ResultPayload { value: Local, .. }` beside `OptionalValue(Local)`. To narrow an inner layer—a `Result<T, E> | None` after `is not None`, or the payload of `Result<Result<T, E>, E>` after `is Ok`—bind it to a new local first (`let inner = x`) and test that local; when the operand is a narrowed local, both kinds of test add this as help. Thus, inside `if r is Ok` on a `Result<Result<int, str>, str>`, `r is Ok` re-tests the outer layer, while `r.is_ok()`, an ordinary read, tests the inner `Result`.
4. **Recognized conditions**: `narrowing_of` recognizes `x is [not] None` and `x is [not] Ok` / `x is [not] Err`, behind any number of `not`, where `x` is a local (parameter, `let` binding, `for` variable, or comprehension variable) whose declared type matches #3. It yields the state that holds when the condition is true and when it is false: `r is Ok` gives `IsOk` / `IsErr`, `r is Err` gives `IsErr` / `IsOk`, and `is not` or `not` swaps them.
5. **Reads**: Every read of a local in state `IsOk` (or `IsErr`)—including a method receiver—has type `T` (or `E`) and lowers to `ResultPayload`. Only the tests in #3 see the declared type.
6. **Joins and scope**: `if` / `else if` / `else` keep an entry only when every non-diverging branch holds the same state for that `LocalId`. A diverging branch (`return`, `break`, `continue`, or `panic(...)`) is ignored, which gives early-return narrowing. `and` / `or` operands never narrow. Comprehension `if` clauses narrow later clauses and the element, and a `while` condition narrows its body, exactly as for `T | None` (`docs/DESIGN.md` §3.8, §3.10).
7. **Invalidation**: Any assignment to a local—including a `mut` parameter, a `for mut` variable, and a tuple-unpacking target—removes its `IsOk` / `IsErr` entry; construction never re-narrows. Loop headers drop entries through `forget_narrowing_assigned_in`, keyed by resolved `LocalId` per `RFC-0003` §4.5 #2, so an inner shadowing `let mut r` never discards an outer narrowed `r`.

### 4.4 `?` propagation

1. **On `Result<T, E>`**: The enclosing function's declared return type must be `Result<U, E2>` for some `U`, with `E2` identical to `E`; the expression has type `T`. If the operand is `Err(e)`, the function returns `Err(e)` re-tagged as `Result<U, E>`. Diagnostics: `` `?` cannot convert the error type `str` into `ConfigError` `` (help: ``convert explicitly: `if r is Err { return Err(ConfigError(...)) }` ``), and `` `?` on a `Result` requires a function returning `Result` `` with a secondary label on the declared return type.
2. **On `T | None`**: The enclosing function must return `U | None` for some `U`; the expression has type `T`, and a `None` operand returns `None`. A `T | None` operand in a function returning `Result` (or the reverse) is an error, with help showing the explicit `if x is None { return Err(...) }` or `if r is Err { return None }` conversion.
3. **Other operands**: Any other operand type reports `` `?` applies to `Result<T, E>` or `T | None`, found `int` ``. In a `fn main()` that returns nothing, `?` reports `` `?` cannot be used in a `main` that returns nothing `` (help: ``declare `fn main() -> Result<None, E>`, or handle the error with `is Err`, `unwrap_or`, or `expect` ``).
4. **Evaluation order**: Operands are evaluated left to right as usual; when `?` exits, operands of the enclosing expression that were already evaluated are discarded. Typhoon has no destructors or `finally`, so nothing else runs.
5. **HIR additions (`crates/sema/src/hir.rs`)**: The type `Type::Result(ok, err)`; the expressions `ResultCtor { variant, value }`, `IsVariant { value, variant, negated }` (also the lowering of `is_ok()` / `is_err()`), `ResultPayload { value, variant }` (a narrowed read), `Propagate { value, kind: PropagateKind::{Result, Optional} }`, `ResultUnwrap { value, expected: Variant, message: Option<Box<Expr>> }` (`unwrap`, `expect`, `unwrap_err`), `ResultUnwrapOr { value, default }`, and `ParseNumber { kind: Int | Float, text }`; and the statement `Stmt::Panic(Expr)`. `Propagate` is an *expression* whose fall-through result is the payload. It is never a `Stmt::Return`, so the invariant that `ExprKind::Seq` statements contain no `return`, `break`, or `continue` still holds verbatim, and `?` is permitted inside comparison chains and comprehensions. A statement containing `?` keeps `Flow::Falls`; definite-assignment analysis is unaffected because the exit leaves the function.
6. **`main` returning `Result`**: `fn main()` may declare no return type, as today, or exactly `-> Result<None, E>`; any other return type reports `` `main` must return nothing or `Result<None, E>` ``, replacing today's `` `main` must not have a return type ``. `E` must implement `Repr` (`` `main` returning `Result<None, E>` needs `E` to implement `Repr` ``). In such a `main`, `?` follows #1. When `main` returns `Ok(None)`, the process exits with code 0 exactly as today; when it returns `Err(e)`, the process flushes stdout, writes `error: <repr(e)>` and a newline to stderr, and exits with code 1, identically on both backends (lowering in §4.7 #6).

### 4.5 Expression statements and must-use

1. **Whitelist extension**: `RFC-0002` §4.3 #3 accepts `ExprKind::Call` and `ExprKind::AssocCall` as expression statements. This RFC also accepts `ExprKind::Propagate(inner)` when `inner` is itself accepted, so `f()?`, `obj.m()?`, and `Registry<int>.reset()?` are valid statements, while `x?` on a plain name still reports `value is not used`.
2. **Must-use rule**: An accepted expression statement whose top-level type is a `Result<T, E>` is an error: ``unused `Result` value`` (label, for example: ``this `Result<int, WithdrawError>` may hold an error that would be silently dropped``; help: ``propagate it with `?`, handle it with `if r is Err { ... }`, assert it with `.expect("...")`, or discard it deliberately with `let _ = ...` ``). The check is type-based (it also covers `xs.pop()` on a `list<Result<T, E>>`) and looks only at the top level: a `Result<T, E> | None` (such as `d.get(k)` on a `dict<str, Result<int, str>>`) or a tuple containing a `Result` is not flagged.
3. **Generics**: Must-use is judged on the statement's type *before* substitution, so a type parameter never triggers it, even when instantiated with a `Result`. A checked generic item applies the rule once, at its definition check, where type parameters are opaque. A template generic item gets the same definition-time judgement from a must-use-only pass over its body with opaque type parameters, whose other diagnostics are discarded. Instances skip the check, with one exception for templates: a statement whose type that pass cannot determine (it becomes the error type, as `g(x + 1)` does when `+` is not defined on an opaque `T`) is judged again in each instance with its concrete type and reported at the instantiation site, as template errors normally are (`docs/DESIGN.md` §3.9). Thus `fn drop_last<T>(xs: list<T>) { xs.pop() }` is accepted for `T = Result<int, str>`, while a generic body containing the statement `int.parse(s)` is rejected once, at its definition.
4. **Deliberate discards**: This RFC adds no discard syntax. `_` is already an ordinary identifier, so `let _ = f()` binds a local named `_`. It can be repeated because `RFC-0003` allows same-block shadowing, and it stays valid if a future pattern-matching RFC makes `_` a wildcard. A future unused-variable lint (`RFC-0003` §5 #3) must exempt `_`.

### 4.6 Built-in methods and the minimal standard API

1. **Methods on `Result<T, E>`** (positional arguments only, like built-in container methods; panics follow #2):

| Method | Result | Requires | On the other variant |
|---|---|---|---|
| `r.is_ok()` / `r.is_err()` | `bool` | — | — |
| `r.unwrap()` | `T` | `E: Repr` | panics `called unwrap() on an Err value: <repr(e)>` |
| `r.expect(msg: str)` | `T` | `E: Repr` | panics `<msg>: <repr(e)>` |
| `r.unwrap_or(default: T)` | `T` | — | returns `default` (evaluated eagerly, like every argument) |
| `r.unwrap_err()` | `E` | `T: Repr` | panics `called unwrap_err() on an Ok value: <repr(t)>` |

   A missing `Repr` reports `` `unwrap` needs `ConfigError` to implement `Repr` `` (help: ``add `@derive(Repr)`, or test the variant with `is Err` ``).
2. **`panic(msg: str)`**: A new built-in function (added to `is_builtin`), valid only as an expression statement. It lowers to `Stmt::Panic`, whose flow is `Flow::Diverges`, so no `return` is needed after it. It flushes stdout, writes `panic: <msg>` to stderr, and exits with code 101 through the existing `ty_panic` entry point; on wasm, `ty_panic` calls `host_exit(101)` and traps with `unreachable`. Panics are not catchable. A user function named `panic` shadows the built-in, as user functions already shadow every built-in name, and is then an ordinary, non-diverging function. *Rationale*: statement-level divergence reuses `Flow::Diverges` without a `Never` type. Typhoon has no `if` expressions or closures where an expression-level `panic` would be needed, and a later RFC can add `Never` compatibly.

   > **Note**: [RFC-0015](0015-semicolons-and-block-values.md) §4.5 #2 extends this rule: a call that resolves to the built-in `panic` may also be a block's tail, where the block diverges. It stays invalid inside other expressions, and no `Never` type is added. RFC-0015 also adds `if` expressions, in whole-statement positions only (§4.6 there).
3. **`int.parse(s: str) -> Result<int, str>`** and **`float.parse(s: str) -> Result<float, str>`**: Associated functions on the built-in types `int` and `float`, resolved like `Point.origin()` (`RFC-0001` §4.5.3). As with every name, a local named `int` or `float` in scope takes precedence, and `int.parse(...)` then means a method call on that local.
   - **`int.parse`** accepts exactly `sign? digit+` (`sign` is `+` or `-`; `digit` is ASCII `0`–`9`; leading zeros allowed). Whitespace is not trimmed (call `s.strip()` first), and `_` separators and radix prefixes are rejected. The value must lie in `[-2**63, 2**63 - 1]`; parsing never wraps, unlike arithmetic. Errors: `""` gives `"empty string"`; any other string not matching the grammar, including a lone sign or trailing junk after an overlong number, gives `"invalid digit"` (the grammar is checked before the range); and a well-formed literal outside the range gives `"out of range"`.
   - **`float.parse`** accepts `sign? (digit+ ('.' digit*)? | '.' digit+) (('e' | 'E') sign? digit+)?`, or `sign? (inf | infinity | nan)` matched case-insensitively, with the same whitespace and `_` rules. The result is correctly rounded (round half to even); magnitudes beyond `float` range become `inf` or `0.0` (keeping the sign) rather than errors. Errors: `""` gives `"empty string"`, and anything else that does not match gives `"invalid float literal"`.
   - **Runtime ABI**: Two scalar C entry points in `crates/runtime` (one source for both targets), never returning an aggregate by value: `ty_int_parse(s: ptr, out: ptr) -> ptr` and `ty_float_parse(s: ptr, out: ptr) -> ptr`. On success they write the `i64` / `f64` to `*out` and return null; on failure they leave `*out` untouched and return a pointer to one of the static error `str` objects above (runtime static data, like its one-character string table). Neither path allocates. Generated code assembles the `Result` from the returned pointer and the `out` slot: an entry-block `alloca` on native, and on wasm an 8-byte scratch cell in linear memory, allocated once in `_start` and held in a global.
   - *Rationale*: The associated-function form keeps `int(x)` a pure numeric conversion (`docs/DESIGN.md` §4.3) rather than overloading it with a fallible meaning. The strict grammar is identical on both targets and makes trimming explicit. A `str` error avoids committing to an error `struct` before `enum` exists.

### 4.7 Native (LLVM) and WebAssembly lowering

1. **Layout**: Non-overlapping, tag first, with tag `0 = Ok` and `1 = Err`. Unit payloads are omitted because `Unit` lowers to `void`:

| Payloads | LLVM value type | wasm flattened values |
|---|---|---|
| `T` and `E` both non-unit | `{ i8, S(T), S(E) }` | `i32`, `flat(T)`, `flat(E)` |
| `T` is unit | `{ i8, S(E) }` | `i32`, `flat(E)` |
| `E` is unit | `{ i8, S(T) }` | `i32`, `flat(T)` |
| Both unit | `{ i8 }` | `i32` |

   `S(X)` is the existing `store_ty`. In memory (fields, list elements, tuple members), `size_of` / `align_of` and `codegen-wasm/src/layout.rs` place the tag at offset 0 and each present payload at its natural alignment, in order, with 4-byte pointers on wasm32. The inactive payload is always zero-filled, as `NoneRef` does, so bytes are deterministic and the GC never sees a stale pointer.
2. **Operations**: `ResultCtor` lowers to `insertvalue` into a zero-filled aggregate (wasm: push the tag, the payload, and zeros for the inactive side). `IsVariant` extracts the tag and compares it with `0` (wasm: `i32.eqz` on the tag local). `ResultPayload` lowers to `extractvalue` (wasm: `local.get` of the payload locals). `ResultUnwrap` and `ResultUnwrapOr` test the tag and branch; the failing side of `ResultUnwrap` builds its message as in #4. `Stmt::Panic` passes the string's bytes to `ty_panic`, and `ParseNumber` calls the entry points of §4.6 #3.
3. **`Propagate`**: On LLVM, extract the tag, `br i1` to `prop.err.N` or `prop.ok.N`; `prop.err.N` builds the function's return aggregate (`Err` re-tagged for a `Result`, `None` for an optional) and `ret`s it, and emission continues in `prop.ok.N` with the extracted payload. On wasm, the tag test feeds `br_if` past a `return` sequence that pushes the function's flattened return values; `return` is stack-polymorphic, so partially evaluated operands on the operand stack are discarded. A `T | None` operand tests its null pointer or tag exactly as `IsNone` does.
4. **`Eq`, `Repr`, and panic messages**: `Eq` and `Repr` for `Result` sit beside the tuple and optional helpers in `codegen/src/emit/data.rs` and `codegen-wasm/src/emit/data.rs`, and must stay byte-for-byte identical across backends. `unwrap`, `expect`, and `unwrap_err` build their messages with the existing repr capture (`ty_repr_begin` / `ty_repr_end`) and call `ty_panic`.
5. **Invariants**: Every user function remains `define internal ... nounwind`. No `invoke`, `landingpad`, or personality routine is emitted, and the wasm backend emits no exception-handling instructions. The only new runtime symbols are `ty_int_parse`, `ty_float_parse`, and `ty_main_error` (#6), with no new external dependencies. Programs that use none of `Result`, `Ok`, `Err`, `?`, `panic`, or `.parse` produce byte-identical LLVM IR and user wasm modules, with one deliberate exception: in a function returning `None`, a `return` whose unit-typed operand has side effects now emits that operand (§4.2 #4), so a previously dropped call runs. The wasm `.parse` scratch cell (§4.6 #3) is allocated in `_start` only when the program uses `.parse`.
6. **Entry point**: For `fn main() -> Result<None, E>`, the native `@main` and the wasm `_start` call the user's `main`, test the tag, and exit through `ty_rt_exit(0)` on `Ok`. On `Err`, they render `repr(e)` with the repr capture of #4 and call the new runtime entry point `ty_main_error(msg_ptr, msg_len)`, which flushes stdout, writes `error: <msg>\n` to stderr (through `host_write(2, ...)` on wasm), and exits through `ty_rt_exit(1)`, which reports `host_exit(1)` on wasm. A `main` that returns nothing keeps today's entry glue unchanged.

### 4.8 Migration and verification

- **Corpus**: No existing program changes meaning. `tests/fail/unsupported_try.ty` is updated for the new note (§4.1 #5).
- **New `tests/run` cases** (native and wasmtime):
  - `?` chains, `Result<None, E>`, and `return r.unwrap()` (with `r: Result<None, E>`) in a function returning `None` evaluating its operand;
  - `fn main() -> Result<None, E>` returning `Ok(None)` (exit code 0) and returning `Err(e)` (`# exit: 1`, `# stderr: error: <repr(e)>`);
  - `is Ok` / `is Err` narrowing through early return, loops, and comprehensions, plus nested `Result<T, E> | None` and `Result<Result<T, E>, E>` values narrowed through `let inner = x`;
  - `list<Result<T, E>>`, `Ok(1) in results`, and `Eq` / `Repr` text;
  - `int.parse("-9223372036854775808")` giving `Ok(-9223372036854775808)`, `int.parse("99999999999999999999x")` giving `Err("invalid digit")`, and the other §4.6 #3 edge cases;
  - each panic message, checked with `# exit: 101` / `# stderr:`;
  - `xs.pop()` as a statement in both a checked and a template generic instantiated with `T = Result<int, str>`.
- **New `tests/fail` cases**: Every diagnostic in §4.1–§4.6, including a variant test on a `Result<T, E> | None`, a `None` test on a narrowed `Result<T | None, E>` local, binding a unit payload (`let x = validate()?`, `let v = r.unwrap()`), `Ok(0)` as a `const` initializer, must-use in a checked and a template generic body, `?` in a `main` that returns nothing, `fn main() -> int`, and `fn main() -> Result<None, E>` whose `E` lacks `Repr`.
- **Playground**: In `web/main.js`, add `Ok` and `Err` to `TYPHOON_ATOMS` (beside `None`), `Result` to `TYPHOON_TYPES`, `panic` to `TYPHOON_BUILTINS`, and `?` to the tokenizer's operator character set; verify `web/build.sh`.
- **Gate**: Full CI (`fmt`, `clippy`, native + wasmtime golden tests), an IR snapshot comparison showing zero diff for the existing corpus, and the Go-comparison benchmarks (`bench/run.sh`) with no regression.

### 4.9 Superseded decisions in `docs/DESIGN.md`

This RFC resolves `docs/DESIGN.md` §9 #2 (exceptions vs. `Result`) in favor of `Result<T, E>` + `?`, and supersedes:

- **§3.10**: The staged-syntax row for exceptions (`try` / `except E as e` / `finally` / `raise`, M4) becomes `Result<T, E>`, `Ok` / `Err`, postfix `?`, and `is Ok` / `is Err`; `try`, `except`, `finally`, and `raise` remain reserved.
- **§3.3**: `main` returning only unit becomes `main` returning nothing or `Result<None, E>` (§4.4 #6).
- **§4.3**: Two statements change. First, the note that panics are uncatchable only in the MVP, to be revisited with the M4 exception system, becomes a permanent rule: panics stay uncatchable, and recoverable errors use `Result`. Second, its statement that a panic prints the message and the location becomes the runtime's actual format: `panic: <msg>`, with no location.
- **§8 (M4)**: The roadmap item "`try` / `except` / `raise`" becomes "`Result<T, E>` + `?` (RFC-0004)".
- **§9 #2**: Marked decided, referencing this RFC.

Upon acceptance, these `docs/DESIGN.md` sections are updated synchronously, together with `README.md`:

- §3.1 (`call?` expression statements and must-use);
- §3.3 (`fn main() -> Result<None, E>`, `?` in `main`, and exit code 1);
- §3.6 (postfix `?` beside call/index/attribute, and `is Ok` / `is Err` in the `is` row);
- §3.8 (`is Ok` / `is Err` narrowing, with `panic` as a diverging branch);
- §3.10 and §3.11 (built-in trait implementations);
- §4.1 and §4.2 (`Result` as a built-in value type);
- §4.3, §4.6 (built-ins `panic`, `int.parse`, `float.parse`), §8, and §9.

### 4.10 Interactions with other RFCs

- **`RFC-0001`**: Error types are ordinary `struct`s with `@derive(Repr)` (and `Eq` when compared). With no inheritance, there is no `except BaseError`; grouping several failure kinds uses a `kind` field until sum types exist.
- **`RFC-0002`**: `?` is a postfix operator; none of the new syntax puts `{` in postfix or infix position, so the §4.4 #1 LL(1) header invariant holds. The reserved `} except ... {` / `} finally {` chaining stays available to a future skin RFC.
- **`RFC-0003`**: Narrowing is keyed by `LocalId` with loop-header invalidation (§4.3 #7), and `let v = r` binds a narrowed payload under a new name; no new binding form is added.
- **Future `enum` + `match` RFC**: That RFC decides whether `Result` stays built in or becomes a library `enum`, and it chooses enum layouts on its own terms. A library `enum` would require `Ok` / `Err` to be usable as variant names under §6.8 Option K1. §4.7 binds only the built-in `Result`. `match` arms would sit beside `is Ok` / `is Err`, and a `match` in a control-flow header must be parenthesized per `RFC-0002` §4.4 #1. *(Update: Accepted `RFC-0008`, [#72](https://github.com/Kilerd/typhoon/pull/72), keeps `Result<T, E>` a built-in type alongside `enum`, with its layout, `?`, must-use rule and `is Ok` / `is Err` narrowing unchanged, and `match` consumes it natively: `Ok(p)` / `Err(p)` patterns nest to any depth, and a `Result` used as a `match` subject counts as handled, `RFC-0008` §4.4 #1 and §4.5 #2. `match` is a statement, so it never appears in a control-flow header.)*
- **Future generic traits and closures**: A `From<E>` trait could let `?` convert error types; relaxing "identical `E`" is backward compatible. Closures enable `map`, `map_err`, `and_then`, and `unwrap_or_else` as additional methods.
- **`RFC-0005` (Modules and `import`)**: The IO standard library returns `Result<T, IoError>`-style values. Error types become module-qualified with no change to this design. *(Update: Accepted `RFC-0006`, [#69](https://github.com/Kilerd/typhoon/pull/69), is that library: `std.env`, `std.io` and `std.fs`, whose fallible functions return `Result<T, IoError>` with the opaque built-in `std.io.IoError`.)*
- **Future `try` skin RFC**: A Swift- or Zig-style surface (§6.1 Options C1/C2) could desugar onto `Result` and `?` without changing types, layout, or ABI.

## 5. Drawbacks

1. **Manual error conversion in the prototype**: Without generic traits (`From<E>`), closures (`map_err`), or `enum`, combining errors from different sources means writing `if r is Err { return Err(MyError(...)) }` by hand, and multi-kind errors use a `kind` field instead of variants.
2. **Narrowing changes what a name means**: Under `is Ok` / `is Err`, `r` reads as `T` in one branch and `E` in the other. For the rest of the narrowed region `r` is no longer usable as a `Result`: there is no implicit wrapping, so `results.append(r)` fails, `print(r)` prints the payload, and the value is rebuilt with `Ok(r)`. Narrowing is also one layer deep (§4.3 #3): nested `Result<T, E> | None` or `Result<Result<T, E>, E>` values need an intermediate `let inner = x`, and inside such a region `r is Ok` and `r.is_ok()` test different layers.
3. **Unfamiliar to Python users**: Developers expecting `try` / `except` must learn `Result`, `?`, and `return Err(e)`; `try` and friends remain reserved but unusable.
4. **Larger values than a union**: The non-overlapping `{ i8, T, E }` layout occupies the sum rather than the maximum of the payload sizes (for example, `Result<int, float>` is 24 bytes instead of 16 on 64-bit native).
5. **Discards rely on an ordinary binding**: `let _ = f()` creates a real, unused local until a future pattern-matching RFC defines `_` as a wildcard, and a future unused-variable lint must special-case it.
6. **A deliberately small standard surface**: `panic` cannot appear in expression position (no `Never` type); `int.parse` is stricter than Python's `int()` (no whitespace trimming or `_` separators); and parse errors are plain `str`, so callers cannot branch on the error kind without comparing strings.

## 6. Alternatives

§6.2 and §6.5–§6.7 presuppose a value-based design (§6.1 Option A or C1), and §6.3, §6.4, §6.8, and §6.9 apply only to Option A. Otherwise, the nine axes are independent (§7).

### 6.1 Overall direction

- **Option A (Recommended): `Result<T, E>` value + postfix `?`**. *Strengths*: Errors are typed, first-class values (storable in `list<Result<...>>`, comparable, printable); propagation is one character; zero new runtime mechanism on either backend; the cost model of Go's `(T, error)` and Rust's `Result`; a later keyword skin can be layered on top without changing types or ABI. *Trade-offs*: Less familiar than `try` / `except` to Python users; error conversion and chaining stay manual until generic traits and closures exist (§5 #1).
- **Option G: Go-style `(T, error)` tuples** (`fn parse(s: str) -> tuple<int, str | None>`, checked with `if err is not None`). *Strengths*: Needs no new type, syntax, or backend work; it is expressible today. *Trade-offs*: Both slots always exist, so a failing function must still produce a dummy `T` (or widen it to `T | None`). Nothing forces callers to look at the error, because tuples are not must-use. Every propagation is a three-line `if err is not None { return (dummy, err) }`, and an outcome cannot be stored or compared as one sum value.
- **Option C1: Zig-style error unions (`T ! E`) with `try` / `catch` keywords**. *Strengths*: Errors remain first-class values, with keyword-based reading closer to Python. *Trade-offs*: Semantically Option A with different spelling, but it adds a type operator, a prefix `try` that reads awkwardly in chains (`try (try load()).parse()`), and a brace-bodied `catch e { ... }` that must be parenthesized in control-flow headers under `RFC-0002` §4.4 #1.
- **Option C2: Swift-style checked effect (`fn f() -> int raises ParseError`)** handled with `try { } except E as e { } finally { }` and lowered to a hidden result. *Strengths*: Reuses Python's reserved keywords while still declaring errors in signatures. *Trade-offs*: Errors are an effect, not a value, so storing outcomes in a list needs a separate `Result` anyway (two concepts). Call-site `try` markers run against the Python habit of unmarked calls. `finally` must be duplicated on every `return`, `break`, `continue`, and error exit, and several error types need `raises A | B`, i.e. general union types beyond `T | None`.
- **Option B: Python-style unchecked exceptions (`raise` / `try` / `except` / `finally`)**. *Strengths*: Most familiar to Python users; with table-driven unwinding, the success path is free. *Trade-offs*: Unchecked errors contradict strong typing (a missed `except` appears only at run time). Without inheritance, `except E as e` must dispatch on runtime type tags, contrary to `docs/DESIGN.md` §1.2 (no runtime-type-driven dispatch). Zero-cost unwinding needs `nounwind` removed from every function, `invoke` / `landingpad` codegen, and a personality routine (hand-written or linked from a C++ ABI library, weakening the single-binary story). The wasm backend would need the separate WebAssembly exception-handling feature (`try_table` / `throw`): two different unwinding mechanisms whose `finally` behavior must match byte for byte. The `setjmp` / `longjmp` alternative adds a cost to every `try`, and `returns_twice` blocks optimization. A throw costs a two-phase unwind (microseconds), far slower than Go in error-heavy parsing loops, and the IR of every existing benchmark changes.

### 6.2 Consumption syntax

- **Option N (Recommended now): `is Ok` / `is Err` narrowing**. *Strengths*: No new syntactic category; extends the existing `is None` idiom and narrowing machinery (§4.3); the cheapest to implement and teach. *Trade-offs*: The name changes meaning per branch, and narrowing is one layer deep (§5 #2); no exhaustiveness checking.
- **Option P: `if let Ok(v) = r { ... } else { ... }`**. *Strengths*: Binds a fresh, explicitly named immutable binding in the spirit of `RFC-0003`'s `let`; `r` keeps its type. *Trade-offs*: Adds a pattern-header form (only `Ok(IDENT)` / `Err(IDENT)`) that a later pattern-matching RFC must generalize; the `else` branch cannot name the error without a second `if let`.
- **Option M: restricted `match r { Ok(v) => { ... } Err(e) => { ... } }`**, either now or deferred to the `enum` + `match` RFC (deferral recommended). *Strengths*: Exhaustive, binds both payloads, familiar from Rust. *Trade-offs*: Adopting it now fixes `match` syntax (`docs/DESIGN.md` §9 #7) before sum types are designed, and it must respect `RFC-0002`'s LL(1) header invariant. Options N and P can coexist with M later.

### 6.3 `?` on `T | None`

- **Option Q1 (Recommended): Allow `?` on `T | None` in functions returning `U | None`, never mixing with `Result`**. *Strengths*: Lookup chains (`aliases.get(name)?`) get the same one-character propagation; mirrors Rust's `Option`. *Trade-offs*: `?` has two meanings selected by operand type, and conversions between the two must be written out.
- **Option Q2: `?` on `Result` only**. *Strengths*: `?` has a single meaning. *Trade-offs*: `T | None` chains keep the three-line `if x is None { return None }` pattern.

### 6.4 Type name

- **Option R1 (Recommended): `Result<T, E>`**. *Strengths*: Matches the capitalized `Ok` / `Err` (and `None`, `True`, `False`) and the Rust and Swift vocabulary. *Trade-offs*: The only capitalized built-in type name.
- **Option R2: `result<T, E>`**. *Strengths*: Lower-case like `list`, `dict`, `set`, and `tuple`. *Trade-offs*: Mismatches the capitalized constructors (lower-case `ok` / `err` would collide with common variable names) and is unfamiliar to Rust and Swift users.

### 6.5 Discarding a `Result`

- **Option U1 (Recommended): Compile error**. *Strengths*: Errors cannot be lost silently, in line with strong typing; `sema` emits no warnings today (`Diagnostic::warning` exists but is unused), so no new infrastructure is needed. *Trade-offs*: Deliberate discards are spelled `let _ = f()` (§5 #5).
- **Option U2: Warning**. *Strengths*: Gentler during prototyping. *Trade-offs*: Introduces `sema`'s first warning (CI policy and suppression syntax), and warnings are easy to ignore.

### 6.6 `raise e` sugar

- **Option S1 (Recommended): No sugar in this RFC**; `try`, `except`, `finally`, and `raise` stay reserved for a possible future skin RFC. *Strengths*: One spelling (`return Err(e)`), with future options left open. *Trade-offs*: Python users must learn `return Err(e)`.
- **Option S2: `raise e` as sugar for `return Err(e)`**. *Strengths*: A familiar keyword. *Trade-offs*: Suggests unwinding and catching that do not exist, and commits `raise` before any skin RFC has evaluated `try` / `except`.

### 6.7 Memory layout

- **Option L1 (Recommended): Non-overlapping `{ i8, T, E }`**. *Strengths*: Each payload keeps its own typed slot, so both backends construct and read values with `insertvalue` / `extractvalue` or wasm locals, without reinterpretation; one rule covers every payload combination. *Trade-offs*: Size is the sum, not the maximum, of the payloads (§5 #4).
- **Option L2: Overlapping union**. *Strengths*: Size is the larger payload plus the tag. *Trade-offs*: LLVM must reinterpret through memory or integer packing; wasm must reinterpret scalars by width (`i64`, `f64`, `i32` pointer); per-combination layout code must stay byte-identical across both backends.

### 6.8 Spelling of `Ok` and `Err`

- **Option K1 (Recommended): Reserved keywords**, like `None`, `True`, and `False` (§4.1 #2). *Strengths*: `Ok(...)` and `r is Ok` can never be captured by a user binding; `is Ok` parses without name resolution; zero conflicts in the current corpus. *Trade-offs*: `Ok` / `Err` can never be user identifiers, and a future library `enum Result` needs a rule that lets them name variants (for example, making them contextual).
- **Option K2: Prelude names that user code may shadow** (Rust's model). *Strengths*: No new keywords; a future `enum Result<T, E> { Ok(T), Err(E) }` can be ordinary library code. *Trade-offs*: `let Ok = 1` or `struct Err {}` silently changes what `Ok(...)` and `r is Ok` mean in scope, and parsing `is Ok` must defer to name resolution.

### 6.9 `?` in `main`

- **Option E1 (Recommended in the draft): Reject `?` in `main`**, which keeps returning unit (`docs/DESIGN.md` §3.3). *Strengths*: No change to the entry-point contract or exit codes; top-level handling stays explicit (`expect`, `is Err`). *Trade-offs*: Script-style programs that would simply stop on an error write `.expect("...")` or an `if r is Err { ... }` block in `main`.
- **Option E2 (Selected): Allow `fn main() -> Result<None, E>` with `E: Repr`** (§4.4 #6). Returning `Err(e)` flushes stdout, prints `error: <repr(e)>` to stderr, and exits with code 1. *Strengths*: Script-style programs propagate to the top with `?`, as in Rust, and expected failures exit with a code distinct from a panic's 101. *Trade-offs*: Adds a second `main` signature, a second exit path in both backends' entry glue, and one runtime entry point (`ty_main_error`).

## 7. Unresolved questions

All questions below were resolved on 2026-12-11 (see §8; trade-offs in §6):

1. **Overall direction (§6.1)**: Option A `Result<T, E>` + `?` (Recommended) vs. G Go-style `(T, error)` tuples vs. C1 Zig-style `T ! E` + `try` / `catch` vs. C2 Swift-style `raises` effect vs. B Python-style unchecked exceptions?
2. **Consumption syntax (§6.2)**: (a) In this RFC, N `is Ok` / `is Err` narrowing (Recommended) vs. P `if let`? (b) Restricted `match` (M): defer to the `enum` + `match` RFC (Recommended) vs. include now?
3. **`?` on `T | None` (§6.3)**: Q1 allow, never mixing (Recommended) vs. Q2 `Result` only?
4. **Type name (§6.4)**: R1 `Result<T, E>` (Recommended) vs. R2 `result<T, E>`?
5. **Discarding a `Result` (§6.5)**: U1 compile error (Recommended) vs. U2 warning?
6. **`raise e` sugar (§6.6)**: S1 none, keeping `try` / `except` / `finally` / `raise` reserved (Recommended) vs. S2 `raise e` as `return Err(e)`?
7. **Memory layout (§6.7)**: L1 non-overlapping `{ i8, T, E }` (Recommended) vs. L2 overlapping union?
8. **Spelling of `Ok` / `Err` (§6.8)**: K1 reserved keywords (Recommended) vs. K2 shadowable prelude names?
9. **`?` in `main` (§6.9)**: E1 reject (recommended in the draft) vs. E2 `fn main() -> Result<None, E>` exiting with code 1 on `Err` (Selected)?

## 8. Decision record

| Field | Value |
|---|---|
| **Date** | 2026-12-11 |
| **Status** | Accepted |
| **Outcome** | Accepted with direction A and nine choices: (1) `Result<T, E>` + postfix `?` (§6.1 Option A); (2) `is Ok` / `is Err` narrowing now, with restricted `match` deferred to the `enum` + `match` RFC (§6.2 Option N, Option M deferred); (3) `?` on `T | None` in functions returning `U | None`, never mixed with `Result` (§6.3 Option Q1); (4) the type name `Result<T, E>` (§6.4 Option R1); (5) discarding a `Result` is a compile error (§6.5 Option U1); (6) no `raise e` sugar, with `try` / `except` / `finally` / `raise` kept reserved (§6.6 Option S1); (7) the non-overlapping `{ i8, T, E }` layout (§6.7 Option L1); (8) `Ok` / `Err` as reserved keywords (§6.8 Option K1); (9) `fn main() -> Result<None, E>`, with `?` allowed in `main` and an `Err` printed as `error: <repr(e)>` on stderr with exit code 1 (§6.9 Option E2, chosen over the draft's recommended E1). |
| **Decision rationale** | The project maintainer approved direction A and the recommended options for questions 1–8, keeping recoverable errors as ordinary typed values with no unwinding on either backend, and panics uncatchable. For question 9, the maintainer chose Option E2 so that script-style programs can propagate errors to the top level with `?`, while an `Err` from `main` stays distinguishable from a panic by its `error:` prefix and exit code 1. |
