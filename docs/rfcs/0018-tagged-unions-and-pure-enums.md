# RFC-0018: Tagged Unions and Pure Enums

- **RFC Number**: 0018
- **Title**: Tagged Unions and Pure Enums
- **Status**: Accepted
- **Start Date**: 2026-12-22
- **Decision Date**: 2026-12-22
- **Depends on**: RFC-0001 (Accepted, [#55](https://github.com/Kilerd/typhoon/pull/55)), RFC-0002 (Accepted, [#54](https://github.com/Kilerd/typhoon/pull/54)), RFC-0003 (Accepted, [#57](https://github.com/Kilerd/typhoon/pull/57)), RFC-0004 (Accepted, [#59](https://github.com/Kilerd/typhoon/pull/59)), RFC-0005 (Accepted, [#60](https://github.com/Kilerd/typhoon/pull/60)), RFC-0008 (Accepted, [#72](https://github.com/Kilerd/typhoon/pull/72)), RFC-0015 (Accepted, [#119](https://github.com/Kilerd/typhoon/pull/119)), RFC-0016 (Accepted, [#129](https://github.com/Kilerd/typhoon/pull/129))
- **Partially Supersedes**: `RFC-0008` naming and syntax (`enum` → `union`, §4.1–§4.3, §4.6, §4.8 #5); `RFC-0016` enum reflection naming and `const build` targets (`enum =>`, `@enum_tag`, §4.2–§4.4, §4.6–§4.9, §4.14). Exact mapping in §4.1; historical RFC texts receive cross-reference notes when PR 1 lands, not in this RFC PR.
- **Related**: RFC-0006 (Standard Library I/O, Accepted, [#69](https://github.com/Kilerd/typhoon/pull/69)), RFC-0010 (Standard Library Services, Accepted, [#75](https://github.com/Kilerd/typhoon/pull/75)), RFC-0013 (Standard Library Networking, Accepted, [#84](https://github.com/Kilerd/typhoon/pull/84)), RFC-0014 (Source-Written Standard Libraries: `std.json` and `std.http`, Accepted, [#85](https://github.com/Kilerd/typhoon/pull/85)), RFC-0017 (Subprocess Execution and Driver Filesystem Primitives, Accepted, [#131](https://github.com/Kilerd/typhoon/pull/131))
- **Implementation Order**: Scheduled in milestone `B1` (`docs/DESIGN.md` §8) under migration path P2 (§4.9). `RFC-0008` part 4 (generic `enum`, [#140](https://github.com/Kilerd/typhoon/pull/140)) has already merged into `master` (`005763f`), so implementation can start immediately upon acceptance. Splits into **PR 1** (pure mechanical `enum` → `union` rename + optional-type terminology), **PR 2** (pure `enum` core), **PR 3** (optional `: int` / `: str` backing values, removable from the `B1` critical path), and coordinated integration with `RFC-0008` part 5 (`dict`/`set` keys) and `RFC-0016` part 3 (`union` and `enum` reflection).
- **Tracking**: [#142](https://github.com/Kilerd/typhoon/pull/142)

## 1. Summary

This RFC separates Typhoon's data-carrying algebraic sum types from pure enumerations by introducing `union` for tagged sum types and dedicating `enum` to Python/Java-style pure enumerations:

1. **Hard keyword `union` for tagged sum types**: Reserves `union` (`TokenKind::Union`) and renames `RFC-0008`'s algebraic sum type declaration from `enum` to `union`. Tagged `union` inherits 100% of `RFC-0008`—unit, tuple, and named variants, generics (`union Either<L, R>`), direct and mutual recursion, three-tier automatic layout (Tier 1 `i32` / Tier 2 ≤ 32 B inline / Tier 3 heap pointer + unit singletons) with Tarjan SCC batch freezing and deferred `StructInfo.has_pointers`, `impl` blocks with a flat namespace, explicit `@derive(Eq, Ord, Hash, Repr)`, `pub` rules, and exhaustive Maranget `match`. Payload-free `union` declarations (`union Dir { North, South }`) remain valid so the rename PR is 100% mechanical with byte-identical IR/WAT verification (§4.2–§4.3).
2. **`T | None` terminology unified as "optional type"**: Across all compiler diagnostics, snapshots, `docs/DESIGN.md`, `README.md`, and website copy, the word "union" refers exclusively to nominal `union` declarations; `T | None` is consistently called an **optional type** (§4.2 #4).
3. **Pure `enum` (Python / Java style)**: Repurposes `enum` for payload-free, non-generic enumerations in two forms: pure labels (`enum Color { Red, Green, Blue }`) and explicit fixed backing values (`enum Status: int { Success = 200, NotFound = 404 }` and `enum Method: str { Get = "GET", Post = "POST" }`). Every pure `enum`—backed or unbacked—is represented at runtime as a 0-based `i32` ordinal (`EnumLayout::Unit`, Tier 1: `is_reference == false`, `is_pointer_free == true`, tagged `E | None`, zero heap allocations per member access, zero new HIR nodes, zero backend/runtime changes, and **+0 B** in `typhoon_rt.wasm`), with no implicit conversion between `E` and `int`/`str` (§4.4).
4. **Batteries-included capabilities and lazy HIR-synthesized members**: Pure `enum` comes with built-in `Eq`, `Hash`, and `Repr` (no `@derive` boilerplate, automatically qualifying for `RFC-0008` part 5's zero-callback `KEY_I32 = 6` `dict`/`set` fast path), while `Ord` stays opt-in via `@derive(Ord)` (declaration order `0..N-1`) or `impl Ord for E`. Pure enums support `impl E` / `impl Trait for E`, share the Maranget `match` engine with `union`, and provide built-in read-only properties (`.name`, `.ordinal`, and `.value` when backed) plus associated functions (`E.values()`, `E.from_name(name)`, and `E.from_value(value)` when backed)—all lazily synthesized in `sema` from existing HIR nodes (§4.5–§4.6).
5. **Revisions to `RFC-0016` compile-time reflection**: `const match T` distinguishes `union =>` (`EnumKind::Union`) from `enum =>` (`EnumKind::Pure`). Tagged unions use `@variants(T)`, `@variant_fields(v)`, `const match x as v(payload)`, `const build v`, and `@union_tag(x)` (renaming `@enum_tag(x)`). Pure enums use `@members(T)` yielding `EnumMember` descriptors (`m.name`, `m.ordinal`, `m.has_value`, `m.value`, `m.ValueType`) and construct member values uniformly with `const build m {}` (§4.7).
6. **Surface-only internal representation and 4-PR path P2**: Internally retains existing Rust `Enum*` identifiers and differentiates declarations via `EnumKind::{Union, Pure}` (plus `backing: Option<EnumBacking>`), avoiding ~660 mechanical Rust renames across ~110 files and shipping cleanly in 4 PRs on top of `master` (`005763f`, with [#140](https://github.com/Kilerd/typhoon/pull/140) already merged) (§4.9).

Design alternatives are compared in §6; resolved questions and implementation verification items are in §7, and the decision record is in §8.

## 2. Motivation

`RFC-0008` unified tagged sum types and plain enumerations under a single keyword `enum`, following Rust. While clean for sum types, overloading `enum` creates two recurring friction points as Typhoon grows toward self-hosting (`B2`–`B5`) and standard-library APIs:

- **Rust-shaped ergonomics for plain enumerations**: In Python and Java, an `enum` is a closed set of named constants that works out of the box with `==`, `print`, `dict`/`set` keys, `.name`/`.ordinal`/`.value`, iteration (`values()`), and reverse lookup (`from_name()`/`from_value()`). Under `RFC-0008`, every plain tag enum requires `@derive(Eq, Hash, Repr)` boilerplate and hand-written `match` tables for string names, integer codes, iteration, and parsing.
- **Empirical evidence from Typhoon's own compiler**: Auditing non-test Rust `enum` declarations across `crates/*/src` shows a sharp behavioral split between the two kinds (types that will be rewritten in Typhoon during `B2`–`B5`):
  - **~40% payload-free enums** vs. **~60% payload-carrying enums**.
  - Among payload-free enums, **91%** derive `PartialEq` and **91%** derive `Debug`, while only **5%** derive `Ord`. Among payload-carrying enums, only **42%** derive `PartialEq` and **53%** derive `Debug`.
  - The compiler contains **32 hand-written enum-to-`&'static str` lookup methods** (for example, `ast/ops.rs`, `diag/diagnostic.rs`, `sema/traits/builtin.rs`, `sema/stdlib*.rs`), reverse keyword lookup (`lexer/token.rs:285`), and **3 explicit-discriminant enums** including `IoErrKind` (`crates/runtime/src/io.rs:77-97`, values `1..=6`) and `NetErrKind`.
- **Zero existing collision for `union`**: An audit of the entire repository on `005763f` confirms that `set<T>` provides only `add`, `remove`, and `discard` (`crates/sema/src/collections.rs:714-755`; `set.union` does not exist), and all 923 `.ty` files contain **zero** identifier occurrences of `union`. The only existing use of the word "union" in compiler diagnostics is for `T | None` (`crates/sema/src/check/resolve.rs:64-79`), which is cleaner to call an **optional type** regardless.
- **Minimal cost right now**: `RFC-0008` Tier 1 (`EnumLayout::Unit` in `crates/sema/src/types/enums.rs:62-65`), Maranget `match`, and HIR-synthesized protocols (`crates/sema/src/protocols/enums.rs`) already exist; `RFC-0016` PR 3 (enum reflection) has not started yet; and both codegen backends plus `crates/runtime` need **zero** changes. Making this split before milestone `B2` avoids migrating a self-hosted compiler later.

| Goal | What this RFC does |
|---|---|
| Python-like readability | Pure `enum` works out of the box with `==`, `print`, `set`/`dict` keys, `.name`/`.ordinal`/`.value`, `values()`, `from_name()`, `from_value()`; data-carrying sum types are unmistakably marked `union`. |
| Rust-like strong typing | Exhaustive Maranget `match` covers both `union` and `enum`; pure `enum` never implicitly converts to `int` or `str`; duplicate backing values and illegal overrides fail at compile time. |
| `struct`, not `class` | Both `union` and `enum` are closed nominal value/tagged types with separate `impl` blocks and zero inheritance or vtables. |
| Compiled, single binary, fast builds | `union` is a single hard keyword; pure `enum` lowers directly to existing Tier 1 `i32` + lazy HIR helpers; zero backend or runtime additions; byte-identical IR/WAT gate on the rename PR. |
| Performance close to Go | Pure `enum` stays 4-byte pointer-free `i32` (0 allocations per member access, O(1) `switch`/`br_table` for `match`, `.name`, and `.value`, zero-callback `KEY_I32 = 6` tables); `union` keeps `RFC-0008`'s three-tier layout. |
| Two backends, one behavior | Native LLVM and WebAssembly share identical HIR, `EnumLayout`, synthesized helpers, and `typhoon_rt.wasm` (**+0 B**). |

## 3. Guide-level explanation

All examples use `RFC-0001`–`RFC-0016` syntax (`;` statement terminators, block tail values, `match` expressions, `const match` / `const for` / `const build`). Each self-contained program is followed by its expected standard output.

### 3.1 Tagged `union` declarations and `match` expressions

Data-carrying sum types—and optionally payload-free sum types—are declared with `union`. Variants, generics, recursion, `@derive`, `impl`, and `match` work identically to `RFC-0008` + `RFC-0015` §4.7:

```typhoon
@derive(Eq, Repr)
union Shape {
    Point
    Circle(float)
    Rect(w: float, h: float)
}

impl Shape {
    fn square(side: float) -> Self {
        Self.Rect(w=side, h=side)
    }

    fn area(self) -> float {
        match self {
            Shape.Point => { 0.0 }
            Shape.Circle(r) => { 3.14159 * r * r }
            Shape.Rect(w=w, h=h) => { w * h }
        }
    }
}

# Payload-free `union` is also valid (explicit `@derive` still required).
@derive(Eq, Repr)
union Dir { North, South }

fn main() {
    let shapes = [Shape.Point, Shape.Circle(2.0), Shape.square(3.0)];
    for s in shapes {
        print(f"{s} -> {s.area():.2f}");
    }
    print(Shape.square(3.0) == Shape.Rect(w=3.0, h=3.0), Dir.North);
}
```

Expected output:

```text
Shape.Point -> 0.00
Shape.Circle(2.0) -> 12.57
Shape.Rect(w=3.0, h=3.0) -> 9.00
True Dir.North
```

### 3.2 Pure `enum`: labels, default capabilities, `impl`, and built-in members

A pure `enum` declares closed named constants with no payloads. `Eq`, `Hash`, and `Repr` are built in automatically; `@derive(Ord)` adds declaration-order comparison (`0 < 1 < ... < N-1`); and `.name`, `.ordinal`, `E.values()`, `E.from_name()`, `impl`, and `match` work out of the box:

```typhoon
@derive(Ord)
enum Color {
    Red
    Green
    Blue
}

impl Color {
    fn is_primary(self) -> bool {
        match self {
            Color.Red | Color.Blue => { True }
            Color.Green => { False }
        }
    }
}

fn main() {
    let c = Color.Green;
    print(c, c.name, c.ordinal, c == Color.Green, Color.Red < Color.Blue);

    let mut names: list<str> = [];
    for item in Color.values() {
        names.append(f"{item.ordinal}:{item.name}");
    }
    print(names);

    # Once RFC-0008 part 5 lands, pure enums work directly as dict/set keys:
    # let seen: set<Color> = {c};

    let parsed = Color.from_name("Blue");
    match parsed {
        Color.Blue => { print("found blue", Color.Blue.is_primary()); }
        _ => { print("other"); }
    }
    print(Color.from_name("Yellow"));
}
```

Expected output:

```text
Color.Green Green 1 True True
["0:Red", "1:Green", "2:Blue"]
found blue True
None
```

### 3.3 Pure `enum` with fixed `: int` and `: str` backing values

Adding `: int` or `: str` attaches a compile-time constant backing value to every member, exposing `.value` and `E.from_value(...)`. Values are strongly typed (never implicitly converted to `int` or `str`), and `Ok` remains a reserved keyword (`Result`), so HTTP 200 is named `Success`:

```typhoon
const BASE_ERR: int = 500;

enum Status: int {
    Success = 200
    NotFound = 404
    ServerError = BASE_ERR
}

enum Method: str {
    Get = "GET"
    Post = "POST"
}

fn describe_status(code: int) -> str {
    let st = Status.from_value(code);
    if st is None {
        return f"unknown({code})";
    }
    f"{st.name}={st.value} (ord {st.ordinal})"
}

fn main() {
    print(Status.Success, Status.Success.value, Status.NotFound.ordinal);
    print(describe_status(404), describe_status(500), describe_status(418));

    let m = Method.from_value("GET");
    if m is not None {
        print(m, m.name, m.value);
    }
}
```

Expected output:

```text
Status.Success 200 1
NotFound=404 (ord 1) ServerError=500 (ord 2) unknown(418)
Method.Get Get GET
```

### 3.4 Compile-time reflection for `union` and pure `enum` (`RFC-0016` revision)

In `const match T`, `union =>` matches tagged unions and `enum =>` matches pure enums. Tagged unions use `@variants(T)`, `@variant_fields(v)`, `const match x as v(payload)`, `const build v`, and `@union_tag(x)`. Pure enums use `@members(T)` (with `m.name`, `m.ordinal`, `m.has_value`, `m.value`, `m.ValueType`) and `const build m {}`:

```typhoon
# Excerpt of `encode_into<T>` and `decode_pure_enum<T>` showing the `union` and `enum` arms
# (see RFC-0016 §3.2–§3.3 for scalar, optional, container, tuple, and struct arms).
fn encode_into<T>(w: JsonWriter, x: T) -> Result<None, str> {
    const match T {
        union => {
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
        enum => {
            # Every pure enum has >= 1 member; inspect member 0 to dispatch O(1) at runtime.
            const for m in @members(T) {
                const if m.ordinal == 0 {
                    const if m.has_value {
                        const if m.ValueType == int {
                            w.int(x.value);
                        } else {
                            w.str(x.value);
                        }
                    } else {
                        w.str(x.name);
                    }
                }
            }
        }
        _ => {
            @compile_error("expected a union or enum, got `" + @type_name(T) + "`");
        }
    }
    Ok(None)
}

fn decode_pure_enum<T>(val: JsonValue, path: str) -> Result<T, JsonError> {
    const match T {
        enum => {
            match val {
                JsonValue.Str(s) => {
                    const for m in @members(T) {
                        const if m.has_value {
                            const if m.ValueType == str {
                                if s == m.value {
                                    let built: T = const build m {};
                                    return Ok(built);
                                }
                            }
                        } else {
                            if s == m.name {
                                let built: T = const build m {};
                                return Ok(built);
                            }
                        }
                    }
                    Err(JsonError(message=f"unknown `{@type_name(T)}` value `{s}`", path=path))
                }
                JsonValue.Int(n) => {
                    const for m in @members(T) {
                        const if m.has_value {
                            const if m.ValueType == int {
                                if n == m.value {
                                    let built: T = const build m {};
                                    return Ok(built);
                                }
                            }
                        }
                    }
                    Err(JsonError(message=f"unknown `{@type_name(T)}` integer `{n}`", path=path))
                }
                _ => {
                    Err(JsonError(message=f"expected string or int for `{@type_name(T)}`", path=path))
                }
            }
        }
        _ => {
            @compile_error("expected a pure enum, got `" + @type_name(T) + "`");
        }
    }
}
```

For `Color`, `encode_into` emits `w.str(x.name);` and `decode_pure_enum` matches `"Red"` / `"Green"` / `"Blue"`. For `Status: int`, `encode_into` emits `w.int(x.value);` and `decode_pure_enum` matches `200` / `404` / `500`. For `Method: str`, `encode_into` emits `w.str(x.value);` and `decode_pure_enum` matches `"GET"` / `"POST"`.

### 3.5 What the compiler rejects

Every error below is diagnosed at compile time (§4.8):

```typhoon
# 1. `union` is a hard keyword
# let union = 1;                # error: expected a variable name, found `union`
                                # note: `union` is a reserved keyword since RFC-0018

# 2. `|` is only for optional types `T | None`
# let x: int | str = 1;         # error: `int | str` is not a valid optional type
                                # help: declare a `union` for other sum types

# 3. Pure `enum` forbids payloads and generic parameters
# enum Bad1 { A(int) }          # error: pure `enum` members cannot carry payloads
                                # help: use `union` for variants with payloads
# enum Bad2<T> { A }            # error: pure `enum` declarations cannot have generic parameters
                                # help: use `union Bad2<T>` for generic tagged sum types

# 4. Redundant `@derive` and forbidden overrides on pure `enum`
# @derive(Eq)
# enum Bad3 { A }               # error: pure `enum` `Bad3` already implements `Eq` by default
# impl Hash for Color { ... }   # error: cannot override built-in `Hash` on pure `enum` `Color`

# 5. Backing-value errors
# enum Bad4: float { A = 1.0 }  # error: invalid backing type `float` for enum `Bad4`
# enum Bad5: int { A = 1, B }   # error: enum `Bad5` has backing type `int`, so member `B` must specify a value
# enum Bad6: int { A = 1, B = 1 }  # error: duplicate backing value `1` in enum `Bad6`
# enum Bad7 { A = 1 }           # error: member `A` cannot have a value without a backing type
# enum Bad8: int { A = "x" }    # error: mismatched types: expected `int`, found `str`

# 6. Unbacked enum `.value` / `from_value` and reserved member names
# let _ = Color.Red.value;      # error: enum `Color` has no backing type, so `.value` is not available
# enum Bad9 { name }            # error: `name` is a reserved built-in member of pure `enum`

# 7. No implicit conversion and no `is` on enum/union values
# let n: int = Status.Success;  # error: mismatched types: expected `int`, found `Status`
# let _ = c is Color.Red;       # error: `is` cannot test enum members; use `match` or `==`
```

## 4. Reference-level design

> This section specifies the concrete normative rules for every part of the split. Each rule is stated once. All source line numbers below are verified against `master` commit `005763f`.

### 4.1 Relationship to accepted RFCs

| Accepted decision | Under this RFC |
|---|---|
| `RFC-0008` §4.1 #1 (`enum` keyword for algebraic sum types) | **Partially superseded.** `union` (`TokenKind::Union`) takes over algebraic sum types; `enum` becomes the pure-enum declaration keyword (§4.2–§4.4). |
| `RFC-0008` §4.1 #2–#4, §4.2–§4.3, §4.6, §4.8 #5 (`enum` grammar, generics, layout, `@derive`, diagnostics, `web/main.js`) | **Partially superseded in naming.** Every semantic rule, layout tier, SCC batch freeze, deferred `StructInfo.has_pointers`, `impl` rule, `@derive` rule, and `dict`/`set` key-slot rule applies verbatim to `union`, with user-facing diagnostics updated from `enum` to `union` (§4.3). |
| `RFC-0008` §4.4, §4.5, §4.7–§4.10 (`match`, Maranget matrix, decision tree, coexistence with `T \| None` and `Result<T, E>`, three-tier layout) | **Kept and shared.** `union` uses all three tiers; pure `enum` reuses Tier 1 (`EnumLayout::Unit`) and the exact same `match` engine (§4.4, §4.6). |
| `RFC-0006` §4.5 #6, `RFC-0008` §4.5 #4, `RFC-0010`, `RFC-0013`, `RFC-0017` §4.13 (`IoErrorKind`) | **Aligned.** Pure `enum` (specifically backed `: int`, matching `crates/runtime/src/io.rs:77-97` values `1..=6`) is the intended representation for `IoErrorKind`, while preserving the `@non_exhaustive` precondition of `RFC-0008` §4.5 #4. |
| `RFC-0015` §4.3–§4.4, §4.7 (`;` terminators, line-break rules, `match` expressions) | **Kept.** `union` and `enum` declarations have no trailing `;`; members/variants keep `,` or `LINE_BREAK` separators; `match` expressions work identically on both. |
| `RFC-0016` §4.2–§4.4, §4.6–§4.9, §4.14 (`enum =>`, `@enum_tag`, `@variants`, `const match x as v(p)`, `const build v {}` in §4.8 #1, invalid target diagnostic in §4.14 #17) | **Revised (§4.7).** `const match T` adds `union =>` alongside `enum =>`; `@enum_tag` is renamed to `@union_tag`; `@variants`/`@variant_fields`/`const match x as v(payload)`/`const build v` apply to `union` only; pure `enum` gains `@members(T)` and extends `const build v {}` (`RFC-0016` §4.8 #1) to `const build m {}`, updating `RFC-0016` §4.14 #17 accordingly. |

Historical RFC texts (`0008-enums-and-match.md` and `0016-compile-time-reflection.md`) are **not** modified by this RFC PR; PR 1 (§4.9) adds short `Partially superseded by RFC-0018` notes to their headers and updates `docs/DESIGN.md`, `README.md`, and `web/`.

### 4.2 Lexical changes, grammar, and `T | None` optional-type terminology

1. **New hard keyword `TokenKind::Union` (`"union"`)**:
   - Added to `crates/lexer/src/token.rs` in `TokenKind`, `keyword()` (`:286-327`), `keyword_text()` (`:392-434`), and `is_keyword()` (`:437-481`), bringing the hard keyword count from 38 to 39. Follows `token.rs:76-78`'s day-one reservation policy.
   - `TokenKind::Enum` (`"enum"`) stays a hard keyword.
   - **Migration diagnostic when `union` is used as an identifier**: Mirrors `RFC-0008` §4.1 #1 at `crates/parser/src/parser.rs:298-303` and `:429-432`. Wherever an identifier is expected (`expect_ident`), encountering `TokenKind::Union` emits `expected <what>, found \`union\`` with note:
     `` `union` is a reserved keyword since RFC-0018; rename the identifier ``
     and recovers by consuming the token as `Ident::new("union", span)` so the rest of the declaration parses cleanly (including `union: T` in `struct_body` at `items.rs:521` and named variant fields at `enum_decl.rs:211, 223`).
   - **Parser dispatch & recovery sites**: `TokenKind::Union` joins `TokenKind::Enum` in `parse_item`, `parse_attributed_item`, `parse_pub_item`, `parse_derive_attr` line-break check, `reject_nested_decl`, `reject_unknown_primitive_stmt`, `parse_type_pattern`, `sync_to_item`, AND the three expression/pattern recovery sites: `crates/parser/src/exprs.rs:628` (expression position), `crates/parser/src/match_stmt.rs:177` (pattern position), and `crates/parser/src/match_stmt.rs:441` (named pattern field).
   - **Top-level and `pub` diagnostics**:
     - `crates/parser/src/items.rs:119`: ``only `fn`, `struct`, `union`, `enum`, `impl`, `trait` and `const` declarations may appear here`` (updating the existing list to include `union`).
     - `crates/parser/src/imports.rs:268`: `` `fn`, `struct`, `union`, `enum`, `trait` or `const` after `pub` ``.
     - `crates/parser/src/items.rs:309, 392-394`, `stmts.rs:413-415`, and `meta_exprs.rs:177-178`: `@derive(...)` applies to `struct`, `union`, or `enum`.

2. **Grammar (EBNF)** (additions and modified productions on top of `RFC-0015` §4.3 #1 and `RFC-0016` §4.2 #2):

```ebnf
item              ::= derive_attr? 'pub'? (struct_decl | union_decl | pure_enum_decl)
                    | link_attr* 'pub'? extern_decl
                    | 'pub'? (fn_decl | trait_decl | const_decl)
                    | impl_decl

union_decl        ::= 'union' IDENT generic_params? '{' union_body '}'
union_body        ::= (variant_decl (field_sep variant_decl)* ','?)?
variant_decl      ::= IDENT variant_payload?
variant_payload   ::= '(' type_expr (',' type_expr)* ','? ')'
                    | '(' named_field (',' named_field)* ','? ')'
named_field       ::= IDENT ':' type_expr

pure_enum_decl    ::= 'enum' IDENT (':' type_expr)? '{' enum_member_body '}'
enum_member_body  ::= (enum_member (field_sep enum_member)* ','?)?
enum_member       ::= IDENT ('=' expr)?

# Compile-time reflection additions (§4.7):
type_pattern      ::= '_'
                    | 'struct' | 'union' | 'enum' | 'tuple'
                    | ...                         # unchanged from RFC-0016 §4.2 #2
const_iter        ::= '@' 'fields' '(' type_expr ')'
                    | '@' 'tuple_fields' '(' type_expr ')'
                    | '@' 'variants' '(' type_expr ')'
                    | '@' 'variant_fields' '(' IDENT ')'
                    | '@' 'members' '(' type_expr ')'
meta_expr         ::= '@' 'field' '(' expr ',' IDENT ')'
                    | '@' 'type_name' '(' type_expr ')'
                    | '@' 'union_tag' '(' expr ')'
                    | '@' 'compile_error' '(' const_expr ')'
```

   - **Same layout rules as `struct` and `union`**: Opening `{` of `union_decl` and `pure_enum_decl` must appear on the header's line (`RFC-0015` §4.4 #4); members/variants are separated by `,` or `LINE_BREAK` (`field_sep`, `RFC-0015` §4.4 #3); no trailing `;` after `}`.
   - **Line-break guard in `enum_member`**: `=` after a member name starts a backing value via `eat(&TokenKind::Eq)` (since `=` cannot start a member name). A `(` or `{` on the same line after a pure-enum member name triggers the dedicated payload-rejection diagnostic (§4.8 #4).
   - **Disambiguating `:` in `pure_enum_decl` (`enum Color:\n ...` and `enum Color: {`)**:
     - If `:` after `IDENT` is followed by a `line_start` token (`enum Color:\n ...`), keep `RFC-0002` §4.5's legacy colon-header diagnostic ("use `{ ... }` rather than `:` and indentation").
     - If `:` is immediately followed by `{` on the same line (`enum Color: { ... }`), emit a dedicated diagnostic: ``expected a backing type after `:` in `enum` header`` (help: ``remove `:` for a pure-label enum, or write `: int` or `: str` before `{` ``) and continue parsing the body cleanly.
     - Otherwise parse `type_expr` as the backing type before `expect_lbrace`.

3. **AST (`crates/ast`)**:
   - Retains `Item::Enum(EnumDecl)` with a `kind: EnumKind` field (`EnumKind::Union` vs. `EnumKind::Pure`), plus `backing: Option<TypeExpr>` on `EnumDecl` and `value: Option<Expr>` on `VariantDecl` (used only when `kind == EnumKind::Pure`).
   - `TypePatternKind` adds `Union` alongside `Enum`; `ConstIter` adds `Members(TypeExpr)`; `MetaExpr::EnumTag` is renamed to `MetaExpr::UnionTag` (AST dump prints `Meta `@union_tag`` and `TypePattern::Union`).

4. **`T | None` terminology unified as "optional type"**:
   - In every compiler diagnostic, help text, note, and user-facing document, `"union"` refers exclusively to a nominal `union` declaration; `T | None` is called an **optional type**.
   - Exact diagnostic updates at `crates/sema/src/check/resolve.rs:64-79`:

| Line | Previous text (`005763f`) | New text (`RFC-0018`) |
|---|---|---|
| `:64` label | ``a union needs a member besides `None` `` | ``an optional type needs a member besides `None` `` |
| `:68` message | ``the union `{}` is not supported`` | `` `{}` is not a valid optional type`` |
| `:69` label | ``only `T \| None` may be written as a union`` | ``only `T \| None` is allowed with `\|` `` |
| `:75-77` help | ``use `T \| None` for a value that may be absent, or a struct to hold the alternatives`` | ``use `T \| None` for an optional value, or declare a `union` for other sum types`` |
| `:79` note | ``typhoon's only union is `T \| None`, see DESIGN.md section 3.10`` | `` `\|` only forms optional types `T \| None`; see DESIGN.md section 3.10`` |

   - Synchronized test and documentation updates in PR 1:
     - `tests/fail/union_other_than_none.ty`, `crates/sema/tests/snapshots/check__snapshot_union_other_than_none.snap`, and `crates/sema/tests/check.rs:699, 1524-1535, 2010`;
     - `docs/DESIGN.md` (§3.5, §3.10 `:489` "除此之外的联合类型一律报错" → optional type wording + `union`/`enum` overview, §4.1, and §8 `B1` row `:977`);
     - `README.md:182` (`B1` roadmap row);
     - `crates/sema/src/lib.rs:33` doc comment;
     - `web/index.template.html:139` (`enum_match.ty` tab), `:235` ("Unboxed value unions" → "Unboxed optionals and `Result`"), `:248-249` (feature card), and `:486` (`B1` roadmap item);
     - `web/main.js:125-127, 168` (add `"union"` to `TYPHOON_KEYWORDS` and update the `match` example to `union Token`).

### 4.3 Tagged `union` specification and diagnostic migration

1. **Full `RFC-0008` capability set**:
   - Declaring `union Name<T> { ... }` supports unit variants (`Point`), positional tuple variants (`Circle(float)`), and parenthesized named-field variants (`Rect(w: float, h: float)`), generics (`EnumTemplate`, checked vs. template bounds, bidirectional construction inference `Either.Left(42)` and explicit `Either<int, str>.Left(42)`), direct and mutual value recursion, three-tier automatic layout (`EnumLayout::{Unit, Inline, Heap}`), two-phase Tarjan SCC batch freezing (`TypeTable::freeze_layouts` + on-demand instantiation batches) and deferred `StructInfo.has_pointers`, inherent and trait `impl` blocks with a flat namespace, explicit `@derive(Eq, Ord, Hash, Repr)`, `pub union` exposing all variants, `dict`/`set` keys (once `RFC-0008` part 5 lands), and exhaustive Maranget `match` (both statements and `RFC-0015` §4.7 expressions).
   - **Payload-free `union` is legal**: A `union` whose variants are all unit variants (`union Dir { North, South }`) is accepted and assigned Tier 1 (`EnumLayout::Unit`), requiring explicit `@derive(...)` and carrying no pure-enum built-in properties (`name`/`ordinal`/`value`/`values`/`from_name`/`from_value` are **not** reserved on `union`). This guarantees PR 1 is a 100% mechanical rename whose compiled LLVM IR and user `.wasm` are byte-identical to pre-rename `enum` programs.

2. **Primary user-facing diagnostic update table (`enum` → `union` / kind-aware `Pure` wording)**:
   - Whenever a diagnostic formats the kind of an `EnumId` / `TypeDecl::Enum`, `sema` selects `"union"` / `"a union"` / `"variant"` when `kind == EnumKind::Union` and `"enum"` / `"an enum"` / `"member"` when `kind == EnumKind::Pure`.
   - The table below lists the primary user-facing diagnostic sites verified on `005763f`; **PR 1 enforces a repository-wide grep-zero gate** across `crates/*/src` to ensure no stray mis-worded `"enum"` or `"variant"` strings remain:

| Location (`005763f`) | Previous text (`enum`) | New text for `union` (and `Pure` where distinct) |
|---|---|---|
| `crates/parser/src/enum_decl.rs:22, 35, 68` | `an enum name`, `the enum header`, `` `}` to close the enum body `` | `a union name`, `the union header`, `` `}` to close the union body `` (and `enum` forms for `Pure`) |
| `crates/parser/src/enum_decl.rs:45-47` | ``an `enum` must declare at least one variant`` / `enum declared here` | ``a `union` must declare at least one variant`` / `union declared here` (`Pure`: ``an `enum` must declare at least one member``) |
| `crates/parser/src/enum_decl.rs:199` | `enum variant fields cannot have default values` | `union variant fields cannot have default values` |
| `crates/parser/src/enum_decl.rs:255` | `brace-style enum variants are not supported` | `brace-style union variants are not supported` |
| `crates/parser/src/enum_decl.rs:273-275` | `variants take the visibility of their enum` / ``every variant of a `pub enum` is public`` | `variants take the visibility of their union` / ``every variant of a `pub union` is public`` (`Pure`: `members` / `pub enum`) |
| `crates/parser/src/stmts.rs:111` | ``nested `enum` declarations are not supported`` | ``nested `union` declarations are not supported`` (and kept for `enum`) |
| `crates/parser/src/meta_exprs.rs:122, 177-178, 236-238` | `@enum_tag`, `@variants` without `@members`, top-level `struct`/`enum`/`extern` help | `@union_tag`, add `@members` to both primitive/iterable help lists, include `union` in top-level attribute help |
| `crates/parser/src/reflect.rs:408, 418` | ``only a variant descriptor is built with `{}` `` / `` `const build v {}` builds a unit variant`` | ``only a variant or enum member descriptor is built with `{}`: `const build v {}` or `const build m {}` `` / `` `const build d {}` builds a unit variant or pure enum member`` |
| `crates/loader/src/resolve.rs:245` | `variants cannot be imported individually; import the enum with ...` | `variants/members cannot be imported individually; import the union or enum with ...` |
| `crates/sema/src/types.rs:945`, `protocols.rs:953`, `modules.rs:84`, `structs.rs:75` | `"enum"` / `"an enum"` | `"union"` / `"a union"` for `EnumKind::Union`; `"enum"` / `"an enum"` for `EnumKind::Pure` |
| `crates/sema/src/structs.rs:757` | ``member `{name}` conflicts with variant `{name}` of enum `{T}` `` | ``member `{name}` conflicts with variant `{name}` of union `{T}` `` (`Pure`: ``conflicts with member `{name}` of enum `{T}` ``) |
| `crates/sema/src/enums.rs:79-82` | ``the variant `{}` is declared twice`` / `duplicate variant` | Kept for `Union`; `Pure`: ``the member `{}` is declared twice`` / `duplicate member` |
| `crates/sema/src/assoc.rs:113-114, 171-173, 227` | ``enum `{T}` cannot be called`` / `` `Self` is an enum here`` / `is a struct, not an enum, and has no variant` / `not an enum variant` / ``enum `{T}` is a type, not a value`` | ``union `{T}` cannot be called`` / `` `Self` is a union here`` / `is a struct, not a union or enum, and has no variant` / `not a union variant` / ``union `{T}` is a type, not a value`` (`Pure`: `enum` forms) |
| `crates/sema/src/enums/construct.rs:74, 115-117, 200, 233, 239` | ``unit variant `{path}` takes no arguments`` / ``enum `{T}` cannot be called`` / `an enum is a type, not a function` / ``construct a variant such as `{T}.{V}` `` / ``has no variant `{V}` `` / ``variant `{V}` must be accessed on the type`` / ``cannot access variant field `{f}` directly on enum `{T}` `` | `Union`: `union` + `variant` forms; `Pure`: ``enum member `{path}` takes no arguments``, ``enum `{T}` cannot be called``, ``access a member such as `{T}.{M}` ``, ``has no member `{M}` ``, ``member `{M}` must be accessed on the type`` |
| `crates/sema/src/enums/construct.rs:311, 352-353` | `` `is` cannot test enum variants`` / `` `is` cannot compare enum values`` / `an enum value has no identity` | `` `is` cannot test union variants`` / `` `is` cannot compare union values`` / `a union value has no identity` (`Pure`: `member` / `enum` forms) |
| `crates/sema/src/dunder.rs:176, 179`, `exprs/compare.rs:223-224` | `no equality for enum values` / `no ordering for enum values` / ``derive or implement `Eq` for the enum`` | `no equality for union values` / `no ordering for union values` / ``derive or implement `Eq` for the union`` (`Pure` has built-in `Eq`, so only ordering can fail: `no ordering for enum values`) |
| `crates/sema/src/collections.rs:805` | ``structs and enums with `__lt__` and `__eq__` `` | ``structs, unions and enums with `__lt__` and `__eq__` `` |
| `crates/sema/src/matching/patterns.rs:494-500` | `a type parameter, not an enum` / `not an enum` / ``cannot find enum `{T}` `` / ``a variant pattern is written `Enum.Variant` `` | `a type parameter, not a union or enum` / `not a union or enum` / ``cannot find union or enum `{T}` `` / ``a variant or member pattern is written `Union.Variant` or `Enum.Member` `` |
| `crates/sema/src/generics/enums.rs:769-770`, `traits.rs:689` | ``enum `{display}` cannot be called`` / `an enum is a type, not a function` / `is an enum, not a trait` | ``union `{display}` cannot be called`` / `a union is a type, not a function` / `is a union, not a trait` (`Pure` in `traits.rs`: `is an enum, not a trait`) |
| `crates/sema/src/reflect/mod.rs:48, 203-204`, `meta.rs:131, 134`, `const_build.rs:216` | `compile-time enum reflection is not supported yet` / `` `@field` on an enum requires a payload handle `` / `this is an enum value, not a payload handle` / ``requires a `struct`, `tuple`, or enum variant descriptor`` | `compile-time union/enum reflection is not supported yet` / `` `@field` on a union requires a payload handle `` / `this is a union value, not a payload handle` / ``requires a `struct`, `tuple`, union variant, or enum member descriptor`` |

3. **Transitional diagnostics across PR 1 → PR 2 → PR 3**:
   - **PR 1 → PR 2**: Parsing a top-level `enum Name ...` reports:
     - Error: ``pure `enum` is not supported yet``
     - Help: ``use `union` for tagged sum types; pure `enum` arrives in the follow-up PR``
     Removed when PR 2 lands.
   - **PR 2 → PR 3**: Because PR 3 (backing values) can move off the `B1` critical path, PR 2 already parses `= expr` on pure `enum` members (so `enum Color { Red = 1 }` reports §4.8 #10 directly) and detects `: ...` after `enum Name` (when not a colon-header newline or `: {`) to emit a dedicated transitional diagnostic:
     - Error: ``backing types on `enum` are not supported yet``
     - Help: ``remove `: ...` for a pure-label `enum`; `: int` and `: str` backing types arrive in a follow-up PR``
     When the enum header has already emitted this transitional diagnostic, `sema` suppresses per-member §4.8 #10 errors on that declaration so `enum S: int { A = 1, B = 2 }` reports a single error rather than cascading per member. Additionally, in PR 2 (before PR 3 lands), §4.8 #10, #16, and #17 help texts omit suggestions to declare `: int` / `: str` (suggesting `.ordinal` / `from_name` only); PR 3 restores the `: int` / `: str` help text.

### 4.4 Pure `enum` declarations, backing values, and runtime representation

1. **Declaration constraints**:
   - **Namespace & visibility**: A pure `enum` enters its module's namespace alongside `fn`, `struct`, `union`, `trait`, `const`, and `extern` (`RFC-0005` §4.3 #1). `pub enum` exposes the type and all its members; `pub` on an individual member is rejected (§4.8 #7).
   - **Non-empty**: Must declare at least one member; `enum Empty {}` reports ``an `enum` must declare at least one member``.
   - **Unique member names**: Duplicate member names within the same `enum` are rejected (``the member `{}` is declared twice``).
   - **No payloads**: Writing `Red(int)`, `Rect(w: float)`, `Red()`, or `Red { x: int }` inside `enum` is a compile-time error with help pointing to `union` (§4.8 #4).
   - **No generic parameters**: Writing `enum E<T> { ... }` is a compile-time error with help pointing to `union E<T>` (§4.8 #5).
   - **Reserved keywords**: `Ok`, `Err`, `None`, `True`, and `False` remain hard keywords (`crates/lexer/src/token.rs:310-314`) and cannot be used as member names (identical to `union` variants).
   - **No `is` / `is not` on enum values**: Pure enum values have value semantics with no heap identity. `x is Color.Red` and `c1 is c2` are rejected with help pointing to `==` or `match` (§4.8 #15). `x is None` / `x is not None` on `E | None` works as for every optional type.
   - **Constant expressions**: Consistent with `RFC-0008` §4.3 #1, pure enum member expressions (`Color.Red`) are not constant expressions in v1; admitting them in `const` initializers later is strictly additive (§4.10).

2. **Optional `: int` / `: str` backing values**:
   - **Allowed backing types**: Only `int` (`TypeId::INT`) and `str` (`TypeId::STR`). Any other type (`float`, `bool`, `bytes`, struct, optional, etc.) reports §4.8 #8.
   - **All-or-nothing explicit values**:
     - If `: int` or `: str` is present, **every** member MUST have an explicit `= const_expr` initializer (no implicit auto-increment). Omitting `=` on any member reports §4.8 #9.
     - If no backing type is declared, **no** member may have `= expr`. Writing `Red = 1` without `: int` reports §4.8 #10.
   - **Constant evaluation (`eval_const`), type checking, and member-reference ban**:
     - Each `= expr` is evaluated during `collect_enum_variants` via existing `Checker::eval_const` (`crates/sema/src/consts.rs`). Because `collect_items` evaluates all top-level `const` declarations before `collect_enum_variants` (`crates/sema/src/lib.rs:420-433`), top-level constants in the module, item-imported constants (`import mod.CODE`), and module-qualified constants (`import mod; ... = mod.CODE`, once `modules/qualify.rs:104-120` qualifies `decl.backing` and member values in PR 3) are all available alongside literals, arithmetic, bitwise ops, and string `+` concatenation.
     - Any valid `i64` constant (including negative values, `i64::MIN`, and values above 32 bits) and any UTF-8 `str` constant (including `""`) is permitted.
     - If the evaluated `ConstValue` does not match the declared backing type (e.g., `enum E: int { A = "x" }`, `A = True`, `A = 1.0`), `sema` reports via `Checker::mismatch` (``mismatched types: expected `int`, found `str` ``, matching `collect_const` at `crates/sema/src/lib.rs:567-579`; §4.8 #11).
     - Referencing another member of the same enum (whether bare `A`, `E.A`, or `Self.A`) in a backing initializer is **rejected**: enum members are not constant expressions in v1, so `eval_const` reports a non-constant expression error.
   - **Uniqueness of backing values**: Two members of the same `enum` MUST NOT evaluate to the same `i64` or the same `str`; duplicates report §4.8 #12 (labeling both members, with `: str` values quoted so `""` never renders as empty backticks). Backing values are therefore injective, making `E.from_value(...)` deterministic and unambiguous.
   - **Strong typing (no implicit conversion)**: `E` is never implicitly assignable to or comparable with `int` or `str`. Users read the backing value explicitly with `e.value` and look up a member with `E.from_value(...) -> E | None`.

3. **Runtime representation and layout (Tier 1 reuse, +0 B runtime)**:
   - Whether unbacked, `: int`, or `: str`, every pure `enum` is represented at runtime as its **0-based `i32` declaration-order ordinal** (`0..N-1`), directly reusing `RFC-0008`'s Tier 1 (`EnumLayout::Unit` in `crates/sema/src/types/enums.rs:62-65, 373`):
     - LLVM value: `i32`; WebAssembly value: `i32`; memory slot: 4 bytes, 4-byte aligned.
     - `is_reference == false`, `is_pointer_free == true` (the element buffer of `list<E>` allocates via `ty_alloc_atomic` and is unscanned by Boehm GC, while the list header itself remains GC-allocated via `ty_alloc`, `crates/runtime/src/list.rs:87-97`).
     - `E | None` uses tagged optional `{ i8, i32 }` on LLVM and `[i32, i32]` locals on WebAssembly.
     - **0 heap allocations** per member access or comparison.
     - **0 new HIR nodes**, **0 changes** to `crates/codegen`, `crates/codegen-wasm`, or `crates/runtime`, and **+0 B** in `typhoon_rt.wasm`.
   - Backing values (`i64` or `str`) are stored purely in compile-time metadata (`EnumInfo.backing`) and emitted on demand only when `.value` or `E.from_value(...)` is called (§4.6 #2).

### 4.5 Pure `enum` default capabilities, `@derive`, `impl`, and namespace rules

1. **Built-in `Eq`, `Hash`, and `Repr`**:
   - Every pure `enum` automatically implements `Eq`, `Hash`, and `Repr` without writing `@derive(...)`:
     - **`Eq` (`__eq__`)**: `EnumTag(self) == EnumTag(other)` (compares 0-based `i32` ordinals, identical to `RFC-0008` §4.6 #2 for unit variants). Enables `==` and `!=` on `E` and `E | None` and satisfies `T: Eq` generic bounds.
     - **`Hash` (`__hash__`)**: `mix(HASH_SEED, i64(EnumTag(self)))` (`crates/sema/src/protocols/enums.rs:138-156`). Satisfies `T: Hash` generic bounds; once `RFC-0008` part 5 lands, every pure `enum` works out of the box as a `dict<E, V>` key and `set<E>` element and automatically routes through the zero-callback **`KEY_I32 = 6`** fast path (`RFC-0008` §4.6 #3), because its `Eq` and `Hash` are registered as compiler-derived (not hand-written)!
     - **`Repr` (`__repr__`)**: Renders `EnumName.MemberName` using the bare enum name (`Color.Green`, `Status.Success`, `Method.Get`, matching `RFC-0008` §4.6 #2 and construction syntax). Enables `print(c)`, `f"{c}"`, `str(c)`, container formatting, and `T: Repr` bounds. (For backed enums, `print(Status.Success)` prints `Status.Success`, while `print(Status.Success.value)` prints `200` and `print(Status.Success.name)` prints `Success`.)

2. **Opt-in `Ord`**:
   - `Ord` is **not** implemented by default (most enumerations such as `Color`, `Method`, or `IoErrorKind` are unordered; §2 shows only 5% of payload-free compiler enums need `Ord`).
   - Writing `@derive(Ord)` on a pure `enum` synthesizes `__lt__` comparing **0-based declaration ordinals** (`0 < 1 < ... < N-1`, identical to `RFC-0008` §4.6 #2), regardless of backing values. (Callers who want ordering by `: int` or `: str` backing value write `impl Ord for Status { fn __lt__(self, other: Self) -> bool { self.value < other.value } }`.)
   - Because pure `enum` already implements `Eq`, `@derive(Ord)` succeeds on its own without writing `@derive(Eq, Ord)`.

3. **Redundant `@derive` and forbidden overrides (uniform rule)**:
   - **Redundant `@derive(Eq)`, `@derive(Hash)`, or `@derive(Repr)`**: Rejected at compile time (§4.8 #13). When a single `@derive(...)` lists multiple redundant built-in traits (e.g., `@derive(Eq, Hash, Repr)`), `sema` **coalesces them into one diagnostic**:
     - Error: ``pure `enum` `Color` already implements `Eq`, `Hash`, `Repr` by default``
     - Label: ``redundant in `@derive(...)` ``
     - Help: ``remove `Eq`, `Hash`, `Repr` from `@derive(...)`; only `Ord` needs to be derived on an `enum` ``
     This matches Typhoon's zero-warning policy and existing duplicate-derive rejection (`crates/sema/src/structs.rs:244`).
   - **No hand-written override of built-in `Eq`, `Hash`, or `Repr`**: Writing `impl Eq for E`, `impl Hash for E`, `impl Repr for E`, or inherent `fn __eq__` / `fn __hash__` / `fn __repr__` on a pure `enum` is rejected at compile time (§4.8 #14).
     - *Rationale*: Fixing `Eq` and `Hash` guarantees ordinal equality always agrees with `match` and keeps `dict`/`set` keys on the zero-callback `KEY_I32 = 6` path. Treating `Repr` identically keeps all three built-in traits 100% uniform with `Origin::Derived` conflict handling (`crates/sema/src/structs.rs:766-785`), guarantees `print(e)` always renders canonical `E.Member` debug output (custom display text uses a named method or `.name`/`.value`), and stays conservatively reversible (allowing `impl Repr for E` later would be strictly additive, §6.10).

4. **`impl` blocks and flat reserved namespace**:
   - Inherent `impl E { ... }` and trait `impl Trait for E { ... }` (including `impl Ord for E` and user traits) follow all `RFC-0001` §4.5 and `RFC-0005` §4.5 rules (declaring-module inherent blocks, orphan rule, coherence, `Self.Member` construction/matching, immutable `self`).
   - **Six reserved built-in names**: On every pure `enum` (whether backed or unbacked), the six names **`name`**, **`ordinal`**, **`value`**, **`values`**, **`from_name`**, and **`from_value`** are reserved in the enum's flat namespace:
     - Declaring an enum member with any of these six names reports §4.8 #6.
     - Declaring an inherent method, associated function, or trait method with any of these six names on a pure `enum` reports §4.8 #6 (note: this also means a pure `enum` cannot implement a user trait declaring a method with one of these names; see §5 #6).
     - Reserving `value` and `from_value` even on unbacked pure enums ensures adding `: int` or `: str` later never breaks existing member or method names.
     - On `union`, **none** of these six names are reserved (`union` variants and methods may freely be named `name`, `value`, `values`, etc.).

### 4.6 Pure `enum` built-in members, lazy HIR synthesis, and `match`

1. **Built-in API table** (`E` is a pure `enum`; `B` is its backing type `int` or `str` when declared):

| Access form | Kind | Signature / Type | Availability | Behavior |
|---|---|---|---|---|
| `e.name` | Read-only instance property | `str` | All pure `enum` | Member's declared identifier (`"Green"`). |
| `e.ordinal` | Read-only instance property | `int` | All pure `enum` | 0-based declaration index (`0..N-1`). |
| `e.value` | Read-only instance property | `B` (`int` or `str`) | Backed `enum` only | Member's declared backing constant; unbacked reports §4.8 #16. |
| `E.values()` | Associated function | `() -> list<E>` | All pure `enum` | Returns a **fresh** `list<E>` of all members in declaration order. |
| `E.from_name(name)` | Associated function | `(name: str) -> E \| None` | All pure `enum` | Exact match on member name, else `None`. Positional arg only. |
| `E.from_value(value)` | Associated function | `(value: B) -> E \| None` | Backed `enum` only | Exact match on backing value, else `None`; unbacked reports §4.8 #17. Positional arg only. |

   - **Access discipline**:
     - Built-in properties are read-only: assigning `e.name = ...;` / `e.ordinal = ...;` / `e.value = ...;` is a compile-time error (§4.8 #18).
     - Calling a property as a method (`e.name()`, `e.ordinal()`, `e.value()`) reports `` `name` is a property of enum `Color`, not a method`` with help ``write `c.name` without `()` `` (§4.8 #19).
     - Reading an instance property on the type (`Color.name`) reports ``property `name` must be accessed on a value of enum `Color`, not the type`` (§4.8 #19).
     - Calling an associated function on an instance (`c.values()`, `c.from_name("Red")`, `c.from_value(200)`) reports the existing associated-function-on-instance error (`crates/sema/src/enums/construct.rs:270`).
     - Inside `impl E`, `Self.values()`, `Self.from_name(...)`, and `Self.from_value(...)` work identically to `E.*`.
     - `E.values()` **always allocates a fresh `list<E>`** on each call (never returning a cached singleton), so mutating the returned list (`let xs = Color.values(); xs.append(Color.Red);`) never affects subsequent `Color.values()` calls.

2. **Lazy HIR synthesis (zero new HIR nodes, zero backend/runtime changes)**:
   All six members lower strictly to existing `crates/sema/src/hir.rs` nodes, synthesized lazily on first reference (matching `crates/sema/src/protocols/enums.rs`) so unused helpers emit zero IR/WAT. Helper names below (`ty_builtin_enum_<op>`) are illustrative—actual symbol mangling follows `crates/sema/src/symbols.rs` without colliding with `$` module separators:

| Built-in | Lowering strategy (existing `hir.rs` nodes only) | Complexity & nesting |
|---|---|---|
| `e.ordinal` | Inline `hir::ExprKind::EnumTag(Box::new(lowered_e))` (`TypeId::INT`). No helper function emitted. | O(1), 0 calls |
| `e.name` | Lazy helper `ty_builtin_enum_name` `(self: E) -> str`: `Stmt::Switch` on `EnumTag(Local(0))` with cases `0..N-2` returning `ExprKind::Str(m_i.name)` and `default` returning `ExprKind::Str(m_{N-1}.name)` (for `N == 1`, empty `cases` and `default` returns `m_0.name`). | O(1) `switch` / `br_table` |
| `e.value` | Lazy helper `ty_builtin_enum_value` `(self: E) -> B`: `Stmt::Switch` on `EnumTag(Local(0))` with cases `0..N-2` returning `ExprKind::Int(v_i)` or `ExprKind::Str(v_i)` and `default` returning `v_{N-1}`. | O(1) `switch` / `br_table` |
| `E.values()` | Lazy helper `ty_builtin_enum_values` `() -> list<E>`: `Return(ExprKind::ListNew { elem: E, items: [EnumCtor(id, 0), ..., EnumCtor(id, N-1)] })`. Fresh list whose element buffer is allocated via `ty_alloc_atomic` (`is_pointer_free == true`, unscanned by Boehm; list header uses `ty_alloc`). | O(N), fresh list |
| `E.from_name(name)` | Lazy helper `ty_builtin_enum_from_name` `(name: str) -> E \| None`: flat sequence of `N` `Stmt::If` statements (`if Local(0) == Str(m_i.name) { return OptionalSome(EnumCtor(id, i)); }`), followed by `Return(NoneRef)`. | O(N) compare, **O(1) block nesting depth** |
| `E.from_value(value)` (`: int`) | Lazy helper `ty_builtin_enum_from_value` `(value: int) -> E \| None`: `Stmt::Switch` on `Local(0)` with cases `(v_i, Return(OptionalSome(EnumCtor(id, i))))` for `i in 0..N` and `default: Return(NoneRef)`. | LLVM: `switch i64` (jump table or comparison tree chosen by LLVM). Wasm (`codegen-wasm/src/emit/switch.rs:43-59, 109`): O(1) `br_table` when `max - min <= 2 * N && max - min <= 256` (`RFC-0008` §4.8 #2), otherwise O(N) sequential comparison chain (constant block nesting depth). All `i64` values (including negative values, `i64::MIN`, and `9_000_000_000`) are valid and exact. |
| `E.from_value(value)` (`: str`) | Lazy helper `ty_builtin_enum_from_value` `(value: str) -> E \| None`: flat sequence of `N` `Stmt::If` statements (`if Local(0) == Str(v_i) { return OptionalSome(EnumCtor(id, i)); }`), followed by `Return(NoneRef)`. | O(N) compare, **O(1) block nesting depth** |

   - Because pure enums are Tier 1 (`is_tagged_optional(E | None) == true`), `OptionalSome(EnumCtor(...))` and `NoneRef` match `crates/sema/src/hir.rs:719-739` verbatim.
   - Using flat sequential `if` statements (rather than nested `else if` chains) in `from_name` and `: str` `from_value` guarantees block nesting depth stays 1 even for 60+ member enums on WebAssembly.

3. **Shared `match` engine**:
   - Pure `enum` and `union` share the exact same Maranget exhaustiveness, reachability, witness generation, definite-assignment, and decision-tree lowering engine (`crates/sema/src/matching/`).
   - Supports qualified member patterns (`Color.Red`), `|` alternatives (`Color.Red | Color.Blue => { ... }`), nested patterns (`Ok(Status.Success)`, `(Color.Red, _)`), `match` expressions (`RFC-0015` §4.7), and O(1) `switch` / `br_table` dispatch with zero changes to `crates/sema/src/matching/`.

4. **Standard-library synergy (`IoErrorKind`)**:
   - `crates/runtime/src/io.rs:77-97` already defines `IoErrKind` with explicit integer discriminants `NotFound = 1` through `Other = 6` (dense span 5 ≤ 256). Pure `enum IoErrorKind: int` matches this layout 1:1 (converting runtime codes via `IoErrorKind.from_value(code)` in O(1) `br_table` / `switch`). Consistent with `RFC-0008` §4.5 #4 and `RFC-0017` §4.13, exposing `IoError.kind() -> IoErrorKind` remains separate standard-library follow-up work gated on `@non_exhaustive` and virtual/source module enum export rules.

### 4.7 Revisions to `RFC-0016` (Compile-Time Reflection)

`RFC-0016` PR 3 (enum reflection) has not yet been implemented, so these revisions incur zero rework on PR 3 and require only small updates to PR 1/PR 2's parser/pattern tables (`crates/parser/src/type_patterns.rs:33`, `meta_exprs.rs:14-17, 122, 236-238`, `reflect.rs:408, 418`, `crates/sema/src/reflect/patterns.rs:99, 350`, `qualify_reflect.rs:88-168`):

1. **`const match T` category patterns (`union` vs. `enum`)**:
   - `union` (`TypePatternKind::Union` → `ResolvedTypePat::Union`): matches `Type::Enum(id)` iff `enum_info(id).kind == EnumKind::Union` (excludes pure `enum`, `Result`, and `T | None`).
   - `enum` (`TypePatternKind::Enum` → `ResolvedTypePat::Enum`): matches `Type::Enum(id)` iff `enum_info(id).kind == EnumKind::Pure` (excludes `union`, `Result`, and `T | None`).
   - **Subsumption**: `union` subsumes concrete `union` types and never subsumes concrete pure `enum` types; `enum` subsumes concrete pure `enum` types and never subsumes concrete `union` types. `union` and `enum` are disjoint, so writing both arms in either order is valid and reachable.

2. **Tagged `union` reflection primitives (revised from `RFC-0016`)**:
   - `@variants(T)`: requires `T` to be a `union` (`EnumKind::Union`); passing a pure `enum` reports §4.8 #20 with help suggesting `@members(T)`.
   - `@variant_fields(v)`: unchanged (`v` is an `EnumVariant` descriptor of a `union`).
   - `const match x as v(payload) { ... }`: requires `x` to have a `union` type; passing a pure `enum` reports §4.8 #20.
   - `const build v for f { ... }` and `const build v {}`: unchanged for `EnumVariant` descriptors.
   - **`@union_tag(x)`** (renames `RFC-0016`'s `@enum_tag(x)`): requires `x` to have a `union` type (visibility checked per `RFC-0016` §4.10) and lowers to `hir::ExprKind::EnumTag` (`TypeId::INT`, `0..N-1`). Passing a pure `enum` reports §4.8 #20 with help suggesting `x.ordinal`.

3. **Pure `enum` reflection primitives (`@members(T)` + `const build m {}`)**:
   - **Iterable `@members(T)`**: Valid as the iterable of `const for m in @members(T) { ... }`. Requires `T` to resolve to `Type::Enum(id)` with `EnumKind::Pure` (caller-stack visibility checked per `RFC-0016` §4.10); passing a `union` reports §4.8 #20 with help suggesting `@variants(T)`. Yields `N` `ConstDescriptor::EnumMember { enum_id, member_idx }` descriptors in declaration order `0..N-1`.
   - **Complete `EnumMember` descriptor properties**:

| Property | Kind / Type | Availability | Lowering |
|---|---|---|---|
| `m.name` | `const str` | All pure `enum` | `ConstValue::Str` / `hir::ExprKind::Str` |
| `m.ordinal` | `const int` (`0..N-1`) | All pure `enum` | `ConstValue::Int` / `hir::ExprKind::Int` |
| `m.has_value` | `const bool` | All pure `enum` | `ConstValue::Bool` (`True` iff `: int` or `: str`) |
| `m.value` | `const int` or `const str` | Only when `m.has_value == True` | `ConstValue::Int` / `ConstValue::Str` (error §4.8 #21 if unbacked) |
| `m.ValueType` | Type projection (`int` or `str`) | Type / `const if` type-compare positions, only when `m.has_value == True` | Resolves to `TypeId::INT` or `TypeId::STR` (error §4.8 #21 if unbacked; error if used as runtime value) |

   - **Guarding conditional descriptor properties (normative — `and`/`or` do NOT guard)**:
     - In `crates/sema/src/consts.rs`, `eval_const_bool_op` short-circuits value faults (such as division by zero) on the right operand of `and` / `or`, but **still type-checks the right operand**, so unavailable descriptor properties (`report_unavailable_descriptor_prop` via `self.error` in `crates/sema/src/reflect/descriptors.rs`) are **not suppressed**.
     - Consequently, writing `const if m.has_value and m.ValueType == int` or `const if m.has_value and m.value == 200` on an unbacked pure `enum` fails with §4.8 #21! Callers MUST guard `m.value` and `m.ValueType` using a **nested `const if m.has_value { ... }`** (or an `else const if` chain), as shown in §3.4.
     - The same rule applies in `RFC-0016` part 3 to `v.is_named` guarding `f.name` on tuple vs. named union variants (`const if v.is_named { ... }`, never `v.is_named and ...`). PR 4 adds a `tests/fail/` regression covering this.
   - **Member value construction (`const build m {}`)**:
     - Because Typhoon does not support associated-function calls on generic type parameters (`T.from_name(s)` fails because `Checker::names_type` at `crates/sema/src/assoc.rs:89-96` excludes type parameters), generic decoders such as `json.decode<T>` construct pure enum values via **`const build m {}`**, where `m` is an active `EnumMember` descriptor.
     - Reuses `RFC-0016` §4.2 #2's existing `'const' 'build' IDENT '{' '}'` grammar (zero new syntax; extends `RFC-0016` §4.8 #1) and lowers directly to `hir::ExprKind::EnumCtor { enum_id, variant_idx: m.member_idx, args: [], eval_order: [] }` with type `Type::Enum(enum_id)`.
     - Follows `RFC-0016` §4.2 #2 whole-statement value positioning (`let built: T = const build m {}; return Ok(built);`), symmetric with unit `union` variants (`const build v {}`).
     - Writing `const build m for f { ... }` on an `EnumMember` reports §4.8 #22 (help: ``use `const build m {}` ``).
   - **Integration with existing `RFC-0016` machinery & expansion-budget scaling**:
     - `Qualify::is_descriptor_type_proj` (`crates/sema/src/modules/qualify_reflect.rs:48`) already recognizes any two-segment `m.<Prop>` where `m` is an active descriptor, so `m.ValueType` works without changes to `Qualify` and needs only branches in `resolve_descriptor_type` / `check_descriptor_attr` (`crates/sema/src/reflect/descriptors.rs:160, 215`) and `const_eval.rs` (two sites currently checking `"Type"`).
     - `crates/parser/src/meta_exprs.rs:14-17` replaces `"enum_tag"` with `"union_tag"` in `META_PRIMITIVES` and adds `"members"` to `ITERABLES` (also updating help strings at `:122, 236-238` and `reflect.rs:408, 418`).
     - `const for m in @members(T)` increments `const_unroll_steps` / `program_steps` (`4_096` / `16` / `262_144`), participates in `assigned_names` loop-narrowing pre-scans, and defers safely during definition-time checking (`is_std`, bounded generics, `must_use.recheck`) identically to `@fields(T)` and `@variants(T)`. Under `MAX_CONST_UNROLL_STEPS = 4_096`, `decode_pure_enum` (§3.4) consumes up to ~6 steps per member (~680 members max per function instance), while `encode_into` consumes ~2 steps per member (~2,000 members max).

### 4.8 Diagnostics catalog

1. **Reserved `union` identifier** (parser): ``expected <what>, found `union` `` (e.g., ``expected a variable name, found `union` ``; note: `` `union` is a reserved keyword since RFC-0018; rename the identifier``).
2. **Invalid optional type with `|`** (sema, `check/resolve.rs:64-79`): `` `int | str` is not a valid optional type`` (label: ``only `T | None` is allowed with `|` ``; help: ``use `T | None` for an optional value, or declare a `union` for other sum types``).
3. **Empty `union` / empty `enum`** (parser): ``a `union` must declare at least one variant`` / ``an `enum` must declare at least one member``.
4. **Payload on pure `enum` member** (parser): ``pure `enum` members cannot carry payloads`` (help: ``use `union` for variants with payloads: `union E { ... }` ``).
5. **Generics on pure `enum`** (parser): ``pure `enum` declarations cannot have generic parameters`` (help: ``use `union E<T>` for generic tagged sum types``).
6. **Reserved built-in member name on pure `enum`** (sema): `` `name` is a reserved built-in member of pure `enum` `Color` `` (for any of `name`, `ordinal`, `value`, `values`, `from_name`, `from_value` used as a member name or user/trait method or associated function on a pure `enum`).
7. **Misplaced `pub` on pure `enum` member** (parser): ``members take the visibility of their enum`` (help: ``remove `pub`; every member of a `pub enum` is public``).
8. **Invalid backing type on pure `enum`** (sema): ``invalid backing type `float` for enum `E` `` (help: ``an `enum` backing type must be `int` or `str` ``).
9. **Missing backing value on backed pure `enum`** (sema): ``enum `Status` has backing type `int`, so member `NotFound` must specify a value`` (help: ``write `NotFound = <int>` ``).
10. **Unexpected backing value on unbacked pure `enum`** (sema): ``member `Red` cannot have a value without a backing type`` (help in PR 3: ``declare a backing type such as `enum Color: int` or `enum Color: str` ``; in PR 2 before PR 3 lands: ``remove `= ...` ``).
11. **Backing-value type mismatch / non-constant member reference** (sema): Reuses `Checker::mismatch` (``mismatched types: expected `int`, found `str` ``, matching `collect_const` at `crates/sema/src/lib.rs:567-579`); referencing another member of the same enum (`A`, `E.A`, or `Self.A`) is rejected by `eval_const` as a non-constant expression.
12. **Duplicate backing value** (sema): ``duplicate backing value `200` in enum `Status` `` for `: int`, and quoted ``duplicate backing value `"GET"` in enum `Method` `` (or ``duplicate backing value `""` in enum `E` ``) for `: str` (primary label on the duplicate member, secondary label ``first used by `Success` here``).
13. **Redundant `@derive` on pure `enum`** (sema): Coalesced to one diagnostic per `@derive(...)` attribute: ``pure `enum` `Color` already implements `Eq` by default`` (or ``already implements `Eq`, `Hash`, `Repr` by default``; label: ``redundant in `@derive(...)` ``; help: ``remove `...` from `@derive(...)`; only `Ord` needs to be derived on an `enum` ``).
14. **Forbidden override of built-in trait on pure `enum`** (sema): ``cannot override built-in `Hash` on pure `enum` `Color` `` (same for `Eq` and `Repr`, whether in `impl Trait for Color` or inherent `fn __eq__` / `__hash__` / `__repr__`).
15. **`is` on `union` or `enum`** (sema): `` `is` cannot test union variants; use `match` or `==` `` / `` `is` cannot compare union values`` / `` `is` cannot test enum members; use `match` or `==` `` / `` `is` cannot compare enum values``.
16. **`.value` on unbacked pure `enum`** (sema): ``enum `Color` has no backing type, so `.value` is not available`` (help in PR 3: ``use `.ordinal` for the 0-based index, or declare a backing type such as `enum Color: int` or `enum Color: str` ``; in PR 2 before PR 3 lands: ``use `.ordinal` for the 0-based index``).
17. **`E.from_value` on unbacked pure `enum`** (sema): ``enum `Color` has no backing type, so `Color.from_value` is not available`` (help in PR 3: ``use `Color.from_name(...)` or declare a backing type such as `enum Color: int` or `enum Color: str` ``; in PR 2 before PR 3 lands: ``use `Color.from_name(...)` ``).
18. **Assigning to built-in pure `enum` property** (sema): ``cannot assign to built-in property `name` of enum `Color` `` (label: `built-in enum properties are read-only`).
19. **Misusing built-in property as method or type attribute** (sema): `` `name` is a property of enum `Color`, not a method`` (help: ``write `c.name` without `()` ``) / ``property `name` must be accessed on a value of enum `Color`, not the type``.
20. **Reflection `union`/`enum` kind mismatch** (sema): `` `@variants(...)` requires a `union` type, found `enum` `Color` `` (help: ``use `@members(Color)` for a pure `enum` ``) / `` `@members(...)` requires a pure `enum` type, found `union` `Shape` `` (help: ``use `@variants(Shape)` for a `union` ``) / `` `const match ... as v(payload)` requires a `union` value, found `enum` `Color` `` / `` `@union_tag(...)` requires a `union` value, found `enum` `Color` `` (help: ``use `c.ordinal` on a pure `enum` ``).
21. **Unbacked `m.value` / `m.ValueType` in reflection** (sema): ``pure `enum` `Color` has no backing type, so `m.value` is not available`` (help: ``guard with a nested `const if m.has_value { ... }` (`and` does not guard descriptor properties)``; same for `m.ValueType`).
22. **Invalid `const build` form on `EnumMember`** (sema): ``pure `enum` member `Color.Red` has no payload fields; use `const build m {}` ``.

### 4.9 Internal compiler architecture and 4-PR implementation plan (Path P2)

1. **Surface-only rename strategy (Option L0)**:
   - Internal Rust compiler identifiers (`Type::Enum`, `Nominal::Enum`, `EnumId`, `EnumInfo`, `EnumLayout`, `ast::EnumDecl`, `hir::ExprKind::EnumCtor`/`EnumTag`/`EnumField`) are **preserved** rather than mechanically renamed across ~660 sites in ~110 files, avoiding merge conflicts with in-flight branches and `rustfmt` churn.
   - `ast::EnumDecl` and `types::EnumInfo` gain:
     ```rust
     #[derive(Debug, Clone, Copy, PartialEq, Eq)]
     pub enum EnumKind {
         /// Tagged sum type declared with `union`.
         Union,
         /// Pure enumeration declared with `enum`.
         Pure,
     }

     #[derive(Debug, Clone, PartialEq, Eq)]
     pub enum EnumBacking {
         Int(Vec<i64>),
         Str(Vec<String>),
     }
     ```
   - Both backends (`crates/codegen` and `crates/codegen-wasm`) and `crates/runtime` already handle `EnumLayout::Unit` and require **zero** modifications across PR 1–PR 3.

2. **4-PR implementation sequence (Path P2)**:
   - `RFC-0008` part 4 (generic `enum`, [#140](https://github.com/Kilerd/typhoon/pull/140)) has already merged into `master` (`005763f`), so PR 1 sweeps both non-generic and generic declarations in one mechanical pass (`match` scratch-reuse work is orthogonal).
   - **File-size headroom note (`005763f`)**: Four files touched by PR 1–PR 3 sit near the 1,000-line module-size warning threshold (CI hard limit 1,500 lines for `.rs`): `docs/DESIGN.md` (1,000 lines), `crates/sema/src/modules/qualify.rs` (999 lines), `crates/parser/src/exprs.rs` (979 lines), and `crates/sema/src/types.rs` (979 lines). PR 1–PR 3 should extract helpers or compact existing sections before adding lines to these files.

   - **PR 1 — Pure mechanical `enum` → `union` rename + optional-type terminology (~200–300 non-test Rust lines + tests/docs)**:
     - Add `TokenKind::Union` (`"union"`), `EnumKind`, parser dispatch (including `exprs.rs:628`, `match_stmt.rs:177, 441`) & `union`-identifier migration diagnostic, and PR 1 transitional diagnostic on `enum` (§4.3 #3).
     - Update all user-facing diagnostics from `enum` to `union` (§4.3 #2), update `crates/sema/src/check/resolve.rs:64-79` to optional-type terminology (§4.2 #4), and update reflection placeholder/type-pattern tables (`union =>`, `@union_tag`, `@members` parser recognition, `meta_exprs.rs`, `reflect.rs`).
     - Mechanically rename all existing `.ty` `enum` declarations (both payload-carrying and payload-free) to `union`, update `tests/fail/` expectations and snapshots, update `web/main.js`, `web/index.template.html`, `README.md:182`, `docs/DESIGN.md` (freeing space as needed at 1,000 lines), and add `Partially superseded by RFC-0018` notes to `docs/rfcs/0008-enums-and-match.md` and `docs/rfcs/0016-compile-time-reflection.md`.
     - **Hard verification gate**: Repository-wide grep confirms **zero** remaining mis-worded `"enum"`/`"variant"` user-facing strings; programs with no `enum`/`union` have **0 diff**; every renamed `enum` → `union` program produces **byte-identical** LLVM IR and **byte-identical** user `.wasm`; `typhoon_rt.wasm` is **+0 B**.

   - **PR 2 — Pure `enum` core (~350–500 non-test Rust lines)**:
     - Enable `enum Name { ... }` (`EnumKind::Pure`), parsing `= expr` on members (reporting §4.8 #10 on unbacked members), rejecting payloads, generics, empty bodies, misplaced `pub`, and reserved built-in names (§4.4–§4.5), and emitting the PR 2 → PR 3 transitional diagnostic on `enum Name: ...` while suppressing cascading per-member §4.8 #10 errors (§4.3 #3).
     - Wire default `Eq`, `Hash`, `Repr`, opt-in `@derive(Ord)`, coalesced redundant-derive rejection, built-in override rejection, `impl E` / `impl Trait for E`, and lazy HIR synthesis for `.name`, `.ordinal`, `E.values()`, and `E.from_name(name)` (§4.5–§4.6).
     - Confirm Maranget `match` works identically on pure `enum`; add dual-backend golden tests (native + `wasmtime` + `TYPHOON_GC_STRESS=16,poison`), `tests/fail/` coverage for all diagnostics, `E.values()` fresh-list mutation isolation test, and migrate suitable unit-only tests back from `union` to `enum`. Verify `typhoon_rt.wasm` **+0 B**.

   - **PR 3 — Pure `enum` optional `: int` / `: str` backing values (~200–300 non-test Rust lines; removable from `B1` critical path)**:
     - Enable optional `: type_expr` (with `enum Color: {` diagnostic, §4.2 #2) and backing-value semantics for the `= expr` member initializers already parsed in PR 2, remove PR 2's transitional diagnostic, and update §4.8 #10/#16/#17 help texts.
     - Update `ast::Item::Enum(decl)` in `crates/sema/src/modules/qualify.rs:104-120` (extracting helper if needed to stay under 1,000 lines) to qualify `decl.backing` and every member's `= value` expression so module-qualified constants (`import errs; ... = errs.CODE`) resolve cleanly; add multi-module golden tests for both `import errs.CODE` and `import errs; ... = errs.CODE`.
     - Validate backing type (`int`/`str`), all-or-nothing explicit values, `eval_const` + `Checker::mismatch`, and uniqueness (quoted `: str` duplicates, §4.8 #12).
     - Synthesize lazy HIR for `.value` and `E.from_value(value)` (`Stmt::Switch` for `: int`, flat sequential `if` for `: str`).
     - Add dual-backend golden tests (including 60+ member enum, top-level & cross-module `const` backing expressions, negative/`i64::MIN`/large sparse ints, empty & UTF-8 strings) and `tests/fail/` cases. Verify `typhoon_rt.wasm` **+0 B**.

   - **PR 4 / Coordinated integration (`RFC-0008` part 5 & `RFC-0016` part 3)**:
     - **`RFC-0008` part 5 (`dict`/`set` keys)**: Pure `enum` automatically qualifies via built-in `Eq` + `Hash` and hits `KEY_I32 = 6` with zero extra special-casing; add pure `enum` `dict`/`set` key tests alongside `union` key tests.
     - **`RFC-0016` part 3 (`union` & `enum` reflection)**: Implement `union =>` (`@variants`, `@variant_fields`, `const match x as v(payload)`, `const build v`, `@union_tag`) and `enum =>` (`@members`, `m.name`/`m.ordinal`/`m.has_value`/`m.value`/`m.ValueType`, `const build m {}`), update `qualify_reflect.rs`'s `None` branch for `const build d {}`, add `tests/fail/` regressions for unguarded `const if m.has_value and m.ValueType == int` and `v.is_named and ...` (§4.7 #3), plus the 100% `std` deferred-arm coverage test and dual-backend `encode`/`decode` golden tests.

### 4.10 Non-goals and future possibilities

**Explicit non-goals (out of scope for this RFC)**:
1. **Java-style enum member fields and constructors** (`enum Planet { Earth(5.97, 6.37) }`): Looks syntactically identical to `union` tuple variants, exceeds `consts.rs` scalar evaluation, and is already cleanly expressed with `impl Planet` + `match`.
2. **Implicit `E` ↔ `int` / `str` conversions**: Breaks strong typing; use `.value` and `E.from_value(...)`.
3. **C-style implicit auto-incrementing backing values** (`enum E: int { A = 1, B }`): Explicit values prevent silent renumbering when members are reordered or inserted.
4. **Generic pure `enum`** (`enum E<T>`): Pure enums carry no payload; generic tagged sum types use `union E<T>`.
5. **`x is Color.Red`**: Rejected in v1; use `==` or `match`.
6. **Pure `enum` members in `const` initializers**: Deferred to a future additive RFC.
7. **`@non_exhaustive` and `IoErrorKind`**: Deferred to follow-up library/RFC work (`RFC-0008` §4.5 #4).
8. **Anonymous union types (`int | str`)**: Rejected; `|` remains optional-only `T | None`.
9. **Internal Rust `Enum*` → `Union*` identifier rename**: Deferred to keep diffs focused and conflict-free.

**Future possibilities (strictly additive)**:
- Allowing pure `enum` members as compile-time constants in `const` initializers and struct field defaults.
- Adding `@non_exhaustive` and exposing `std.io.IoErrorKind: int` once virtual/source enum export rules are finalized.
- Allowing `impl Repr for E` to override default `Repr` on a pure `enum` if compelling use cases emerge.
- Allowing keywords after `.` (`s.union(t)`) or set operators (`a | b`) if set algebra is later added to `set<T>`.

## 5. Drawbacks

1. **Two sum-like declaration keywords (`union` and `enum`)**: Users must choose between `enum` (closed constants with built-in utilities) and `union` (tagged data with payloads or generics). While this mirrors Zig (`enum` vs. `union(enum)`) and Kotlin/Java (`enum` vs. `sealed`), developers coming from C, C++, or Rust may initially associate `union` with untagged, unsafe overlapping memory until documentation and examples clarify that Typhoon's `union` is always safe and tagged.
2. **`union` cannot be used as an identifier or method name**: Because `union` is a hard keyword, `s.union(t)` cannot be added later without either choosing another name/operator (`a | b`) or relaxing `.` member parsing for keywords.
3. **Internal Rust naming divergence**: Keeping `Type::Enum`, `EnumId`, and `EnumInfo` with `EnumKind::{Union, Pure}` means compiler contributors must distinguish internal `EnumInfo` from surface `union` vs. `enum` until an optional cleanup PR runs.
4. **Explicit values required on every backed member**: Large `: int` enums cannot rely on C-style implicit `A = 1, B, C` incrementing (though `E.ordinal` already provides automatic `0..N-1` numbering for unbacked enums).
5. **Brief transitional states between PR 1, PR 2, and PR 3**: On `master` after PR 1 merges and before PR 2 merges, `enum` temporarily produces a transitional diagnostic; between PR 2 and PR 3, `enum Name: ...` temporarily produces a transitional diagnostic.
6. **Reserved built-in member names block matching trait methods**: Because `name`, `ordinal`, `value`, `values`, `from_name`, and `from_value` are reserved in every pure `enum`'s flat namespace (§4.5 #4), a pure `enum` cannot implement a user trait that declares a method with one of those names (for example, `trait Named { fn name(self) -> str; }`).

## 6. Alternatives

### 6.1 `union` keyword: hard vs. contextual (Decision 1)

- **Option K1 (Chosen): Hard keyword `TokenKind::Union`.** Consistent with every declaration keyword (`fn`, `struct`, `enum`, `impl`, `trait`, `extern`) and `token.rs:76-78`'s day-one reservation policy; zero parser lookahead complexity; cleanest diagnostics and syntax highlighting; zero collisions in the 923-file `.ty` corpus (`set.union` does not exist).
- **Option K2: Contextual keyword.** Preserves `s.union(t)` forever, matching Rust's compatibility-driven `union`, at the cost of ~30–40 lines of parser lookahead across 6 dispatch sites, banning types named `union` in `sema` (to avoid `const match T { union => }` ambiguity), and imprecise syntax highlighting.
- **Option K3: Hard keyword + allow keywords after `.`.** Affects every keyword (`x.match`, `x.in`) and requires a separate grammar RFC.

### 6.2 `T | None` terminology (Decision 2)

- **Option O1 (Chosen): Rename `T | None` to "optional type" across all diagnostics and docs.** Eliminates overloading "union" between `union Shape` and `int | None`.
- **Option O2: Keep calling `T | None` a "union".** Confuses users whenever diagnostics say "the only union is `T | None`" alongside `union Shape`.

### 6.3 Payload-free `union` declarations (Decision 3)

- **Option U1 (Chosen): Permit payload-free `union` (`union Dir { North, South }`).** Keeps PR 1 100% mechanical so every existing `enum` test compiles to byte-identical IR/WAT after keyword substitution; avoids arbitrary errors when a developer temporarily comments out a variant's payload during prototyping.
- **Option U2: Reject payload-free `union` and force `enum`.** Forces PR 1 and PR 2 to merge together, breaking byte-identical rename verification.

### 6.4 Pure `enum` backing values (Decision 4)

- **Option A1 (Chosen): Pure labels by default; optional `: int` / `: str` fixed backing values, specified together and shipped in PR 2 + PR 3.** Covers Python's `Enum` / `IntEnum` / `StrEnum` and directly addresses the compiler's 32 enum-to-string tables and `IoErrKind` integer codes, while keeping PR 3 off the `B1` critical path.
- **Option A3: Pure labels only.** Smaller initial scope, but forces a second RFC and syntax revision as soon as `IoErrorKind` or AST token tables need backing values.
- **Option A2: Java-style member fields + constructors (`Earth(5.97, 6.37)`).** Syntactically indistinguishable from `union` tuple variants, unsupported by scalar `consts.rs`, and redundant with `impl` + `match`.

### 6.5 Pure `enum` default capabilities (Decision 5)

- **Option D1 (Chosen): Built-in `Eq`, `Hash`, `Repr`; opt-in `@derive(Ord)`.** Matches Python/Java ergonomics and empirical compiler data (91% `PartialEq`/`Debug`, 5% `Ord`), while keeping `union` explicit `@derive` (only 42% `PartialEq`).
- **Option D2: Require explicit `@derive(Eq, Hash, Repr)` on pure `enum`.** Forces repetitive boilerplate on nearly every pure enumeration.

### 6.6 Pure `enum` built-in members (Decision 6)

- **Option M1 (Chosen): Properties `.name`/`.ordinal`/`.value` + associated functions `values()`/`from_name()`/`from_value()`.** Matches Python's `.name`/`.value` ergonomics and Typhoon's existing associated-function style (`Type.fn(...)`), all synthesized lazily into existing HIR with +0 B runtime cost.
- **Option M2: `.name` and `.ordinal` only.** Forces manual `match` boilerplate for iteration and reverse lookup.
- **Option M3: Java-style methods `e.name()`, `e.ordinal()`.** Adds noisy `()` for constant-time read-only attributes.

### 6.7 Reflection naming and pure `enum` construction (Decision 7)

- **Option R1 (Chosen): Split `union =>` / `enum =>`, rename `@enum_tag` → `@union_tag`, add `@members(T)` + `const build m {}` + `m.ValueType`.** Keeps reflection terms 1:1 with surface keywords (`union` has variants, `enum` has members), reuses `const build <desc> {}` with zero new grammar, and lets generic `encode`/`decode` handle unbacked, `: int`, and `: str` pure enums cleanly (§3.4).
- **Option R2: Share `@variants` for both `union` and `enum`, rename `@enum_tag` → `@tag`.** Saves ~60–120 lines in PR 3, but re-conflates pure enum members with union variants.
- **Option R3: `m.instance` property instead of `const build m {}`.** Saves a `let` binding in `return Ok(m.instance);`, but breaks `RFC-0016`'s uniform rule that descriptor properties yield compile-time metadata/constants while `const build` constructs nominal values.

### 6.8 Internal rename depth (Decision 8)

- **Option L0 (Chosen): Surface-only rename with `EnumKind::{Union, Pure}`.** ~200–300 non-test Rust lines, 0 backend lines, minimal rebase conflict risk.
- **Option L1: Rename ~660 internal `Enum*` Rust identifiers across ~110 files.** Pure churn that conflicts with every open branch and risks pushing functions past `rustfmt` size limits.
- **Option L2: Separate `Type::PureEnum` variant.** Duplicates ~57 `Type::Enum` match arms across 28 files plus both backends for zero behavioral gain.

### 6.9 RFC structure and migration path (Decisions 9–10)

- **New `RFC-0018` + Path P2 (Chosen)**: Preserves `RFC-0008` and `RFC-0016` as historical accepted records; [#140](https://github.com/Kilerd/typhoon/pull/140) has already merged cleanly with zero rework, allowing PR 1 to perform a single repository-wide mechanical rename before PR 2, PR 3, `RFC-0008` PR 5, and `RFC-0016` PR 3 proceed in parallel (estimated +1.5 days on the `B1` critical path).
- **Path P1** (rename before [#140](https://github.com/Kilerd/typhoon/pull/140) merged): Slower (~+2 days on `B1`) and would have forced an extra rebase/re-review pass on [#140](https://github.com/Kilerd/typhoon/pull/140).
- **Path P3** (port [#140](https://github.com/Kilerd/typhoon/pull/140) after pure `enum`): ~+5 days on `B1` with heavy conflicts across ~8 `sema` files.

### 6.10 Supporting fixed choices

- **Rejecting redundant `@derive(Eq | Hash | Repr)` on pure `enum` (coalesced per attribute) vs. idempotent acceptance**: Rejecting matches Typhoon's zero-warning policy and existing duplicate-derive error (`crates/sema/src/structs.rs:244`), keeping pure `enum` declarations free of stale `union` boilerplate while emitting at most one diagnostic per `@derive(...)`.
- **Forbidding `Repr` override on pure `enum` in v1 vs. allowing `impl Repr for E`**: Keeping `Eq`, `Hash`, and `Repr` uniform avoids precedence complexity in `structs.rs`, keeps `print(e)` canonical (`E.Member`), and remains conservatively reversible (allowing `impl Repr for E` later is purely additive).
- **Reserving all six built-in names (`name`, `ordinal`, `value`, `values`, `from_name`, `from_value`) on every pure `enum`**: Prevents breaking member/method names if a backing type `: int` / `: str` is added later.
- **`m.ValueType` vs. `m.Type` on `EnumMember`**: `m.ValueType` unambiguously denotes the backing type (`int` or `str`) rather than the enum type `T` itself, directly pairing with `m.has_value` and `m.value`.

## 7. Unresolved questions

All questions below—along with the 10 high-level design directions (`K1`, `O1`, `U1`, `A1`, `D1`, `M1`, `R1`, `L0`, new `RFC-0018`, Path `P2`)—were resolved on 2026-12-22 (see §8; trade-offs in §6):

1. **Redundant `@derive(Eq | Hash | Repr)` on pure `enum` (§4.5 #3, §6.10)**: Compile-time error, coalesced to one diagnostic per `@derive(...)` attribute (recommended; relaxing later is purely additive).
2. **Built-in `Repr` override on pure `enum` (§4.5 #3, §6.10)**: Forbid `impl Repr for E` in v1 uniformly with `Eq`/`Hash` (recommended; relaxing later is purely additive).
3. **Pure `enum` reflection construction primitive & backing-type projection (§4.7 #3, §6.7)**: `const build m {}` + `m.ValueType` with explicit nested-`const if` guarding rule (revising `RFC-0016` §4.8 #1 and §4.14; zero new grammar).

**To verify during implementation.** The implementation PRs (§4.9) must empirically measure and report the following items; any finding contradicting this RFC reopens the corresponding detail:

1. **PR 1 byte-identical IR/WAT & grep-zero gate**: Verify via repository-wide grep that zero mis-worded `"enum"`/`"variant"` user-facing strings remain; verify that programs without `enum`/`union` have 0 diff, and that every existing `enum` program mechanically renamed to `union` compiles to byte-identical LLVM IR and byte-identical user `.wasm`.
2. **`typhoon_rt.wasm` +0 B invariant**: Verify before/after byte size, export table, and function bodies of `typhoon_rt.wasm` remain **+0 B** (byte-identical) across PR 1, PR 2, and PR 3.
3. **`E.values()` fresh-list isolation**: Verify on both native LLVM and WebAssembly (`wasmtime`) that mutating the `list<E>` returned by `E.values()` (`.append()`, `.pop()`, `.clear()`) does not affect subsequent `E.values()` calls.
4. **Large pure `enum` (60+ members) scale and GC safety**: Measure compile time, Wasm local count, and block nesting depth for `E.name`, `E.value`, `E.values()`, `E.from_name()`, and `E.from_value()` (both dense/sparse `: int` including negative/`i64::MIN`/large values, and `: str`) on a 60+ member pure `enum`, and run native golden tests under `TYPHOON_GC_STRESS=16,poison`.
5. **CI regressions and compile-time budget**: Confirm `bench/compile_time.py --check`, `deps::check_binary_deps`, module-size headroom, and `0 ignored` golden test summary on both Linux and macOS CI across every PR.

## 8. Decision record

| Field | Value |
|---|---|
| **Date** | 2026-12-22 |
| **Status** | Accepted |
| **Outcome** | Accepted with all 10 core design decisions and all three §7 supporting rules: (1) hard keyword `TokenKind::Union` for tagged sum types (`K1`, §6.1); (2) unify `T \| None` terminology as "optional type" across all diagnostics, snapshots, and documentation (`O1`, §6.2); (3) allow payload-free `union` declarations so PR 1 is 100% mechanical (`U1`, §6.3); (4) pure `enum` supports pure labels plus optional `: int` / `: str` fixed backing values, specified together and shipped across PR 2 and PR 3 (`A1`, §6.4); (5) pure `enum` provides built-in `Eq`, `Hash`, and `Repr`, with opt-in `@derive(Ord)` (`D1`, §6.5); (6) built-in read-only properties `.name`, `.ordinal`, `.value` and associated functions `values()`, `from_name()`, `from_value()` lazily synthesized into existing HIR with +0 B runtime cost (`M1`, §6.6); (7) compile-time reflection splits `const match T` into `union =>` and `enum =>`, renames `@enum_tag` to `@union_tag`, and adds `@members(T)` with `m.ValueType` and `const build m {}` (`R1`, §6.7); (8) surface-only internal rename via `EnumKind::{Union, Pure}` and `backing: Option<EnumBacking>` (`L0`, §6.8); (9) standalone `RFC-0018` preserving `RFC-0008` and `RFC-0016` as historical records; (10) 4-PR rollout under Path `P2` on top of `master` (`005763f`, with [#140](https://github.com/Kilerd/typhoon/pull/140) already merged, §6.9). Finalized §7 details: (a) redundant `@derive(Eq \| Hash \| Repr)` on a pure `enum` is a compile-time error, coalesced to one diagnostic per `@derive(...)` attribute; (b) built-in `Eq`, `Hash`, and `Repr` cannot be overridden in v1 (relaxing `impl Repr for E` later is purely additive); (c) pure `enum` reflection uses `const build m {}` + `m.ValueType` (revising `RFC-0016` §4.8 #1 and §4.14) and requires nested `const if` guards rather than short-circuit `and`/`or`. |
| **Decision rationale** | Approved by the maintainer on 2026-12-22. Separating `union` (tagged sum types) from pure `enum` aligns Typhoon's ergonomics with Python/Java enumerations while preserving Rust-level strong typing, exhaustive Maranget `match`, and three-tier layout at zero backend or runtime cost (`typhoon_rt.wasm` +0 B). The empirical checks under *To verify during implementation* in §7 remain open for PR 1–PR 4 to report; any finding contradicting this RFC reopens the corresponding detail. |
