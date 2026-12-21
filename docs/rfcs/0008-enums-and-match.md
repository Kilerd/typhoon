# RFC-0008: Enums and Pattern Matching

- **RFC Number**: 0008
- **Title**: Enums and Pattern Matching
- **Status**: Accepted
- **Start Date**: 2026-12-13
- **Decision Date**: 2026-12-13
- **Depends on**: RFC-0001 (Accepted, [#55](https://github.com/Kilerd/typhoon/pull/55)), RFC-0002 (Accepted, [#54](https://github.com/Kilerd/typhoon/pull/54)), RFC-0003 (Accepted, [#57](https://github.com/Kilerd/typhoon/pull/57)), RFC-0004 (Accepted, [#59](https://github.com/Kilerd/typhoon/pull/59)), RFC-0005 (Accepted, [#60](https://github.com/Kilerd/typhoon/pull/60))
- **Related**: RFC-0006 (Standard Library I/O, Accepted, [#69](https://github.com/Kilerd/typhoon/pull/69)), whose `IoError` stores an internal kind intended to expose an enum once enums exist (`RFC-0006` §4.5 #6; this RFC §4.5 #4)
- **Implementation Order**: After RFC-0001–RFC-0005 (all implemented); independent of RFC-0006 and RFC-0007 at the compiler level (scheduled in milestone `B1` of `docs/DESIGN.md` §8; `IoError.kind()` in this RFC §4.5 #4 is a standard-library follow-up once both RFC-0006 and this RFC are implemented)
- **Tracking**: [#72](https://github.com/Kilerd/typhoon/pull/72)

## 1. Summary

This RFC adds algebraic data types (`enum`) and exhaustive statement-level pattern matching (`match`) to Typhoon:

1. **Algebraic `enum` declarations**: `enum` becomes a reserved keyword. A single `enum` block can combine unit variants (`Red`), positional tuple variants (`Lit(int)`), and parenthesized named-field variants (`Bin(op: BinOp, lhs: Expr, rhs: Expr)`), separated by newlines or commas. Enums support generics (`enum Either<L, R>`), `impl` blocks (inherent and trait), `pub` visibility, and direct self- or mutual recursion without manual `Box<T>` wrappers.
2. **Always-qualified variant access**: Variants are always written through their enum type (`Color.Red`, `Expr.Bin(op=..., lhs=..., rhs=...)`, `Self.Variant` inside `impl`, and `ast.BinOp.Add` across modules). Bare variant names are never imported into scope, preventing collisions between enums and ensuring bare identifiers in patterns never silently match variants; pattern bindings that would shadow a visible `const` are rejected at compile time.
3. **Statement-level exhaustive `match`**: `match expr { Pat => { ... } }` matches enums, `T | None`, `Result<T, E>`, tuples, and `int`, `bool`, and `str` literals, supporting wildcards (`_`), block-scoped `[mut]` bindings, nested patterns, partial named-field matching (`V(a=p, ..)`), and binding-free `|` alternatives. A single Maranget usefulness matrix checks exhaustiveness, reachability, and optional-binding narrowing: missing cases and unreachable arms are both compile-time errors. Definite initialization joins across non-diverging arms (`RFC-0003`).
4. **Coexistence with `T | None` and `Result<T, E>`, plus `@derive` and map keys**: Built-in `T | None` and `Result<T, E>` keep their existing representations, `?` propagation, and `is` narrowing unchanged, while `match` consumes both natively (`None` / `v` and `Ok(p)` / `Err(p)`). `@derive(Eq, Ord, Hash, Repr)` extends to `enum`, and enums implementing `Hash` and `Eq` work as `dict` keys and `set` elements with target-exact key slot layouts.
5. **Three-tier automatic layout with dual-backend parity**: A single target-independent rule assigns every `enum`—once and permanently during `sema`—to Tier 1 (unit-only `i32`, 0 allocations), Tier 2 (non-recursive ≤ 32 B slot-merged inline aggregate, 0 wrapper allocations, zero bit-reinterpretation), or Tier 3 (value-recursive or > 32 B heap pointer, with zero-per-construction singletons for unit variants—a read-only constant on LLVM, initialized once at startup on WebAssembly—and per-variant-sized allocations for payload variants). Native LLVM (`switch`) and WebAssembly (`br_table`) produce identical observable results, and programs that use neither `enum` nor `match` compile to byte-identical LLVM IR and user WebAssembly modules.

Design options are compared in §6; the questions left for review are in §7.

## 2. Motivation

`docs/DESIGN.md` §9 #7 leaves the syntax and semantics of `enum` and `match` to this RFC. Today, `match` and `case` are reserved keywords that fail at parse time with `` `match` is not supported yet ``, while `enum` is not yet a keyword at all. Programs that need tagged alternatives—such as lexer tokens, AST and HIR nodes, interned compiler types, JSON values, protocol messages, or structured error kinds—must currently simulate them with integer tag constants and optional fields on a `struct`. That workaround wastes memory on inactive fields, loses compile-time exhaustiveness checking, invites runtime `panic`s when reading the wrong field, and turns every dispatch into a chain of `if` / `else if` checks.

Two concrete goals motivate designing `enum` and `match` now:

- **Self-hosting the Typhoon compiler (`B1`–`B5`)**: A compiler written in Typhoon relies heavily on sum types—unit tags, single- and multi-field variants, deeply recursive AST/HIR trees, and interned value types stored as `dict<Type, int>` keys—dispatched across hundreds of `match` sites.
- **Structured data and standard-library APIs**: JSON values (`Null`, `Bool(bool)`, `Num(float)`, `Str(str)`, `Arr(list<Json>)`, `Obj(dict<str, Json>)`) and structured error classification (`IoError.kind() -> IoErrorKind`, anticipated by `RFC-0006` §4.5 #6) need ergonomic, zero-boilerplate sum types and exhaustive matching.

| Goal | Requirement on `enum` and `match` |
|---|---|
| Python-like readability | Clean, brace-delimited `enum` and `match` blocks; named payloads use `(...)` matching `struct` construction; no manual `Box<T>` for recursive trees; `match` handles `T \| None` without a synthetic `Some`. |
| Rust-like strong typing | Exhaustiveness and unreachable arms checked statically at compile time; strong typed payloads; `@derive(Eq, Ord, Hash, Repr)` and checked generics work identically to `struct`. |
| `struct`, not `class` | Enums are closed tagged data with separate `impl` blocks, zero inheritance, and no vtables. |
| Compiled, single binary, fast builds | Bounded-lookahead grammar preserving `RFC-0002` §4.4 #1's `LL(1)` control-flow headers; linear-time front-end parsing; fast Maranget matrix checks; zero diff on user IR and user wasm for programs that do not use `enum` or `match`. |
| Performance close to Go | O(1) tag dispatch via `switch` / `br_table`; zero heap wrapper allocations for unit enums and small inline sum types (`TokenKind`, `Type`, `Json`); pointer-free variants skip GC scanning. |
| Two backends, one behavior | Identical tier selection, `Repr` output, `Ord` ordering, `Hash` values, and runtime behavior on native LLVM and WebAssembly. |

## 3. Guide-level explanation

All examples use the accepted syntax of `RFC-0001`–`RFC-0007`; only `enum`, `match`, `=>`, and `..` are new. Each subsection is a self-contained program (or multi-file program where filenames are shown), followed by its expected standard output.

### 3.1 Unit enums, payload shapes, and matching

An `enum` can declare unit variants, positional tuple variants, and named-field variants in the same block, separated by newlines or commas. Every variant is constructed and matched through its enum name, and `impl` blocks can add methods and associated functions using `Self`:

```typhoon
@derive(Eq, Repr)
enum Shape {
    Point
    Circle(float)
    Rect(w: float, h: float)
}

impl Shape {
    fn square(side: float) -> Self {
        return Self.Rect(w=side, h=side)
    }

    fn area(self) -> float {
        let out: float
        match self {
            Shape.Point => { out = 0.0 }
            Shape.Circle(r) => { out = 3.14159 * r * r }
            Shape.Rect(w=w, h=h) => { out = w * h }
        }
        return out
    }
}

fn main() {
    let shapes = [Shape.Point, Shape.Circle(2.0), Shape.square(3.0)]
    for s in shapes {
        print(f"{s} -> {s.area():.2f}")
    }
    print(Shape.square(3.0) == Shape.Rect(w=3.0, h=3.0))
}
```

Expected output:

```text
Shape.Point -> 0.00
Shape.Circle(2.0) -> 12.57
Shape.Rect(w=3.0, h=3.0) -> 9.00
True
```

Because `match` is exhaustive, the compiler knows `out` is initialized on every path before `return out` (`RFC-0003` §4.4). Single-statement arm bodies fit cleanly on one line; multi-statement arms span multiple lines inside `{ ... }`.

### 3.2 Recursive and generic enums

Recursive enums reference themselves directly with no `Box<T>` wrapper; the compiler detects value cycles and automatically places recursive enums on the GC heap. Nested patterns, `|` alternatives (without bindings), and partial named matching with `..` make tree traversals concise:

```typhoon
@derive(Eq, Repr)
enum BinOp { Add, Sub, Mul }

@derive(Eq, Repr)
enum Expr {
    Int(int)
    Neg(Expr)
    Bin(op: BinOp, lhs: Expr, rhs: Expr)
}

fn is_additive(op: BinOp) -> bool {
    match op {
        BinOp.Add | BinOp.Sub => { return True }
        BinOp.Mul => { return False }
    }
}

fn eval(e: Expr) -> int {
    match e {
        Expr.Int(n) => { return n }
        Expr.Neg(Expr.Int(n)) => { return -n }
        Expr.Neg(inner) => { return -eval(inner) }
        Expr.Bin(op=BinOp.Add, lhs=a, rhs=b) => { return eval(a) + eval(b) }
        Expr.Bin(op=BinOp.Sub, lhs=a, rhs=b) => { return eval(a) - eval(b) }
        Expr.Bin(op=BinOp.Mul, lhs=a, rhs=b) => { return eval(a) * eval(b) }
    }
}

fn left_leaf(e: Expr) -> int | None {
    match e {
        Expr.Bin(lhs=Expr.Int(n), ..) => { return n }
        _ => { return None }
    }
}

@derive(Eq, Repr)
enum Either<L, R> {
    Left(L)
    Right(R)
}

impl<L, R> Either<L, R> {
    fn is_left(self) -> bool {
        match self {
            Self.Left(_) => { return True }
            Self.Right(_) => { return False }
        }
    }
}

fn parse_tag(s: str) -> Either<int, str> {
    let n = int.parse(s)
    if n is Ok {
        return Either.Left(n)          # `R = str` inferred from return type
    }
    return Either.Right(s)             # `L = int` inferred from return type
}

fn main() {
    let tree = Expr.Bin(
        op=BinOp.Mul,
        lhs=Expr.Int(3),
        rhs=Expr.Bin(op=BinOp.Add, lhs=Expr.Int(4), rhs=Expr.Neg(Expr.Int(2))),
    )
    print(eval(tree), left_leaf(tree), is_additive(BinOp.Sub))
    let a = parse_tag("42")
    let b: Either<int, str> = Either.Right("ok")
    let c = Either<int, str>.Left(7)
    print(a, a.is_left(), b, c)
}
```

Expected output:

```text
6 3 True
Either.Left(42) True Either.Right("ok") Either.Left(7)
```

### 3.3 Matching `T | None`, `Result<T, E>`, tuples, and literals

`match` consumes built-in `T | None` and `Result<T, E>` directly alongside tuples and `int`, `bool`, and `str` literals. On a `T | None` position, a variable binding is narrowed to `T` whenever earlier arms have already covered `None` (otherwise its type stays `T | None`, §4.4 #2). Pattern bindings are immutable by default and accept `mut` when an arm needs to update the bound local (`RFC-0003`):

```typhoon
fn route(method: str, path: str) -> str {
    match (method, path) {
        ("GET", "/healthz") => { return "200 ok" }
        ("GET", "/") => { return "200 index" }
        ("POST", p) => { return f"201 created {p}" }
        _ => { return "404 not found" }
    }
}

fn describe_parse(raw: str | None) -> str {
    match raw {
        None => { return "missing" }
        text => {                      # `None` is already covered, so `text: str`
            match int.parse(text) {
                Ok(0) => { return "zero" }
                Ok(mut n) => {
                    if n < 0 { n = -n }
                    return f"abs={n}"
                }
                Err(msg) => { return f"err={msg}" }
            }
        }
    }
}

fn main() {
    print(route("GET", "/healthz"))
    print(route("POST", "/items"))
    print(route("DELETE", "/items"))
    print(describe_parse(None))
    print(describe_parse("0"))
    print(describe_parse("-15"))
    print(describe_parse("abc"))
}
```

Expected output:

```text
200 ok
201 created /items
404 not found
missing
zero
abs=15
err=invalid digit
```

### 3.4 Modules, `pub`, `@derive`, and `dict` / `set` keys

A `pub enum` exposes the type and every variant. Across modules, variants are accessed through the module alias (`types.TypeKey.Pair(1, 2)`) or after an item import (`import types.TypeKey`). Deriving `Eq`, `Ord`, `Hash`, and `Repr` lets enums be sorted and used directly as `dict` keys and `set` elements:

```typhoon
# types.ty
@derive(Eq, Ord, Hash, Repr)
pub enum TypeKey {
    Int
    Str
    List(int)
    Pair(int, int)
}
```

```typhoon
# main.ty
import types
import types.TypeKey

fn main() {
    let intern: dict<TypeKey, int> = {}
    let keys = [
        types.TypeKey.Pair(1, 2),
        TypeKey.Int,
        TypeKey.List(1),
        TypeKey.Int,
    ]
    for k in keys {
        if k not in intern {
            intern[k] = len(intern)
        }
    }
    print(len(intern), intern[TypeKey.List(1)])
    print(sorted([TypeKey.Pair(1, 2), TypeKey.List(1), TypeKey.Int]))
}
```

Expected output:

```text
3 2
[TypeKey.Int, TypeKey.List(1), TypeKey.Pair(1, 2)]
```

### 3.5 What the compiler rejects

Every error below is caught at compile time:

```typhoon
const LIMIT: int = 10

enum Color { Red, Green, Blue }

fn bad_examples(c: Color, code: int, x: float) {
    # 1. Missing arm -> error: non-exhaustive match (missing pattern: `Color.Blue`)
    match c {
        Color.Red => { print("r") }
        Color.Green => { print("g") }
    }

    # 2. Forgotten `Color.` prefix binds a variable `Red` that catches everything,
    #    making the next arm an error (with a hint suggesting `Color.Red`):
    match c {
        Red => { print("r") }
        Color.Green => { print("g") }    # error: unreachable match arm
    }

    # 3. Bare identifier matching a visible `const` -> error: pattern binding `LIMIT` shadows constant `LIMIT`
    # match code { LIMIT => { print("hit") } _ => {} }

    # 4. `case` syntax -> error: `case` is not used in `match`
    # match c { case Color.Red { ... } }

    # 5. Float literals are forbidden in patterns -> error: floating-point literals cannot be used in patterns
    # match x { 0.0 => { print("zero") } _ => {} }

    # 6. `match` is a statement, not an expression
    # let n = match c { Color.Red => { 1 } _ => { 0 } }
}
```

## 4. Reference-level design

> This section specifies the **recommended** option for each design axis in §6–§7. Each rule is stated once.

### 4.1 Lexical changes, grammar, and AST

1. **Tokens (`crates/lexer`)**:
   - **New keyword `TokenKind::Enum` (`"enum"`)**: Previously `enum` was lexed as `TokenKind::Ident("enum")` (at top level it fell through to `top-level statements are not allowed`). Scanning the entire existing repository `.ty` corpus confirms zero occurrences of `enum`, `match`, or `case` as identifiers.
     - *Impact and migration diagnostic*: Any external program that uses `enum` as a variable, parameter, field, function, struct, or module name (`enum.ty`, `RFC-0005` §4.2 #2) becomes a syntax error. Because `TokenKind::describe()` renders keywords as `` `enum` ``, whenever `TokenKind::Enum` appears where an identifier is expected (`let enum = 1`, `fn enum()`, `struct S { enum: int }`, or expression position), the parser emits its standard ``expected <context>, found `enum` `` diagnostic with the note `` `enum` is a reserved keyword since RFC-0008; rename the identifier ``.
   - **New punctuation**:
     - `TokenKind::FatArrow` (`"=>"`), scanned in `scan_operator` under `'='` with maximal munch (`"=="` → `EqEq`, `"=>"` → `FatArrow`, `"="` → `Eq`).
     - `TokenKind::DotDot` (`".."`), scanned under `'.'` after the float-literal lookahead (`.` followed by ASCII digit remains `scan_number`), before single `TokenKind::Dot`. Outside named-variant patterns (§4.4 #2), `..` is rejected as an unexpected token, reserving it for future range patterns and slicing extensions.
   - **Existing reserved keywords**: `TokenKind::Match` (`"match"`) leaves `unsupported_keyword` and becomes an active statement keyword; at top level (`crates/parser/src/items.rs`), `match` falls through to `top-level statements are not allowed` like `if` or `while`, and the top-level label updates to ``only `fn`, `struct`, `enum`, `impl`, `trait` and `const` declarations may appear here`` (plus `extern` once `RFC-0007` is implemented). `TokenKind::Case` (`"case"`) remains reserved and gets a dedicated migration diagnostic (#3 below).

2. **Grammar (EBNF)** (changed and added productions only; all other productions are unchanged from `RFC-0001`–`RFC-0005`, plus `RFC-0007` `extern_decl` once implemented):

```ebnf
item              ::= derive_attr? 'pub'? (struct_decl | enum_decl)
                    | link_attr* 'pub'? extern_decl    # once RFC-0007 is implemented
                    | 'pub'? (fn_decl | trait_decl | const_decl)
                    | impl_decl

enum_decl         ::= 'enum' IDENT generic_params? '{' enum_body '}'
enum_body         ::= NEWLINE* (variant_group (NEWLINE+ variant_group)* NEWLINE*)?
variant_group     ::= variant_decl (',' NEWLINE* variant_decl)* ','?
variant_decl      ::= IDENT variant_payload?
variant_payload   ::= '(' type_expr (',' type_expr)* ','? ')'
                    | '(' named_field (',' named_field)* ','? ')'
named_field       ::= IDENT ':' type_expr

stmt              ::= ... | match_stmt
match_stmt        ::= 'match' expr '{' match_body '}'
match_body        ::= NEWLINE* (match_arm (NEWLINE+ match_arm)* NEWLINE*)?
match_arm         ::= or_pattern '=>' block

or_pattern        ::= pattern ('|' NEWLINE* pattern)*
pattern           ::= '_'
                    | 'mut'? IDENT
                    | '-'? INT
                    | 'True' | 'False' | 'None' | STRING
                    | ('Ok' | 'Err') '(' or_pattern ')'
                    | '(' or_pattern ')'
                    | '(' or_pattern ',' ')'
                    | '(' or_pattern (',' or_pattern)+ ','? ')'
                    | variant_pat
variant_pat       ::= pat_type_path '.' IDENT ('(' variant_pat_args ')')?
pat_type_path     ::= 'Self' | mod_path
variant_pat_args  ::= or_pattern (',' or_pattern)* ','?
                    | named_pat_field (',' named_pat_field)* (',' '..')? ','?
                    | '..'
named_pat_field   ::= IDENT '=' or_pattern
```

   - **Bounded lookahead (no backtracking)**: Inside `(` of `variant_payload`, 2 tokens of lookahead (`IDENT ':'`) select `named_field`, otherwise `type_expr`. Inside `(` of `variant_pat_args`, 2 tokens of lookahead (`IDENT '='`) select `named_pat_field`, `'..'` selects ignore-all, otherwise positional `or_pattern`. In `pattern`, `'Self' '.'` or `IDENT '.'` selects `variant_pat`; a lone `IDENT` not followed by `'.'` selects a variable binding (`'_'` selects the wildcard).
   - **Explicit generic unit variants (`try_type_args`)**: In `crates/parser/src/exprs.rs`, `try_type_args` currently recognizes `TypeArgsEnd::AssocCall` only when `.IDENT` is immediately followed by `(`. Relaxing that check to accept `.IDENT` without a following `(` allows explicit generic unit-variant construction such as `Option<int>.Empty` alongside `Either<int, str>.Left(1)`. Because `.` cannot start the right operand of `>`, comparison chains (`a < b > c`) gain no ambiguity.

3. **Grammar constraints, `RFC-0002` invariants, and migration diagnostics**:
   - **Block headers and `LL(1)` invariant (`RFC-0002` §4.4 #1)**: `match expr { ... }` reuses `parse_header_expr` identically to `if expr { ... }` and `while expr { ... }`. Because named variants use `(...)` in declarations, construction, and patterns, `{` still never appears in expression postfix or infix position, so unparenthesized control-flow headers stay strictly `LL(1)`. Leading-`{` recovery (`RFC-0002` §4.4 #2) extends to `match`: `match { ... }` reports `missing match subject before '{'` and recovers cleanly.
   - **Line breaks (`RFC-0002` §4.2–§4.3)**:
     - Opening `{` of `enum_decl`, `match_stmt`, and each `match_arm`'s `block` must appear on the same logical line as the preceding header token (`=> { ... }`, never `=>\n{ ... }`).
     - Inside `(...)` in `variant_payload`, `variant_pat_args`, `Ok(...)` / `Err(...)`, and tuple patterns, `expr_delim_depth > 0` skips interior `NEWLINE` tokens.
     - Trailing `|` in `or_pattern` calls `skip_newlines()`, allowing multi-line alternatives (`Token.Plus |\n Token.Minus => { ... }`).
     - `enum_body` permits variants separated by newlines, commas, or both (matching `struct` fields in `RFC-0001` / `RFC-0002`).
     - Each `match_arm` terminates via `expect_stmt_end("the match arm")` after its closing `}`, forbidding two arms on one line while permitting single-line single-statement arms (`Color.Red => { return 1 }`) and empty arms (`_ => {}`).
   - **Dedicated diagnostics**:
     - **`case` keyword**: Anywhere `TokenKind::Case` appears (inside `match`, as a statement, or at top level), report `` `case` is not used in `match` `` (label: ``write `Pattern => { ... }` instead of `case Pattern` ``; help: ``remove `case` and follow the pattern with `=> { ... }` ``), replacing the current `` `case` is not supported yet ``.
     - **`match` in expression position**: Report `` `match` is a statement and cannot be used as an expression `` (help: ``declare `let x: T` before the `match` and assign it in each arm``).
     - **Rust-style brace variant (`Bin { op: Op }`)**: Report ``brace-style enum variants are not supported`` (help: ``use parentheses for named fields: `Bin(op: Op)` ``).
     - **Empty variant parentheses (`Red()`)**: In `enum_decl`, report ``unit variants do not take parentheses`` (help: ``write `Red` without `()` ``).
     - **Mixed positional and named fields (`Bad(int, y: str)`)**: Report ``cannot mix positional and named fields in a variant``.
     - **Variant field defaults (`Bin(op: Op = Op.Add)`)**: Rejected in v1 with ``enum variant fields cannot have default values``.
     - **Misplaced `pub`**: `pub` on a variant or payload field reports ``variants take the visibility of their enum`` (help: ``remove `pub`; every variant of a `pub enum` is public``), mirroring `RFC-0005` §4.1 #3.
     - **Nested `enum`**: `enum` inside a function body reports ``nested `enum` declarations are not supported``.
     - **Attributes**: `parse_attributed_item` dispatches attributes uniformly across `struct`, `enum`, and (once `RFC-0007` lands) `extern` (§4.10 #4). `@derive` above anything other than `struct` or `enum` reports ``` `@derive(...)` can only be applied to a `struct` or `enum` ```; `pub @derive(...)` reports the existing ``attributes come before `pub` ``.
     - **Invalid bindings**: `mut _` reports ``wildcard `_` cannot be marked `mut` ``; bare `Self` (not followed by `.`) in pattern position reports `` `Self` cannot be used as a pattern binding ``.
     - **Float literal pattern**: A `TokenKind::Float` (with or without leading `-`) in pattern position reports ``floating-point literals cannot be used in patterns`` (note: ``floating-point `NaN` and `-0.0` do not have structural pattern equality; use `if` comparisons instead``).
     - **F-string pattern**: An f-string in pattern position reports ``f-strings cannot be used in patterns; use a plain string literal``.
   - **Recovery**: `sync_to_item` adds `TokenKind::Enum`.

4. **AST (`crates/ast`)**:
   - `Item::Enum(EnumDecl)` with `is_pub: bool`, `derives: Vec<Ident>` (matching `StructDecl.derives`), `name: Ident`, `generics: Vec<GenericParam>`, `variants: Vec<VariantDecl>`, `span: Span`.
   - `VariantDecl { name: Ident, payload: VariantPayload, span: Span }` with `VariantPayload::Unit | Tuple(Vec<TypeExpr>) | Named(Vec<VariantField>)` (`VariantField { name: Ident, ty: TypeExpr, span: Span }`).
   - `StmtKind::Match { subject: Expr, arms: Vec<MatchArm>, span: Span }` with `MatchArm { pattern: Pattern, body: Block, span: Span }`.
   - `Pattern` (`PatternKind` + `Span`): `Wildcard`, `Binding { name: Ident, mutable: bool }`, `Int(i64)`, `Bool(bool)`, `Str(String)`, `None`, `Result { variant: Variant, inner: Box<Pattern> }`, `Tuple(Vec<Pattern>)`, `Variant { type_path: Path, variant: Ident, args: VariantPatArgs }`, `Or(Vec<Pattern>)`, where `VariantPatArgs` is `Unit | Tuple(Vec<Pattern>) | Named { fields: Vec<(Ident, Pattern)>, rest: bool }`.

### 4.2 Enum declarations, generics, recursion, and `impl` blocks

1. **Type identity and declaration checks**:
   - An `enum` joins its module's namespace (`RFC-0005` §4.3 #1) alongside `fn`, `struct`, `trait`, `const`, import bindings, and (once `RFC-0007` lands) `extern`, obeying uniqueness, one-meaning-per-path (`RFC-0005` §4.2 #5), and built-in name restrictions.
   - An `enum` must declare at least one variant; `enum Empty {}` reports ``an `enum` must declare at least one variant`` (relaxing empty enums once a `Never` type exists is backward compatible).
   - Variant names must be unique within an `enum`, and field names must be unique within each named variant.
   - A payload field type cannot be `None` (unit is not a value type, `docs/DESIGN.md` §4.1 and `RFC-0004` §4.2 #4; use a unit variant instead).
   - **Value semantics**: Enum payloads are immutable; replacing a value means constructing a new variant (a mutable heap object such as a `struct` or `list` inside a payload remains mutable through its reference, as with `tuple` in `RFC-0003` §4.3 #1). Because layout tiers (§4.7) are an internal optimization and never observable as identity, `is` and `is not` between two enum values are rejected: `` `is` cannot compare enum values`` (help: ``use `==` or `match` instead``). `x is None` / `x is not None` on `E | None` remains valid as for every optional type.

2. **Generics (`EnumTemplate`)**:
   - `enum E<T, U: Eq>` follows the checked-vs-template generic rules of `docs/DESIGN.md` §3.11: if any type parameter on the `enum` (or an `impl` block) carries a trait bound, the `enum` and its `impl`s are checked once at definition time with opaque type parameters; otherwise template semantics apply per instantiation.
   - `crates/sema/src/generics.rs` adds `EnumTemplate`, reusing `(TemplateId, Vec<TypeId>)` memoization, `MAX_DEPTH` polymorphic-recursion protection, on-demand method instantiation, deterministic `FuncId`-sorted emission, `.L`/`.G`/`.C`/`.U` type-argument escaping (`docs/DESIGN.md` §4.5), and `$` module qualification (`RFC-0005` §4.6 #3).
   - **Bidirectional construction inference**: Constructing a generic enum variant (`Either.Left(42)`) infers type parameters present in the arguments first and resolves remaining type parameters from the expected type (annotation, return type, parameter, assignment target, container element, `==` operand, or `in` container element), reusing the checking-context propagation of `RFC-0004` §4.2 #2. Explicit type arguments (`Either<int, str>.Left(42)`, `ast.Either<int, str>.Left(42)`) override inference. Unresolvable type parameters report ``cannot infer type argument `R` for `Either.Left` `` (help: ``annotate the type or write `Either<int, R>.Left(...)` ``).

3. **Direct recursion and tier-finalization timing**:
   - Variants may reference the enclosing `enum` directly (`Neg(Expr)`) or mutually through other enums (`Stmt` ↔ `Expr`) without wrapper types.
   - **Direct value-containment graph**: An edge `E1 -> E2` exists between concrete `enum` types whenever a payload field of `E1` contains `E2` by value (directly, inside a `tuple`, inside `T | None`, or inside `Result<T, E>`). References through heap types (`list<E>`, `dict<K, E>`, `set<E>`, or any `struct` field) already cross a pointer and add **no** edge.
   - **When tiers are finalized (immutable once set)**: Because `sema` bakes `is_reference` and `is_tagged_optional` into HIR during function-body checking (for example, choosing `OptionalSome` vs. pointer widening in `coerce`, and `OptionalValue` vs. direct read in `narrowed_read`), an enum's layout tier **must** be fixed before any body uses it and **never** changes thereafter. Tiers are frozen in batches, and every concrete enum belongs to exactly one batch:
     - *Collection batch (non-generic enums and every instance created before body checking)*: Item collection (before any function body is checked) resolves the variant field types of every non-generic enum, together with every `struct` field, function and method signature, `impl` header, and `const` type. Each generic enum instance those resolutions create—directly (`Pair<A>` in `enum A { X(Pair<A>) }`, given `enum Pair<T> { Both(T, T) }`), through the fields of a generic `struct` instance, or transitively while resolving another instance's payload types (bounded by `MAX_DEPTH` against polymorphic recursion)—registers its `EnumId` and resolves its payload types but is **not** frozen at the end of its own instantiation. When collection ends, `sema` runs Tarjan's SCC algorithm **once** over the value-containment graph of all non-generic enums together with all instances created so far, marks every enum in a cyclic SCC (self-loop or SCC size ≥ 2) `is_recursive = true`, and computes and freezes `EnumInfo::layout` (§4.7 #1) for all of them at once. Tiers therefore do not depend on declaration order (`struct S { p: Pair<B> }` declared before the non-generic `enum B` it instantiates), and a cycle through an instance (`A -> Pair<A> -> A`) is always seen whole.
     - *On-demand batches (instances created during body checking)*: After the collection batch, when body checking triggers a new instantiation of an `EnumTemplate` (`crates/sema/src/generics.rs`), instantiation registers the new `EnumId`(s), transitively resolves the variant payload types of all newly created enum instances (bounded by `MAX_DEPTH`), and **at the end of the outermost instantiation** runs Tarjan's SCC algorithm over the batch of newly created `EnumId`s to assign and freeze `EnumInfo::layout` for every one of them—before returning the `TypeId` to the caller and before checking any expression or method body that constructs, widens, narrows, or matches that enum. A new instance cannot share a cycle with an already frozen enum, because every instance a frozen enum contains by value was created—and frozen—in that enum's own batch or an earlier one (a later `Wrap<Pair<int>>` reuses an earlier `Pair<int>`, which never refers back to it). Once frozen, `EnumInfo::layout` is immutable.
   - **Layout-dependent struct data waits for the batch**: Today `TypeTable::set_fields` computes `StructInfo.has_pointers` from `is_pointer_free` of the field types the moment the fields are recorded (`crates/sema/src/types.rs`), and both struct collection (`crates/sema/src/lib.rs`) and generic struct instantiation (`crates/sema/src/generics.rs`) call it. A field can hold a Tier 1 or Tier 2 enum by value (`struct S { p: Pair<B> }`) whose layout is not frozen yet at that point, and a wrong `has_pointers = false` would make both backends allocate `S` with `ty_alloc_atomic`, so Boehm would not scan a live `str` inside `Pair<B>`. Therefore `set_fields` only records the fields, and `has_pointers` (like any other value derived from `is_pointer_free`, `is_reference`, or `is_tagged_optional`) is computed for a struct only after every enum its fields contain by value is frozen: for every struct and struct instance registered during collection, right after the collection-batch freeze; for a struct instance created during body checking, at the end of the outermost instantiation (of a struct or enum template) that created it, after that instantiation's enum batch is frozen. Nothing reads `has_pointers` before then, and it never changes afterwards.
   - Under these rules, `enum Json` (whose recursion passes through `list<Json>` and `dict<str, Json>`) has no value-containment cycle (`is_recursive = false`) and qualifies for Tier 2 inline layout.
   - **`TypeTable` layout predicates (`crates/sema/src/types.rs`)**: The layout predicates extend to `Type::Enum(id)` using the frozen `EnumInfo::layout`:
     - `is_reference`: `true` iff `Tier 3` (`Heap`).
     - `is_tagged_optional`: `true` for `Type::Optional(E)` iff `!is_reference(E)` (Tier 1 and Tier 2 use tagged `{ i8, E }` / `[i32, ...flat(E)]`; Tier 3 uses the null-pointer niche).
     - `is_pointer_free`: `true` for Tier 1; `true` for Tier 2 iff the enum has zero `ptr` slots; `false` for Tier 3.
   - **`TypeTable` runtime-capability predicates keep their meaning**: `key_desc`, `is_hashable`, `is_sortable`, and `is_printable` describe what the runtime and backends handle **without any protocol method**: `key_desc` is the per-member descriptor (`1` `int`, `2` `float`, `3` `bool`, `4` `str`) of a scalar or a flat tuple of up to 16 scalars; `is_hashable` is a `key_desc` without a `float` member; `is_sortable(t)` is `key_desc(t).is_some()` and sends `sorted` to the runtime sort (`ty_list_sorted`) without checking `Ord`; `is_printable` excludes anything that needs a `__repr__`. As for `Type::Struct`, every `Type::Enum`—and every tuple, container, or `T | None` holding one—gets `key_desc = None` and `false` from all four, whatever the enum derives. Codegen keeps relying on that: it `expect`s `key_desc` for every `ty_list_sorted` call and `table_key_desc` for every `ty_dict_new`. Only `table_key_desc`, the descriptor passed to `ty_dict_new`, gains enum cases (§4.6 #3): `KEY_I32 = 6` for a Tier 1 enum whose `Eq` and `Hash` are both derived, `KEY_CLASS = 5` for Tier 3, and a packed `KEY_VALUE = 7` descriptor for every other enum that implements `Hash` and `Eq`; because that descriptor carries a target byte size and alignment, `table_key_desc` takes the target layout from the calling backend (§4.6 #3). `prints_with_user_code` counts an enum as it counts a struct instance, since rendering one runs a `__repr__`.
   - **Trait-based checks**: Enums reach `Eq`, `Ord`, `Hash`, and `Repr` through the same paths as structs, and each path keeps its existing struct rule (`docs/DESIGN.md` §3.11) when its `Type::Struct` branch extends to `Type::Enum`:
     - *Nominal checks*: `satisfies` (`crates/sema/src/traits.rs`), and with it `is_key_type` / `require_key_type` (`crates/sema/src/collections.rs`) and every generic bound such as `T: Ord`, accept an enum only if it implements the trait—by `@derive(...)` or `impl Trait for E`. Dunder methods written only in an inherent `impl E` do not count.
     - *Dunder checks on concrete types*: `ensure_eq`, `ensure_ord`, `ensure_hash`, and `ensure_repr` (`crates/sema/src/protocols.rs`) look for a dunder with the canonical signature (`__eq__` / `__lt__` as `(self, other: Self) -> bool`, `__hash__` as `(self) -> int`, `__repr__` as `(self) -> str`) that is visible at the use site, whether it is derived, written in an `impl Trait for E`, or written in an inherent `impl E`.
     - Hence an enum is a `dict` key or `set` element iff it implements `Hash` and `Eq` (§4.6 #3); `sorted` on a concrete enum type needs a visible canonical `__lt__` and `__eq__` (§4.6 #4); and `print` needs a visible canonical `__repr__` (§4.6 #2).

4. **`impl` blocks and flat member namespace**:
   - Inherent `impl E { ... }` / `impl<T> E<T> { ... }` and trait `impl Trait for E { ... }` / `impl<T> Trait for E<T> { ... }` obey all rules of `RFC-0001` §4.5 and `RFC-0005` §4.5 (multiple inherent blocks in the declaring module, orphan rule, coherence, dunder methods restricted to the declaring module).
   - Inside any `impl` block for `E`, `Self` denotes `E` (with its type parameters), and `Self.Variant` / `Self.Variant(...)` constructs and matches variants of `E`.
   - **Flat namespace**: Variants, inherent methods, associated functions, derived methods, and trait methods share one flat namespace on `E`. Declaring a method or associated function with the same name as a variant reports ``member `Red` conflicts with variant `Red` of enum `Color` `` (labeling both). Hence `E.Name` is never ambiguous between a variant and an associated function.
   - Methods on enums receive `self` as an immutable binding (`RFC-0003` §4.3 #2).

### 4.3 Construction, variant scoping, modules, and `pub` visibility

1. **Always-qualified construction**:
   - **Unit**: `Color.Red` (no parentheses). Writing `Color.Red()` reports ``unit variant `Color.Red` takes no arguments`` (help: ``write `Color.Red` without `()` ``).
   - **Tuple**: `Token.Int(42)`, `Shape.Pair(1, "a")` (positional arguments only; keyword arguments report ``tuple variant `Token.Int` takes positional arguments only``; arity mismatches report expected vs. found argument counts).
   - **Named**: `Expr.Bin(op=BinOp.Add, lhs=a, rhs=b)` (keyword arguments only, in any order, every field required; positional arguments report ``named variant `Expr.Bin` requires keyword arguments``; missing, duplicate, or unknown field names report the same diagnostics as `struct` construction).
   - **Misuses**:
     - Using an enum type as a bare value (`let x = Color`) reports ``enum `Color` is a type, not a value`` (help: ``construct a variant such as `Color.Red` ``).
     - Accessing a variant on an enum value (`c.Red`) reports ``variant `Red` must be accessed on the type `Color`, not a value`` (help: ``write `Color.Red` ``).
     - Accessing a named variant's payload field directly on an enum value (`e.op`, where `op` is a payload field rather than a method) reports ``cannot access variant field `op` directly on enum `Expr` `` (help: ``extract it with `match` ``).
     - Using a tuple or named variant without arguments (`let x = Expr.Int`) reports ``variant `Expr.Int` requires arguments`` (help: ``call it as `Expr.Int(...)` ``).
   - **Constant expressions**: Enum constructions are not constant expressions in v1 (matching `Result` in `RFC-0004` §4.2 #2, and `struct` values which are likewise non-constant); admitting unit variants in `const` initializers later is backward compatible.

2. **Modules and `pub` (`RFC-0005`)**:
   - An `enum` is private to its module unless marked `pub enum`.
   - Across modules, `import ast` exposes `ast.BinOp.Add` and `ast.Expr.Bin(op=..., lhs=..., rhs=...)` via `RFC-0005` §4.3 #5 (`alias.Item` resolves `ast.BinOp` to the enum, and `.Add` selects its variant); `import ast.BinOp` (or `import ast.BinOp as Op`) allows `BinOp.Add` (or `Op.Add`).
   - Importing a variant directly (`import ast.BinOp.Add`) is rejected under `RFC-0005` §4.2 #4 with help ``variants cannot be imported individually; import the enum with `import ast.BinOp` and write `BinOp.Add` ``.
   - **`pub enum` exposes all variants**: Aligning with `RFC-0005` §4.4 #2 (`pub struct` exposes all fields), a `pub enum` exposes the type, every variant for both construction and pattern matching, and every payload field. Private variants do not exist. Consequently, because `match` is exhaustive, **adding a variant to an existing `pub enum` is a source-breaking change** for callers outside its module that match it without a `_` arm (see §4.5 #4 and §4.12).
   - **No private types in public interfaces (`RFC-0005` §4.4 #4)**: Every payload field type and generic bound of a `pub enum` must be public; violations report ``private struct `Inner` in the public interface of `Outer` `` (or `private enum ...`).
   - **Display names**: Follow `RFC-0005` §4.3 #7—bare name in diagnostics within the declaring module, full module path (`ast.BinOp`) in other modules, and bare enum name in runtime `Repr`.

### 4.4 `match` statement, patterns, exhaustiveness, and control flow

1. **Evaluation, subject type, and must-use**:
   - `match subject { ... }` evaluates `subject` exactly once as an **ordinary expression**, tests arms in source order from top to bottom, executes the body of the first matching arm in a fresh lexical scope (`RFC-0003` §4.2 #1), and exits the `match` (no fallthrough).
   - **Narrowed local as `subject`**: Because `subject` is checked as an ordinary expression (unlike `is None` / `is Ok` / `is Err`, which inspect the unnarrowed outer layer per `RFC-0004` §4.3 #3), matching a local already narrowed by an enclosing `if x is not None` or `if r is Ok` matches its **narrowed** type and value. For example, inside `if x is not None { match x { ... } }` on `x: Color | None`, `x` has type `Color`, so `match x` matches `Color` variants directly (and writing `None =>` there is a type mismatch).
   - **Must-use interaction (`RFC-0004` §4.5 #2)**: Using a `Result<T, E>` expression as a `match` subject—including `match f() { _ => {} }`—consumes the `Result` and counts as explicit handling or discarding (just like `let _ = f()`), so it does not trigger ``unused `Result` value``.
   - An empty `match subject {}` reports `` `match` must have at least one arm ``.
   - Supported scrutinee types with structural matching: any `enum`, `T | None`, `Result<T, E>`, `tuple<...>`, `int`, `bool`, and `str`. Other types (such as `struct`, `float`, containers, opaque type parameters, and—once `RFC-0006`/`RFC-0007` are implemented—`IoError` and `c_ptr`) may still be matched with `_` or a variable binding; attempting a literal or variant pattern against an incompatible type reports a type mismatch.

2. **Pattern semantics**:
   - **Wildcard `_` and variable binding `x` / `mut x` (irrefutable wildcards)**:
     - Both `_` and `x` / `mut x` are **always irrefutable wildcards**: they match **any** value at their position (including `None` on a `T | None` position).
     - `_` introduces no binding and may appear multiple times in one pattern (`(_, _)`). (`let _ = expr` from `RFC-0004` §4.5 #4 remains valid and unaffected.)
     - `x` / `mut x` binds a fresh local in the arm's lexical scope (`mutable = false` unless `mut` is present, per `RFC-0003` §4.2–§4.3). It may shadow outer locals, and obeys `RFC-0005` §4.3 #4 (cannot shadow a module alias) and—once `RFC-0007` lands—`RFC-0007` §4.2 #5 (cannot shadow an `extern` block).
     - **No shadowing of visible constants**: If a bare binding identifier `NAME` resolves to a `const` in the current module's namespace (declared in the module or imported via `import mod.NAME`), `sema` rejects it with a compile-time error:
       ``pattern binding `LIMIT` shadows constant `LIMIT` ``
       (help: ``constants cannot be matched by name in patterns; match a literal, compare with `==` inside an arm, or rename the binding``).
       "Resolves" follows the value-position order of `RFC-0005` §4.3 #3 at the `match` statement: a local comes first. So when a local `LIMIT` is in scope there (a parameter, an earlier `let LIMIT` that already shadows the constant per `RFC-0003` §4.2 #2, or a binding of an enclosing arm), the pattern binding `LIMIT` shadows that local like any other binding and is accepted; the error applies only when no local of that name is in scope and the module namespace holds a `const` of that name.
       This closes the Python 3.10 pitfall where writing a constant name in the final arm silently binds a catch-all variable instead of comparing values.
     - Binding the same name twice in one pattern (`(x, x)`, `Pair(x, x)`) reports ``identifier `x` is bound more than once in the same pattern``.
     - Binding a `None`-typed payload (such as `Ok(v)` on `Result<None, E>`) reports the existing ``cannot declare `v` with type `None` `` (help: ``use `_` or `None` to ignore a unit payload``).
   - **Optional (`T | None`) matching and binding narrowing**:
     - `None` matches the absent state.
     - Any non-wildcard pattern valid for `T` (a literal, `Ok`/`Err`, tuple, or enum variant pattern) matches the present state `Present(p)`.
     - `_` and variable bindings `v` / `mut v` are irrefutable wildcards covering both `None` and `Present(_)` (so `match opt { v => { ... } }` and `match opt { _ => { ... } }` are exhaustive on their own).
     - **Usefulness-driven binding narrowing**: For any binding `v` at a `T | None` position (whether top-level or nested, e.g., `(a, b)` after `(None, _)` on `tuple<int | None, int>`, or `Ok(v)` after `Ok(None)` on `Result<str | None, E>`), `sema` queries the same Maranget usefulness matrix (#3) to test whether placing `None` at `v`'s position (with wildcards at the arm's other binding positions) is **unreachable** given all preceding arms. If `None` is unreachable at that position, `v` is typed as **`T`** (and lowered by unwrapping the optional); otherwise `v` keeps type **`T | None`**. Thus in §3.3, `None => { ... }` covers `None`, so the following `text => { ... }` binds `text: str`, whereas in `match pair { (None, 0) => { ... } (a, b) => { ... } }`, `(None, 1)` can still reach the second arm, so `a` stays `int | None`. No `Some(...)` wrapper exists.
   - **Literals**:
     - `int` (including unary `-`, covering all of `i64` down to `-9223372036854775808`), matched by integer equality.
     - `bool` (`True`, `False`).
     - `str` (plain string literals), matched by string content equality.
     - `float` literals are rejected (§4.1 #3).
   - **`Result<T, E>`**: `Ok(p)` and `Err(p)` match the corresponding variant and recursively match `p` against `T` or `E`.
   - **Tuple**: `(p1, p2, ...)` and 1-tuple `(p1,)` match `tuple<T1, ...>` of identical arity; `(p)` is grouping.
   - **Enum variant**:
     - Unit: `Enum.Unit` (or `mod.Enum.Unit`, `Self.Unit`). Writing `Enum.Unit()` reports ``unit variant `Enum.Unit` has no payload``.
     - Tuple: `Enum.Tup(p1, p2)`. Arity must match exactly; keyword fields are rejected.
     - Named: `Enum.Named(x=p1, y=p2)`, partial `Enum.Named(x=p1, ..)`, or ignore-all `Enum.Named(..)`. Fields may be listed in any order; unknown or duplicate fields are errors; omitting fields without `..` reports ``pattern for `Expr.Bin` is missing fields: `lhs`, `rhs` `` (help: ``list the remaining fields or add `, ..` to ignore them``). `..` must appear last and at most once; writing `..` on a unit or tuple variant is an error.
     - Generic type arguments are inferred from the scrutinee type, so patterns write `Either.Left(v)` without repeating `<L, R>`.
   - **Nested patterns**: Every sub-pattern position accepts any pattern recursively.
   - **Or-patterns (`p1 | p2`)**: Supported at arm top level and inside any sub-pattern (`Token.Plus | Token.Minus`, `Ok(1 | 2)`), **without bindings** in v1. If any alternative of a `|` pattern contains a variable binding, `sema` reports ``bindings are not supported in `|` patterns`` (help: ``split into separate arms, or replace the binding with `_` ``).

3. **Exhaustiveness and reachability (Maranget usefulness matrix)**:
   `sema` checks every `match` with Maranget's pattern-matrix usefulness algorithm:
   - **Constructor domains**:
     - `enum`: finite constructors `0..N-1` (each with its variant's field arity).
     - `bool`: `{False, True}`.
     - `None` (unit): single constructor `{None}` (so `Ok(None)` exhausts the `Ok` side of `Result<None, E>`).
     - `T | None`: `{None, Present(T)}` (with `_` and bindings acting as wildcards covering both).
     - `Result<T, E>`: `{Ok(T), Err(E)}`.
     - `tuple<T1..Tk>`: single k-ary constructor.
     - `int` and `str`: infinite constructor domains (requiring a wildcard or binding for exhaustiveness).
   - **Unreachable arms and `|` alternatives (compile-time error)**: Checking arms in order `0..M-1` (and alternatives within each `|` left to right), `sema` tests usefulness against the matrix of all preceding patterns. Continuing `sema`'s zero-warning convention, any non-useful pattern is a compile-time error:
     - Whole arm unreachable: error `unreachable match arm`, primary label `this pattern is already covered by earlier arms`.
     - Alternative inside `|` unreachable: error ``unreachable pattern in `|` ``, primary label `this pattern is already covered by an earlier pattern`.
     - When a single earlier catch-all arm (`_` or a bare binding) covers all values, attach a secondary label on that arm: `this earlier arm already covers all values`. If that catch-all is a bare variable binding whose identifier matches a variant name of the scrutinee's enum, also attach help:
       ```text
       error: unreachable match arm
         --> example.ty:14:9
          |
       13 |         Red => { print("r") }
          |         --- this earlier arm already covers all values
       14 |         Color.Green => { print("g") }
          |         ^^^^^^^^^^^ this pattern is already covered by earlier arms
          = help: the earlier arm binds a variable named `Red` instead of matching a variant; did you mean `Color.Red`?
       ```
       When multiple earlier arms collectively cover the unreachable pattern, no single-arm secondary label is emitted.
   - **Non-exhaustive matches (compile-time error)**: After all arms, `sema` tests usefulness of `_` against the full matrix. If `_` is useful, it enumerates missing witness patterns deterministically—depth-first, trying constructors in domain order (enum variants by tag, `False` before `True`, `None` before the present state, `Ok` before `Err`) and listing each missing constructor of an incomplete finite column (`enum`, `bool`, `T | None`, `Result`) as its own witness, while all unlisted values of an `int` or `str` column form one residual constructor that yields a single `_` witness—and stops as soon as it has found four. Matching only `0` on an `int` therefore reports ``missing pattern: `_` `` once, never `_` repeated. The label is:
     - 1 witness: ``missing pattern: `<W1>` ``
     - 2–3 witnesses: ``missing patterns: `<W1>`, `<W2>` `` (or `` `<W1>`, `<W2>`, `<W3>` ``)
     - 4 witnesses found: ``missing patterns: `<W1>`, `<W2>`, `<W3>`, and more`` (the first three, then the fixed suffix `, and more`; no count is printed, because the set of witnesses has no canonical size and may be infinite)
     - Witness rendering uses `RFC-0005` §4.3 #7 display names (`ast.BinOp.Add` for imported enums, `Color.Blue` in the declaring module); tuple variants render unconstrained fields as `_` (`Expr.Neg(_)`); named variants render `Expr.Bin(..)` when all fields are unconstrained, or list constrained fields followed by `, ..` when specific sub-values are missing (`Expr.Bin(op=BinOp.Mul, ..)`); infinite domains render `_`:
       ```text
       error: non-exhaustive match
         --> example.ty:6:5
          |
        6 |     match c {
          |     ^^^^^ missing pattern: `Color.Blue`
          = help: add arms for the missing cases, or add a `_ => { ... }` arm
       ```
   - **Checking limit (added during implementation)**: Usefulness is NP-complete in the number of columns, so `sema` counts what checking each `match` takes against a fixed limit of 10,000,000 steps: a step for every subproblem it visits and for every row that subproblem holds, and one for every word of memory the checks allocate, so the limit bounds both the time and the memory of the checks. The lists and maps of the search, the copies of `str` literals it keeps, and the fields of a named pattern, the wildcards of those it leaves out with `..` among them, are counted before they are allocated, and a search of a variant's fields for a name written out of order is counted before it runs. Each diagnostic the checks make is counted after it is made, by the memory its text and parts take. A `match` that would pass the limit gets one error on its `match` keyword and is checked no further: past the limit nothing is guessed, so no arm is reported unreachable, no missing pattern is listed, and the `match` is not lowered. The code after it is checked as if the `match` did not fall through, and as if each local that one of its arms might assign had been assigned and was no longer narrowed; every other local keeps what was known of it. So, in the rest of the function, a missing return is not reported, and neither is a second assignment to an immutable local that one of its arms might assign; the program is rejected by the limit error in any case. Other `match`es are checked as usual. The limit is fixed, so a large enough flat `match` passes it too: 100,000 `int` literal arms take about 89% of it, and the work then grows in steps, as the lists the checks keep for the arms double, so that a flat `match` of more than 131,072 such arms is too complex to check. The `match`es of this repository's tests and examples take at most about 7,000 steps. Larger ones are built to test the limit: those of `crates/driver/tests/match_scale.rs`, with up to 30,000 arms, a `|` of 10,000 alternatives or a tuple of 3,000 members, take at most about 4,800,000, and `tests/fail/match_too_complex*.ty` holds ones that pass it:
       ```text
       error: this `match` is too complex to check
         --> example.ty:9:5
          |
        9 |     match row {
          |     ^^^^^ checking it would exceed the limit of 10000000 steps
          = help: split it into smaller matches, or match on fewer fields at once
       ```

4. **Control-flow joins, definite initialization, and narrowing (`RFC-0003` & `RFC-0004`)**:
   - **Divergence**: A `match` has `Flow::Diverges` iff **every** arm body has `Flow::Diverges` (`return`, `break`, `continue`, or `panic(...)`).
   - **Definite initialization (`RFC-0003` §4.4 #4, `crates/sema/src/bindings.rs`)**: Every arm starts from the **same** pre-`match` `Assigned { definite, maybe }` state, so each arm may independently initialize a deferred `let x: T` (as `out` in §3.1). Across all non-diverging arms, `definite` is intersected (`&&`) and `maybe` is unioned (`||`), ignoring diverging arms. Assigning `x` twice within the same arm, or assigning an immutable `let` **after** the `match` when any non-diverging arm already initialized it (`maybe == true`), reports the existing `RFC-0003` diagnostics.
   - **Outer narrowing (`RFC-0004` §4.3 #6)**: Existing `narrowed` states of outer locals are intersected across non-diverging arms. Matching a local `x` does not alter `self.narrowed` for `x` itself inside an arm; payload bindings carry the unpacked values directly.
   - **Loop invalidation (`RFC-0003` §4.5 #2)**: `assigned_names` traverses `StmtKind::Match`, visiting `subject` in the outer scope and each arm body with that arm's bound variable names added to `shadowed`, so a shadowing `mut x` pattern binding inside a loop never invalidates an outer narrowed `x`.

### 4.5 Coexistence with `T | None`, `is` narrowing, `Result<T, E>`, `?`, and `IoError`

1. **`T | None` unchanged**: `Type::Optional(T)` keeps its null-pointer niche for reference types (including Tier 3 enums, §4.7 #4) and `{ i8, S(T) }` / flattened `[i32, ...flat(T)]` representation for value types (including Tier 1 and Tier 2 enums). Implicit widening `T -> T | None`, `is None` / `is not None` narrowing, and `?` on `T | None` are unchanged. `match` consumes `T | None` directly (§4.4 #2).
2. **`Result<T, E>` and `?` unchanged**: `Type::Result(T, E)` (`RFC-0004`) keeps its built-in `{ i8, S(T), S(E) }` representation, reserved `Ok` / `Err` keywords, `?` propagation, must-use check (with `match` counting as consuming the `Result`, §4.4 #1), `fn main() -> Result<None, E>`, and `is Ok` / `is Err` single-layer narrowing. `match` consumes `Result<T, E>` with `Ok(p)` / `Err(p)` and supports arbitrary nesting (`Ok(Token.Int(n))`).
3. **`is` stays single-layer**: `is` narrowing is not extended to arbitrary user enums. Writing `x is Color.Red` reports `` `is` cannot test enum variants; use `match` or `==` ``. Multi-field variants have no single narrowed type for `x`, and keeping `is` limited to reference identity, `None`, `Ok`, and `Err` preserves `narrow.rs` simplicity.
4. **Evolution of `IoError` (`RFC-0006` §4.5 #6)**: Once `RFC-0006` is implemented, `IoError` remains an opaque built-in reference type whose `message()` and `Repr` (`IoError("...")`) stay byte-identical. Because adding a variant to a closed `pub enum` is a source-breaking change under exhaustive `match` (§4.3 #2), this RFC does **not** add `@non_exhaustive` in v1 (§6.7) and does **not** add `IoErrorKind` itself. When the standard library later exposes `IoError.kind() -> IoErrorKind` (for example, alongside networking errors such as `WouldBlock` and `ConnectionReset`), that standard-library work either precedes `IoErrorKind` with a small additive `@non_exhaustive` RFC (§4.12) so external `match` statements must include `_`, or chooses an extensible non-breaking API design.

### 4.6 `@derive(Eq, Ord, Hash, Repr)` and `dict` / `set` keys

1. **Derivation rules**: `@derive(Eq, Ord, Hash, Repr)` applies to `enum` declarations with the same rules as `struct` (`docs/DESIGN.md` §3.11):
   - Only `Eq`, `Ord`, `Hash`, and `Repr` may be derived; duplicates are rejected; `@derive(Trait)` is mutually exclusive with `impl Trait for E` and inherent dunder methods for that trait.
   - `Ord` and `Hash` require `Eq` (derived or hand-written).
   - Every payload field type of every variant must implement the derived trait; errors identify the offending variant and field.
2. **Synthesized HIR semantics (`crates/sema/src/protocols.rs`)**:
   Derived methods are synthesized as ordinary HIR functions using `Stmt::Switch`, `EnumTag`, and `EnumField`, requiring no special backend support for derivation:
   - **`Eq` (`__eq__(self, other: Self) -> bool`)**: Compares `EnumTag(self) == EnumTag(other)`. If unequal, returns `False`; otherwise switches on the active tag and compares each payload field in declaration order with `==` (returning `True` for unit variants).
   - **`Ord` (`__lt__(self, other: Self) -> bool`)**: Compares `EnumTag(self)` and `EnumTag(other)` in variant declaration order (`0 < 1 < ... < N-1`). If tags differ, returns `tag(self) < tag(other)`; if equal, compares payload fields lexicographically in declaration order (first non-equal field decides `<`, identical to `struct` and `tuple`).
   - **`Hash` (`__hash__(self) -> int`)**: Starts with `acc = mix(HASH_SEED, i64(EnumTag(self)))` using the existing 64-bit FNV-1a mixer (`protocols/build.rs`), then switches on the active tag and folds each payload field's hash in declaration order via `acc = mix(acc, hash(field))`. Deterministic across runs and identical on native and wasm; not promised stable across compiler versions. Consistent with derived `Eq`.
   - **`Repr` (`__repr__(self) -> str`)**: Renders using the bare enum name (`RFC-0005` §4.3 #7), matching construction syntax:
     - Unit: `Color.Red`
     - Tuple: `Token.Int(42)`, `Token.Ident("foo")` (fields rendered in container form, so strings are quoted and escaped)
     - Named: `Expr.Bin(op=BinOp.Add, lhs=Expr.Int(1), rhs=Expr.Int(2))` (fields in declaration order, `name=repr(val)` joined by `, `)
     - Generic instances use the template base name (`Either.Left(42)`), matching `struct` (`Box(item=1)`).
     - As with `struct` (`docs/DESIGN.md` §3.11), derived `Repr` does not perform cycle detection.
   - Printing an enum that implements neither `@derive(Repr)` nor a hand-written `__repr__` reports the existing `cannot print` diagnostic (matching `struct`, `docs/DESIGN.md` §3.11).
3. **`dict` keys and `set` elements**:
   Any `enum` implementing `Hash` and `Eq` (by `@derive` or `impl Trait for E`; as for `struct`, dunders written only in an inherent `impl` do not count, §4.2 #3)—including generic enum instances and `T: Hash` checked generics—is accepted as a `dict<E, V>` key or `set<E>` element across all table operations (`d[k]`, `d[k] = v`, `in`, `get`, `pop`, `keys()`, `values()`, `items()`, `for k in d`, `sorted(d)`, `print(d)`, set operations, and comprehensions). Acceptance goes through the trait branch of `is_key_type` (§4.2 #3), never through `is_hashable`; `sorted(d)` additionally needs a visible `__lt__` and `__eq__` (#4).
   - **Key-slot layout invariant**: Every key's slot layout in `dict` and `set` equals that type's exact memory layout on the target (byte size, alignment, and pointer-presence). Thus `keys()`, `items()`, `for k in d`, `sorted(d)`, and `print(d)` read exact `list<E>` elements and `tuple<E, V>` pairs with zero stride or alignment mismatch on both backends.
   - **Tier 1 with derived `Eq` and `Hash` (`KEY_I32 = 6`)**:
     - *Runtime kind*: Add a 4-byte descriptor kind `KEY_I32 = 6` to `KeyShape` (`crates/runtime/src/dict.rs`): `kind_size` returns 4 (4-byte aligned, `has_pointers = false`), `hash_fields` hashes it as `hash_int(u64::from(tag))` with `tag: u32`, `fields_equal` compares it as `u32`, and `write_field` reads it as `u32`, so no code path reads a kind-6 member at 8 bytes. The runtime hashes and compares these keys itself, with no user code.
     - *Only `table_key_desc` produces it*: `table_key_desc` returns `6` for a Tier 1 enum whose `Eq` and `Hash` are both derived. `key_desc`, `is_hashable`, and `is_sortable` do not change (§4.2 #3), so kind 6 never appears in a `ty_list_sorted` descriptor or inside a tuple descriptor, and `crates/runtime/src/sort.rs` gains no new kind.
     - *Key word*: `ty_dict_new(6, ...)` selects the generic table path, so, as for a tuple key, the key word is the address of the 4-byte tag laid out in an entry-block stack slot on LLVM and in `ty_key_buf()` on WebAssembly, written immediately before the single runtime call that reads it.
     - *Panicking operations*: For `d[k]`, `d.pop(k)`, and `s.remove(x)` on a `KEY_I32` table, generated code calls the non-panicking `ty_dict_find` or `ty_dict_remove` instead of `ty_dict_get` or `ty_dict_pop`, and reports a null result itself (see *Missing-key panic message* below), so the runtime's tuple-style `missing()` formatter never renders an enum key.
   - **Tier 3 (heap pointer, `KEY_CLASS = 5`)**: Reuses the existing single-pointer `KEY_CLASS = 5` probe-function path (`crates/sema/src/protocols.rs`, `crates/runtime/src/dict.rs`) with `stored is key or stored.__eq__(key)` (where the pointer-identity short-circuit is internal to the compiler-generated probe function for heap references, matching `struct` in `docs/DESIGN.md` §3.11, with zero runtime-to-user callbacks).
   - **Tier 2 inline value and Tier 1 with hand-written `Eq` or `Hash` (`KEY_VALUE = 7`)**:
     - *Descriptor encoding*: `ty_dict_new` keeps its existing `desc: u64` signature. Nibble 0 = `KEY_VALUE = 7` marks a custom fixed-size value key whose layout is packed directly into `desc`:
       - bits `4..=11`: `size` (`u8`, exact target byte size of the enum on the current target, rounded to `align`: 4 B for custom Tier 1, ≤ 32 B for Tier 2 using target pointer width),
       - bits `12..=15`: `align` (`u4`: `1`, `4`, or `8`),
       - bit `16`: `has_pointers` (`0` = atomic/unscanned, `1` = scanned by Boehm).
       `KeyShape::of(desc)` detects `(desc & 0xF) == KEY_VALUE`, populates `shape.size`, `shape.align`, and `shape.has_pointers`, and routes the table through the custom probe path. `ty_dict_keys` and `ty_dict_items` read `shape.size`, `shape.align`, and `shape.has_pointers` (combined with `val_has_ptrs` for `items()`) directly, so list allocation uses the exact element size and GC scan mode.
     - *Target layout comes from the backend*: The tier is target-independent (§4.7 #1), but slot sizes are not: a Tier 2 `{ i32, ptr }` is 16 B aligned to 8 on 64-bit LLVM and 8 B aligned to 4 on wasm32 (`crates/codegen-wasm/src/layout.rs`). `table_key_desc` therefore takes the target layout (pointer size and alignment) as an argument: the LLVM backend passes its 64-bit layout and the wasm backend its wasm32 layout, so each packs the `size`, `align`, and `has_pointers` of the key as laid out on its own target. The other descriptor kinds do not depend on it.
     - *Probe ABI*: Add `ty_dict_probe_key_ptr(d: *const TyDict, pos: i64) -> *const u8` to `crates/runtime/src/dict.rs`, identical to `ty_dict_probe_key` except it returns the address of the stored key slot inside entry `pos` rather than dereferencing a pointer. Generated code loads the stored enum value from that address and invokes `stored.__eq__(key)` directly, preserving zero runtime-to-user callbacks on both targets.
     - *WebAssembly `ty_key_buf` reentrancy rule*: On native LLVM, `ty_dict_probe_insert` receives the address of an entry-block stack `alloca`. On WebAssembly, there is no addressable stack and `ty_key_buf()` is a single static scratch buffer (`crates/runtime/src/dict.rs:1445-1463`). To prevent a user `__hash__` or `__eq__` that performs another `dict` operation from clobbering `ty_key_buf`, generated wasm code follows a strict ordering:
       1. Evaluate the key into wasm locals;
       2. Call `__hash__(key)` (passed by value in locals—never touching `ty_key_buf`);
       3. Run the probe loop (`ty_dict_probe` → `ty_dict_probe_key_ptr` → load stored key into locals → `stored.__eq__(key)` passed by value in locals—never touching `ty_key_buf`);
       4. Only on insertion (`d[k] = v` or `s.add(k)` after probe returns `-1`), after `__hash__` and all `__eq__` calls have completed, write the key locals into `ty_key_buf()` **immediately before** calling `ty_dict_probe_insert`, which copies `shape.size` bytes into the entry without calling user code. Lookups (`in`, `d[k]`, `get`, `pop`, `remove`) never touch `ty_key_buf` at all.
   - **Missing-key panic message**: For every enum key kind (`KEY_I32`, `KEY_VALUE`, and `KEY_CLASS`), the generated code—not the runtime—reports a missing key on `d[k]`, `d.pop(k)`, and `s.remove(x)`, as it already does for struct keys: if the enum implements `__repr__` (derived or hand-written), it renders `repr(k)`, and otherwise the literal `<<EnumName> object>` using the bare enum name, then calls `ty_dict_key_missing`, which panics with `key not found: <text>` (matching `struct`, `docs/DESIGN.md` §3.10).
   - **Tuples containing enums and `E | None` keys**: Following `docs/DESIGN.md` §3.11 (where only flat tuples of `int`, `bool`, and `str` implement `Hash`, and neither `T | None` nor `Result<T, E>` implements `Hash`), in v1 neither `E | None` nor tuples containing `enum` members implement `Hash` (and cannot serve as `dict` keys or `set` elements): their `key_desc` is `None` (§4.2 #3), so `is_hashable` and the tuple `Hash` check in `crates/sema/src/traits.rs` stay `false`. Keeping that rule uniform avoids leaking internal layout tiers into `Hash` eligibility; extending `Hash` to tuples of hashable enums later is strictly additive.
4. **`sorted` over enums**: Because `is_sortable` is `false` for every enum and every tuple containing one (§4.2 #3), `sorted(xs)` on `list<E>` or `list<tuple<E, int>>`, and `sorted(d)` / `sorted(s)` on enum-keyed tables (which sort a snapshot of the keys), never reach the runtime `ty_list_sorted`. As for structs, `check_sorted` (`crates/sema/src/collections.rs`) lowers them to the synthesized merge sort calling `__lt__` when the element type passes `ensure_ord`.
   - *Concrete element types follow the existing struct rule*: `ensure_ord` accepts an enum that has a visible `__lt__` and `__eq__` with the canonical signature `(self, other: Self) -> bool` (§4.2 #3)—derived, from `impl Ord for E` / `impl Eq for E`, or written in an inherent `impl E`. So an enum that derives `Eq` and `Hash` and defines `__lt__` only in its inherent `impl` can be sorted directly, ordered by that `__lt__`; derived `Ord` gives declaration order (#2).
   - *Generic bounds stay nominal*: A type parameter bounded by `T: Ord` still requires `@derive(Ord)` or `impl Ord for E` (`docs/DESIGN.md` §3.11), so passing that same enum to `fn smallest<T: Ord>(xs: list<T>)` is rejected at the call site by the existing bound check.
   - *Rejections*: An enum with no canonical `__lt__` at all, including one that derives only `Eq` and `Hash`, gets the existing ``` `sorted` cannot order `Color` values ``` diagnostic. An enum whose canonical `__lt__` or `__eq__` exists but is not visible at the call site (a method without `pub` in another module's inherent `impl`) is rejected by the existing member-visibility check instead, as for structs (`RFC-0005` §4.4), with ``method `__lt__` of `geo.Color` is private`` (help: ``mark it `pub` ``), not with ``` `sorted` cannot order ```. The help texts that list key types and sortable types name `enum` alongside `struct`.

### 4.7 Memory representation, three-tier layout, and Boehm allocation counts

1. **Target-independent tier classification (`EnumLayout`)**:
   To ensure native (64-bit) and WebAssembly (`wasm32`) always assign the exact same tier to every `enum`, `sema` computes each concrete `enum`'s layout once (§4.2 #3) using canonical 64-bit primitive sizes (`ptr = 8`, `i64 = 8`, `f64 = 8`, `i32 = 4`, `i8 = 1`):
   - **Tier 1 (`Unit`)**: Every variant is a unit variant (zero payload fields).
   - **Tier 2 (`Inline`)**: Not value-recursive (`!is_recursive`, §4.2 #3), has at least one payload variant, and its canonical 64-bit slot-merged inline size (§4.7 #3) is **≤ 32 bytes** (including alignment padding).
   - **Tier 3 (`Heap`)**: Either value-recursive (`is_recursive`) **or** its canonical slot-merged inline size exceeds 32 bytes.

   Both backends read `EnumInfo::layout` from `TypeTable`; neither backend re-classifies an enum independently.

2. **Tier 1: Unit enum (`i32`)**:
   - Value representation: `i32` holding the 0-based declaration-order tag `0..N-1` (LLVM `i32`, wasm `i32`).
   - Memory representation (struct fields, lists, tuples, `dict`/`set` keys via `KEY_I32`): 4 bytes, 4-byte aligned.
   - `is_reference = false`, `is_pointer_free = true`: `list<E>` allocates via `ty_alloc_atomic` (unscanned by Boehm); `E | None` uses `{ i8, i32 }` on LLVM and `[i32, i32]` locals on wasm.
   - **Boehm allocations**: **0** per construction or match.

3. **Tier 2: Slot-merged inline aggregate (`≤ 32 B`, zero bit-reinterpretation)**:
   - **Typed slot merging**: Each variant's payload fields are flattened into typed primitive storage slots drawn from five disjoint classes: `i8` (`bool`, `Optional` / `Result` tags), `i32` (Tier 1 enums / inner enum tags), `ptr` (all heap references: `str`, `struct`, `list`, `dict`, `set`, Tier 3 enums, plus `IoError` and `c_ptr` once `RFC-0006`/`RFC-0007` are implemented), `i64` (`int`), and `f64` (`float`). Nested value aggregates (`tuple`, `T | None`, `Result`, or a nested Tier 2 enum) contribute their flattened slots.
   - For each slot class `c`, the enum allocates `max_{v in variants} count(v, c)` slots. The aggregate's canonical field order places the `i32` tag at index `0`, followed by `i8` slots (packing up to four `i8` slots into the alignment padding before 8-byte slots), `i32` payload slots, `ptr` slots, `i64` slots, and `f64` slots:
     - Example (`Type`-like enum with up to two `int` IDs): `{ i32, i64, i64 }` → **24 bytes**.
     - Example (`TokenKind`-like enum with variants carrying `str`, `int`, or `float`): `{ i32, ptr, i64, double }` → **32 bytes**.
     - Example (`Json` with `Null`, `Bool(bool)`, `Num(float)`, `Str(str)`, `Arr(list<Json>)`, `Obj(dict<str, Json>)`, where `Str`/`Arr`/`Obj` share one `ptr` slot): `{ i32, i8, ptr, double }` → **24 bytes**.
   - Within each variant `v`, payload fields map deterministically to slots `0, 1, ...` of their respective class. Every slot unused by `v` is **zero-initialized** at construction.
   - **GC and WebAssembly safety**: Because `ptr` slots hold only valid GC pointers or `null` and never overlap with `i64` or `f64`, there is zero bit-reinterpretation (`bitcast` / `inttoptr`). LLVM represents Tier 2 values as first-class aggregates (`%E.<n>`) accessed via `insertvalue` / `extractvalue`; WebAssembly flattens them directly into strongly typed locals `[I32, ...]` with no shadow memory stack. On wasm32 linear memory, `ptr` slots occupy 4 bytes (`codegen-wasm/src/layout.rs`), while the slot list and tier match native identically. Future precise GC (M5) gets an exact static pointer map for every Tier 2 enum.
   - `is_reference = false`; `is_pointer_free = true` iff the enum has zero `ptr` slots (so `list<Type>` uses `ty_alloc_atomic`).
   - **Boehm allocations**: **0 wrapper allocations** per construction (only heap objects constructed for payload fields, such as a new `list`, allocate on their own).

4. **Tier 3: Heap-allocated tagged object (`ptr` / wasm `i32`)**:
   - Used for value-recursive enums (e.g. `Expr`) and large non-recursive enums (> 32 B canonical Tier 2 size).
   - Value representation: single pointer (LLVM `ptr` 8 B, wasm `i32` 4 B). Because `is_reference = true`, `E | None` automatically reuses the null-pointer niche (`null` / `0` = `None`) with zero changes to `Type::Optional`.
   - **Per-variant memory layout**: Each variant `v` has its own struct layout `{ i32 tag, field_0, field_1, ... }` sized to `v`'s own fields, never padded to the largest sibling variant.
   - **Unit variants (0 per-construction allocations)**:
     - On LLVM: codegen emits one read-only global constant `private unnamed_addr constant { i32 } { i32 <v> }`; constructing the variant returns its address (**0 Boehm allocations**).
     - On WebAssembly: because the user wasm module imports `env.memory` (`crates/codegen-wasm/src/emit.rs`), each unit variant singleton follows the same startup-global mechanism as string literals—one `(global $enum.unit.<n> (mut i32) (i32.const 0))`, allocated once in `_start` via `ty_alloc_atomic(4)` and initialized with the 4-byte `i32` tag (emitted only when the program references that unit variant). Every subsequent construction executes a single `global.get` (**0 per-construction allocations**).
   - **Payload variants (1 allocation)**: Constructing a payload variant allocates `sizeof({ i32, fields_of_v... })` bytes via `ty_alloc_atomic` if variant `v` contains no pointers (so Boehm skips scanning it) or `ty_alloc` if `v` contains any pointer, writes the tag and fields, and returns the pointer: **1 Boehm allocation** per construction.

| Tier | Condition (canonical 64-bit size) | Value repr (LLVM / wasm) | Unit allocs | Payload allocs | `E \| None` repr |
|---|---|---|---|---|---|
| Tier 1 (`Unit`) | All variants unit | `i32` / `i32` | 0 | — | `{ i8, i32 }` / `[i32, i32]` |
| Tier 2 (`Inline`) | Non-recursive, slot-merged ≤ 32 B | `{ i32, ... }` / flat locals | 0 | 0 (wrapper) | `{ i8, T }` / `[i32, ...]` |
| Tier 3 (`Heap`) | Value-recursive or > 32 B | `ptr` / `i32` | 0 per construction (global singleton) | 1 (per-variant; atomic if ptr-free) | Null pointer (`ptr` / `i32`) |

### 4.8 Lowering, HIR, dual-backend parity, and zero-diff invariant

1. **HIR additions (`crates/sema/src/hir.rs`)**:
   - `Type::Enum(EnumId)` registered in `TypeTable` with `EnumInfo` (§4.7 #1, §4.10 #1).
   - Expressions:
     - `ExprKind::EnumCtor { enum_id: EnumId, variant_idx: u32, args: Vec<Expr> }`
     - `ExprKind::EnumTag(Box<Expr>)` (yields `i32`: identity on Tier 1, `extractvalue 0` on Tier 2, `load i32` at offset 0 on Tier 3)
     - `ExprKind::EnumField { value: Box<Expr>, enum_id: EnumId, variant_idx: u32, field_idx: u32 }` (reads field `field_idx` of active variant `variant_idx`)
   - Statement:
     - `Stmt::Switch { scrutinee: Expr, cases: Vec<(i64, Vec<Stmt>)>, default: Vec<Stmt> }` (accepting `i32` tags or `i64` integer scrutinees; LLVM emits `switch i32` or `switch i64` matching `scrutinee.ty`).
   - **Tag width (changed during implementation)**: `ExprKind::EnumTag` yields an `int`, not an `i32`, so `Stmt::Switch` always has an `int` scrutinee and LLVM emits `switch i64`. Typhoon has no `i32` source type. The derived `Ord`, `Hash` and `Repr` of §4.6 already switch on the tag as an `int`, so keeping it leaves their IR, and that of every program with an `enum` but no `match`, byte-identical. The tag itself is still the `i32` of §4.7: LLVM zero-extends it to `i64` (`zext i32 ... to i64`). Narrowing the `switch i64` back to a `switch i32` on the loaded tag is an optimization `clang -O2` may make; it made it in the cases measured for this RFC. WebAssembly wraps the tag to `i32` (`i32.wrap_i64`) right before `br_table`.

2. **Decision-tree lowering, blowup cap, and binding hoisting**:
   - `sema` compiles each `match` statement into a decision tree of `Stmt::Switch` (for enum tags, `bool`, `T | None`, `Result`, and `int` literals) and `Stmt::If` chains (for `str` literals), introducing hidden locals for the scrutinee and extracted fields.
   - **Two-way tests (changed during implementation)**: A test on a `bool`, a `T | None` or a `Result` is one `Stmt::If`, not a `Stmt::Switch`.
     - The condition is the test the arm-by-arm lowering already uses: the `bool` itself, `value is None`, or the `Result` variant test.
     - A `Stmt::Switch` needs an `int` scrutinee, so these would first need a conversion to `int`, and LLVM turns a two-case switch into the same branch anyway.
     - An enum of two variants still switches on its tag.
   - **Arm-body deduplication & multi-path bindings**: Arms reached by a single decision-tree path emit inline. When any arm is reached by multiple paths (from `|` patterns or overlapping nested patterns), `sema` hoists that arm's bound variables into shared hidden locals initialized by each reaching path right before setting an integer `arm_idx` local, and emits one trailing `Stmt::Switch(arm_idx)` that runs each arm body once—guaranteeing zero arm-body duplication on both LLVM and structured WebAssembly.
   - **Decision-tree size cap**: To prevent exponential node blowup on multi-column tuple matches with interleaved wildcards, decision-tree compilation enforces a per-`match` node budget (`MAX_DECISION_NODES = 4096`). If a `match` would exceed the budget, `sema` falls back to linear arm-by-arm testing (evaluating each arm's tests in source order, bounded linearly in pattern size).
   - **What the budget counts, and further bounds (added during implementation)**:
     - The node budget counts what the tree emits. That is each test and leaf, each field the tree reads into a hidden local, each binding a leaf stores, and each comparison of a `str` test. For an enum tag test, it also counts every jump-table entry that only the default takes (see *Enum tags on WebAssembly* below).
     - A tree that stays within the budget can still be far larger than the arm-by-arm code of the same `match`, nest deeply, take long to build, or take many WebAssembly locals, and many trees in one function can take far more together. Five more bounds cover that. Passing any of them falls back to arm-by-arm testing, as passing the budget does:
       - **Cost against the arms**: the tree's nodes, apart from jump-table entries, may be at most `max(128, 8 × c)`, or `8 × c` for a `match` of one arm. Here `c` is what the arm-by-arm lowering emits for the arms, never more: for each arm but the last, the `if` it is tested by and a test for each constructor its pattern tests whose type has others; for every arm, a store for each binding. The last arm of an exhaustive `match` is entered untested, and a `|` one of whose alternatives tests nothing (`... | _`) is not tested, so neither counts. Fields are not counted either: that lowering reads a field where a test needs it, or once before the arms when several arms do. A wildcard and the arm bodies cost nothing. A `match` of one arm is not tested at all arm by arm, so a tree could only add tests to it; it gets a tree only within `8 × c`, as when it binds names. A switch over many arms of one column costs about as much as its arms, so it stays a tree. A test checks every `match` of the test programs again with each lowered arm by arm, counts what that lowering emits in the same units (each `if`, each test in a condition, and each store, outside the arm bodies), and checks that `c` is never more.
       - **Depth**: at most 32 tests on one path through the tree. The bound counts the tests on a path, which can nest the code below them deeper than the arm-by-arm lowering does, which nests no deeper than the patterns. It does not count levels of code: reading a tuple tests nothing, and a WebAssembly table opens a block for each case. A tree with `d` tests on its longest path counts as `d - 1` more for the `match` whose arm holds it: the trees of the `match`es nested in a `match`'s arms take that from its 32, so along any chain of nested `match`es the trees add at most 31 tests to a path.
       - **Building work**: at most 2^20 units of work while building one tree. A unit is a pattern slot copied into the matrices below the root, or a word (8 bytes) of `str` literal text. Before building, each `str` literal pattern of the arms is numbered by its text, equal texts alike, and pays two units a word, to hash its text and to compare it with an equal text before it. A test finds its cases by these numbers and reads no text. Each time the tree copies a literal, and each time the test it emits does, it pays a unit a word again. These are fixed rates, so whether a tree is built depends only on the program, not on how a hash map probes. The numbering map is sized for every literal up front, so it does not grow, and so does not hash the texts in it again on growing. A row whose head is a catch-all is copied into every case, so a tree within the node budget can still take quadratic work to build: for example, 1,000 `(i, _)` cases above 3,000 `(_, j)` rows.
       - **WebAssembly locals**: at most 8,192 locals for the trees of one function, counted as WebAssembly lays values out, one per scalar and a tuple member by member. The count covers:
         - each field a tree reads into a hidden local; a field that several paths read is held by one local;
         - the hidden `match.case` of each `str` test, and the `match.arm` of a tree that reaches an arm on several paths;
         - the `int` local the backend holds the value of each `Stmt::Switch` in, unless it switches on an enum tag;
         - each copy the backend makes of a value that is neither a tuple nor a scalar when it tests or reads a part of it.

         Some of these overcount, which only makes a tree fall back sooner: testing the tag of an enum that holds no payload in place, testing a `T | None` held as a pointer, and binding a tagged `T | None` that is not narrowed copy nothing. The width of a value is counted a type at a time, once for each tree, and each type only up to one past the bound, so a tuple that holds another twice, nested, is never listed slot by slot, and a wide type costs each tree that reads it at most the bound. A test compiles programs to WebAssembly twice, with and without the code of their trees, and checks that the trees of no function take more locals than were counted.
       - **Nodes of one function**: at most 4,096 nodes for the trees of one function together, counted as the cost against the arms counts a tree, without the jump-table entries that only the default takes: those add to a table and open no block. Each tree in a function can be within its own bounds while the function holds many: a `match` repeated a thousand times in one body. A WebAssembly engine compiles a function in memory that grows with its locals times its blocks, and the trees take more of both than the arm-by-arm code of the same `match`es, so the memory grows with the square of their number: a function of 256 copies of one `match` of five columns took Node.js 3.1 GB to compile as trees, against 0.3 GB arm by arm. A tree is charged when it is built, after the trees nested in its arms, and a `match` that does not fit what the trees before it left in its function falls back to arm-by-arm testing. The bound is what one tree may have, so the first tree of a function always fits and a function with one `match` is never changed by it. Within it, that function takes 0.75 GB, and what the trees add grows with the size of the function, as its arm-by-arm code does, rather than with the square of their number: 1,024 copies take 5.0 GB against 3.6 GB. The largest total of a function in the test programs is 139 nodes. This bound and the one on locals are separate, so a function whose few trees take most of both still takes more: one `match` that tests a wide optional under 62 cases, then a switch on 3,800 `int` literals, took 0.87 GB, against 0.2 GB arm by arm.

         A `match` that falls back for this bound can take more WebAssembly locals than its tree did, so near the 50,000 locals WebAssembly allows a function, this bound is a regression. Lowered arm by arm, a `match` takes a hidden `match.done` flag when an arm before its last can fall through, and its tree did not need one. An enum `match` of three arms or more that binds no payload also takes a hidden `match.tag`, an `i64` that holds the tag its arms test: up to two more locals for each `match` that falls back. A function that compiled without this bound can now fail to compile to WebAssembly, with an internal error (the generated module is invalid: too many locals) rather than a diagnostic. For example, one function holds 78 copies of `match (w, 0) { (x, _) => {} }`, on a tuple `w` of 256 `int`s, then 1,500 copies of `match b { True => {}  _ => {} }`. Without this bound it declared 49,962 locals. With it, 178 of the `bool` `match`es fall back, each with its flag, and it declares 50,140. With every `match` lowered arm by arm, it declares 43,270: against that, the trees of a function still add at most the 8,192 locals counted for them. A diagnostic from the WebAssembly backend when a function passes the limit, and `match.done` and `match.tag` locals shared by the `match`es at the same depth of nesting, are left for a follow-up.

         This bound also charges trees that are smaller than the arm-by-arm code they replace, so it is a regression for a function that holds many of them. A `match` that lists its alternatives or arms one by one, as 64 `(i, j)` pairs or 66 arms, compiles to a tree far more compact than testing those arms in turn. Past the budget, such `match`es are lowered arm by arm, toward part 3a. With 128 copies of `(100, 100)`, 64 `(i, j)` arms and `_` in one function, Node.js took 2.0 GB to compile the module, against 0.78 GB without this bound (2.56 times), and the native `-O2` build took 36.4 s against 1.55 s (23.5 times). That is still less than part 3a, 2.3 GB and 98 s: on every such shape measured, the memory stays within 0.71 to 0.91 times part 3a's. Charging a tree only for what it costs past its arms is left for a follow-up, which must also count the second dispatch of an arm that several leaves reach: a tree that costs no more than its arms can still open more WebAssembly blocks than they do.
     - Building has no side effects, so a dropped tree costs only the work done on it.
   - **Backend `Switch` lowering**: LLVM lowers `Stmt::Switch` directly to `switch i32` or `switch i64` (letting LLVM choose jump tables or binary search). WebAssembly lowers dense `Stmt::Switch` ranges (where `max - min <= 2 * cases.len()` and `max - min <= 256`) by subtracting `min`, performing an unsigned bounds check (`< span`, truncating a shifted `i64` offset to `i32` after the bounds check), and jumping via `br_table` for O(1) dispatch; sparse integer switches lower to `if` / `else` chains.
   - **Bounds check (changed during implementation)**: The check is `offset < max - min + 1`, unsigned, on the `i64` offset before `i32.wrap_i64`. The table has `max - min + 1` entries; `< span`, with `span = max - min`, read literally, would send the largest case to the default.
   - **Enum tags on WebAssembly (changed during implementation)**: The density rule above applies to `int` scrutinees other than tags.
     - A `Stmt::Switch` on an `EnumTag` indexes one `br_table` by the tag directly, whatever its span. A tag is in `0..N`, so this needs no bounds check, and a value past the largest case goes to the default.
     - This is the lowering of the derived `Eq`, `Ord`, `Hash` and `Repr` (§4.6). `Eq`, `Ord` and `Hash` switch only on the variants that carry a payload, so their cases can be sparse and their tags can pass 256. Capping tag tables in the backend would therefore change the code of programs that never execute a `match`.
     - `sema` bounds the tables of a `match` instead. A tag test's table has an entry for every tag up to the largest one a case tests, and the entries that only the default takes count toward `MAX_DECISION_NODES`. A test that names every variant pays nothing extra. A test that names a few high tags of a wide enum falls back to arm-by-arm testing once its table no longer fits the budget.

3. **Two-backend parity**:
   - Native LLVM and WebAssembly consume the exact same HIR, frozen `EnumLayout` tier assignments, and synthesized `@derive` functions.
   - Printed output, `Repr` text, `Ord` ordering, `Hash` values, `dict`/`set` iteration order (insertion order, `docs/DESIGN.md` §3.10), and runtime exit codes are byte-for-byte identical between native binaries and WebAssembly (`wasmtime`, Node.js, and the playground).

4. **Zero-diff invariant**:
   - Programs that declare no `enum` and execute no `match` produce **byte-identical** LLVM IR and **byte-identical user WebAssembly modules** compared to before this RFC. (The shared runtime library `libtyphoon_runtime.a` / `typhoon_rt.wasm` does change: `crates/runtime/src/dict.rs` gains the `KEY_I32` and `KEY_VALUE` descriptor kinds—touching `KeyShape::of`, `kind_size`, `hash_fields`, `fields_equal`, `write_field`, and `ty_dict_new`—plus the new `ty_dict_probe_key_ptr` entry point and their unit tests, while `crates/runtime/src/sort.rs` is unchanged (§4.6 #4). `ty_dict_probe_key_ptr` is declared/imported in generated user output only when a program uses a `KEY_VALUE` enum key.)

5. **Playground (`web/main.js`)**:
   - Add `"enum"` to `TYPHOON_KEYWORDS` (beside `"match"` and `"case"`, which are already present) and add `=>` and `..` to the syntax highlighter's operator tokenizer. No runtime or loader host imports change.

### 4.9 Compile-time and run-time performance

1. **Compile time**:
   - Parsing `enum` and `match` is O(source size) with bounded lookahead and no backtracking.
   - Maranget usefulness checks run in microseconds on typical pattern matrices (1–3 columns, 2–60 arms); a `match` whose check would pass the step limit of §4.4 #3 is rejected rather than checked in exponential time, and the `MAX_DECISION_NODES` fallback (§4.8 #2) prevents exponential codegen blowup on pathological multi-column tuple matches.
   - Capping Tier 2 at 32 bytes prevents oversized SSA aggregates from inflating `clang -O2` `mem2reg` / SROA compile times or WebAssembly local frame sizes.
   - Programs without `enum` or `match` pay zero additional front-end or back-end work.

2. **Run time**:
   - `Stmt::Switch` compiles to O(1) jump tables (`switch` / `br_table`), replacing linear `if` / `else if` tag chains.
   - Tier 1 and Tier 2 eliminate heap wrapper allocations for high-frequency sum types (`TokenKind`, `Type`, `Json`, `IoErrorKind`), reducing Boehm GC pressure on native targets and preventing unbounded linear-memory growth on v1 WebAssembly (which has no collector).
   - Tier 3 eliminates per-construction allocations for unit variants via global singletons, sizes payload allocations to each variant's exact fields, and places pointer-free payload variants on `ty_alloc_atomic` so Boehm does not scan them.

### 4.10 Compatibility with future compile-time reflection

This RFC does not design compile-time reflection, but fixes four internal compiler invariants so a future compile-time reflection RFC can support enums without syntax, ABI, or `TypeTable` breaking changes:

1. **Full variant metadata in `TypeTable`**: `EnumInfo` preserves every variant in exact source declaration order with its source `name`, dense `tag: u32` (`0..N-1`), and exact `VariantShape` (`Unit`, `Tuple(Vec<TypeId>)`, or `Named(Vec<FieldInfo>)` retaining every field's `name` and `TypeId`). Named variants are never erased to anonymous tuples before entering `TypeTable`.
2. **All variants public on `pub enum`**: Because `pub enum` exposes every variant and payload field (§4.3 #2), a generic reflection function in another module (such as a future JSON encoder or decoder) can inspect and construct every variant of any public enum without visibility exceptions.
3. **Index-addressed HIR primitives**: `EnumCtor { enum_id, variant_idx, args }`, `EnumTag`, and `EnumField { value, enum_id, variant_idx, field_idx }` (§4.8 #1) identify variants and fields by dense compile-time indices, allowing a future compile-time expansion pass to both read active fields (serialization) and construct arbitrary variants by index (deserialization) without adding backend lowering forms.
4. **Uniform attribute parsing**: `parse_attributed_item` attaches attributes uniformly to `struct`, `enum`, and (once `RFC-0007` lands) `extern` (§4.1 #3), leaving room for future reflection or serialization attributes on `enum` declarations.

### 4.11 Golden tests and verification

Every new golden case must actually run in CI on both backends. The harness (`crates/driver/tests/golden.rs`) reports a case whose `# milestone:` ranks above `CURRENT_MILESTONE` (`"M3"` today; ranks from `crates/driver/tests/golden/milestones.rs`) as *ignored*, and CI does not set the `TYPHOON_MILESTONE` override, so tagging the cases `# milestone: B1` would silently skip all of them. Following the precedent of `RFC-0004` and `RFC-0005`, which were implemented ahead of their `M4` roadmap row and whose cases carry milestones the harness already enforced (`# milestone: M3` for their feature cases, such as `tests/run/result_main_struct_err.ty`), the implementation PR tags every new case with the milestone that `CURRENT_MILESTONE` names when the PR lands, or else raises `CURRENT_MILESTONE` in the same PR to the milestone its cases carry. The `B1` row of `docs/DESIGN.md` §8 still references this RFC (§4.13); the tag only decides enforcement. The gate (#4) checks that no case is ignored.

1. **New `tests/run` cases (native and `wasmtime`)**:
   - **Tiers & recursion**: Tier 1 unit enums; Tier 2 mixed unit/tuple/named enums and container-recursive `Json`; Tier 3 value-recursive `Expr`, mutually recursive `Stmt` ↔ `Expr`, and a > 32 B non-recursive enum; `E | None` on all three tiers; collection-batch instances (§4.2 #3): a cycle through a generic instance (`enum A { X(Pair<A>) }` with `enum Pair<T> { Both(T, T) }`, both Tier 3) and a `struct` field of type `Pair<B>` declared before the non-generic `enum B` it instantiates, checked in both declaration orders.
   - **Generics & `impl`**: Generic `Either<L, R>` with bidirectional type inference and explicit `Either<int, str>.Left(1)` and generic unit variant `Opt<int>.Empty`; bounded generic `enum Boxed<T: Repr>`; inherent `impl` and `impl Trait for E` using `Self.Variant`.
   - **Modules (`tests/run/<dir>/main.ty`)**: `pub enum` constructed and matched via module alias (`ast.BinOp.Add`) and item import (`import ast.BinOp`), plus cross-module `impl Trait for mod.Enum` obeying the orphan rule.
   - **Patterns & control flow**: Matching enums, `T | None` (including both narrowed `T` bindings after `None` and un-narrowed `T | None` bindings when `None` stays reachable, at top level and nested inside `tuple`/`Result`), `Result<T, E>` (including `Result<None, E>` matched with `Ok(_)` and `Ok(None)`, and `match f() { _ => {} }` consuming a `Result`), 1-tuples and n-tuples, `int` (including negative numbers and `-9223372036854775808`), `bool`, `str`; `_` wildcards, `[mut]` bindings and shadowing; 3-level nested patterns; partial named patterns `V(a=p, ..)` and `V(..)`; top-level and nested binding-free `|` patterns (verifying arm side effects run once with no duplication); matching a local already narrowed by `if x is not None` or `if r is Ok`; definite initialization of `let x: T` across exhaustive arms with diverging arms (`return`, `break`, `continue`, `panic`); all-diverging `match` ending a non-unit function; loop narrowing preservation with inner shadowed `match` bindings; a pattern binding named after a `const` that a local `let` already shadows (accepted, §4.4 #2).
   - **`@derive` & keys**: `@derive(Eq, Ord, Hash, Repr)` on Tier 1, Tier 2, and Tier 3 enums; `dict<E, V>` and `set<E>`—explicitly testing `keys()`, `items()`, `print(d)`, `for k in s`, and `sorted(d)`—for derived Tier 1 (`KEY_I32`), custom-`Hash` Tier 1 (`KEY_VALUE`), Tier 2 with and without `ptr` slots (`KEY_VALUE`, including a user `__hash__`/`__eq__` that accesses another `dict` to verify wasm `ty_key_buf` reentrancy), and Tier 3 (`KEY_CLASS`); missing-key panic on `d[k]`, `d.pop(k)`, and `s.remove(x)` for enum keys both with and without `Repr`, including a `KEY_I32` table; `sorted` on `list<E>`, `list<tuple<E, int>>`, and enum-keyed tables through the `__lt__` merge sort, with derived `Ord`, with `impl Ord for E`, and with an enum that derives `Eq` and `Hash` and defines a canonical `__lt__` only in its inherent `impl` (sorted directly, in that `__lt__`'s order); printing and `repr()` inside containers.
   - **Large switch**: A 60+-variant enum dispatched through `match` on both backends.
2. **New `tests/fail` cases**:
   - Lexical & syntax diagnostics: `enum` used as an identifier (local, parameter, function, struct, and `import enum`); `case` inside `match`; `match` at top level and in expression position; `enum Empty {}`; `match x {}`; `Variant()` unit parens; mixed positional/named fields; Rust-style `Bin { op: Op }`; variant field default; `pub` on a variant or field; nested `enum` in `fn`; `@derive` on a function; `mut _` and bare `Self` in patterns.
   - Resolution & visibility diagnostics: bare enum as value; `val.Variant` and `val.field` on an enum instance; `Color.Red()`; positional args to named variant / keyword args to tuple variant; importing a variant (`import m.E.V`); private type in `pub enum`; method colliding with variant name; uninferable generic type argument on `Either.Left(1)`; printing an enum without `Repr`; `E | None` or `tuple<E, int>` as a `dict` key; `sorted` on an enum that derives `Eq` and `Hash` and has no `__lt__`; passing an enum that derives `Eq` and `Hash` and defines `__lt__` only in its inherent `impl` (which `sorted` accepts directly, #1) to `fn smallest<T: Ord>(xs: list<T>)` (bound not satisfied); `sorted` in another module on an enum whose inherent canonical `__lt__` is not `pub` (private-method error).
   - Pattern & exhaustiveness diagnostics: `non-exhaustive match` across enum (1 witness, 2–3 witnesses, > 3 witnesses, named `..` witness, cross-module witness), `bool`, `T | None`, `Result`, `int`, `str`, and nested tuples/enums; `unreachable match arm` (including the bare-identifier shadowing hint `Red` → `Color.Red`) and ``unreachable pattern in `|` ``; pattern binding shadowing a visible `const`; float literal pattern; f-string pattern; duplicate binding `(x, x)`; binding inside `|` pattern; missing named field without `..`; `..` on a tuple variant; `is` between enum values and `x is Color.Red`; binding a `None` payload in `Result<None, E>`; `None =>` when matching a local already narrowed by `if x is not None`.
   - Update `crates/parser/tests/errors.rs` (`reserved_but_unimplemented_keywords`), where `match` was previously asserted to fail with `` `match` is not supported yet ``.
3. **IR and WAT snapshots**:
   - Existing IR and WAT snapshots must show **zero diff** (§4.8 #4).
   - Add targeted IR and WAT snapshots pinning Tier 1 (`i32`, `switch` / `br_table`), Tier 2 (`{ i32, ... }` with zeroed inactive slots), and Tier 3 (global unit singleton, per-variant allocation, and null-pointer `E | None`).
   - Add IR and WAT snapshots asserting which allocation constructs `struct S { p: Pair<B> }` (§4.2 #3, layout-dependent struct data): with `enum Pair<T> { Both(T, T) }`, `ty_alloc` for `enum B { Text(str), Flag }` and `ty_alloc_atomic` for `enum B { Num(int), Flag }`. Both choices keep `Pair<B>` at a canonical 32 B in Tier 2, so the allocation depends only on whether `Pair<B>` has a `ptr` slot. (A larger pointer-free `B` such as `XY(int, int)` would make `Pair<B>` 48 B and Tier 3, a reference, and `S` would correctly use `ty_alloc`; that case is not a substitute for the `ty_alloc_atomic` assertion.) Each assertion covers `S` declared both before and after `B`, plus a generic `struct Box<T>` first instantiated as `Box<Pair<B>>` inside a function body.
4. **Gate**: Full CI (`fmt`, `clippy`, `build`, native and `wasmtime` golden tests), `web/build.sh`, `bench/compile_time.py --check`, and the Go-comparison benchmarks with no regression. The golden test binary's summary in CI must report `0 ignored`, so every case of #1 and #2 runs natively, every `tests/run` case also runs on `wasmtime`, and none is skipped by its milestone tag.

### 4.12 Future possibilities

Each item below is strictly additive and is not blocked by this RFC:

- **Pattern guards (`Pat if cond => { ... }`)**: Adding an optional `if expr` guard before `=>` is purely additive because `if` cannot appear inside a pattern and guarded arms simply count as non-covering during Maranget exhaustiveness checking.
- **Single-pattern conditionals (`if let`, `let ... else`, `while let`)**: Sugar over single-arm matching reuses this RFC's exact pattern grammar and semantics without colliding with `if expr { ... }`, since `let` cannot start an expression.
- **Or-patterns with bindings (`Ok(x) | Err(x)`)**: Lifting the v1 rejection of variable bindings inside `|` patterns (requiring identical binding names, types, and mutability across alternatives) only accepts programs this RFC rejects.
- **Expression-form `match` (`let y = match x { Pat => expr }`)**: Admitting `match` in expression position—with expression arms and requiring parentheses in control-flow headers per `RFC-0002` §4.4 #1—is strictly additive because this RFC rejects `match` in expression position.

  > **Note**: [RFC-0015](0015-semicolons-and-block-values.md) takes this up in two steps (§4.1, §4.7 there): `match` stays a statement in its first step, and its second step admits `match` expressions in whole-statement positions (`let n = match c { ... };`, a `return` value, a block's tail), with the arms' `=> { ... }` blocks producing the value through their tails rather than a separate `=> expr` arm syntax.
- **Compile-time reflection**: Because `TypeTable` retains variant order, tags, and field names, `pub enum` exposes all variants, and HIR constructs and reads variants by index (§4.10), a future compile-time reflection RFC can build directly on v1 enums without syntax or ABI changes.
- **Non-exhaustive enums (`@non_exhaustive`)**: Because attributes parse uniformly above `enum` (§4.10 #4), a future `@non_exhaustive` attribute requiring a `_` arm outside the declaring module can be added before extensible standard-library enums such as `IoErrorKind` (§4.5 #4) are published, without changing any existing `enum`.

### 4.13 Superseded decisions and documentation updates

Upon acceptance, this RFC resolves `docs/DESIGN.md` §9 #7 (`match` / `case` and sum types) and updates:

- **`docs/DESIGN.md`**: §3.3 (top-level declarations: add `enum`), §3.4 (lexical block scoping and definite-assignment joins across `match` arms), §3.6 (`is` does not apply to enum values), §3.10 (keywords table—`enum` reserved, `match` active, `case` rejected—and staged syntax for `enum` and `match`), §3.11 (`@derive` and `dict`/`set` keys on `enum`), §4.1 and §4.2 (`enum` as a value-semantic algebraic type with three-tier layout), §4.5 (enum monomorphization), §4.6 (built-in printing/formatting table for `enum`), §8 (`B1` roadmap row references this RFC), and §9 #7 (marked decided, referencing this RFC).
- **`RFC-0004` §4.10**: Notes that `Result<T, E>` remains a built-in type alongside `enum`, and is consumed natively by `match`.
- **`RFC-0005` §4.1, §4.3, and §4.4**: `item` adds `enum_decl`, module namespaces include enums, and `pub enum` exposes all variants.
- **`README.md`**: Lists `enum` and `match` in the language overview and links this RFC in the `B1` milestone row.

## 5. Drawbacks

1. **New reserved keyword `enum`**: Any external code using `enum` as an identifier—or as a module filename `enum.ty` (`RFC-0005` §4.2 #2)—must rename it (though the existing repository corpus has zero occurrences).
2. **Verbosity of qualified variants and statement-only `match`**: Writing `TokenKind.Plus` at every site and declaring `let out: T` before `match` is more verbose than Rust's `use TokenKind::*` and expression `match`.
3. **Deferred conveniences**: Without `if let`, pattern guards, or bound `|` patterns in v1, single-variant extraction requires a two-arm `match` and guarded dispatch uses an inner `if`.
4. **Compiler surface area**: Adding a new type family, SCC recursion detection, Maranget exhaustiveness/reachability checking, duplication-free decision-tree lowering with blowup fallback, three-tier dual-backend codegen, and `KEY_I32`/`KEY_VALUE` in `runtime/src/dict.rs` is a substantial compiler change (~3.4k–4.0k lines of non-test code).
5. **No custom discriminant integers, private variants, or `@non_exhaustive` in v1**: Variants always take dense `0..N-1` tags (C ABI integer constants continue to use `const` + `c_int`), `pub enum` exposes every variant (opaque library types continue to use a `struct` wrapper or built-in opaque type), and adding a variant to a `pub enum` is a source-breaking change until a future `@non_exhaustive` RFC lands (§4.5 #4, §4.12).
6. **Layout threshold sensitivity**: Growing a Tier 2 enum from 32 bytes to 36 bytes shifts it to Tier 3 heap allocation without changing source syntax; although semantically invisible, performance-sensitive code must be aware of the 32-byte boundary.

## 6. Alternatives

§6.1–§6.5 correspond to the five review questions in §7 (with matching option codes `A1`–`E3`). §6.6–§6.7 record choices settled by this RFC (marked *Chosen*); they are not open questions unless reopened during review.

### 6.1 Variant payload shapes

- **Option A1 (Recommended): Unit (`Red`), positional tuple (`Lit(int)`), and parenthesized named fields (`Bin(op: BinOp, lhs: Expr)`)**, as in Swift and Gleam. *Strengths*: Named payloads mirror `struct` keyword construction (`Expr.Bin(op=..., lhs=...)`) symmetrically, avoid introducing `{}` in expression position (preserving `RFC-0002` §4.4 #1's `LL(1)` header invariant), and prevent dozens of helper `struct` boilerplate declarations for AST/HIR enums. *Trade-offs*: Differs visually from Rust's brace-style struct variants.
- **Option A2: Unit and positional tuple variants only**; multi-field variants must wrap a separate `struct`. *Strengths*: Smallest grammar and AST. *Trade-offs*: Forces dozens of single-use helper `struct`s (and extra heap indirections, since `struct` is a heap reference) for multi-field AST/HIR variants.
- **Option A3: Rust-style brace syntax in declarations (`Bin { op: Op }`)**, either with brace construction or with parenthesized construction. *Strengths*: Familiar to Rust users. *Trade-offs*: Brace construction `Bin { op: x }` violates `RFC-0002` §4.4 #1 (breaking `LL(1)` `if` / `while` / `match` headers); declaring with `{}` while constructing with `()` splits declaration and use into two inconsistent syntaxes.

### 6.2 Variant scoping and construction

- **Option B1 (Recommended): Always qualified (`Color.Red`, `ast.BinOp.Add`, `Self.Variant` inside `impl`)**, with no bare variant imports. *Strengths*: Consistent with associated functions (`Point.origin()`) and `RFC-0005` `alias.Item` paths; zero name collisions when multiple enums in one module define `Int`, `Str`, or `Error` (as compiler `TokenKind`, `ExprKind`, and `Type` do); and, combined with rejecting pattern bindings that shadow visible `const`s (§4.4 #2), eliminates Python 3.10's silent-binding footgun. *Trade-offs*: More typing in dense `match` blocks.
- **Option B2: B1 plus contextual `.Variant` shorthand** when an expected enum type is known (as in Swift and Zig). *Strengths*: Shorter in return statements, arguments, and `match` arms. *Trade-offs*: In expression position, a leading `.` on a new line conflicts with `RFC-0002` §4.3 #2's leading-`.` method-chain continuation rule (`s\n .strip()`). Note that choosing B1 now does not foreclose adding `.Variant` exclusively in `match` arm heads later.
- **Option B3: Allow importing bare variant names (`import mod.Color.Red`)**, as in Rust or OCaml. *Strengths*: Short unqualified variant names. *Trade-offs*: Breaks `RFC-0005` §4.2 #4's two-level module/item path rule, reintroduces collisions across enums in the same module, and makes bare identifiers in patterns ambiguous between unit variants and variable bindings.

### 6.3 `match` syntax and statement vs. expression form

> **Note**: [RFC-0015](0015-semicolons-and-block-values.md) keeps Option C1 for its first step and supersedes it in its second step, which adds `match` expressions in whole-statement positions (§4.1, §4.7 there); see the note in §4.12. Blocks there gain tail expressions, and statements end with `;`.

- **Option C1 (Recommended): Statement-level `match x { Pat => { ... } }`** (`case` kept reserved for a migration diagnostic). *Strengths*: Completely uniform with statement-only `if`, statement-only `panic`, brace-delimited blocks without tail expressions (`RFC-0002`), and deferred definite assignment (`RFC-0003`); avoids any `{}` ambiguity between an empty block and an empty `dict` literal; matches `RFC-0004` §6.2's preview of `=>`. Expression `match` remains purely additive later (§4.12). *Trade-offs*: Simple lookup tables require `return` or assigning a pre-declared `let` variable in each arm.
- **Option C2: Support both statement and expression `match` (`let y = match x { Pat => expr }`) in v1**. *Strengths*: Shorter value-mapping tables. *Trade-offs*: Introduces two arm syntaxes (`=> { ... }` vs. `=> expr`), requires expression-level `panic` / `Never` (absent in `RFC-0004` §4.6 #2) or forbids `return`/`panic` inside expression arms, creates `{}` empty-block vs. empty-dict ambiguity, and requires parentheses in control-flow headers (`RFC-0002` §4.4 #1).
- **Option C3: `match x { case Pat { ... } }`** (reusing `case`, no `=>`). *Strengths*: Avoids adding `=>`. *Trade-offs*: Verbose on 40+ arm compiler tables and diverges from `RFC-0004` §6.2's preview of `=>`.

### 6.4 Relationship to `T | None` and `Result<T, E>`

- **Option D1 (Recommended): Coexist with both built-in types unchanged; `match` consumes both natively (`None`/`v` and `Ok(p)`/`Err(p)`)**. *Strengths*: Zero breakage to existing code, golden tests, IR/WAT snapshots, `T | None` implicit widening and null-pointer niche, `Result` `?` / must-use / `main`, and `RFC-0006` / `RFC-0007` signatures, while giving users one unified `match` surface for all tagged types. *Trade-offs*: Three distinct internal tagged-type representations (`Optional`, `Result`, `Enum`) remain in `sema` and backends.
- **Option D2: Rewrite `Result<T, E>` as a standard-library `enum`**. *Strengths*: Conceptually unifies `Result` with user enums. *Trade-offs*: Bare `Ok`/`Err` keywords, `?` propagation, must-use checks, `fn main() -> Result<None, E>`, and `.unwrap()` (which needs conditional `E: Repr` bounds that Typhoon lacks) still require compiler special-casing, while rewriting breaks existing IR/WAT snapshots for negative practical gain.
- **Option D3 *(Rejected)*: Replace `T | None` with an `Option<T>` enum (or extend `is` narrowing to arbitrary enums)**. Replacing `T | None` conflicts directly with accepted `RFC-0006` (`read_line() -> Result<str | None, IoError>`) and `RFC-0007` (`c_str | None`, `c_ptr | None`) APIs and breaks implicit widening; extending `is` narrowing to arbitrary enums has no clean meaning for multi-field variants and blurs reference identity `is`.

### 6.5 Scope of v1 patterns

- **Option E1 (Recommended): Nested patterns plus binding-free `p1 | p2`**; defer guards (`if cond`) and `if let` to follow-up RFCs. *Strengths*: Covers the high-value patterns needed by compilers and JSON/protocol code (combining unit tags with `|`, destructuring AST trees), keeps exhaustiveness purely structural with no arbitrary boolean expressions, and keeps v1 implementation bounded. *Trade-offs*: Guarded arms must use an inner `if`, and single-variant checks use a two-arm `match` until follow-up RFCs land.
- **Option E2: Include pattern guards (`Pat if cond => { ... }`) in v1**. *Strengths*: Directly expresses value-dependent conditions without duplicating fallback code. *Trade-offs*: Complicates decision-tree lowering (a failing guard must resume matching subsequent arms, including across `|` or nested switches, without duplicating bodies on structured wasm) and expands v1 scope.
- **Option E3: Omit `|` patterns from v1**. *Strengths*: Slightly simpler pattern AST and decision-tree lowering. *Trade-offs*: Forces duplicating arm bodies or helper functions across dozens of grouped token/operator cases.

### 6.6 Recursive representation and memory layout (Chosen)

- **Option L1 *(Chosen)*: Automatic SCC recursion detection + three-tier layout (Tier 1 `i32`, Tier 2 ≤ 32 B slot-merged inline, Tier 3 heap with global unit singletons)** (§4.2 #3, §4.7). *Strengths*: Zero manual `Box<T>` (matching GC ergonomics in `docs/DESIGN.md` §5.3 and Kotlin/OCaml); zero wrapper allocations for unit enums (`TokenTag`, `IoErrorKind`) and small sum types (`TokenKind`, `Type`, `Json`); zero bit-reinterpretation so wasm uses plain typed locals and future M5 precise GC has exact pointer maps. *Trade-offs*: Both backends implement all three tiers.
- **Option L2: Always heap-allocate every payload enum (Tier 3 only for payloads; Tier 1 for unit enums)**, similar to OCaml and Kotlin `sealed class`. *Strengths*: ~30% less backend code and simpler `dict` keys. *Trade-offs*: Adds a Boehm heap allocation for every `TokenKind`, `Type`, and `Json` construction (and uncollected linear-memory growth on v1 wasm).
- **Option L3: Rust-style byte-overlapping inline union** for non-recursive enums. *Strengths*: Smallest memory footprint when variants have disjoint large fields. *Trade-offs*: WebAssembly has no untyped register unions (requiring a shadow memory stack for every local enum), and overlapping `ptr` with `i64`/`f64` breaks future M5 precise GC scanning.
- **Option L4: Reject direct value recursion and require explicit `Box<T>`** (Rust / Zig). *Strengths*: Avoids SCC analysis. *Trade-offs*: Contradicts Typhoon's GC-managed data model (`docs/DESIGN.md` §3.8, §4.2, §5.3), where recursive `struct Node { next: Node | None }` already works without boxing.

### 6.7 Smaller fixed choices (Chosen)

- **Maranget usefulness matrix** (§4.4 #3): Single well-known algorithm unifying exhaustiveness, reachability, missing-witness generation, and optional-binding narrowing.
- **Unreachable arms and `|` alternatives are compile-time errors** (§4.4 #3): Continues `sema`'s zero-warning policy and turns forgotten `Enum.` prefixes into immediate errors with targeted hints.
- **Pattern bindings cannot shadow visible `const`s** (§4.4 #2): Rejecting `match code { LIMIT => ... }` prevents silent catch-all binding bugs (over allowing `const` shadowing as `let` does); relaxing `const` names into constant-value patterns later remains strictly additive.
- **Irrefutable wildcards with usefulness-driven `T | None` narrowing** (§4.4 #2): Keeps `_` and variable bindings uniformly irrefutable across all positions while giving `None => ...; text => ...` the expected narrowed `text: str` type (over making bindings match only `Present`, which would break `match opt { v => ... }` exhaustiveness and diverge from `_`).
- **No `@non_exhaustive` in v1** (§4.5 #4, §4.12): Keeps v1 attributes and exhaustiveness simple; extensible standard-library enums such as `IoErrorKind` can be preceded by a small additive `@non_exhaustive` RFC when needed.
- **`@derive(Repr)` outputs `Enum.Variant(...)`** (§4.6 #2, over bare `Variant(...)`): Matches construction syntax verbatim and avoids ambiguous log output when two enums share variant names.
- **`case` stays reserved with a migration diagnostic** (§4.1 #3): Prevents silent confusion for users coming from Python 3.10 `match`/`case`.
- **`pub enum` exposes all variants and fields** (§4.3 #2): Matches `pub struct` (`RFC-0005` §4.4 #2) and keeps future compile-time reflection unblocked (§4.10 #2).
- **`float` literal patterns are forbidden** (§4.1 #3): Avoids `NaN != NaN` and `-0.0 == 0.0` hazards in structural matching.
- **Empty `enum` declarations and empty `match` blocks are forbidden** (§4.2 #1, §4.4 #1): Avoids uninhabited-type edge cases before a `Never` type exists; both can be relaxed compatibly later.

## 7. Unresolved questions

All questions below were resolved on 2026-12-13 (see §8; trade-offs in §6):

1. **Variant payload shapes (§6.1)**: **A1 (Recommended)** support unit (`Red`), positional tuple (`Lit(int)`), and parenthesized named fields (`Bin(op: Op, lhs: Expr)`) vs. **A2** unit and positional tuple only (wrap multi-field data in `struct`) vs. **A3** Rust-style braces in declarations (`Bin { op: Op }`) with parentheses at construction sites?
2. **Variant scoping (§6.2)**: **B1 (Recommended)** require `Enum.Variant` everywhere (`Self.Variant` inside `impl`), with no bare variant imports vs. **B2** additionally allow contextual `.Variant` shorthand when an expected enum type is known vs. **B3** allow importing bare variant names?
3. **`match` form (§6.3)**: **C1 (Recommended)** statement-level `match x { Pat => { ... } }` first (consistent with statement-level `if` and `panic`, with expression `match` additive later) vs. **C2** also support expression-form `let y = match x { Pat => expr }` in v1 vs. **C3** `match x { case Pat { ... } }`?
4. **Relationship to `T | None` and `Result<T, E>` (§6.4)**: **D1 (Recommended)** keep both built-in representations and `is` narrowing unchanged and consume both natively in `match` vs. **D2** rewrite `Result<T, E>` as a standard-library `enum`?
5. **v1 pattern scope (§6.5)**: **E1 (Recommended)** include nested patterns and binding-free `p1 | p2`, leaving guards (`if cond`) and `if let` to follow-up RFCs vs. **E2** include pattern guards `Pat if cond =>` in this RFC vs. **E3** omit `|` patterns from v1?

**To verify during implementation.** The following points have not been measured yet. The implementation PR reports them, and a result that contradicts this RFC reopens the corresponding detail:

- Compile time of large `Stmt::Switch` dispatches (60+ arms, such as a lexer token enum) under `clang -O2` and `wasmtime`.
- Throughput and allocation impact of the Tier 2 inline threshold (24 B vs. 32 B vs. 48 B) on realistic token-stream and type-interning workloads.
- Decision-tree node count and `clang -O2` compile time on multi-column (3-column) tuple `match` statements relative to the `MAX_DECISION_NODES` fallback threshold (§4.8 #2).

## 8. Decision record

| Field | Value |
|---|---|
| **Date** | 2026-12-13 |
| **Status** | Accepted |
| **Outcome** | Accepted with the recommended option for all five questions: (1) unit, positional tuple, and parenthesized named-field variants (§6.1 Option A1); (2) variants always qualified by their enum (`Color.Red`, `Self.Variant`, `ast.BinOp.Add`), with no bare variant imports (§6.2 Option B1); (3) statement-level `match x { Pat => { ... } }`, with `case` kept reserved for a migration diagnostic and expression `match` left to a later RFC (§6.3 Option C1); (4) built-in `T \| None` and `Result<T, E>` kept unchanged, including `is` narrowing, and consumed natively by `match` (§6.4 Option D1); (5) nested patterns and binding-free `\|` alternatives in v1, with pattern guards and `if let` left to follow-up RFCs (§6.5 Option E1). The choices recorded in §6.6–§6.7 stand as written. |
| **Decision rationale** | The project maintainer approved the design with the recommended options for all five questions. The points listed under *To verify during implementation* in §7 remain open: the implementation PR reports them, and a result that contradicts this RFC reopens the corresponding detail. |
