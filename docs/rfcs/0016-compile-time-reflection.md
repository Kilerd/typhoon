# RFC-0016: Compile-Time Reflection

- **RFC Number**: 0016
- **Title**: Compile-Time Reflection
- **Status**: Accepted *(partially superseded by [RFC-0018](0018-tagged-unions-and-pure-enums.md): `const match T` splits `union =>` and `enum =>`, `@enum_tag` renamed to `@union_tag`, pure `enum` uses `@members(T)` and `const build m {}`)*
- **Start Date**: 2026-12-21
- **Decision Date**: 2026-12-21
- **Depends on**: RFC-0001 (Accepted, [#55](https://github.com/Kilerd/typhoon/pull/55)), RFC-0003 (Accepted, [#57](https://github.com/Kilerd/typhoon/pull/57)), RFC-0004 (Accepted, [#59](https://github.com/Kilerd/typhoon/pull/59)), RFC-0005 (Accepted, [#60](https://github.com/Kilerd/typhoon/pull/60)), RFC-0008 (Accepted, [#72](https://github.com/Kilerd/typhoon/pull/72)), RFC-0012 (Accepted, [#82](https://github.com/Kilerd/typhoon/pull/82)), RFC-0015 (Accepted, [#119](https://github.com/Kilerd/typhoon/pull/119))
- **Related**: RFC-0009 (Bytes and Growable Buffers, Accepted, [#74](https://github.com/Kilerd/typhoon/pull/74)), RFC-0014 (Source-Written Standard Libraries: `std.json` and `std.http`, Accepted, [#85](https://github.com/Kilerd/typhoon/pull/85))
- **Implementation Order**: PR 1 (`ast`/`parser`) and PR 2 (`sema` core for scalars, containers, `T | None`, `Result`, tuples, and structs) follow `RFC-0015` PR 4 (block values, `Block.tail`/`open_end`, `if` expressions, and lowering targets; `match` in value position aligns with `RFC-0015` PR 5); PR 3 (`enum` reflection and end-to-end dual-backend tests) follows `RFC-0008` part 4 (generic `enum`). Scheduled in milestone `B1` (`docs/DESIGN.md` §8), before generic `std.json` `encode<T>` / `decode<T>` (which are separate follow-up library work).
- **Tracking**: [#129](https://github.com/Kilerd/typhoon/pull/129)

## 1. Summary

This RFC adds **bounded, structured compile-time reflection** to Typhoon so generic functions can inspect types, iterate `struct` fields, `tuple` members, and `enum` variants, dispatch on active enum variants, and construct values safely at compile time:

1. **Four orthogonal compile-time constructs plus `@` meta-primitives**: `const match` (type dispatch and enum variant dispatch), `const if` / `else const if`, `const for` (bounded structural unrolling over `@fields(T)`, `@tuple_fields(T)`, `@variants(T)`, and `@variant_fields(v)`), and `const build` (safe value construction), paired with `@field`, `@type_name`, `@enum_tag`, and `@compile_error` (§4.2–§4.9).
2. **Zero new hard keywords, zero new HIR nodes, zero backend changes**: Reuses `const`, `match`, `if`, `else`, `for`, `in`, `as`, and `@` with contextual `build` only after `const`. Every reflection construct expands completely during `sema` monomorphization into existing HIR (`Stmt::Group`, `Stmt::Switch`, `GetField`, `TupleGet`, `EnumField`, `New`, `TupleNew`, `EnumCtor`), giving LLVM and WebAssembly identical behavior, zero runtime overhead, and byte-identical output for programs that do not use reflection (§4.2, §4.13).
3. **Non-escaping compile-time descriptors and type-safe variant dispatch**: Field descriptors (`f`, `m`) and variant descriptors (`v`) are compile-time-only handles that cannot escape into runtime variables. `const match x as v(payload)` snapshots `x`, emits a single O(1) `hir::Stmt::Switch`, and binds `payload` to the active variant so inactive variant payloads can never be read (§4.3, §4.7).
4. **Zero-uninitialized-memory construction**: `const build T for f { ... }`, `const build v for f { ... }`, and `const build v {}` evaluate fields sequentially in declaration order using `RFC-0015` block-value rules, support `?` / `return` early exits without leaking partially initialized objects to Boehm GC, and expose `f.has_default` / `f.default` without re-evaluating private names across modules (§4.8).
5. **Caller-stack visibility, definition-time deferral, and hard expansion budgets**: Cross-module reflection checks visibility against the active instantiation caller stack (Option V1, preserving `RFC-0005` §4.4 #4 encapsulation while letting single-file private structs work with `std.json`); definition-time checking across `is_std` modules, bounded user generics, and template must-use passes defers opaque-dependent reflection bodies safely without false errors or dropped must-use checks, backed by a mechanical `std` branch-coverage gate; monomorphization memoization ensures recursive types converge, while `FnState` and `Generics` enforce per-instance (`MAX_CONST_UNROLL_STEPS = 4_096`, `MAX_CONST_DEPTH = 16`) and program-wide (`MAX_PROGRAM_CONST_STEPS = 262_144`) expansion budgets (§4.10–§4.12).
6. **Clear boundaries**: No runtime reflection (`docs/DESIGN.md` §1.4), no general `comptime` interpreter, no macro system, no v1 migration of compiler-built-in `@derive`, and no field- or variant-level `@attr` metadata (§4.15).

Design options are compared in §6, resolved questions and implementation verification items are in §7, and the decision record is in §8.

## 2. Motivation

`docs/DESIGN.md` §1.4 explicitly rules out runtime reflection—no `Any` boxing, no RTTI descriptors, and no dynamic field access—while reserving compile-time reflection for a dedicated RFC. As Typhoon moves through milestone `B1` (`enum` and `match`) toward generic `std.json` encoding/decoding, HTTP query/form binding, structured debug formatting, and the self-hosted compiler (`B2`–`B5`), writing boilerplate per `struct` and `enum` by hand does not scale.

Today, `crates/std-sources/std/json.ty` (`RFC-0014`) provides only `json.quote` and the manual streaming `JsonWriter`. Serializing or deserializing a 15-field `struct` or a 20-variant AST `enum` requires hand-writing dozens of repetitive `w.field_*` / `match` calls that silently drift when fields change.

Two standard industry alternatives do not fit Typhoon's architecture:

- **Rust `serde`-style `@derive` + trait impls**: Conditional `impl` blocks (`impl<T: Serialize> Serialize for list<T>`) remain an open design question in `docs/DESIGN.md` §9 #1, user trait `impl`s cannot be written for built-in `T | None`, third-party types hit the orphan rule (`RFC-0005`), and Typhoon has no macro system. Adopting this route would first require resolving conditional `impl`s and trait `impl`s on `T | None` plus designing a macro or derive-template system; hardcoding `@derive(Json)` inside the compiler would solve only JSON and lock every future format (TOML, query params, CLI flags, AST dumpers) behind compiler changes.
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

The two-module example below shows how a future follow-up library PR can implement generic `encode<T>` in `codec.ty` (or `crates/std-sources/std/json.ty`) directly on top of `RFC-0014`'s `JsonWriter`, covering scalars, `T | None`, `list<E>`, `dict<str, V>`, `tuple`, `struct`, all three `enum` variant shapes, and recursive types, while `main.ty` encodes a private `struct User` across the module boundary:

```typhoon
# codec.ty  (illustrative generic encoder module; future follow-up in std/json.ty)
import std.json.JsonWriter;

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

pub fn encode<T>(x: T) -> Result<str, str> {
    let w = JsonWriter.new();
    encode_into<T>(w, x)?;
    Ok(w.to_str())
}
```

```typhoon
# main.ty
import codec;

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
    print(codec.encode(u)?);
    Ok(None)
}
```

Expected output (identical on native and WebAssembly):

```text
{"name":"ada","bio":null,"expr":{"Add":{"lhs":{"Lit":1},"rhs":"Zero"}}}
```

Notice two properties:
- `User` and `Expr` are private types in `main.ty`, yet `codec.encode(u)` reflects both across the module boundary because `main` is on the active instantiation stack (§4.10).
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

    # 5. Writing `else if` instead of `else const if` (parse error)
    # const if T == int { print("int"); } else if T == str { print("str"); }

    # 6. Nesting `const build` inside an expression (parse error)
    # return Ok(const build v {});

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

fn main() {
    bad_examples<int>(1, Color.Red);    # instantiates `bad_examples<int>` so every semantic check above runs
}
```

## 4. Reference-level design

> This section specifies the **accepted** options across all five design axes in §6–§8 (`A`, `V1`, `C1`, `S1`, `P1 + P1a`). Each rule is stated once.

### 4.1 Relationship to accepted RFCs

| Accepted decision | Under this RFC |
|---|---|
| `docs/DESIGN.md` §1.4: no runtime reflection; compile-time reflection deferred to a future RFC | **Fulfilled.** All reflection expands in `sema`; zero runtime RTTI or `Any`. |
| `RFC-0001` §4.1, `RFC-0007` §4.1: `@derive(...)` and `@link(...)` attributes at top level | **Kept.** Top-level `@` remains declaration attributes only; inside blocks, `@derive` / `@link` keep `reject_nested_attribute()`, while known `@`-primitives parse as expressions (§4.2 #2). |
| `RFC-0002` §4.4 #1: `LL(1)` block headers, `{` on the header's line | **Kept.** Every `const match`, `const if`, `const for`, and `const build` header places `{` on its line (§4.2 #2). |
| `RFC-0003` §4.2, §4.4: block scoping and definite assignment | **Extended.** `const for` unrolls into consecutive block scopes; `const match x as v(payload)` joins definite assignment across non-diverging variant arms; `const build` initializes hidden field locals before constructing; loop narrowing pre-scans (`assigned_names`) traverse all reflection bodies conservatively (§4.6–§4.8). |
| `RFC-0004` §4.5: must-use `Result` checking in generic templates | **Extended.** All three definition-time passes register expression statements inside deferred reflection subtrees in `must_use.recheck` (or deferred span ranges) so `judges_must_use` enforces unused `Result` checks at every concrete instantiation (§4.11 #3). |
| `RFC-0005` §4.3–§4.4: qualified `alias.Item`, private structs/enums, and no leaking private types in `pub` interfaces | **Kept & integrated.** `modules/qualify.rs` tracks active descriptors so `f.Type` never hijacks `ast.Type` / `types.Type`, and descriptors cannot shadow module aliases (§4.2 #2, §4.3 #4). Caller-stack visibility (Option V1) relies on `RFC-0005` §4.4 #4 to prevent unauthorized cross-module inspection (§4.10). |
| `RFC-0008` §4.2, §4.7, §4.10 #1: three-tier `enum` layout and preserved variant field metadata | **Relied upon.** `EnumInfo` and `VariantShape` (`Unit`/`Tuple`/`Named`) already store every datum reflection needs; generic `enum` instances (`RFC-0008` part 4) work uniformly (§4.13 #3). |
| `RFC-0012` §4.5 #3–#4: `is_std` definition-time generic checking and user-site primary spans | **Extended.** Definition-time checking across `is_std`, bounded generics, and template must-use defers opaque-dependent reflection blocks with unknown flow and `TypeId::ERROR` fallback (Option P1), backed by a mechanical `std` branch-coverage gate; `@compile_error` inside `std` places the primary label on the innermost non-`std` caller frame without the compiler-bug note (§4.9 #3, §4.11). |
| `RFC-0015` §4.3–§4.7: semicolon-terminated statements, block tails, whole-statement value positions | **Aligned (depends on `RFC-0015` PR 4; `match` values align with PR 5).** `const match`, `const if`, and `const build` obey `RFC-0015` statement/value positions, `None`-tail rules, loop narrowing pre-scans, and semicolon rules verbatim (§4.2 #2, §4.6 #4, §4.8 #2). |

### 4.2 Lexical changes, EBNF grammar, and ambiguity resolution

1. **Lexical changes (`crates/lexer`)**: **None.** Zero new keywords and zero new tokens are added. The grammar reuses existing `TokenKind::Const`, `TokenKind::Match`, `TokenKind::If`, `TokenKind::Else`, `TokenKind::For`, `TokenKind::In`, `TokenKind::As`, `TokenKind::At`, `TokenKind::FatArrow`, and `TokenKind::Pipe`. `build` is a contextual identifier recognized only immediately after `const` inside a block or value position (`let build = 1;`, `fn build()`, `struct S { build: int }` remain valid).

2. **Grammar (EBNF)** (additions and modified productions on top of `RFC-0015` §4.3 #1):

```ebnf
block_stmt       ::= if_chain | while_stmt | for_stmt | match_stmt | const_stmt
const_stmt       ::= const_match | const_if | const_for

# Whole-statement value forms (extending RFC-0015 PR 4 `if_value`; `match_stmt` enters with RFC-0015 PR 5):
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

# Descriptor type projection: parsed as an ordinary two-segment `ast::Path` (`IDENT '.' IDENT`),
# and disambiguated from `alias.Item` in `modules/qualify.rs` only when `IDENT` is an active descriptor (§4.2 #2, §4.3 #2).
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
       - `TokenKind::Ident("build")` -> inspect `kind_at(2)`: if `TokenKind::Colon` (`:`) or `TokenKind::Eq` (`=`) (e.g., `const build: int = 1;` or `const build = 1;`), call existing `reject_nested_const()`; otherwise parse `const_build` (valid as a block `tail` when last before `}`, or report §4.14 #2 when followed by `;` or another statement).
       - Anything else (e.g., `const X: int = 1;`) -> calls existing `reject_nested_const()`, preserving all existing tests unchanged.
   - **Disambiguating `const match T { ... }` vs. `const match x as v(payload) { ... }`**:
     - `as` is a hard keyword (`crates/lexer/src/token.rs:305`) that appears **only** in `import path as alias` (`crates/parser/src/imports.rs:87`); it never appears inside any `type_expr` or expression.
     - After consuming `const match`, the parser scans forward to the header's opening `{` (tracking only `(...)` and `[...]` nesting—never `<...>` and without stopping at `line_start`, so multi-line `RFC-0015` headers and comparisons such as `pick(a < b) as v(p)` work cleanly):
       - If `TokenKind::As` appears before the depth-0 `{`, it parses `const_variant_match` (`header_expr 'as' IDENT '(' IDENT ')' block`).
       - Otherwise, it parses `const_type_match` (`type_expr '{' const_match_body '}'`).
     - This disambiguation is deterministic with zero speculative AST rollback and keeps all control-flow headers `LL(1)`-compatible.
   - **Disambiguating `f.Type` vs. `RFC-0005` qualified types (`alias.Item`)**:
     - `crates/parser` parses `f.Type` as a regular two-segment `ast::Path` inside `TypeExprKind::Named`—it does **not** special-case `.Type` syntactically, so module-qualified types such as `ast.Type` or `types.Type` remain untouched.
     - `Qualify` (`crates/sema/src/modules/qualify.rs:817-898`) maintains lexical stacks of active compile-time descriptors (`descriptors`) and `const match` type-pattern binders (`type_binders`) while walking function bodies:
       - When `Qualify::ty` encounters a two-segment `Named` path `X.Type` (with no type arguments) and `X` is an active descriptor, it marks the node as a descriptor type projection (skipping `self.resolve(name)` so `X` is never misreported as an unknown module).
       - When `X` is not an active descriptor, `Qualify::ty` runs `self.resolve(name)` as usual, resolving `ast.Type` / `types.Type` cleanly.
       - When `Qualify::plain_type` sees a name in `type_binders`, it accepts it as a local type binder rather than testing module aliases.
       - `Qualify` also enforces §4.3 #4 and §4.4 #2 by reusing `Qualify::declare`'s module-alias (`Binding::Module`) and `local_extern_block` (`crates/sema/src/modules/qualify.rs:174-207`) conflict checks for both descriptor binders and `type_binders`, reporting §4.14 #7 / #10 on any collision.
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
   - A descriptor binder (`f`, `m`, `v`, `payload`) MUST NOT shadow an active enclosing descriptor, an in-scope runtime local/parameter, a visible type name in the current module, or an imported module alias / local `extern` block name (checked via `Binding::Module` and `local_extern_block`, `RFC-0005` §4.3 #4); violations report §4.14 #7. The same module-alias and `local_extern_block` ban applies to `const match` type-pattern binders (§4.4 #2).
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

   - **`None` (`TypeId::UNIT`) matching and impossible optionals**: Although `check_type_args` (`crates/sema/src/generics/instantiate.rs:267-277`) forbids passing `None` as a generic type argument (`f<None>()`), destructuring `Result<None, E>` binds `O = TypeId::UNIT`. Supporting `None` as a first-class pattern in `const match T` (and inside `Result<None, E>`) lets callers handle unit `Result` payloads by matching a specialized `Result<None, E>` arm before `Result<O, E>` or dispatching `const match O { None => { ... } _ => { ... } }` before passing `O` to any generic call (passing `O` directly to `encode_into<O>(...)` when `O == None` is still rejected by `check_type_args`). Conversely, impossible optional patterns such as `None | None` or `(U | None) | None`—which can never match any `Type::Optional(inner)` (`crates/sema/src/types.rs`)—are rejected statically at pattern validation time (§4.14 #9).
   - **Binder vs. concrete type resolution inside constructor patterns**:
     - At the **top level** of a `const_match_arm`, a bare identifier `X` (other than `_`, built-in type names, `struct`, `enum`, `tuple`) ALWAYS resolves as an existing type in scope (never a catch-all binder; use `_` for a wildcard arm).
     - Inside a constructor pattern (`list<P>`, `set<P>`, `dict<P1, P2>`, `Result<P1, P2>`, `P | None`), each `type_pat_arg` is one level deep in v1: `_`, a single fresh binder `IDENT`, or a concrete `type_expr` containing no binders (to inspect a bound inner type further, write a nested `const match E { ... }`). A bare `IDENT` `E` that is not `_` and not a built-in type (`int`, `float`, `bool`, `str`, `bytes`, `None`, `c_ptr`) is a **type-pattern binder** scoped to that arm's block (pushed into `generics.env`). To prevent silent shadowing (mirroring `RFC-0008` §4.4 #2's `const` shadowing rule and `RFC-0005` §4.3 #4's module-alias ban), if `E` shadows a visible type, an outer type parameter, an imported module alias (`Binding::Module`), or a local `extern` block (`local_extern_block`), `sema` / `qualify` reports §4.14 #10 (help: rename the binder, or bind `Elem` and test `const if Elem == E`). Duplicate binders in the same pattern (`dict<T, T>`) report §4.14 #11 (write `dict<K, V>` with `const if K == V`).

3. **Priority, specialization, and reachability**:
   - Arms are tested strictly **top to bottom**; the first matching arm wins.
   - More specific patterns precede broader ones (e.g., `User` before `struct`, `list<int>` before `list<E>`, `Result<None, E>` before `Result<O, E>`, everything before `_`).
   - **Subsumption check (unreachable arms)**: `sema` checks every arm `j > i` against earlier arms `i` regardless of the instantiated `T`. If arm `i` statically subsumes arm `j` (`_` subsumes all; `struct` subsumes concrete structs; `enum` subsumes concrete enums; `tuple` subsumes concrete tuples; `list<E>` / `list<_>` subsumes any `list<P>`; identical concrete patterns subsume each other), `sema` reports §4.14 #9 (`unreachable `const match` arm`).
   - **No matching arm**: If no arm matches the concrete `T` at instantiation time, `sema` reports §4.14 #8 (`` `const match` on type `T` has no matching arm ``).

4. **Lazy arm checking and value semantics**:
   - **Only the single matching arm's body is type-checked and lowered** for a given concrete `T`. Untaken arms are parsed, passed through `modules/qualify.rs` (resolving qualified `alias.Item` paths and checking module-alias / `local_extern_block` conflicts), and validated for pattern syntax/subsumption, while `sema`'s unqualified name resolution and body type-checking are skipped until taken (Option P1a, §6.5).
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
   - `Flow`, `Assigned`, and `Narrowed` propagate sequentially from iteration `i` to iteration `i + 1`. If iteration `i` diverges (`Flow::Diverges`), remaining iterations `i + 1..N` are still type-checked (and counted toward expansion budgets) so dead-code type errors are not hidden, but are **not** lowered into HIR (matching `RFC-0015` §4.5 #2), and the `const for` itself has `Flow::Diverges`.
   - **`break` and `continue` semantics**: `const for` is unrolled into straight-line blocks and is **NOT** a target for `break` or `continue` (`FnState.loop_depth` is unchanged). A `break` or `continue` inside `const for` targets the innermost enclosing runtime `while` or `for` loop; if none exists, `sema` reports the existing `` `break` outside a loop `` / `` `continue` outside a loop `` error with note `` `const for` is unrolled at compile time and is not a loop target ``.

3. **`@field(target, desc)` read and struct write**:
   - **Read (`@field(target, desc)` in expression position)**:
     - `target` has `Type::Struct(sid)` and `desc` is `StructField` belonging to `sid` (visibility checked per §4.10) -> `hir::ExprKind::GetField { obj, class: sid, field: desc.index }`, type `desc.Type`.
     - `target` has `Type::Tuple(tid)` and `desc` is `TupleMember` belonging to `tid` -> `hir::ExprKind::TupleGet { tuple, index: desc.index }`, type `desc.Type`.
     - `target` is a `VariantPayload` handle `(subj_local, eid, v_idx)` and `desc` is `VariantField` belonging to `(eid, v_idx)` -> `hir::ExprKind::EnumField { value: Local(subj_local), enum_id: eid, variant_idx: v_idx, field_idx: desc.index }`, type `desc.Type`.
     - Any mismatch (descriptor from a different struct/tuple/enum/variant, or `target` is an enum value instead of `payload`) reports §4.14 #13.
   - **Struct field write (`@field(target, desc) = rhs;`)**:
     - Permitted as a simple assignment target **only** when `target` has `Type::Struct(sid)` and `desc` is a `StructField` of `sid` (matching Typhoon's heap-struct field mutability, `docs/DESIGN.md` §3.4, §3.8, §4.2). Lowers to `hir::Stmt::SetField { obj, class: sid, field: desc.index, value: coerce(rhs, desc.Type) }`.
     - Assigning to `@field` on a `tuple` or enum `payload` reports §4.14 #14 (tuples and enum payloads are immutable).
     - Compound assignment (`@field(x, f) += rhs;`) and tuple unpacking (`@field(x, f), y = ...;`) are not supported in v1 (write `@field(x, f) = @field(x, f) + rhs;`).

4. **Loop narrowing pre-scan (`assigned_names`) and AST walks (normative)**:
   - Before checking any runtime `while` or `for` loop body, `assigned_names` (`crates/sema/src/narrow.rs:287-347`) scans the body to invalidate flow-sensitive narrowing (`NotNone`, `IsOk`, `IsErr`) for any outer local the body may reassign (`RFC-0008` §4.4 #4, `RFC-0015` §4.6 #6).
   - Every such AST pre-scan MUST conservatively traverse:
     - **all** arms of `const match T` and the body of `const match x as v(payload)`;
     - **all** branches (`then`, `else const if`, `else`) of `const if`;
     - the bodies of `const for` and `const build`;
     - both statement positions and whole-statement value positions (`let` initializers before adding the `let`'s names to `shadowed`, assignment right-hand sides, `return` operands, and block tails).
   - Compile-time descriptors (`f`, `m`, `v`, `payload`) and type-pattern binders (`E`, `K`, `V`, `U`) MUST NOT be pushed into `assigned_names`'s `shadowed` list (they are not runtime locals and cannot shadow runtime locals per §4.3 #4).
   - Without this traversal, reassigning an outer `T | None` local to `None` inside a `const for` inside a runtime loop would leave the local falsely narrowed on the next iteration (null-pointer dereference natively / trap on WebAssembly).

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
       - If any field `k` unconditionally diverges (`Flow::Diverges`), remaining fields `k + 1..N` are still type-checked (and counted toward expansion budgets) so dead-code type errors are not hidden, but are **not** lowered into HIR (matching `RFC-0015` §4.5 #2), no constructor expression is emitted, and the entire `const build` has `Flow::Diverges`.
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
   - **Canonical formatting**: Uses the bare runtime display spelling matching `StructInfo.name` (`crates/sema/src/types.rs:231`), `EnumInfo.name` (`crates/sema/src/types/enums.rs:121`), and `OpaqueKind::name()`—never module-qualified (unlike cross-module diagnostic names in `RFC-0005` §4.3 #7) and never `$`-mangled:
     - Scalars / primitives: `"int"`, `"float"`, `"bool"`, `"str"`, `"bytes"`, `"None"`, `"c_ptr"`.
     - Containers / composites: `"list<E>"`, `"set<E>"`, `"dict<K, V>"`, `"tuple<A, B>"`, `"U | None"`, `"Result<O, E>"`.
     - Nominals & opaques: `"User"`, `"Stack<Point>"`, `"Shape"`, `"Either<int, str>"`, `"IoError"`.
   - Guaranteed byte-identical across native LLVM and WebAssembly.

2. **`@enum_tag(x)`**:
   - Requires `x` to have type `Type::Enum(eid)` (visibility checked per §4.10; else compile error).
   - Evaluates `x` once and lowers to `hir::ExprKind::EnumTag(Box::new(lowered_x))` with type `TypeId::INT` (`i64`, values `0..N-1` matching `v.tag`).

3. **`@compile_error(msg)`**:
   - `msg` is evaluated via extended `eval_const` (§4.5 #1) and must yield `ConstValue::Str` (else compile error).
   - Only fires when reached in a **taken** branch during concrete checking (never in untaken `const match`/`const if` arms, never in 0-iteration `const for` bodies, and skipped in opaque-dependent definition checks, §4.11).
   - Emits `Diagnostic::error(msg)` with the full instantiation stack (`generics.stack`, up to `MAX_LABELS = 3` and `MAX_NOTES = 8`).
   - **`RFC-0012` §4.5 #3–#4 alignment**: When `@compile_error` fires inside an `is_std == true` module during user instantiation (e.g., `json.encode(ptr)`), `finalize_std_diag` (`crates/sema/src/modules/std_diag.rs:111`) promotes the **innermost non-`std` caller frame** on `generics.stack` (`stack.iter().rev().find(|f| !is_std(f.at))`) to the primary label, demotes `<std>/...` spans to secondary labels, and omits the compiler-bug note (`this error occurred inside the built-in standard library`).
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

### 4.11 Interaction with definition-time checking (`is_std`, bounded generics, and template must-use)

1. **Three definition-time checking scopes**: `sema` runs body checking with opaque placeholder type parameters (`self.generics.validating == true`) in **three** distinct passes:
   1. **All generics in `is_std == true` modules** (`crates/sema/src/traits/definitions.rs:62-86`, `RFC-0012` §4.5 #3) — full body check; any error poisons the template.
   2. **All bounded user generic functions and generic structs** (`definitions.rs:62-86`, `docs/DESIGN.md` §3.11) — full body check; any error poisons the template.
   3. **All unbounded user generic templates during `check_template_must_use`** (`crates/sema/src/must_use.rs:118-128`, `RFC-0004` §4.5 #3) — runs with `validating == true` and `must_use.in_pass == true`, discarding non-must-use errors while populating `must_use.recheck`.

   Inside any of these passes, a reflection construct whose target depends on an opaque type parameter `T` (such as `std.json.encode<T>`, `std.json.decode<T>`, or `fn dump<T: Repr>(x: T)`) cannot yet evaluate concrete type arms or struct fields.

2. **Deferred reflection checking rule (Option P1 / P1a, recommended)**:
   - Track whether a `TypeId` contains an opaque definition-check type parameter (`contains_opaque_param(ty)`).
   - While `self.generics.validating == true`:
     - **Reflection constructs whose inspected target does NOT depend on an opaque type parameter** (e.g., `const for f in @fields(LocalStruct)`) are checked completely as normal.
     - **Reflection constructs whose inspected target DOES depend on an opaque type parameter** (`const match T`, `const if` whose condition inspects an opaque `TypeId`, `const for` over `@fields(T)`/`@tuple_fields(T)`/`@variants(T)`, `const match x as v(p)` where `x`'s type is opaque, `const build T` where `T` is opaque, `@enum_tag(x)` where `x`'s type is opaque, `@compile_error` inside an opaque-guarded branch):
       1. `sema` still checks **static structural invariants** immediately: pattern syntax, impossible optionals (`None | None`), duplicate type binders, type-pattern shadowing, pairwise pattern subsumption (unreachable arms), descriptor name shadowing (including module aliases), and `const if` missing-`else` in value position.
       2. `sema` **defers** body/arm type-checking to concrete instantiation, with three exact placeholder rules so valid generic functions (such as `from_value<T>` in §3.3) never produce false definition-time errors that poison the template:
          - **Control flow & downstream definite-assignment/narrowing**: A deferred reflection construct produces an **unknown** control-flow effect—treated as `Flow::Diverges` for fall-through (`missing return`) purposes, and marking a per-function `fn_state.saw_deferred_const = true` flag that suppresses false downstream `missing return`, uninitialized-local (`let x: T;` assigned inside the deferred construct), and narrowing errors for the remainder of that definition-time check, while still type-checking ordinary non-reflection statements around the reflection construct.
          - **Value result type**: In a targeted value position (`let x: E = ...;`, `x = ...;`, `return ...;`, or body tail with target `E`), the deferred construct yields `E`. In a **no-target** value position (`let n = const match T { ... };` with no annotation), it yields **`TypeId::ERROR`** (NOT an opaque placeholder), because `Type::Error` propagates silently through downstream expressions like `n + 1` whereas an opaque placeholder rejects all operators (`RFC-0012` §4.5 #3).
       3. **Non-reflection code stays checked**: Function signatures, calls before/after the reflection block (e.g., `JsonWriter` methods, `return Ok(w.to_str())`), and non-dependent expressions remain fully definition-checked.
     - **`@compile_error` at definition time**: Outside an opaque-dependent reflection construct, `@compile_error` fires immediately at definition time (catching dead unconditional `@compile_error` in `std` or bounded generics). Inside a deferred reflection branch, it is checked only on concrete instantiation.

3. **Preserving `RFC-0004` §4.5 #3 (`must_use`) inside deferred bodies**:
   - In `crates/sema/src/must_use.rs:100-108`, `judges_must_use(span)` judges an expression statement inside a generic instance **only** when the expression's own `Span` (`value.span`, excluding `;`, `must_use.rs:69-80`) is present in `must_use.recheck` (and `recheck` is normally populated only when `in_pass == true` and `value.ty == TypeId::ERROR`). Simply skipping a deferred reflection body during definition-time checking would leave its expression spans absent from `recheck`, silently dropping `unused Result value` errors (e.g., forgetting `?` on `w.float(x)`) in `is_std`, bounded, and unbounded reflection generics alike.
   - **Normative rule**: Whenever any of the three definition-time passes defers a reflection construct, `sema` either walks the deferred AST subtree and registers each contained expression statement's **expression span** (`expr.span`, matching `value.span`) into `must_use.recheck`, or records the deferred reflection construct's span range in `must_use.deferred_ranges` checked directly by `judges_must_use`. Every concrete instantiation then judges every taken expression statement inside that reflection body for unused `Result` values (still deduplicated per span via `must_use.reported`).

4. **Mechanical `std-sources` branch-coverage gate**:
   - Under Option P1a (lazy untaken arms), deferred reflection branches in `is_std` modules are type-checked only when instantiated. To turn branch coverage from a manual convention into a mechanical CI gate:
     - Under `#[cfg(test)]`, `Checker` records (a) every deferred reflection arm/branch span declared in loaded `is_std` modules, and (b) every deferred reflection arm/branch span actually entered during instantiation.
     - Because `#[cfg(test)]` items on `Checker` are visible only inside `crates/sema`'s own crate (not from integration tests in `crates/driver/tests`), this 100% deferred-arm coverage gate runs as an **in-crate unit test in `crates/sema`** (which already depends on `typhoon-std-sources` and has `typhoon-loader` / `typhoon-parser` in `[dev-dependencies]`; alternatively, an explicit test-only `Checker` option may expose the same report to driver tests). The test asserts that **100%** of deferred reflection arms/branches across all shipped `STD_SOURCE_MODULES` are instantiated by the test suite (covering scalars, `T | None`, containers, tuples, structs with and without defaults, unit/tuple/named enums, recursive types, and `@compile_error` paths on both native and WebAssembly targets).

### 4.12 Termination, recursion, and resource budgets

1. **Recursive type convergence**:
   - `crates/sema/src/generics/instantiate.rs:206` inserts `(args -> FuncId)` into `FnTemplate.instances` **before** pushing `Pending` onto the body-checking queue.
   - When a reflection function like `encode_into<Expr>` emits a recursive call `encode_into<Expr>(w, @field(payload, f))` (directly or through `list<Expr>`, `Expr | None`, or mutually recursive types `Stmt` <-> `Expr`), `instantiate_fn` finds the already-registered `FuncId` in O(1) and emits a normal runtime recursive `hir::ExprKind::Call`.
   - Polymorphic recursion (e.g., `f<T>` calling `f<list<T>>`) remains bounded by existing `MAX_DEPTH = 64` and `MAX_INSTANCES = 10_000` (`crates/sema/src/generics/instantiate.rs:14-18`).

2. **Per-instance and program-wide compile-time expansion budgets**:
   - A per-instance cap alone is insufficient: a ~10-line template `f<T>` combining a nested `const for` on a 63-variant enum (`63 + 63² = 4_032` steps, within a 4,096-step per-instance limit) with branching instantiation `f<tuple<T, int>>` / `f<tuple<T, str>>` could multiply `4_032 × 10_000 ≈ 4 × 10⁷` expanded HIR statements while staying below `MAX_INSTANCES = 10_000`, overwhelming `clang -O2` or the playground's `crates/memlimit` allocator.
   - `sema` therefore enforces **three** hard limits (mirroring `RFC-0008`'s `tree_nodes` / `tree_depth` / `tree_slots` budgets):
     - **`MAX_CONST_UNROLL_STEPS: usize = 4_096`** (per function instance, on `FnState`): incremented by 1 for each unrolled `const for` iteration, each `const build` field/member, each variant arm expanded by `const match x as v(payload)`, and each `const match T` / `const if` dispatch inside one function instance.
     - **`MAX_CONST_DEPTH: usize = 16`** (per function instance, on `FnState`): incremented on entering any `const match`, `const if`, `const for`, or `const build` body and decremented on exit.
     - **`MAX_PROGRAM_CONST_STEPS: usize = 262_144`** (program-wide cumulative total, on `Generics`): incremented alongside `const_unroll_steps` across every function instance in the program (equivalent to ~64 worst-case 4,096-step functions, or ~1,000 normal 200-step struct/enum codecs).
   - Exceeding any of the three limits emits §4.14 #19 (with the instantiation stack) and halts further reflection expansion cleanly.
   - Because WebAssembly engine compilation memory scales roughly with `locals × blocks` (as noted in `RFC-0008`'s decision-tree budget), PR 2–PR 3 also measure hidden-local and block counts produced under these limits (§7) so per-function local/block caps can be tightened if needed.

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

   - **Hidden local naming invariant**: Hidden locals synthesized by `const match x as v(payload)` and `const build` MUST use a reflection-specific prefix (e.g., `const.subj.<n>` and `const.field.<n>`) and **MUST NOT** use the `match.tree.` prefix, which `crates/codegen-wasm/src/tree_locals.rs:201-205` reserves exclusively to recognize `match` decision-tree locals.

2. **Zero backend and runtime changes**: Neither `crates/codegen`, `crates/codegen-wasm`, `crates/runtime`, nor `typhoon_rt.wasm` is modified. Programs that do not use compile-time reflection emit **byte-identical** LLVM IR and user `.wasm` modules.

3. **Generic `enum` integration (`RFC-0008` part 4)**: Every monomorphized generic `enum` instance (e.g., `Either<int, str>`) receives its own `EnumId`, substituted `VariantInfo` list, and frozen `EnumLayout` in `TypeTable`. Every `enum` reflection primitive reads `TypeTable::enum_info(eid)` directly, so generic and non-generic enums work identically without special cases.

### 4.14 Diagnostics catalog

1. **`else if` after `const if`** (parser): ``expected `{` or `const if` after `else` in `const if` `` (help: ``write `else const if` for a compile-time branch, or `else { if ... { ... } }` for a runtime branch``).
2. **Misplaced `const` value expression** (parser): ``a `const build` expression cannot be used here`` (also `const match` / `const if` when nested in an expression, matching `RFC-0015` §4.10 #14; help: ``bind it first: `let v = const build ...;` ``). When `const build` is used as a discarded statement: `` `const build` produces a value and cannot be used as a statement ``.
3. **Compile-time iterable outside `const for`** (parser/sema): `` `@fields(...)` can only be used as the iterable of `const for` `` (same for `@tuple_fields`, `@variants`, `@variant_fields`).
4. **Descriptor escape** (sema): ``compile-time descriptor `f` cannot be used as a runtime value`` (help: ``use `f.name`, `f.index`, `f.Type`, or `@field(x, f)` ``; for `payload`: ``read its fields with `@field(payload, f)` ``).
5. **Unavailable descriptor property** (sema): ``tuple member descriptor `m` has no `.name` property`` / ``tuple variant field descriptor `f` has no `.name` property`` (help: ``guard with `const if v.is_named` ``) / ``field `a` of `Pair` has no default value`` (help: ``guard with `const if f.has_default` ``) / ``enum variant field descriptor `f` has no `.default` property``.
6. **`f.Type` used as a value** (sema): `` `f.Type` is a type, not a value`` (help: ``use `@type_name(f.Type)` for its name as a `str` ``).
7. **Descriptor shadowing** (sema/qualify): ``compile-time descriptor `f` shadows an existing `f` in scope`` / ``compile-time descriptor `m` cannot share a name with imported module `m` `` / ``local variable `f` cannot shadow compile-time descriptor `f` ``.
8. **Uncovered `const match T`** (sema): `` `const match` on type `T` has no matching arm`` (help: ``add an arm for `...` or a wildcard `_ => { ... }` arm``).
9. **Unreachable or impossible `const match T` arm** (sema): ``unreachable `const match` arm`` (secondary label on the earlier subsuming arm: ``already covered by this pattern``) / ``invalid optional type pattern `None | None` `` (an optional never wraps `None` or another optional).
10. **Type pattern binder shadows visible type or module alias** (sema/qualify): ``type pattern binding `E` shadows type `E` in scope`` / ``type pattern binding `m` cannot share a name with imported module `m` `` (help: ``rename the binding, or bind `Elem` and test `const if Elem == E` ``).
11. **Duplicate type pattern binder** (sema): ``duplicate type binding `T` in pattern`` (help: ``use distinct names and compare them with `const if K == V` ``).
12. **Value-producing `const if` missing `else`** (sema): ``a `const if` used as a value must have an `else` branch`` (matching `RFC-0015` §4.10 #5).
13. **`@field` target/descriptor mismatch** (sema): `` `@field` descriptor `f` belongs to `StructA`, not `StructB` `` / `` `@field` on an enum requires a payload handle from `const match ... as v(payload)` `` / `` `@field` descriptor `f` belongs to variant `E.A`, not active variant `E.B` ``.
14. **Invalid `@field` write** (sema): ``cannot assign to a tuple member via `@field` `` / ``cannot assign to an enum variant payload field via `@field` ``.
15. **`const match ... as v(p)` on non-enum** (sema): `` `const match ... as v(payload)` requires an `enum` value, found `T` ``.
16. **Mismatched `const build` variant form** (sema): ``variant `E.Unit` has no payload fields; use `const build v {}` `` / ``variant `E.Lit` carries payload fields; use `const build v for f { ... }` ``.
17. **Invalid `const build` target** (sema): `` `const build` requires a `struct`, `tuple`, or enum variant descriptor, found `T` ``.
18. **Private type reflection violation** (sema): ``cannot reflect on private struct `S` from module `m` `` (with `STD_INTERNAL_NOTE` if `m` is `is_std`, else help ``make `S` pub``).
19. **Expansion budget exceeded** (sema): ``compile-time reflection in `fn_name` exceeded the 4096-step expansion budget`` / ``compile-time reflection exceeded the maximum nesting depth of 16`` / ``program-wide compile-time reflection exceeded the 262144-step expansion budget`` (with instantiation stack).
20. **User `@compile_error`** (sema): `<msg>` with instantiation stack; primary label promoted to the innermost non-`std` caller frame when originating inside `is_std` (§4.9 #3).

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

Estimated total size: **M (~2,000–2,600 non-test Rust lines across `ast`, `parser`, and `sema` only, accounting for `qualify.rs`, `narrow.rs`, `must_use.rs`, and definition-time deferral integration)**, split into **3 serial PRs**:

1. **PR 1 (`ast`, `parser`, AST dump, syntax diagnostics)** — lands after `RFC-0015` PR 4 (`Block.tail`/`open_end` and `if` expressions; `match` in `block_value` aligns with `RFC-0015` PR 5):
   - Add AST nodes for `const match` (type + variant), `const if`, `const for`, `const build`, and `@`-meta expressions (`f.Type` stays an ordinary two-segment `ast::Path` in `parser`).
   - Implement `const` (including `const build: T = ...` / `const build = ...` routing to `reject_nested_const`) and `@` disambiguation in `crates/parser/src/stmts.rs` and `exprs.rs`, `const match` header-`as` lookahead, and parser diagnostics (§4.14 #1–#3).
   - `sema` temporarily rejects all new reflection AST nodes with ``compile-time reflection is not supported yet``.
   - Tests: parser unit tests (including `ast.Type` / `types.Type`, `pick(a < b) as v(p)`, multi-line `const match` headers, `const build: int = 1;`), AST dump tests, `tests/fail/` syntax cases (confirming nested `@derive`/`@link` and nested `const X: int = 1;` diagnostics are unchanged).
2. **PR 2 (`sema` core: scalars, containers, `T | None`, `Result`, `tuple`, `struct`)** — lands after PR 1:
   - Extend `modules/qualify.rs` with scoped descriptor and type-binder tracking (`f.Type` projection vs. `alias.Item`, module-alias collision checks); extend `narrow.rs` (`assigned_names`) to traverse all reflection constructs conservatively.
   - Add `defaults_by_struct` side table, `ConstBindings`, extended `eval_const`, `const match T` (with subsumption and `None | None` rejection), `const if`, `const for` (`@fields`, `@tuple_fields`), `@field` (read + struct write), `const build` (`struct`, `tuple`, using non-`match.tree.` hidden-local prefixes), `@type_name`, `@compile_error`, V1 caller-stack visibility, three-scope definition-time deferral (`is_std`, bounded generics, `must_use.recheck` registration, `TypeId::ERROR` no-target fallback, unknown-flow handling), mechanical `std` branch-coverage gate, and per-instance + program-wide budgets (`4_096` / `16` / `262_144`).
   - Tests: `sema` unit tests, dual-backend `tests/run/` golden cases (native + `wasmtime` byte-identical + `TYPHOON_GC_STRESS=16,poison`), loop-narrowing `tests/run` + `tests/fail` regressions (reassigning narrowed `T | None` inside `const for`/`const match`/`const if`/`const build` inside a loop), `from_value<T>`-shaped `source_std` tests (statement-position `const match` with returns, outer deferred `let`, no-annotation `let` + operator) and `tests/fail` regressions for unused `Result` inside deferred `std`/bounded/unbounded reflection bodies, `tests/fail/` cases for every applicable diagnostic in §4.14, and zero-diff verification on existing IR/WAT snapshots.
3. **PR 3 (`enum` reflection + generic `enum` integration)** — lands after `RFC-0008` part 4 (generic `enum`) and PR 2:
   - Implement `@variants(T)`, `@variant_fields(v)`, `const match x as v(payload)`, `const build v for f { ... }`, `const build v {}`, and `@enum_tag(x)` across all three `EnumLayout` tiers (Unit / Inline / Heap), recursive enums, and generic enums.
   - Tests: dual-backend golden suite including an end-to-end reflection encoder and decoder covering scalars, containers, `T | None`, `Result<None, E>`, tuples, structs with defaults, Unit/Tuple/Named enums, generic enums, and recursive trees (native + `wasmtime` + GC stress).

## 5. Drawbacks

1. **Less general than a full `comptime` interpreter**: Users cannot run arbitrary Typhoon functions at compile time (for example, compiling a regex string into a DFA table or transforming field names with `f.name.upper()` at compile time beyond constant string `+` concatenation).
2. **Whole-statement value positions add a `let` binding**: Because `const build` cannot be nested inside `Ok(const build v {})`, callers write `let built: T = const build v {}; return Ok(built);` until `RFC-0015` §4.15 lifts the nesting restriction.
3. **Monomorphization code-size growth**: Instantiating a large reflection function like `json.decode<T>` for dozens of distinct structs/enums generates one monomorphized HIR function per concrete type (same trade-off as Rust `serde` and generics today).
4. **Lazy untaken arms defer typo detection to instantiation**: Under Option P1a, aside from `modules/qualify.rs` qualified-name resolution (`alias.Item`) and alias conflict checks, an unqualified typo or type error in an untaken `const match`/`const if` arm or 0-iteration `const for` body is only caught when instantiated (in `std` modules this is enforced mechanically by §4.11 #4's 100% branch-coverage gate; in user code it matches existing unbounded template generics).
5. **No field-level rename/skip attributes in v1**: JSON keys match Typhoon field/variant identifiers verbatim until a follow-up attribute RFC lands (§4.15).
6. **Transitive reflection under V1**: If a module explicitly passes a private struct to a foreign generic helper, that helper (and callees on the same instantiation stack) can inspect its fields.

## 6. Alternatives

§6.1–§6.5 correspond to the five open design questions in §7. §6.6 records smaller fixed choices.

### 6.1 Language mechanism (Question 1)

- **Option A (Recommended): Bounded structured compile-time reflection (`const match` / `const if` / `const for` / `const build` + `@` primitives).**
  - *Strengths*: 0 new hard keywords, 0 new HIR nodes, 0 backend changes; naturally terminating via bounded iteration and per-instance + program-wide step budgets; directly supports `json.encode<T>`, `json.decode<T>`, `bind_query<T>`, and recursive types without needing conditional `impl`; M-sized (3 PRs, ~2.0–2.6k lines) and straightforward to port in self-hosting (`B3`).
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
  # Hypothetical Option C (Rust serde pattern): needs conditional impls + T | None impls
  @derive(JsonEncode, JsonDecode)
  pub struct User {
      tags: list<str>         # needs `impl<T: JsonEncode> JsonEncode for list<T>`
      bio: str | None         # needs trait impl for built-in `T | None`
  }
  ```
  - *Strengths*: Familiar to Rust users; integrates with trait bounds.
  - *Trade-offs*: First requires resolving the open conditional-`impl` question in `docs/DESIGN.md` §9 #1, allowing trait `impl`s on built-in `T | None`, and working around the orphan rule (`RFC-0005`) for third-party types; adding a macro system with hygiene and span mapping is L–XL and outside Typhoon's non-goals; hardcoding `@derive(Json)` inside the compiler is non-extensible.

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

### 6.5 Surface syntax, definition-time deferral, and untaken-arm semantics (Question 5)

- **Option P1 (Recommended): Reuse `const` + contextual `build` + `@`-prefixed meta-primitives (0 new hard keywords); defer opaque-dependent reflection bodies across all three definition-time passes (`is_std`, bounded generics, template `must_use.recheck`) with a mechanical `std` branch-coverage gate (§4.2, §4.11).**
  - *Sub-choice on untaken arms and 0-iteration bodies (irreversible once shipped)*:
    - **P1a (Recommended, Zig-style lazy)**: Untaken `const match`/`const if` arms and 0-iteration `const for`/`const build` bodies are parsed, passed through `modules/qualify.rs` (resolving `alias.Item` qualified paths and checking module-alias / `local_extern_block` conflicts), and checked for pattern subsumption and descriptor shadowing, while `sema`'s unqualified name resolution and body type-checking are deferred until taken. *Strengths*: Simple, matches Zig `comptime` and Typhoon's unbounded templates, zero false positives from type-dependent constructs. *Trade-offs*: Irreversible semantic choice (enforcing free-name lookup in untaken arms later would be a breaking change); unqualified typos in never-instantiated user arms go undetected until hit.
    - **P1b (Alternative, C++-style two-phase lookup)**: Resolve non-dependent free names (names not bound by type parameters or descriptors) at definition time even inside untaken arms and 0-iteration bodies. *Strengths*: Catches dead-arm typos immediately in user and `std` code. *Trade-offs*: Requires specifying and maintaining a dependent vs. non-dependent AST classification across `sema` and the self-hosted port (`B3`).
- **Option P2: Reserve new hard keywords (`comptime`/`inline`) or expose `std.meta` functions, and/or require explicit annotations to opt out of definition-time checking.**
  - *Strengths*: Familiar `comptime` terminology for Zig users; explicit opt-out annotation marks deferred functions in `std`.
  - *Trade-offs*: Reserving new hard keywords risks breaking identifiers; `std.meta.fields<T>()` conflicts with `const for` non-first-class descriptor semantics and blurs runtime calls with compile-time constructs.

### 6.6 Smaller fixed choices (Chosen)

- **`else const if` for chained compile-time conditionals (§4.2 #2)**: Prevents silent confusion between a compile-time `else const if` and a runtime `if` inside an `else` block (`else { if ... { ... } }`), matching C++ `else if constexpr` and D `else static if`.
- **`const for` is not a `break`/`continue` target (§4.6 #2)**: `const for` unrolls into straight-line blocks; `break`/`continue` always target the innermost enclosing runtime `while`/`for` loop.
- **`const match T` top-to-bottom + shadowing ban (§4.4 #2–#3)**: Concrete patterns specialize before category patterns; bare binders inside constructors cannot shadow visible types (mirroring `RFC-0008`'s `const` shadowing ban); subsumed arms and impossible optionals (`None | None`) are compile-time errors.
- **`f.default` coerced to `f.Type` (§4.8 #3)**: Ensures `U | None = None` defaults produce `NoneRef` of type `U | None`, satisfying `RFC-0015` §4.5 #5 cleanly.
- **`const match x as v(payload)` snapshots `x` (§4.7 #1)**: Eliminates re-evaluation side effects and tag-mutation soundness holes.
- **`@field(x, f) = rhs;` allowed for `struct` only (§4.6 #3)**: Matches Typhoon's mutability model (`struct` fields mutable, `tuple` members and `enum` payloads immutable).
- **Bare `@type_name(T)` (§4.9 #1)**: Matches runtime `StructInfo.name` / `EnumInfo.name` (`Repr`) conventions; avoids leaking module paths or internal `$` mangling.
- **Hard budgets `MAX_CONST_UNROLL_STEPS = 4_096`, `MAX_CONST_DEPTH = 16`, and `MAX_PROGRAM_CONST_STEPS = 262_144` (§4.12 #2)**: Protects `clang -O2` compile times and the browser playground's memory cap against both single-function and cross-instance amplification.

## 7. Unresolved questions

All questions below were resolved on 2026-12-21 (see §8; trade-offs in §6):

1. **Language mechanism (§6.1)**: **A (Recommended)** bounded structured compile-time reflection (`const match` / `const if` / `const for` / `const build` + `@` primitives, M-sized, naturally terminating) vs. **B** Zig-style general `comptime` evaluator (L–XL, self-hosting tax) vs. **C** `@derive` / declarative AST macros (requires resolving `DESIGN.md` §9 #1 conditional `impl`s, `T | None` trait `impl`s, orphan-rule workarounds, and a macro system)?
2. **Cross-module visibility (§6.2)**: **V1 (Recommended)** caller-stack visibility (private types reflectable when their declaring module is on `generics.stack`, protected by `RFC-0005` §4.4 #4) vs. **V2** strictly require `pub struct`/`pub enum` for any cross-module reflection?
3. **Safe value construction (§6.3)**: **C1 (Recommended)** declarative `const build T for f { ... }` / `const build v for f { ... }` / `const build v {}` (zero uninitialized memory, Boehm GC safe) vs. **C2** mutable partial-builder / uninitialized field slots?
4. **v1 scope boundary (§6.4)**: **S1 (Recommended)** keep compiler-built-in `@derive` untouched and defer field/variant `@attr` to follow-up RFCs vs. **S2** include field attributes and/or migrate `@derive` in v1 (L-sized)?
5. **Surface syntax, definition-time deferral, and untaken-arm semantics (§6.5)**: **P1 + P1a (Recommended)** reuse `const` + contextual `build` + `@` primitives (0 new hard keywords), defer opaque-dependent reflection bodies across `is_std` / bounded / template-`must_use` passes with a mechanical `std` branch-coverage gate, and keep untaken arms / 0-iteration bodies lazy after `qualify` (Zig-style) vs. **P1 + P1b** two-phase free-name lookup in untaken arms (C++-style) vs. **P2** new hard keywords (`comptime`/`inline`) or `std.meta` syntax / explicit opt-out annotations?

**To verify during implementation.** The implementation PRs (§4.16) must measure and report the following; any result contradicting this RFC reopens the corresponding detail:

- **Zero-diff verification**: Existing HIR, LLVM IR, and WebAssembly WAT snapshots remain byte-identical across PR 1, PR 2, and PR 3 for programs not using reflection.
- **Compile-time, HIR, and wasm local/block budget tuning**: Measure front-end check time, HIR statement count, synthesized hidden-local and block counts (`locals × blocks` for wasm compilation memory), `clang -O2` time, and playground `memlimit` behavior on: (a) a 100-field struct and a 100-variant enum, (b) an adversarial branching instantiation hitting `MAX_PROGRAM_CONST_STEPS = 262_144`, and (c) a realistic near-self-hosting workload (~200 AST/HIR structs and enums instantiated across `encode`, `decode`, and `debug` reflection generics) to confirm legitimate compiler-scale programs remain comfortably below the non-configurable `262_144`-step ceiling under `MAX_CONST_UNROLL_STEPS = 4_096` and `MAX_CONST_DEPTH = 16`.
- **GC safety on early `?` exits in `const build`**: Run `TYPHOON_GC_STRESS=16,poison` on `const build` cases that allocate strings/lists in fields `0..k-1` and exit early via `?` or `return` on field `k`.
- **Dual-backend parity**: Verify byte-identical stdout, stderr, and exit codes across native LLVM and `wasmtime` for all PR 2 and PR 3 golden tests, including Tier 1 (`Unit`), Tier 2 (`Inline`), and Tier 3 (`Heap`) enums and generic/recursive enums.
- **`RFC-0008` part 4 integration**: Confirm that generic `enum` instances freeze their `EnumLayout` before any reflection function body reading `@variants(T)` or `const match x as v(payload)` is checked.
- **Mechanical `std-sources` branch coverage**: Confirm that the `crates/sema` in-crate `#[cfg(test)]` deferred-arm coverage gate (§4.11 #4) passes at 100% for synthetic reflection `std` tests in PR 2–PR 3 and for follow-up `std.json` `encode<T>` / `decode<T>` on both native and WebAssembly targets.

## 8. Decision record

| Field | Value |
|---|---|
| **Date** | 2026-12-21 |
| **Status** | Accepted |
| **Outcome** | Accepted with the recommended option for all five questions: (1) bounded structured compile-time reflection (`const match` / `const if` / `const for` / `const build` + `@` meta-primitives, §6.1 Option **A**); (2) instantiation caller-stack visibility for cross-module reflection (§6.2 Option **V1**); (3) declarative `const build` safe construction without uninitialized memory (§6.3 Option **C1**); (4) keep compiler-built-in `@derive(Eq, Ord, Hash, Repr)` untouched and defer field/variant `@attr` to follow-up RFCs (§6.4 Option **S1**); (5) reuse `const` + contextual `build` + `@` primitives with three-scope definition-time deferral, mechanical `std` branch-coverage gate, and Zig-style lazy untaken arms after `qualify` (§6.5 Option **P1 + P1a**). Implementation pacing approved as **PR 1–PR 2 following `RFC-0015` PR 4** (`match` in `block_value` aligned with `RFC-0015` PR 5) and **PR 3 following `RFC-0008` part 4** (generic `enum`), before follow-up `std.json` `encode<T>` / `decode<T>`. |
| **Decision rationale** | Approved with all five recommended options (`A`, `V1`, `C1`, `S1`, `P1 + P1a`) and the staged implementation order (`PR 1–PR 2` after `RFC-0015` PR 4, `PR 3` after `RFC-0008` part 4). The empirical checks listed under *To verify during implementation* in §7 remain open for PR 1–PR 3 to report; any result contradicting this RFC reopens the corresponding detail. |
