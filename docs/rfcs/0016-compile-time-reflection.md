# RFC-0016: Compile-Time Reflection

- **RFC Number**: 0016
- **Title**: Compile-Time Reflection
- **Status**: Draft
- **Start Date**: 2026-12-21
- **Depends on**: RFC-0001 (Accepted, [#55](https://github.com/Kilerd/typhoon/pull/55)), RFC-0003 (Accepted, [#57](https://github.com/Kilerd/typhoon/pull/57)), RFC-0004 (Accepted, [#59](https://github.com/Kilerd/typhoon/pull/59)), RFC-0005 (Accepted, [#60](https://github.com/Kilerd/typhoon/pull/60)), RFC-0008 (Accepted, [#72](https://github.com/Kilerd/typhoon/pull/72)), RFC-0012 (Accepted, [#82](https://github.com/Kilerd/typhoon/pull/82)), RFC-0015 (Accepted, [#119](https://github.com/Kilerd/typhoon/pull/119))
- **Related**: RFC-0009 (Bytes and Growable Buffers, Accepted, [#74](https://github.com/Kilerd/typhoon/pull/74)), RFC-0014 (Source-Written Standard Libraries: `std.json` and `std.http`, Accepted, [#85](https://github.com/Kilerd/typhoon/pull/85))
- **Implementation Order**: PR 1 (`ast`/`parser`) and PR 2 (`sema` core for scalars, containers, `T | None`, `Result`, tuples, and structs) follow `RFC-0015` PR 3 (the semicolon-only switch); PR 3 (`enum` reflection and end-to-end dual-backend tests) follows `RFC-0008` part 4 (generic `enum`). Scheduled in milestone `B1` (`docs/DESIGN.md` §8), before generic `std.json` `encode<T>` / `decode<T>` (which are separate follow-up library work).
- **Tracking**: [#129](https://github.com/Kilerd/typhoon/pull/129)

## 1. Summary

This RFC adds **bounded, structured compile-time reflection** to Typhoon so generic functions can inspect types, iterate `struct` fields, `tuple` members, and `enum` variants, dispatch on active enum variants, and construct values safely at compile time:

1. **Four orthogonal compile-time constructs plus `@` meta-primitives**: `const match` (type dispatch and enum variant dispatch), `const if` / `else const if`, `const for` (bounded structural unrolling over `@fields(T)`, `@tuple_fields(T)`, `@variants(T)`, and `@variant_fields(v)`), and `const build` (safe value construction), paired with `@field`, `@type_name`, `@enum_tag`, and `@compile_error` (§4.2–§4.9).
2. **Zero new hard keywords, zero new HIR nodes, zero backend changes**: Reuses `const`, `match`, `if`, `else`, `for`, `in`, `as`, and `@` with contextual `build` only after `const`. Every reflection construct expands completely during `sema` monomorphization into existing HIR (`Stmt::Group`, `Stmt::Switch`, `GetField`, `TupleGet`, `EnumField`, `New`, `TupleNew`, `EnumCtor`), giving LLVM and WebAssembly identical behavior, zero runtime overhead, and byte-identical output for programs that do not use reflection (§4.2, §4.13).
3. **Non-escaping compile-time descriptors and type-safe variant dispatch**: Field descriptors (`f`, `m`) and variant descriptors (`v`) are compile-time-only handles that cannot escape into runtime variables. `const match x as v(payload)` snapshots `x`, emits a single O(1) `hir::Stmt::Switch`, and binds `payload` to the active variant so inactive variant payloads can never be read (§4.3, §4.7).
4. **Zero-uninitialized-memory construction**: `const build T for f { ... }`, `const build v for f { ... }`, and `const build v {}` evaluate fields sequentially in declaration order using `RFC-0015` block-value rules, support `?` / `return` early exits without leaking partially initialized objects to Boehm GC, and expose `f.has_default` / `f.default` without re-evaluating private names across modules (§4.8).
5. **Caller-stack visibility, `is_std` deferral, and hard expansion budgets**: Cross-module reflection checks visibility against the active instantiation caller stack (Option V1, preserving `RFC-0005` §4.4 #4 encapsulation while letting single-file private structs work with `std.json`); `RFC-0012` §4.5 #3 definition-time checks defer opaque-dependent reflection bodies to instantiation backed by full branch-coverage tests; monomorphization memoization ensures recursive types converge, while `FnState` enforces `MAX_CONST_UNROLL_STEPS = 4_096` and `MAX_CONST_DEPTH = 16` (§4.10–§4.12).
6. **Clear boundaries**: No runtime reflection (`docs/DESIGN.md` §1.4), no general `comptime` interpreter, no macro system, no v1 migration of compiler-built-in `@derive`, and no field- or variant-level `@attr` metadata (§4.15).

Design options are compared in §6, the five open design questions and implementation verification items are in §7, and §8 holds the pending decision record.

## 2. Motivation

`docs/DESIGN.md` §1.4 explicitly rules out runtime reflection—no `Any` boxing, no RTTI descriptors, and no dynamic field access—while reserving compile-time reflection for a dedicated RFC. As Typhoon moves through milestone `B1` (`enum` and `match`) toward generic `std.json` encoding/decoding, HTTP query/form binding, structured debug formatting, and the self-hosted compiler (`B2`–`B5`), writing boilerplate per `struct` and `enum` by hand does not scale.

Today, `crates/std-sources/std/json.ty` (`RFC-0014`) provides only `json.quote` and the manual streaming `JsonWriter`. Serializing or deserializing a 15-field `struct` or a 20-variant AST `enum` requires hand-writing dozens of repetitive `w.field_*` / `match` calls that silently drift when fields change.

Two standard industry alternatives do not fit Typhoon's architecture:

- **Rust `serde`-style `@derive` + trait impls**: Typhoon intentionally has no conditional `impl` blocks (`impl<T: Serialize> Serialize for list<T>`, `docs/DESIGN.md` §9 #1), no blanket `impl`s, no user trait `impl`s for built-in `T | None`, and no macro system. Hardcoding `@derive(Json)` inside the compiler would solve only JSON and lock every future format (TOML, query params, CLI flags, AST dumpers) behind compiler changes.
- **Zig-style Turing-complete `comptime` interpreter**: `crates/sema/src/consts.rs` evaluates only scalar constants (`int`, `float`, `bool`, `str`, `None`). Building a full compile-time interpreter over `TypeInfo` structs/enums/lists with step and memory sandboxes is an L–XL compiler subsystem that would also have to be ported into Typhoon during self-hosting (`B3`), and Typhoon's lack of `undefined` uninitialized structs still leaves safe construction unsolved.

Bounded structured compile-time reflection gives Typhoon what it actually needs—generic type inspection, bounded structural iteration, type-safe enum dispatch, and safe construction—in an M-sized front-end extension (~3 PRs in `ast`, `parser`, and `sema`) with guaranteed termination and zero backend impact.

| Goal | What this RFC does |
|---|---|
| Python-like readability | Clean `const match`, `const if`, `const for`, and `const build` blocks reusing `RFC-0015` block values; zero boilerplate at call sites (`json.encode(user)`). |
| Rust-like strong typing | Every field type, variant payload, and missing case is checked statically at monomorphization; invalid types fail at compile time via `@compile_error`. |
| `struct`, not `class` | Inspects closed `struct` fields (including defaults) and `enum` variants (`Unit`/`Tuple`/`Named`) uniformly with zero inheritance and zero runtime descriptors. |
| Compiled, single binary, fast builds | Expands directly to monomorphic HIR with bounded unroll budgets; zero runtime RTTI tables; zero overhead when unused. |
| Performance close to Go | Monomorphized field reads, `Switch` dispatch, and direct `New`/`EnumCtor` calls optimize identically to hand-written code under `clang -O2`. |
| Two backends, one behavior | Zero changes to `codegen`, `codegen-wasm`, or `runtime`; native LLVM and WebAssembly produce identical results. |

## 3. Guide-level explanation

All examples use `RFC-0001`–`RFC-0015` syntax (`;` statement terminators, block tail values, `if` expressions in whole-statement positions, single-variable `for` loops, qualified `Enum.Variant` names). Only `const match`, `const if` / `else const if`, `const for`, `const build`, and the `@`-prefixed meta-primitives are new.

### 3.1 Inspecting types, structs, and tuples

A generic function inspects its type parameter `T` with `const match T`, loops over struct fields with `const for f in @fields(T)`, reads field values with `@field(x, f)`, and rejects unsupported types with `@compile_error`:

```typhoon
struct Point {
    x: int
    y: int = 0
}

fn describe_fields<T>(x: T) -> str {
    const match T {
        struct => {
            let mut out = f"{@type_name(T)}(";
            const for f in @fields(T) {
                const if f.index > 0 {
                    out += ", ";
                }
                let val_text = const match f.Type {
                    int => { f"{@field(x, f)}" }
                    str => { f"\"{@field(x, f)}\"" }
                    bool => { f"{@field(x, f)}" }
                    _ => { @compile_error("unsupported field type `" + @type_name(f.Type) + "`") }
                };
                out += f"{f.name}={val_text}";
            }
            out += ")";
            out
        }
        _ => {
            @compile_error("describe_fields requires a struct, got `" + @type_name(T) + "`")
        }
    }
}

fn main() {
    let p = Point(x=3, y=4);
    print(describe_fields(p));
}
```

Expected output:

```text
Point(x=3, y=4)
```

For `describe_fields<Point>`, the compiler takes only the `struct` arm, unrolls `const for` twice (`f.index = 0, f.name = "x", f.Type = int` and `f.index = 1, f.name = "y", f.Type = int`), folds `const if f.index > 0` statically, and emits straight-line HIR reading `p.x` and `p.y` directly.

### 3.2 Generic JSON encoding over `std.json.JsonWriter`

The example below shows how a future follow-up library PR can implement generic `encode<T>` in `crates/std-sources/std/json.ty` directly on top of `RFC-0014`'s `JsonWriter`, covering scalars, `T | None`, `list<E>`, `dict<str, V>`, `tuple`, `struct`, all three `enum` variant shapes, and recursive types:

```typhoon
import std.json
import std.json.JsonWriter

fn encode_into<T>(w: JsonWriter, x: T) -> Result<None, str> {
    const match T {
        bool => { w.bool(x); }
        int => { w.int(x); }
        float => { w.float(x)?; }
        str => { w.str(x); }
        U | None => {
            if x is None {
                w.null();
            } else {
                encode_into<U>(w, x)?;
            }
        }
        list<E> => {
            w.begin_array();
            for item in x {
                encode_into<E>(w, item)?;
            }
            w.end_array();
        }
        dict<K, V> => {
            const if K == str {
                w.begin_object();
                for pair in x.items() {
                    let (k, v) = pair;
                    w.key(k);
                    encode_into<V>(w, v)?;
                }
                w.end_object();
            } else {
                @compile_error("json.encode: dict key must be `str`, got `" + @type_name(K) + "`");
            }
        }
        tuple => {
            w.begin_array();
            const for m in @tuple_fields(T) {
                encode_into<m.Type>(w, @field(x, m))?;
            }
            w.end_array();
        }
        struct => {
            w.begin_object();
            const for f in @fields(T) {
                w.key(f.name);
                encode_into<f.Type>(w, @field(x, f))?;
            }
            w.end_object();
        }
        enum => {
            const match x as v(payload) {
                const if v.is_unit {
                    w.str(v.name);
                } else const if v.is_tuple {
                    w.begin_object();
                    w.key(v.name);
                    const if v.arity == 1 {
                        const for f in @variant_fields(v) {
                            encode_into<f.Type>(w, @field(payload, f))?;
                        }
                    } else {
                        w.begin_array();
                        const for f in @variant_fields(v) {
                            encode_into<f.Type>(w, @field(payload, f))?;
                        }
                        w.end_array();
                    }
                    w.end_object();
                } else {
                    w.begin_object();
                    w.key(v.name);
                    w.begin_object();
                    const for f in @variant_fields(v) {
                        w.key(f.name);
                        encode_into<f.Type>(w, @field(payload, f))?;
                    }
                    w.end_object();
                    w.end_object();
                }
            }
        }
        _ => {
            @compile_error("json.encode: unsupported type `" + @type_name(T) + "`");
        }
    }
    Ok(None)
}

fn encode<T>(x: T) -> Result<str, str> {
    let w = JsonWriter.new();
    encode_into<T>(w, x)?;
    Ok(w.to_str())
}

enum Expr {
    Zero
    Lit(int)
    Add(lhs: Expr, rhs: Expr)
}

struct User {
    name: str
    bio: str | None = None
    expr: Expr
}

fn main() -> Result<None, str> {
    let u = User(
        name="ada",
        expr=Expr.Add(lhs=Expr.Lit(1), rhs=Expr.Zero),
    );
    print(encode(u)?);
    Ok(None)
}
```

Expected output (identical on native and WebAssembly):

```text
{"name":"ada","bio":null,"expr":{"Add":{"lhs":{"Lit":1},"rhs":"Zero"}}}
```

Notice two properties:
- `User` is a private `struct` in `main.ty`, yet `encode(u)` works without marking `User` `pub` (§4.10).
- `Expr` is recursive (`Expr.Add` holds `Expr`), yet `encode_into<Expr>` terminates during monomorphization because `sema` registers `encode_into<Expr>` in `FnTemplate.instances` before checking its body (§4.12).

### 3.3 Safe generic construction: `json.decode<T>`

`const build` constructs `struct`, `tuple`, and `enum` values without uninitialized memory. Each field expression is evaluated in declaration order with `?` propagation and `RFC-0015` block tails; the object is allocated only after every field succeeds.

The example below illustrates a complete generic `from_value<T>` over a `JsonValue` enum (the JSON text parser `parse_value` and the public `std.json.encode`/`decode` APIs are separate follow-up library work, not part of this RFC's compiler PRs):

```typhoon
enum JsonValue {
    Null
    Bool(bool)
    Int(int)
    Float(float)
    Str(str)
    Arr(list<JsonValue>)
    Obj(dict<str, JsonValue>)
}

struct JsonError {
    message: str
    path: str
}

fn from_value<T>(val: JsonValue, path: str) -> Result<T, JsonError> {
    const match T {
        bool => {
            match val {
                JsonValue.Bool(b) => { return Ok(b); }
                _ => { return Err(JsonError(message="expected bool", path=path)); }
            }
        }
        int => {
            match val {
                JsonValue.Int(n) => { return Ok(n); }
                _ => { return Err(JsonError(message="expected int", path=path)); }
            }
        }
        float => {
            match val {
                JsonValue.Float(x) => { return Ok(x); }
                JsonValue.Int(n) => { return Ok(float(n)); }
                _ => { return Err(JsonError(message="expected float", path=path)); }
            }
        }
        str => {
            match val {
                JsonValue.Str(s) => { return Ok(s); }
                _ => { return Err(JsonError(message="expected str", path=path)); }
            }
        }
        U | None => {
            match val {
                JsonValue.Null => { return Ok(None); }
                other => {
                    let inner = from_value<U>(other, path)?;
                    return Ok(inner);
                }
            }
        }
        list<E> => {
            match val {
                JsonValue.Arr(items) => {
                    let out: list<E> = [];
                    let mut idx = 0;
                    for item in items {
                        out.append(from_value<E>(item, f"{path}[{idx}]")?);
                        idx += 1;
                    }
                    return Ok(out);
                }
                _ => { return Err(JsonError(message="expected array", path=path)); }
            }
        }
        dict<K, V> => {
            const if K == str {
                match val {
                    JsonValue.Obj(map) => {
                        let out: dict<str, V> = {};
                        for pair in map.items() {
                            let (k, v) = pair;
                            out[k] = from_value<V>(v, f"{path}.{k}")?;
                        }
                        return Ok(out);
                    }
                    _ => { return Err(JsonError(message="expected object", path=path)); }
                }
            } else {
                @compile_error("json.decode: dict key must be `str`, got `" + @type_name(K) + "`");
            }
        }
        tuple => {
            match val {
                JsonValue.Arr(elems) => {
                    let mut arity = 0;
                    const for m in @tuple_fields(T) {
                        arity += 1;
                    }
                    if len(elems) != arity {
                        return Err(JsonError(message="tuple length mismatch", path=path));
                    }
                    let built: T = const build T for m {
                        from_value<m.Type>(elems[m.index], f"{path}[{m.index}]")?
                    };
                    return Ok(built);
                }
                _ => { return Err(JsonError(message="expected array for tuple", path=path)); }
            }
        }
        struct => {
            match val {
                JsonValue.Obj(map) => {
                    let built: T = const build T for f {
                        if f.name in map {
                            from_value<f.Type>(map[f.name], f"{path}.{f.name}")?
                        } else {
                            const if f.has_default {
                                f.default
                            } else {
                                const match f.Type {
                                    _ | None => { None }
                                    _ => {
                                        return Err(JsonError(
                                            message=f"missing required field `{f.name}`",
                                            path=path,
                                        ));
                                    }
                                }
                            }
                        }
                    };
                    return Ok(built);
                }
                _ => { return Err(JsonError(message="expected object", path=path)); }
            }
        }
        enum => {
            match val {
                JsonValue.Str(tag) => {
                    const for v in @variants(T) {
                        const if v.is_unit {
                            if tag == v.name {
                                let built: T = const build v {};
                                return Ok(built);
                            }
                        }
                    }
                    return Err(JsonError(message=f"unknown unit variant `{tag}`", path=path));
                }
                JsonValue.Obj(map) => {
                    if len(map) != 1 {
                        return Err(JsonError(
                            message="expected single-key variant object",
                            path=path,
                        ));
                    }
                    for pair in map.items() {
                        let (tag, payload) = pair;
                        const for v in @variants(T) {
                            const if v.is_tuple {
                                if tag == v.name {
                                    const if v.arity == 1 {
                                        let built: T = const build v for f {
                                            from_value<f.Type>(payload, f"{path}.{v.name}")?
                                        };
                                        return Ok(built);
                                    } else {
                                        match payload {
                                            JsonValue.Arr(elems) => {
                                                if len(elems) != v.arity {
                                                    return Err(JsonError(
                                                        message="tuple variant arity mismatch",
                                                        path=path,
                                                    ));
                                                }
                                                let built: T = const build v for f {
                                                    from_value<f.Type>(
                                                        elems[f.index],
                                                        f"{path}.{v.name}[{f.index}]",
                                                    )?
                                                };
                                                return Ok(built);
                                            }
                                            _ => {
                                                return Err(JsonError(
                                                    message="expected array for tuple variant",
                                                    path=path,
                                                ));
                                            }
                                        }
                                    }
                                }
                            } else const if v.is_named {
                                if tag == v.name {
                                    match payload {
                                        JsonValue.Obj(fmap) => {
                                            let built: T = const build v for f {
                                                if f.name in fmap {
                                                    from_value<f.Type>(
                                                        fmap[f.name],
                                                        f"{path}.{v.name}.{f.name}",
                                                    )?
                                                } else {
                                                    const match f.Type {
                                                        _ | None => { None }
                                                        _ => {
                                                            return Err(JsonError(
                                                                message=f"missing variant field `{f.name}`",
                                                                path=path,
                                                            ));
                                                        }
                                                    }
                                                }
                                            };
                                            return Ok(built);
                                        }
                                        _ => {
                                            return Err(JsonError(
                                                message="expected object for named variant",
                                                path=path,
                                            ));
                                        }
                                    }
                                }
                            }
                        }
                        return Err(JsonError(message=f"unknown variant `{tag}`", path=path));
                    }
                    return Err(JsonError(message="unreachable", path=path));
                }
                _ => {
                    return Err(JsonError(
                        message="expected string or object for enum",
                        path=path,
                    ));
                }
            }
        }
        _ => {
            @compile_error("json.decode: unsupported type `" + @type_name(T) + "`");
        }
    }
}
```

Every `const build` sits in a whole-statement value position (`let built: T = const build ...;`), matching `RFC-0015` §4.6 #1. When a required field is missing or a nested `from_value<f.Type>(...)?` returns `Err`, control exits immediately before `hir::ExprKind::New` or `EnumCtor` runs.

### 3.4 What the compiler rejects

Every mistake below is caught statically at compile time (§4.14):

```typhoon
struct Pair { a: int, b: str }
enum Color { Red, Rgb(int, int, int) }

fn bad_examples<T>(x: T, c: Color) {
    # 1. Descriptor cannot escape as a runtime value
    const for f in @fields(Pair) {
        let saved = f;                  # error: compile-time descriptor `f` cannot be used as a runtime value
    }

    # 2. Reading f.default when the field has no default
    const for f in @fields(Pair) {
        let d = f.default;              # error: field `a` of `Pair` has no default value
    }

    # 3. Reading `.name` on a tuple variant field
    const match c as v(p) {
        const for f in @variant_fields(v) {
            print(f.name);              # error: tuple variant field descriptor `f` has no `.name` property
        }
    }

    # 4. Reading an enum payload without `const match x as v(payload)`
    const for v in @variants(Color) {
        const for f in @variant_fields(v) {
            let _ = @field(c, f);       # error: `@field` on an enum requires a payload handle from `const match ... as v(payload)`
        }
    }

    # 5. Writing `else if` instead of `else const if`
    const if T == int {
        print("int");
    } else if T == str {                # error: expected `{` or `const if` after `else` in `const if`
        print("str");
    }

    # 6. Nesting `const build` inside an expression
    # return Ok(const build v {});      # error: a `const build` expression cannot be used here

    # 7. Unreachable arm after a broader pattern
    const match T {
        struct => { print("struct"); }
        Pair => { print("pair"); }      # error: unreachable `const match` arm
        _ => {}
    }

    # 8. `break` inside `const for` with no enclosing runtime loop
    const for f in @fields(Pair) {
        break;                          # error: `break` outside a loop (note: `const for` is not a loop target)
    }
}
```

## 4. Reference-level design

> This section specifies the **recommended** options across all five design axes in §6–§7 (`A`, `V1`, `C1`, `S1`, `P1`). Each rule is stated once.

### 4.1 Relationship to accepted RFCs

| Accepted decision | Under this RFC |
|---|---|
| `docs/DESIGN.md` §1.4: no runtime reflection; compile-time reflection deferred to a future RFC | **Fulfilled.** All reflection expands in `sema`; zero runtime RTTI or `Any`. |
| `RFC-0001` §4.1, `RFC-0007` §4.1: `@derive(...)` and `@link(...)` attributes at top level | **Kept.** Top-level `@` remains declaration attributes only; inside blocks, `@derive` / `@link` keep `reject_nested_attribute()`, while known `@`-primitives parse as expressions (§4.2 #2). |
| `RFC-0002` §4.4 #1: `LL(1)` block headers, `{` on the header's line | **Kept.** Every `const match`, `const if`, `const for`, and `const build` header places `{` on its line (§4.2 #2). |
| `RFC-0003` §4.2, §4.4: block scoping and definite assignment | **Extended.** `const for` unrolls into consecutive block scopes; `const match x as v(payload)` joins definite assignment across non-diverging variant arms; `const build` initializes hidden field locals before constructing (§4.6–§4.8). |
| `RFC-0004` §4.5: must-use `Result` checking in generic templates | **Extended.** Definition-time must-use pass skips reflection bodies dependent on uninstantiated type parameters and checks the taken branch at each concrete instantiation (§4.11 #3). |
| `RFC-0005` §4.4 #2, #4: private structs/enums and no leaking private types in `pub` interfaces | **Kept & relied upon.** Caller-stack visibility (Option V1) relies on `RFC-0005` §4.4 #4 to prevent unauthorized cross-module inspection while allowing single-file private structs in `std.json` (§4.10). |
| `RFC-0008` §4.2, §4.7, §4.10 #1: three-tier `enum` layout and preserved variant field metadata | **Relied upon.** `EnumInfo` and `VariantShape` (`Unit`/`Tuple`/`Named`) already store every datum reflection needs; generic `enum` instances (`RFC-0008` part 4) work uniformly (§4.13 #3). |
| `RFC-0012` §4.5 #3–#4: `is_std` definition-time generic checking and user-site primary spans | **Extended.** Opaque-dependent reflection blocks inside `is_std` modules defer body checking to instantiation (Option P1) with mandatory branch-coverage tests; `@compile_error` inside `std` places the primary label on the user call site without the compiler-bug note (§4.9 #3, §4.11). |
| `RFC-0015` §4.3–§4.7: semicolon-terminated statements, block tails, whole-statement value positions | **Aligned.** `const match`, `const if`, and `const build` obey `RFC-0015` statement/value positions, `None`-tail rules, and semicolon rules verbatim (§4.2 #3, §4.8 #2). |

### 4.2 Lexical changes, EBNF grammar, and ambiguity resolution

1. **Lexical changes (`crates/lexer`)**: **None.** Zero new keywords and zero new tokens are added. The grammar reuses existing `TokenKind::Const`, `TokenKind::Match`, `TokenKind::If`, `TokenKind::Else`, `TokenKind::For`, `TokenKind::In`, `TokenKind::As`, `TokenKind::At`, `TokenKind::FatArrow`, and `TokenKind::Pipe`. `build` is a contextual identifier recognized only immediately after `const` inside a block or value position (`let build = 1;`, `fn build()`, `struct S { build: int }` remain valid).

2. **Grammar (EBNF)** (additions and modified productions on top of `RFC-0015` §4.3 #1):

```ebnf
block_stmt       ::= if_chain | while_stmt | for_stmt | match_stmt | const_stmt
const_stmt       ::= const_match | const_if | const_for

# Whole-statement value forms (extending RFC-0015 §4.3 #1 `if_value`):
block_value      ::= if_chain | match_stmt | const_match | const_if | const_build
                   | '(' block_value ')'

let_stmt         ::= 'let' let_binding (':' type_expr)? ('=' (expr_or_tuple | block_value))?
assign_stmt      ::= expr_or_tuple '=' (expr_or_tuple | block_value)  # with block_value, target must be a single name
return_stmt      ::= 'return' (expr_or_tuple | block_value)?
tail             ::= expr | const_build | '(' block_value ')'

# Compile-time dispatch:
const_match      ::= const_type_match | const_variant_match
const_type_match ::= 'const' 'match' type_expr '{' const_match_body '}'
const_match_body ::= (const_match_arm (LINE_BREAK const_match_arm)*)?
const_match_arm  ::= type_pattern '=>' block

const_variant_match
                 ::= 'const' 'match' header_expr 'as' IDENT '(' IDENT ')' block

type_pattern     ::= '_'
                   | 'struct' | 'enum' | 'tuple'
                   | 'int' | 'float' | 'bool' | 'str' | 'bytes' | 'None' | 'c_ptr'
                   | 'list' '<' type_pat_arg '>'
                   | 'set' '<' type_pat_arg '>'
                   | 'dict' '<' type_pat_arg ',' type_pat_arg '>'
                   | 'Result' '<' type_pat_arg ',' type_pat_arg '>'
                   | type_pat_arg '|' 'None'
                   | concrete_type_expr
type_pat_arg     ::= '_' | IDENT | concrete_type_expr

# Compile-time conditional:
const_if         ::= 'const' 'if' const_expr block
                     ('else' 'const' 'if' const_expr block)*
                     ('else' block)?

# Compile-time bounded iteration:
const_for        ::= 'const' 'for' IDENT 'in' const_iter block
const_iter       ::= '@' 'fields' '(' type_expr ')'
                   | '@' 'tuple_fields' '(' type_expr ')'
                   | '@' 'variants' '(' type_expr ')'
                   | '@' 'variant_fields' '(' IDENT ')'

# Compile-time safe construction:
const_build      ::= 'const' 'build' type_expr 'for' IDENT block
                   | 'const' 'build' IDENT '{' '}'

# Compile-time meta-primitive expressions:
meta_expr        ::= '@' 'field' '(' expr ',' IDENT ')'
                   | '@' 'type_name' '(' type_expr ')'
                   | '@' 'enum_tag' '(' expr ')'
                   | '@' 'compile_error' '(' const_expr ')'

# Descriptor type projection (extending `type_expr`):
type_expr        ::= ... | IDENT '.' 'Type'
```

   - **`@` at statement start vs. nested `@derive` / `@link` (`crates/parser/src/stmts.rs:136`)**:
     - At **top level** (`crates/parser/src/items.rs`), `@` continues to introduce only `@derive(...)` and `@link(...)` (`RFC-0001`, `RFC-0007`); meta-primitives are never allowed at top level.
     - Inside a **block** (`parse_stmt`), when the current token is `TokenKind::At`, the parser inspects the next token (`kind_at(1)`):
       - `Ident("derive")` or `Ident("link")` -> calls existing `reject_nested_attribute()`, preserving every existing error test unchanged.
       - `Ident(name)` matching a reflection primitive (`"field"`, `"type_name"`, `"enum_tag"`, `"compile_error"`, `"fields"`, `"tuple_fields"`, `"variants"`, `"variant_fields"`) -> parses as an expression statement or tail (`parse_expr_or_bare_tuple` + `parse_stmt_after_expr`). Calling an iterator primitive (`@fields`, `@tuple_fields`, `@variants`, `@variant_fields`) outside `const for` reports a targeted error (§4.14 #3).
       - Any other `@<ident>` -> reports ``unknown compile-time primitive `@<ident>` `` (and if followed by `struct`/`enum`/`extern`, adds help that attributes are only allowed at top level).
   - **`const` at statement start (`crates/parser/src/stmts.rs:104`)**:
     - When `parse_stmt` sees `TokenKind::Const`, it inspects `kind_at(1)`:
       - `TokenKind::Match` -> `parse_const_match`
       - `TokenKind::If` -> `parse_const_if`
       - `TokenKind::For` -> `parse_const_for`
       - `TokenKind::Ident("build")` -> parses `const_build` for recovery and reports §4.14 #2 (when terminated by `;` or followed by another statement); as the last item before `}`, `const_build` is the block's `tail`.
       - Anything else (e.g., `const X: int = 1;`) -> calls existing `reject_nested_const()`, preserving all existing tests unchanged.
   - **Disambiguating `const match T { ... }` vs. `const match x as v(payload) { ... }`**:
     - Per `RFC-0002` §4.2 #2 and `RFC-0015` §4.4 #4, the opening `{` of any block header must appear on the header's line. `as` is a reserved keyword that never appears inside either a `type_expr` or an expression (`as` is used only in `import path as alias`).
     - After consuming `const match`, the parser performs a bounded single-line lookahead (tracking `(...)`, `[...]`, and `<...>` nesting) up to the first depth-0 `{` or `line_start`:
       - If `TokenKind::As` appears at nesting depth 0 before `{`, it parses `const_variant_match` (`header_expr 'as' IDENT '(' IDENT ')' block`).
       - Otherwise, it parses `const_type_match` (`type_expr '{' const_match_body '}'`).
     - This disambiguation is deterministic with zero speculative AST rollback and keeps all control-flow headers single-line and bounded.
   - **Disambiguating `const build T for f { ... }` vs. `const build v for f { ... }`**:
     - Both forms share the syntax `'const' 'build' type_expr 'for' IDENT block`. When the target is a bare `IDENT`, `sema` checks active variant descriptors in `ConstBindings` first, then resolves it as a type `T` (§4.8 #1). Because descriptors cannot share a name with visible types or outer descriptors (§4.3 #4), the lookup is unambiguous.
   - **Disambiguating `else const if` vs. `else if`**:
     - In `const_if`, after `else`, only `{` or `const if` is valid. Writing `else if` reports §4.14 #1 (`expected `{` or `const if` after `else` in `const if``) so a runtime `if` inside an `else` block (`else { if cond { ... } }`) can never be confused with a compile-time branch.
   - **`const_match` / `const_if` / `const_build` in statement vs. value positions (`RFC-0015` alignment)**:
     - `const_match` and `const_if` behave identically to `if` / `match` in `RFC-0015` §4.3, §4.5, and §4.6:
       - At the start of a statement, they end at `}` and take at most one optional `;`. When last in a block without `;`, the block is *open-ended*, and `RFC-0015` §4.6 #2 decides from syntax whether any arm/branch has a value tail.
       - In `let x [: T] = ...;`, `x = ...;`, or `return ...;`, they are values and the `;` ends the enclosing statement.
       - Never nested inside larger expressions (`print(const if ...)` reports §4.14 #2).
     - `const_build` is *always* a value and appears only as the whole value of `let`, single-name assignment, `return`, or a block's `tail` (never as a discarded statement and never nested inside another expression).
     - `const_for` is *always* a `block_stmt` (never a value; its body is always in discard context, matching `for` and `while` in `RFC-0015` §4.5 #3).
   - **Nested `const build` scopes**:
     - A `const build` body may freely contain `const match`, `const if`, `const for`, and inner `const build` expressions (e.g., `let sub: Inner = const build Inner for g { ... };`). Each `const build` pushes its own descriptor binding and hidden-local list onto `FnState` and pops them upon completion; inner descriptors must not reuse an active outer descriptor name (§4.3 #4).

### 4.3 Compile-time descriptors and binding rules

1. **Not first-class runtime values**: Field descriptors (`f`, `m`), variant descriptors (`v`), and active variant payload handles (`payload`) are **compile-time-only handles** stored in `FnState.const_bindings` (a lexical stack parallel to `FnState.scope`). They have no `TypeId`, no runtime representation, and cannot be stored in runtime locals, passed to functions, returned, placed in containers, or compared at runtime.

2. **Allowed descriptor properties (exhaustive)**:

| Descriptor origin | Kind | Allowed properties & types |
|---|---|---|
| `const for f in @fields(T)` / `const build T for f` (`T` = `struct`) | `StructField` | `f.name` (`const str`), `f.index` (`const int`, 0-based), `f.Type` (type), `f.has_default` (`const bool`), `f.default` (value of type `f.Type`, only when `f.has_default == true`) |
| `const for m in @tuple_fields(T)` / `const build T for m` (`T` = `tuple`) | `TupleMember` | `m.index` (`const int`, 0-based), `m.Type` (type) |
| `const for v in @variants(T)` / `const match x as v(p)` (`T` = `enum`) | `EnumVariant` | `v.name` (`const str`), `v.tag` (`const int`, `0..N-1`), `v.is_unit` (`const bool`), `v.is_tuple` (`const bool`), `v.is_named` (`const bool`), `v.arity` (`const int`, payload field count) |
| `const for f in @variant_fields(v)` / `const build v for f` (`v` = `Tuple`) | `VariantField(Tuple)` | `f.index` (`const int`, 0-based), `f.Type` (type) |
| `const for f in @variant_fields(v)` / `const build v for f` (`v` = `Named`) | `VariantField(Named)` | `f.name` (`const str`), `f.index` (`const int`, 0-based), `f.Type` (type) |
| `const match x as v(payload)` | `VariantPayload` | First operand of `@field(payload, f)` only, where `f` is a `VariantField` of the same `(enum_id, variant_idx)` |

   - Accessing any property not listed in the row for the descriptor's concrete kind is a compile-time error (§4.14 #5). In particular:
     - `f.name` on a `TupleMember` or `VariantField(Tuple)` is an error (guard with `const if v.is_named`).
     - `f.has_default` and `f.default` on a `TupleMember` or `VariantField` are errors (`RFC-0008` variants do not have default values).
     - `f.default` on a `StructField` whose `f.has_default` is `False` is an error (guard with `const if f.has_default`).
   - `f.Type` / `m.Type` is valid in **type positions only** (`encode_into<f.Type>(...)`, `let tmp: f.Type = ...;`, `const match f.Type { ... }`, `const if f.Type == int`, `@type_name(f.Type)`, `@fields(f.Type)`, `const build f.Type for g { ... }`). Using `f.Type` in an expression position reports §4.14 #6.

3. **Escape prohibition**:
   - Referencing a bare descriptor `f`, `m`, `v`, or `payload` in any runtime expression position (other than as the explicit argument of `@field`, `@variant_fields`, `const build`, or as the receiver of a valid `.prop` / `.Type` projection) reports §4.14 #4 (`compile-time descriptor `f` cannot be used as a runtime value`).
   - A descriptor cannot be assigned to (`f = ...;` or `f.name = ...;`).

4. **Name collision and shadowing rules**:
   - A descriptor binder (`f`, `m`, `v`, `payload`) MUST NOT shadow an active enclosing descriptor, an in-scope runtime local/parameter, or a visible type name in the current module; violations report §4.14 #7.
   - Inside a reflection block where descriptor `d` is active, declaring `let d = ...;` or binding pattern variable `d` reports §4.14 #7.
   - Exception: `_` may be used as a discard binder in `const for _ in @tuple_fields(T)` (does not enter `const_bindings` and may be repeated in nested `const for` loops).

### 4.4 `const match T` type pattern matching

1. **Subject resolution**: The subject `type_expr` is resolved to a concrete `TypeId` under the active `generics.env` and `const_bindings` (supporting `T`, `f.Type`, `Self`, `list<T>`, concrete types, etc.).

2. **Exact matching semantics across all `Type` variants (`crates/sema/src/types.rs`)**:

| Pattern | Matches `Type` | Bindings introduced in arm scope |
|---|---|---|
| `int`, `float`, `bool`, `str`, `bytes`, `None`, `c_ptr` | `Int`, `Float`, `Bool`, `Str`, `Bytes`, `Unit`, `CPtr` | *(none)* |
| `P \| None` | `Optional(inner)` if `P` matches `inner` | Binder from `P` (if `P` is a fresh `IDENT`) |
| `list<P>` | `List(elem)` if `P` matches `elem` | Binder from `P` |
| `set<P>` | `Set(elem)` if `P` matches `elem` | Binder from `P` |
| `dict<P1, P2>` | `Dict(k, v)` if `P1` matches `k` and `P2` matches `v` | Binders from `P1`, `P2` |
| `Result<P1, P2>` | `Result(ok, err)` if `P1` matches `ok` and `P2` matches `err` | Binders from `P1`, `P2` |
| `tuple` | `Tuple(_)` (any arity) | *(none)* |
| `struct` | `Struct(_)` (non-generic or instantiated generic struct; excludes `Opaque`) | *(none)* |
| `enum` | `Enum(_)` (non-generic or instantiated generic enum; excludes `Result` and `Optional`) | *(none)* |
| Concrete `type_expr` (e.g., `User`, `Pair<int, str>`, `tuple<int, str>`, `io.IoError`) | Exact `TypeId` equality | *(none)* |
| `_` | Any concrete `TypeId` (including `Opaque`, `CPtr`, `Unit`) | *(none)* |

   - **`None` (`TypeId::UNIT`) matching**: Although `check_type_args` forbids passing `None` directly as a generic type argument (`f<None>()`), destructuring `Result<None, E>` binds `O = TypeId::UNIT`. Supporting `None` as a first-class pattern in `const match T` (and inside `Result<None, E>`) ensures recursive calls or inner `const match O` handle unit `Result` payloads cleanly.
   - **Binder vs. concrete type resolution inside constructor patterns**:
     - At the **top level** of a `const_match_arm`, a bare identifier `X` (other than `_`, built-in type names, `struct`, `enum`, `tuple`) ALWAYS resolves as an existing type in scope (never a catch-all binder; use `_` for a wildcard arm).
     - Inside a constructor pattern (`list<P>`, `set<P>`, `dict<P1, P2>`, `Result<P1, P2>`, `P | None`), each `type_pat_arg` is one level deep in v1: `_`, a single fresh binder `IDENT`, or a concrete `type_expr` containing no binders (to inspect a bound inner type further, write a nested `const match E { ... }`). A bare `IDENT` `E` that is not `_` and not a built-in type (`int`, `float`, `bool`, `str`, `bytes`, `None`, `c_ptr`) is a **type-pattern binder** scoped to that arm's block (pushed into `generics.env`). To prevent silent shadowing (mirroring `RFC-0008` §4.4 #2's `const` shadowing rule), if `E` shadows a visible type or outer type parameter in scope, `sema` reports §4.14 #10 (help: rename the binder, or bind `Elem` and test `const if Elem == E`). Duplicate binders in the same pattern (`dict<T, T>`) report §4.14 #11 (write `dict<K, V>` with `const if K == V`).

3. **Priority, specialization, and reachability**:
   - Arms are tested strictly **top to bottom**; the first matching arm wins.
   - More specific patterns precede broader ones (e.g., `User` before `struct`, `list<int>` before `list<E>`, `Result<None, E>` before `Result<O, E>`, everything before `_`).
   - **Subsumption check (unreachable arms)**: `sema` checks every arm `j > i` against earlier arms `i` regardless of the instantiated `T`. If arm `i` statically subsumes arm `j` (`_` subsumes all; `struct` subsumes concrete structs; `enum` subsumes concrete enums; `tuple` subsumes concrete tuples; `list<E>` / `list<_>` subsumes any `list<P>`; identical concrete patterns subsume each other), `sema` reports §4.14 #9 (`unreachable `const match` arm`).
   - **No matching arm**: If no arm matches the concrete `T` at instantiation time, `sema` reports §4.14 #8 (`` `const match` on type `T` has no matching arm ``).

4. **Lazy arm checking and value semantics**:
   - **Only the single matching arm's body is type-checked and lowered** for a given concrete `T`. Untaken arms are parsed and checked for pattern validity/subsumption, never body-type-checked.
   - In statement position (or with trailing `;`), the matching arm is checked in discard context and inlined as `hir::Stmt::Group`.
   - In value position (`let`, single-name assignment, `return`, block tail), the matching arm is checked in the enclosing target or no-target context (`RFC-0015` §4.5 #3). Because exactly one arm is selected, `Flow`, `Assigned`, and `Narrowed` after `const match T` are simply those of the matched arm.

### 4.5 `const if` compile-time conditional

1. **Extended constant evaluation**: The condition of `const if` (and of each `else const if`) is parsed with the standard expression grammar and evaluated using `eval_const` (`crates/sema/src/consts.rs`) extended with:
   - Type equality and inequality: `T1 == T2` and `T1 != T2`, where each operand is a simple type expression representable in expression grammar—a built-in scalar/unit name (`int`, `float`, `bool`, `str`, `bytes`, `None`, `c_ptr`), a type parameter (`K`), a nominal or qualified type (`User`, `mod.User`), or a descriptor type projection (`f.Type`)—resolved under `generics.env` and `const_bindings` and compared by `TypeId` equality, yielding `ConstValue::Bool`. Because `<` / `>` and `|` remain comparison and bitwise operators in expression grammar, compound or parameterized type checks (`list<int>`, `U | None`, `tuple<A, B>`) are written with `const match T { ... }` rather than `const if T == ...`.
   - Scalar descriptor properties: `f.name`, `f.index`, `f.has_default`, `m.index`, `v.name`, `v.tag`, `v.is_unit`, `v.is_tuple`, `v.is_named`, `v.arity`.
   - `@type_name(T)` yielding `ConstValue::Str`.
   - All existing `consts.rs` scalar and string operations (including `Str + Str`, integer/string comparisons, and short-circuiting `and` / `or`).
   - Mixing a type operand and a value operand on `==` / `!=` (e.g., `K == "str"`) reports a type error.

2. **Branch selection and value semantics**:
   - Conditions are evaluated top-to-bottom; each must evaluate to `ConstValue::Bool` (else compile error).
   - Only the **first true branch** (or `else` if all conditions are `False`) is type-checked and lowered. Untaken branches are not body-type-checked.
   - When `const if` is used as a value (`let`, single-name assignment, `return`, or value tail), a final `else` branch is **required** (even if the first condition happens to be `True` for the current instantiation), matching `RFC-0015` §4.6 #2; omitting `else` reports §4.14 #12.
   - `Flow`, `Assigned`, and `Narrowed` after `const if` are those of the single taken branch (or unchanged `Flow::Falls` if no branch matched in statement position).

### 4.6 `const for` bounded iteration and `@field` access

1. **Iterables**:
   - `@fields(T)`: `T` must resolve to `Type::Struct(sid)` (visibility checked per §4.10). Yields `0..N` `StructField` descriptors in declaration order.
   - `@tuple_fields(T)`: `T` must resolve to `Type::Tuple(tid)`. Yields `0..N` `TupleMember` descriptors in positional order `0..N-1`.
   - `@variants(T)`: `T` must resolve to `Type::Enum(eid)` (visibility checked per §4.10). Yields `0..N` `EnumVariant` descriptors in declaration order `0..N-1`.
   - `@variant_fields(v)`: `v` must be an active `EnumVariant` descriptor. Yields `0` iterations for `VariantShape::Unit`, `0..K` `VariantField(Tuple)` for `Tuple`, or `0..K` `VariantField(Named)` for `Named` in declaration order.

2. **Unrolling, scope, and control flow**:
   - Each iteration `i` pushes a fresh lexical block scope (`FnState.scope`) and binds the loop identifier in `FnState.const_bindings`, checks the body in discard context, increments `const_unroll_steps` (§4.12 #2), and appends the resulting statements to an outer `hir::Stmt::Group`.
   - When the iterable has 0 elements (an empty `struct` or a `Unit` variant), the body is not type-checked and lowers to an empty `hir::Stmt::Group`.
   - `Flow`, `Assigned`, and `Narrowed` propagate sequentially from iteration `i` to iteration `i + 1`. If iteration `i` diverges (`Flow::Diverges`), the remaining iterations `i + 1..N` are not lowered (following `RFC-0015` §4.5 #2 for dead code after a diverging statement), and the `const for` itself has `Flow::Diverges`.
   - **`break` and `continue` semantics**: `const for` is unrolled into straight-line blocks and is **NOT** a target for `break` or `continue` (`FnState.loop_depth` is unchanged). A `break` or `continue` inside `const for` targets the innermost enclosing runtime `while` or `for` loop; if none exists, `sema` reports the existing `` `break` outside a loop `` / `` `continue` outside a loop `` error with note `` `const for` is unrolled at compile time and is not a loop target ``.

3. **`@field(target, desc)` read and struct write**:
   - **Read (`@field(target, desc)` in expression position)**:
     - `target` has `Type::Struct(sid)` and `desc` is `StructField` belonging to `sid` (visibility checked per §4.10) -> `hir::ExprKind::GetField { obj, class: sid, field: desc.index }`, type `desc.Type`.
     - `target` has `Type::Tuple(tid)` and `desc` is `TupleMember` belonging to `tid` -> `hir::ExprKind::TupleGet { tuple, index: desc.index }`, type `desc.Type`.
     - `target` is a `VariantPayload` handle `(subj_local, eid, v_idx)` and `desc` is `VariantField` belonging to `(eid, v_idx)` -> `hir::ExprKind::EnumField { value: Local(subj_local), enum_id: eid, variant_idx: v_idx, field_idx: desc.index }`, type `desc.Type`.
     - Any mismatch (descriptor from a different struct/tuple/enum/variant, or `target` is an enum value instead of `payload`) reports §4.14 #13.
   - **Struct field write (`@field(target, desc) = rhs;`)**:
     - Permitted as a simple assignment target **only** when `target` has `Type::Struct(sid)` and `desc` is a `StructField` of `sid` (matching Typhoon's heap-struct mutability, `docs/DESIGN.md` §3.4). Lowers to `hir::Stmt::SetField { obj, class: sid, field: desc.index, value: coerce(rhs, desc.Type) }`.
     - Assigning to `@field` on a `tuple` or enum `payload` reports §4.14 #14 (tuples and enum payloads are immutable).
     - Compound assignment (`@field(x, f) += rhs;`) and tuple unpacking (`@field(x, f), y = ...;`) are not supported in v1 (write `@field(x, f) = @field(x, f) + rhs;`).

### 4.7 `const match x as v(payload)` enum variant dispatch

1. **Subject validation and single evaluation**:
   - The subject `header_expr` must have type `Type::Enum(eid)` (visibility checked per §4.10); any other type reports §4.14 #15.
   - The subject is lowered once and stored into a fresh hidden local `subj_local: LocalId` of type `Type::Enum(eid)` before dispatching. Side effects in the subject run once, and reassigning a `let mut x` inside the body never mutates `subj_local` or invalidates `payload`.

2. **Per-variant expansion and lowering**:
   - Let `N = variants.len()` (`N >= 1`, since `RFC-0008` §4.2 #1 forbids empty enums).
   - For each variant index `i` in `0..N`:
     - Increments `const_unroll_steps` (§4.12 #2).
     - Restores `Assigned` and `Narrowed` to the snapshot immediately after evaluating the subject.
     - Enters a fresh lexical scope with `v` bound to `EnumVariant(eid, i)` and `payload` bound to `VariantPayload(subj_local, eid, i)`.
     - Checks the body block in the enclosing context (discard, target `E`, or no-target per `RFC-0015` §4.5 #3) and lowers its tail to the statement's target (`Discard`, `Return`, or `Assign(out_local)` per `RFC-0015` §4.11 #2).
   - **Typing in no-target value position**: Identical to `RFC-0015` §4.5 #3 and §4.7 #3—the first non-diverging variant fixes the result type `R`, and every other non-diverging variant must produce exact type `R`; if all variants diverge, reports `RFC-0015` §4.10 #8.
   - **Control flow, narrowing, and definite assignment**: Joins `Assigned` and `Narrowed` across all non-diverging variant arms; `Flow` is `Flow::Diverges` iff all `N` variant arms diverge. `return`, `break`, and `continue` inside an arm behave identically to `RFC-0008` `match` arms.
   - **HIR output**: Emits `hir::Stmt::Group` containing `Stmt::Assign { local: subj_local, value: lowered_subj }` followed by a single:
     ```rust
     hir::Stmt::Switch {
         scrutinee: hir::Expr {
             kind: hir::ExprKind::EnumTag(Box::new(local(subj_local))),
             ty: TypeId::INT,
             span,
         },
         cases: vec![(0, block_0), ..., ((N - 2) as i64, block_{N-2})],
         default: block_{N-1},
     }
     ```
     Putting variant `N - 1` in `default` matches existing enum switching and avoids any unreachable fallback block. Every `@field(payload, f)` inside `block_i` reads `EnumField { enum_id: eid, variant_idx: i, field_idx: f.index }` on `subj_local`, which is guaranteed to hold variant `i`.

### 4.8 `const build` safe construction and field defaults

1. **Target resolution**:
   - `const build target for f { ... }`:
     - If `target` is a bare `IDENT` matching an active `EnumVariant(eid, v_idx)` descriptor in `const_bindings`:
       - If variant `v_idx` is `VariantShape::Unit`, report §4.14 #16 (help: ``use `const build v {}` for a unit variant``).
       - Otherwise constructs `Type::Enum(eid)` variant `v_idx` with its `K` payload fields (`VariantField(Tuple)` or `VariantField(Named)`).
     - Otherwise resolves `target` as a `type_expr`:
       - `Type::Struct(sid)` (visibility checked per §4.10): constructs `sid` with its `N` `StructField`s (`N >= 0`).
       - `Type::Tuple(tid)`: constructs `tid` with its `N` `TupleMember`s (`N >= 1`).
       - Any other type (scalar, container, `enum` type directly without a variant descriptor, `Opaque`, `Result`, `Optional`) reports §4.14 #17.
   - `const build v {}`:
     - `v` must be an active `EnumVariant(eid, v_idx)` descriptor whose shape is `VariantShape::Unit`; if `v` has a payload, report §4.14 #16 (help: ``use `const build v for f { ... }` to supply payload fields``); if `v` is not a variant descriptor, report §4.14 #17.

2. **Sequential evaluation, zero uninitialized memory, and early exits**:
   - For `const build` with `N` fields/members (`N >= 0`):
     - Evaluates fields strictly in **declaration order `0..N-1`**.
     - For each index `i`:
       - Increments `const_unroll_steps` (§4.12 #2).
       - Declares a hidden local `tmp_i: LocalId` of type `field_ty_i`.
       - Enters a fresh block scope binding `f` to descriptor `i`, checks the body block in **Target `field_ty_i` context** (`RFC-0015` §4.5 #3), and lowers its tail to `hir::Stmt::Assign { local: tmp_i, value: coerce(tail, field_ty_i) }`.
       - `Flow`, `Assigned`, and `Narrowed` flow sequentially from field `i` to field `i + 1`.
     - **Early exit safety (`?`, `return`, `break`, `continue`, `panic`)**:
       - Because the constructed object is allocated **only after** all `N` field temporaries `tmp_0..tmp_{N-1}` are initialized, any runtime `?` error propagation, `return`, `break`, `continue`, or `panic` during field `k` exits before `New` / `TupleNew` / `EnumCtor` executes. No uninitialized or partially initialized `struct` or `enum` ever exists on the Boehm GC heap or WebAssembly stack; earlier temporaries `tmp_0..tmp_{k-1}` are ordinary initialized locals collected normally.
       - If any field `k` unconditionally diverges (`Flow::Diverges`), the entire `const build` diverges (`Flow::Diverges`), remaining fields are not lowered, and no constructor expression is emitted.
     - **Final construction**: Once all `N` fields fall through, emits:
       - `Struct(sid)`: `hir::ExprKind::New { class: sid, fields: [tmp_0..tmp_{N-1}], eval_order: [0..N-1] }`
       - `Tuple(tid)`: `hir::ExprKind::TupleNew([tmp_0..tmp_{N-1}])`
       - `Enum(eid)` variant `v_idx`: `hir::ExprKind::EnumCtor { enum_id: eid, variant_idx: v_idx, args: [tmp_0..tmp_{N-1}], eval_order: [0..N-1] }` (empty `args`/`eval_order` for `const build v {}`).
       - The enclosing whole-statement position (`let`, single-name assignment, `return`, or block tail) receives the constructed value via `RFC-0015` §4.11 #2 (`Assign` or `Return`).
   - **Zero-field structs**: For `struct Empty {}`, `const build Empty for f { ... }` runs 0 iterations (body is not type-checked) and emits `New { class: sid, fields: [], eval_order: [] }`.

3. **Field defaults (`f.default`): evaluation timing, coercion, and cross-module visibility**:
   - **Side table**: `Checker` maintains `defaults_by_struct: HashMap<StructId, Vec<Option<ConstValue>>>` populated alongside `StructEntry.defaults` during struct collection and `instantiate_class` (`crates/sema/src/generics/instantiate.rs:138`).
   - **Evaluation timing**: Every field default in Typhoon is a compile-time `ConstValue` (`Int`, `Float`, `Bool`, `Str`, or `Unit` for `U | None = None`) already evaluated and validated **once** in the struct's declaring module when the struct (or generic struct instance) is resolved.
   - **Coercion and `RFC-0015` §4.5 #5 compatibility**: When `f.default` is lowered, `sema` emits `self.coerce(const_val.to_expr(span), f.Type)`. Thus for a field `bio: str | None = None`, `f.default` produces `hir::ExprKind::NoneRef` with type `str | None` (NOT raw `TypeId::UNIT`), so `const if f.has_default { f.default }` satisfies `RFC-0015` §4.5 #5 without tripping the `None`-typed tail error!
   - **Cross-module default visibility**: Because the default expression (which may reference private `const` items of the struct's home module) was already folded in the struct's declaring module, reading `f.default` from another module (such as `std.json.decode`) never resolves private names and never leaks anything beyond what calling `S(...)` with omitted defaulted fields already exposes.

### 4.9 Meta-primitives: `@type_name`, `@enum_tag`, and `@compile_error`

1. **`@type_name(T)`**:
   - Resolves `T` and folds to `ConstValue::Str` (usable in both `const_expr` and runtime expressions, lowering to `hir::ExprKind::Str`).
   - **Canonical formatting**: Uses the bare display spelling matching `StructInfo.name`, `EnumInfo.name`, `OpaqueKind::name()`, and `RFC-0005` §4.3 #7—never module-qualified and never `$`-mangled:
     - Scalars / primitives: `"int"`, `"float"`, `"bool"`, `"str"`, `"bytes"`, `"None"`, `"c_ptr"`.
     - Containers / composites: `"list<E>"`, `"set<E>"`, `"dict<K, V>"`, `"tuple<A, B>"`, `"U | None"`, `"Result<O, E>"`.
     - Nominals & opaques: `"User"`, `"Stack<Point>"`, `"Shape"`, `"Either<int, str>"`, `"IoError"`.
   - Guaranteed byte-identical across native LLVM and WebAssembly.

2. **`@enum_tag(x)`**:
   - Requires `x` to have type `Type::Enum(eid)` (visibility checked per §4.10; else compile error).
   - Evaluates `x` once and lowers to `hir::ExprKind::EnumTag(Box::new(lowered_x))` with type `TypeId::INT` (`i64`, values `0..N-1` matching `v.tag`).

3. **`@compile_error(msg)`**:
   - `msg` is evaluated via extended `eval_const` (§4.5 #1) and must yield `ConstValue::Str` (else compile error).
   - Only fires when reached in a **taken** branch during concrete checking (never in untaken `const match`/`const if` arms, never in 0-iteration `const for` bodies, and skipped in opaque-dependent `is_std` definition checks, §4.11).
   - Emits `Diagnostic::error(msg)` with the full instantiation stack (`generics.stack`, up to `MAX_LABELS = 3` and `MAX_NOTES = 8`).
   - **`RFC-0012` §4.5 #3–#4 alignment**: When `@compile_error` fires inside an `is_std == true` module during user instantiation (e.g., `json.encode(ptr)`), the **primary label** is placed on the user's call/instantiation site (`generics.stack[0].at`), the `<std>/...` `@compile_error` span appears as a **secondary label**, and the compiler-bug note (`this error occurred inside the built-in standard library`) is **NOT** attached.
   - `@compile_error(msg)` has `Flow::Diverges` and may stand as a statement (`@compile_error("...");`) or as a diverging block tail (`_ => { @compile_error("...") }`), producing no HIR and suppressing cascading `missing return` or type-mismatch errors.

### 4.10 Cross-module visibility (Option V1)

1. **The problem**: In `crates/sema/src/modules/visibility.rs`, `hidden_struct(class, at)` checks `!item.is_pub && home != self.module_of(at)`. If reflection used that rule verbatim, calling `std.json.encode(u)` on a private `struct User` in single-file `main.ty` would fail because `module_of(at)` is `std.json != main`.

2. **Caller-stack visibility rule (Option V1, recommended)**:
   - A nominal type (`struct` or `enum`) declared in module `home` is **reflectable** at span `at` iff at least one of the following holds:
     1. The type is marked `pub` (`item.is_pub == true`); OR
     2. `home == self.module_of(at)` (same module); OR
     3. `self.generics.stack.iter().any(|frame| !frame.at.is_dummy() && self.module_of(frame.at) == home)` (the defining module initiated a generic instantiation on the active call stack).
   - Checked on `@fields(T)`, `@variants(T)`, `@field(x, f)` (for structs), `const match x as v(p)`, `const build T` (for structs), `const build v`, and `@enum_tag(x)`.
   - **Why checking the full `generics.stack` (not only `stack[0]`) matters**: Suppose module `a` calls `b.helper<PrivateA>(a)`, and inside `b.helper` module `b` also reflects its own `PrivateB` via `std.json.encode(b_val)`. Here `stack = [b.helper<PrivateA> @ a, encode<PrivateB> @ b, encode_into<PrivateB> @ std.json]`. Checking `any` frame on `stack` allows `a` to reflect `PrivateA` AND allows `b` to reflect `PrivateB`, while still rejecting any private type of a module `c` not on the stack.
   - **Why private encapsulation remains intact (`RFC-0005` §4.4 #4)**: Because `RFC-0005` §4.4 #4 forbids any private `struct` or `enum` from appearing in any `pub` function signature, `pub struct` field, `pub enum` variant, `pub trait`, or `pub const`, no external module `evil` can obtain a value or name of `secret.Secret` unless `secret` itself explicitly passes it into a generic function (placing `secret` on `generics.stack`). Direct reflection such as `@fields(secret.Secret)` from `evil` is already rejected by `RFC-0005` private-item import/lookup rules before reflection runs.
   - **Failure diagnostic**: When a reflection operation fails visibility (e.g., if a future language feature allowed a private type through without `home` on the stack, or via an error-recovery path), emit §4.14 #18 naming the private type and its home module (with `STD_INTERNAL_NOTE` if `home` is `is_std`).
   - **Interaction with `RFC-0012` §4.4 #3 `_`-prefixed `std` fields**: Because `pub struct` currently exposes all fields (`RFC-0005` §4.4 #2), `@fields(S)` sees all fields of a `pub struct`. If a future RFC adds opt-in private struct fields (`RFC-0005` §4.9), `@fields(S)` and `const build S` will respect field-level visibility under the same caller-stack rule.

### 4.11 Interaction with `RFC-0012` §4.5 #3 (`is_std` definition-time checking)

1. **Constraint**: `crates/sema/src/traits/definitions.rs:65-75` checks every generic function and generic struct in `is_std == true` modules once at definition time with opaque placeholder types (`self.generics.validating == true`). Inside `std.json.encode<T>`, `T` is opaque during that pass, so concrete type matching and field iteration cannot be evaluated yet.

2. **Deferred reflection checking rule (Option P1, recommended)**:
   - Track whether a `TypeId` contains an opaque definition-check type parameter (`contains_opaque_param(ty)`).
   - While `self.generics.validating == true`:
     - **Reflection constructs whose inspected target does NOT depend on an opaque type parameter** (e.g., `const for f in @fields(LocalStruct)`) are checked completely as normal.
     - **Reflection constructs whose inspected target DOES depend on an opaque type parameter** (`const match T`, `const if` whose condition inspects an opaque `TypeId`, `const for` over `@fields(T)`/`@tuple_fields(T)`/`@variants(T)`, `const match x as v(p)` where `x`'s type is opaque, `const build T` where `T` is opaque, `@enum_tag(x)` where `x`'s type is opaque, `@compile_error` inside an opaque-guarded branch):
       1. `sema` still checks **static structural invariants** immediately: pattern syntax, duplicate type binders, type-pattern shadowing, pairwise pattern subsumption (unreachable arms), descriptor name shadowing, and `const if` missing-`else` in value position.
       2. `sema` **defers** body/arm type-checking to concrete instantiation, returning the expected target type (or an opaque placeholder in no-target `let`, and `Flow::Falls` in discard context) so that **all non-reflection code around the reflection block** (signatures, `JsonWriter` calls, return statements, variable names) is still fully definition-checked!
     - **`@compile_error` at definition time**: Outside an opaque-dependent reflection construct, `@compile_error` fires immediately at definition time (catching dead unconditional `@compile_error` in `std`). Inside a deferred reflection branch, it is checked only on concrete instantiation.

3. **Interaction with `RFC-0004` §4.5 #3 (`must_use_pass`)**:
   - The definition-time `must_use_pass` for unbounded templates similarly skips opaque-dependent reflection bodies and lets each concrete instantiation check the taken branch for unused `Result` values (deduplicated per span via `MustUse::reported`).

4. **Mandatory `std-sources` coverage constraint**:
   - Because deferred reflection branches in `is_std` modules are type-checked only when instantiated, the workspace test suite (`crates/driver/tests/source_std.rs` and `tests/run/` + `tests/fail/`) MUST instantiate **every** branch of every reflection-bearing `std` generic function—covering scalars, `T | None`, containers, tuples, structs (with and without defaults), unit/tuple/named enums, recursive types, and every `@compile_error` path—under both native and WebAssembly targets (`Targets::Both`).

### 4.12 Termination, recursion, and resource budgets

1. **Recursive type convergence**:
   - `crates/sema/src/generics/instantiate.rs:206` inserts `(args -> FuncId)` into `FnTemplate.instances` **before** pushing `Pending` onto the body-checking queue.
   - When a reflection function like `encode_into<Expr>` emits a recursive call `encode_into<Expr>(w, @field(payload, f))` (directly or through `list<Expr>`, `Expr | None`, or mutually recursive types `Stmt` <-> `Expr`), `instantiate_fn` finds the already-registered `FuncId` in O(1) and emits a normal runtime recursive `hir::ExprKind::Call`.
   - Polymorphic recursion (e.g., `f<T>` calling `f<list<T>>`) remains bounded by existing `MAX_DEPTH = 64` and `MAX_INSTANCES = 10_000` (`crates/sema/src/generics/instantiate.rs:14-18`).

2. **Per-function compile-time expansion budgets**:
   - Because nested `const for` loops (e.g., `const for v1 in @variants(E) { const for v2 in @variants(E) { ... } }`) can cause quadratic or exponential HIR growth—risking slow `clang -O2` compilation or tripping the playground's `crates/memlimit` allocator—`FnState` (`crates/sema/src/check.rs`) adds two hard limits (mirroring `RFC-0008`'s `tree_nodes` / `tree_depth` budgets):
     - **`MAX_CONST_UNROLL_STEPS: usize = 4_096`**: incremented by 1 for each unrolled `const for` iteration, each `const build` field/member, each variant arm expanded by `const match x as v(payload)`, and each `const match T` / `const if` dispatch inside one function instance.
     - **`MAX_CONST_DEPTH: usize = 16`**: incremented on entering any `const match`, `const if`, `const for`, or `const build` body and decremented on exit.
   - Exceeding either limit emits §4.14 #19 (with the instantiation stack) and halts further reflection expansion in that function body cleanly.

### 4.13 Lowering, HIR, and backends

1. **HIR lowering map (0 new HIR nodes)**:

| Source construct | Lowered HIR (existing nodes in `crates/sema/src/hir.rs`) |
|---|---|
| `const match T { ... }` | Matched arm body inlined as `Stmt::Group` (or value target `Assign`/`Return`) |
| `const if <cond> { ... }` | Taken branch inlined as `Stmt::Group` (or value target `Assign`/`Return`) |
| `const for d in @fields/@tuple_fields/@variants/@variant_fields` | `Stmt::Group` containing `N` sequential block bodies |
| `const match x as v(payload) { ... }` | `Stmt::Assign(subj_local, x)` + `Stmt::Switch { scrutinee: EnumTag(subj_local), cases: 0..N-2, default: N-1 }` |
| `@field(x, f)` (read) | `ExprKind::GetField` (struct) / `ExprKind::TupleGet` (tuple) / `ExprKind::EnumField` (variant payload) |
| `@field(x, f) = rhs;` (struct write) | `Stmt::SetField` |
| `const build T for f { ... }` | Hidden locals `tmp_0..tmp_{N-1}` + `ExprKind::New` (struct) or `ExprKind::TupleNew` (tuple) |
| `const build v for f { ... }` / `const build v {}` | Hidden locals `tmp_0..tmp_{K-1}` + `ExprKind::EnumCtor` |
| `@type_name(T)` / `f.name` / `v.name` | `ExprKind::Str` |
| `f.index` / `v.tag` / `v.arity` | `ExprKind::Int` |
| `f.has_default` / `v.is_*` | `ExprKind::Bool` |
| `f.default` | `const_val.to_expr(span)` coerced to `f.Type` (`NoneRef` for `U \| None = None`) |
| `@enum_tag(x)` | `ExprKind::EnumTag` (`TypeId::INT`) |
| `@compile_error(msg)` | `Diagnostic::error(msg)` (no HIR emitted) |

2. **Zero backend and runtime changes**: Neither `crates/codegen`, `crates/codegen-wasm`, `crates/runtime`, nor `typhoon_rt.wasm` is modified. Programs that do not use compile-time reflection emit **byte-identical** LLVM IR and user `.wasm` modules.

3. **Generic `enum` integration (`RFC-0008` part 4)**: Every monomorphized generic `enum` instance (e.g., `Either<int, str>`) receives its own `EnumId`, substituted `VariantInfo` list, and frozen `EnumLayout` in `TypeTable`. Every `enum` reflection primitive reads `TypeTable::enum_info(eid)` directly, so generic and non-generic enums work identically without special cases.

### 4.14 Diagnostics catalog

1. **`else if` after `const if`** (parser): ``expected `{` or `const if` after `else` in `const if` `` (help: ``write `else const if` for a compile-time branch, or `else { if ... { ... } }` for a runtime branch``).
2. **Misplaced `const` value expression** (parser): ``a `const build` expression cannot be used here`` (also `const match` / `const if` when nested in an expression, matching `RFC-0015` §4.10 #14; help: ``bind it first: `let v = const build ...;` ``). When `const build` is used as a discarded statement: `` `const build` produces a value and cannot be used as a statement ``.
3. **Compile-time iterable outside `const for`** (parser/sema): `` `@fields(...)` can only be used as the iterable of `const for` `` (same for `@tuple_fields`, `@variants`, `@variant_fields`).
4. **Descriptor escape** (sema): ``compile-time descriptor `f` cannot be used as a runtime value`` (help: ``use `f.name`, `f.index`, `f.Type`, or `@field(x, f)` ``; for `payload`: ``read its fields with `@field(payload, f)` ``).
5. **Unavailable descriptor property** (sema): ``tuple member descriptor `m` has no `.name` property`` / ``tuple variant field descriptor `f` has no `.name` property`` (help: ``guard with `const if v.is_named` ``) / ``field `a` of `Pair` has no default value`` (help: ``guard with `const if f.has_default` ``) / ``enum variant field descriptor `f` has no `.default` property``.
6. **`f.Type` used as a value** (sema): `` `f.Type` is a type, not a value`` (help: ``use `@type_name(f.Type)` for its name as a `str` ``).
7. **Descriptor shadowing** (sema): ``compile-time descriptor `f` shadows an existing `f` in scope`` / ``local variable `f` cannot shadow compile-time descriptor `f` ``.
8. **Uncovered `const match T`** (sema): `` `const match` on type `T` has no matching arm`` (help: ``add an arm for `...` or a wildcard `_ => { ... }` arm``).
9. **Unreachable `const match T` arm** (sema): ``unreachable `const match` arm`` (secondary label on the earlier subsuming arm: ``already covered by this pattern``).
10. **Type pattern binder shadows visible type** (sema): ``type pattern binding `E` shadows type `E` in scope`` (help: ``rename the binding, or bind `Elem` and test `const if Elem == E` ``).
11. **Duplicate type pattern binder** (sema): ``duplicate type binding `T` in pattern`` (help: ``use distinct names and compare them with `const if K == V` ``).
12. **Value-producing `const if` missing `else`** (sema): ``a `const if` used as a value must have an `else` branch`` (matching `RFC-0015` §4.10 #5).
13. **`@field` target/descriptor mismatch** (sema): `` `@field` descriptor `f` belongs to `StructA`, not `StructB` `` / `` `@field` on an enum requires a payload handle from `const match ... as v(payload)` `` / `` `@field` descriptor `f` belongs to variant `E.A`, not active variant `E.B` ``.
14. **Invalid `@field` write** (sema): ``cannot assign to a tuple member via `@field` `` / ``cannot assign to an enum variant payload field via `@field` ``.
15. **`const match ... as v(p)` on non-enum** (sema): `` `const match ... as v(payload)` requires an `enum` value, found `T` ``.
16. **Mismatched `const build` variant form** (sema): ``variant `E.Unit` has no payload fields; use `const build v {}` `` / ``variant `E.Lit` carries payload fields; use `const build v for f { ... }` ``.
17. **Invalid `const build` target** (sema): `` `const build` requires a `struct`, `tuple`, or enum variant descriptor, found `T` ``.
18. **Private type reflection violation** (sema): ``cannot reflect on private struct `S` from module `m` `` (with `STD_INTERNAL_NOTE` if `m` is `is_std`, else help ``make `S` pub``).
19. **Expansion budget exceeded** (sema): ``compile-time reflection in `fn_name` exceeded the 4096-step expansion budget`` / ``compile-time reflection exceeded the maximum nesting depth of 16`` (with instantiation stack).
20. **User `@compile_error`** (sema): `<msg>` with instantiation stack; primary label on user call site when originating inside `is_std` (§4.9 #3).

### 4.15 Non-goals and future possibilities

**Explicit non-goals (out of scope for this RFC)**:
1. **No runtime reflection** (`docs/DESIGN.md` §1.4): no runtime type table, no `Any`, no dynamic field lookup by runtime string.
2. **No general `comptime` interpreter**: no compile-time execution of user functions, loops over runtime values, heap allocations, or first-class `type` values.
3. **No macro system**: no token-stream macros, procedural macros, or synthetic identifier generation.
4. **No v1 migration of `@derive(Eq, Ord, Hash, Repr)`** (Option S1): built-in derives stay compiler-synthesized in `crates/sema/src/traits/derive.rs` to keep v1 M-sized and avoid touching `dict`/`set` key paths or requiring multi-subject `const match (a, b) as v(p1, p2)`.
5. **No field- or variant-level custom attributes (`@json(rename=...)`) in v1** (Option S1): deferred to a follow-up RFC once reflection is proven in `std.json`.
6. **No `std.json` `encode<T>` / `decode<T>` implementation in this RFC's compiler PRs**: `std.json` parser (`parse_value`) and generic `encode<T>` / `decode<T>` land as follow-up library work after this RFC's 3 compiler PRs merge.

**Future possibilities (additive)**:
- Field- and variant-level metadata attributes (`@attr` / `@json(...)`) exposed as compile-time descriptor properties.
- Multi-subject `const match (a, b) as v(pa, pb)` (enabling user-space `Eq`/`Ord` over enums and optional migration of `@derive`).
- Nested expression positions for `const if` / `const match` / `const build` (paired with `RFC-0015` §4.15).
- Trait capability queries (`@implements(T, Trait)`).
- Field-level visibility filtering if `RFC-0005` §4.9 adds opt-in private struct fields.

### 4.16 Implementation plan and verification

Estimated total size: **M (~1,500 non-test Rust lines across `ast`, `parser`, and `sema` only)**, split into **3 serial PRs**:

1. **PR 1 (`ast`, `parser`, AST dump, syntax diagnostics)** — lands after `RFC-0015` PR 3:
   - Add AST nodes for `const match` (type + variant), `const if`, `const for`, `const build`, `TypeExpr::DescriptorType`, and `@`-meta expressions.
   - Implement `const` and `@` disambiguation in `crates/parser/src/stmts.rs` and `exprs.rs`, `const match` single-line `as` lookahead, and parser diagnostics (§4.14 #1–#3).
   - `sema` temporarily rejects all new reflection AST nodes with ``compile-time reflection is not supported yet``.
   - Tests: parser unit tests, AST dump tests, `tests/fail/` syntax cases (confirming nested `@derive`/`@link` and nested `const X: int = 1;` diagnostics are unchanged).
2. **PR 2 (`sema` core: scalars, containers, `T | None`, `Result`, `tuple`, `struct`)** — lands after PR 1:
   - Add `defaults_by_struct` side table, `ConstBindings`, extended `eval_const`, `const match T` (with subsumption check), `const if`, `const for` (`@fields`, `@tuple_fields`), `@field` (read + struct write), `const build` (`struct`, `tuple`), `@type_name`, `@compile_error`, V1 caller-stack visibility, `is_std` deferred checking, and `FnState` budgets (`4_096` / `16`).
   - Tests: `sema` unit tests, dual-backend `tests/run/` golden cases (native + `wasmtime` byte-identical + `TYPHOON_GC_STRESS=16,poison`), `tests/fail/` cases for every applicable diagnostic in §4.14, `crates/driver/tests/source_std.rs` `is_std` reflection tests, and zero-diff verification on existing IR/WAT snapshots.
3. **PR 3 (`enum` reflection + generic `enum` integration)** — lands after `RFC-0008` part 4 (generic `enum`) and PR 2:
   - Implement `@variants(T)`, `@variant_fields(v)`, `const match x as v(payload)`, `const build v for f { ... }`, `const build v {}`, and `@enum_tag(x)` across all three `EnumLayout` tiers (Unit / Inline / Heap), recursive enums, and generic enums.
   - Tests: dual-backend golden suite including an end-to-end reflection encoder and decoder covering scalars, containers, `T | None`, `Result<None, E>`, tuples, structs with defaults, Unit/Tuple/Named enums, generic enums, and recursive trees (native + `wasmtime` + GC stress).

## 5. Drawbacks

1. **Less general than a full `comptime` interpreter**: Users cannot run arbitrary Typhoon functions at compile time (for example, compiling a regex string into a DFA table or transforming field names with `f.name.upper()` at compile time beyond constant string `+` concatenation).
2. **Whole-statement value positions add a `let` binding**: Because `const build` cannot be nested inside `Ok(const build v {})`, callers write `let built: T = const build v {}; return Ok(built);` until `RFC-0015` §4.15 lifts the nesting restriction.
3. **Monomorphization code-size growth**: Instantiating a large reflection function like `json.decode<T>` for dozens of distinct structs/enums generates one monomorphized HIR function per concrete type (same trade-off as Rust `serde` and generics today).
4. **Deferred checking in `is_std` relies on test discipline**: Deferring opaque-dependent reflection bodies in `std` modules means a typo in an untested `const match` branch would not be caught until an instantiation hits that branch, making the branch-coverage test matrix (§4.11 #4) mandatory.
5. **No field-level rename/skip attributes in v1**: JSON keys match Typhoon field/variant identifiers verbatim until a follow-up attribute RFC lands (§4.15).
6. **Transitive reflection under V1**: If a module explicitly passes a private struct to a foreign generic helper, that helper (and callees on the same instantiation stack) can inspect its fields.

## 6. Alternatives

§6.1–§6.5 correspond to the five open design questions in §7. §6.6 records smaller fixed choices.

### 6.1 Language mechanism (Question 1)

- **Option A (Recommended): Bounded structured compile-time reflection (`const match` / `const if` / `const for` / `const build` + `@` primitives).**
  - *Strengths*: 0 new hard keywords, 0 new HIR nodes, 0 backend changes; naturally terminating via bounded iteration and `FnState` step budgets; directly supports `json.encode<T>`, `json.decode<T>`, `bind_query<T>`, and recursive types without conditional `impl`; M-sized (~3 PRs, ~1.5k lines) and straightforward to port in self-hosting (`B3`).
  - *Trade-offs*: Cannot run arbitrary user functions at compile time (§5 #1).
- **Option B: Zig-style general `comptime` evaluator with first-class `type` values and `TypeInfo` enums.**
  ```typhoon
  # Hypothetical Option B: still lacks `var out: T = undefined;` in Typhoon
  fn from_value<T>(val: JsonValue) -> Result<T, JsonError> {
      comptime match @type_info(T) {
          TypeInfo.Struct(s) => {
              # Typhoon's Boehm GC + RFC-0003 forbid uninitialized struct slots,
              # so Option B STILL needs `const build` or generated `Partial<T>` types.
          }
      }
  }
  ```
  - *Strengths*: Maximum compile-time expressiveness (compile-time string transformations, lookup-table generation).
  - *Trade-offs*: Requires new keywords (`comptime`/`inline`/`type`), a Turing-complete compile-time interpreter over heap/enum/list values with step and memory sandboxes (L–XL, 6–10+ PRs), duplicating that interpreter in Typhoon during self-hosting (`B3`), and *still* needing a safe construction mechanism because Typhoon forbids `undefined` memory.
- **Option C: Expand `@derive` / declarative AST macros generating `impl Trait for T`.**
  ```typhoon
  # Hypothetical Option C (Rust serde pattern): blocked by missing conditional impls
  @derive(JsonEncode, JsonDecode)
  pub struct User {
      tags: list<str>         # needs `impl<T: JsonEncode> JsonEncode for list<T>`
      bio: str | None         # cannot write user trait impl for built-in `T | None`
  }
  ```
  - *Strengths*: Familiar to Rust users; integrates with trait bounds.
  - *Trade-offs*: Blocked by Typhoon's deliberate absence of conditional `impl`s (`docs/DESIGN.md` §9 #1) and trait impls for `T | None`; third-party structs hit the orphan rule (`RFC-0005`); adding a macro system with hygiene and span mapping is L–XL and outside Typhoon's non-goals; hardcoding `@derive(Json)` inside the compiler is non-extensible.

### 6.2 Cross-module reflection visibility (Question 2)

- **Option V1 (Recommended): Instantiation caller-stack visibility (§4.10).** A private `struct`/`enum` is reflectable whenever its declaring module is the current module or appears on `generics.stack`.
  - *Strengths*: Single-file scripts can write `struct User { ... }` without `pub` and call `std.json.encode(u)` / `decode<User>(s)`; multi-module transitive generics work; `RFC-0005` §4.4 #4 prevents unauthorized external inspection.
  - *Trade-offs*: Slightly more subtle rule than "must be `pub`"; passing a private value into a foreign generic helper grants that call stack reflection access.
- **Option V2: Strict `pub` requirement for cross-module reflection.** Any type reflected from another module (including `std.json`) must be declared `pub struct` / `pub enum`.
  - *Strengths*: Dead-simple rule matching `visible_field` verbatim.
  - *Trade-offs*: Every single-file program and playground snippet must mark all serialized/deserialized structs and enums `pub` purely to call `std.json.encode`, which is unintuitive in single-file programs where `pub` otherwise has no effect.

### 6.3 Compile-time safe construction (Question 3)

- **Option C1 (Recommended): Declarative `const build T for f { ... }` / `const build v for f { ... }` / `const build v {}` (§4.8).**
  - *Strengths*: Zero uninitialized memory; 100% Boehm GC safe on early `?` / `return` / `panic`; aligns naturally with `RFC-0015` block tails; lowers straight to hidden locals + `New`/`TupleNew`/`EnumCtor`.
  - *Trade-offs*: Fields must be computed in declaration order (fine when decoding from a parsed `dict<str, JsonValue>` map; streaming single-pass decoders without an intermediate value tree would need temporary locals or a later builder).
- **Option C2: Mutable partial-builder / uninitialized field slots (`let mut b = @partial(T); @field(b, f) = ...; @finish(b)`).**
  - *Strengths*: Allows out-of-order field population (e.g., streaming JSON object keys in wire order without a `JsonValue` map).
  - *Trade-offs*: Requires tracking compile-time per-field definite assignment across dynamic branches/loops (impossible in general without runtime bitmasks + panic on missing fields), risks escaping partial objects to GC, and complicates `sema` and both backends.

### 6.4 v1 scope boundary: `@derive` and field attributes (Question 4)

- **Option S1 (Recommended): Keep compiler-built-in `@derive(Eq, Ord, Hash, Repr)` untouched and defer field/variant `@attr` metadata to a follow-up RFC.**
  - *Strengths*: Keeps v1 focused at M size (3 PRs) to unblock `std.json` `encode<T>`/`decode<T>` quickly; avoids touching `dict`/`set` key-probe paths and avoids designing multi-subject `const match (a, b)` and attribute syntax prematurely.
  - *Trade-offs*: JSON field renaming (`@json(rename=...)`) and `@derive` unification wait for dedicated follow-up RFCs.
- **Option S2: Include field/variant `@attr` metadata and/or migrate `@derive` in v1.**
  - *Strengths*: Complete serialization customization and smaller compiler synthesis code from day one.
  - *Trade-offs*: Expands scope to L (adds attribute grammar, typed attribute arguments, multi-subject `const match (a, b) as v(pa, pb)` for `Eq`/`Ord`, and extensive golden regression risk), delaying `std.json` decode and `B2`.

### 6.5 Surface syntax and `is_std` checking strategy (Question 5)

- **Option P1 (Recommended): Reuse `const` + contextual `build` + `@`-prefixed meta-primitives (0 new hard keywords); defer opaque-dependent reflection bodies in `is_std` definition checks, backed by mandatory `std-sources` branch-coverage tests (§4.2, §4.11).**
  - *Strengths*: Zero breaking keyword reservations in user code; visually distinct compile-time `@` operations; keeps `RFC-0012` §4.5 #3 definition checking active on all non-reflection code in `std` modules.
  - *Trade-offs*: Untested branches inside `std` reflection generics are caught by the test matrix rather than definition-time type checking alone.
- **Option P2: Reserve new hard keywords (`comptime`/`inline`) or expose `std.meta` functions, and/or require explicit annotations to opt out of `is_std` definition checking.**
  - *Strengths*: Familiar `comptime` terminology for Zig users; explicit opt-out annotation marks deferred functions in `std`.
  - *Trade-offs*: Reserving new hard keywords risks breaking identifiers; `std.meta.fields<T>()` conflicts with `const for` non-first-class descriptor semantics and blurs runtime calls with compile-time constructs.

### 6.6 Smaller fixed choices (Chosen)

- **`else const if` for chained compile-time conditionals (§4.2 #2)**: Prevents silent confusion between a compile-time `else const if` and a runtime `if` inside an `else` block (`else { if ... { ... } }`), matching C++ `else if constexpr` and D `else static if`.
- **`const for` is not a `break`/`continue` target (§4.6 #2)**: `const for` unrolls into straight-line blocks; `break`/`continue` always target the innermost enclosing runtime `while`/`for` loop.
- **`const match T` top-to-bottom + shadowing ban (§4.4 #2–#3)**: Concrete patterns specialize before category patterns; bare binders inside constructors cannot shadow visible types (mirroring `RFC-0008`'s `const` shadowing ban); subsumed arms are compile-time errors.
- **`f.default` coerced to `f.Type` (§4.8 #3)**: Ensures `U | None = None` defaults produce `NoneRef` of type `U | None`, satisfying `RFC-0015` §4.5 #5 cleanly.
- **`const match x as v(payload)` snapshots `x` (§4.7 #1)**: Eliminates re-evaluation side effects and tag-mutation soundness holes.
- **`@field(x, f) = rhs;` allowed for `struct` only (§4.6 #3)**: Matches Typhoon's mutability model (`struct` fields mutable, `tuple` members and `enum` payloads immutable).
- **Bare `@type_name(T)` (§4.9 #1)**: Matches `RFC-0005` §4.3 #7 and `Repr` conventions; avoids leaking module paths or internal `$` mangling.
- **Hard budgets `MAX_CONST_UNROLL_STEPS = 4_096` and `MAX_CONST_DEPTH = 16` (§4.12 #2)**: Protects `clang -O2` compile times and the browser playground's memory cap.

## 7. Unresolved questions

The following five design questions are open for decision (trade-offs in §6):

1. **Language mechanism (§6.1)**: **A (Recommended)** bounded structured compile-time reflection (`const match` / `const if` / `const for` / `const build` + `@` primitives, M-sized, naturally terminating) vs. **B** Zig-style general `comptime` evaluator (L–XL, self-hosting tax) vs. **C** `@derive` / declarative AST macros (blocked by missing conditional `impl`s)?
2. **Cross-module visibility (§6.2)**: **V1 (Recommended)** caller-stack visibility (private types reflectable when their declaring module is on `generics.stack`, protected by `RFC-0005` §4.4 #4) vs. **V2** strictly require `pub struct`/`pub enum` for any cross-module reflection?
3. **Safe value construction (§6.3)**: **C1 (Recommended)** declarative `const build T for f { ... }` / `const build v for f { ... }` / `const build v {}` (zero uninitialized memory, Boehm GC safe) vs. **C2** mutable partial-builder / uninitialized field slots?
4. **v1 scope boundary (§6.4)**: **S1 (Recommended)** keep compiler-built-in `@derive` untouched and defer field/variant `@attr` to follow-up RFCs vs. **S2** include field attributes and/or migrate `@derive` in v1 (L-sized)?
5. **Surface syntax and `is_std` checking (§6.5)**: **P1 (Recommended)** reuse `const` + contextual `build` + `@` primitives (0 new hard keywords) and defer opaque-dependent reflection bodies in `is_std` definition checks with mandatory branch-coverage tests vs. **P2** new hard keywords (`comptime`/`inline`) or `std.meta` syntax / explicit `is_std` opt-out annotations?

**To verify during implementation.** The implementation PRs (§4.16) must measure and report the following; any result contradicting this RFC reopens the corresponding detail:

- **Zero-diff verification**: Existing HIR, LLVM IR, and WebAssembly WAT snapshots remain byte-identical across PR 1, PR 2, and PR 3 for programs not using reflection.
- **Compile-time and HIR budget tuning**: Measure front-end check time, HIR statement count, `clang -O2` time, and playground `memlimit` behavior on a 100-field struct and a 100-variant enum under `MAX_CONST_UNROLL_STEPS = 4_096` and `MAX_CONST_DEPTH = 16`.
- **GC safety on early `?` exits in `const build`**: Run `TYPHOON_GC_STRESS=16,poison` on `const build` cases that allocate strings/lists in fields `0..k-1` and exit early via `?` or `return` on field `k`.
- **Dual-backend parity**: Verify byte-identical stdout, stderr, and exit codes across native LLVM and `wasmtime` for all PR 2 and PR 3 golden tests, including Tier 1 (`Unit`), Tier 2 (`Inline`), and Tier 3 (`Heap`) enums and generic/recursive enums.
- **`RFC-0008` part 4 integration**: Confirm that generic `enum` instances freeze their `EnumLayout` before any reflection function body reading `@variants(T)` or `const match x as v(payload)` is checked.
- **`std-sources` branch coverage**: Confirm that follow-up `std.json` `encode<T>` / `decode<T>` tests cover 100% of `const match` / `const if` branches on both native and WebAssembly targets.

## 8. Decision record

| Field | Value |
|---|---|
| **Date** | Pending |
| **Status** | Draft (Pending decision) |
| **Outcome** | Pending decision on §7 Questions 1–5 (recommended: **A**, **V1**, **C1**, **S1**, **P1**). |
| **Decision rationale** | Pending review and decision. |
