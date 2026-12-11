# RFC-0005: Modules and Imports

- **RFC Number**: 0005
- **Title**: Modules and Imports
- **Status**: Draft
- **Start Date**: 2026-12-11
- **Depends on**: RFC-0001 (Accepted, [#55](https://github.com/Kilerd/typhoon/pull/55)), RFC-0002 (Accepted, [#54](https://github.com/Kilerd/typhoon/pull/54)), RFC-0003 (Accepted, [#57](https://github.com/Kilerd/typhoon/pull/57))
- **Implementation Order**: After RFC-0001 and RFC-0003 land; independent of RFC-0004

## 1. Summary

This RFC lets a Typhoon program span many files while `typhoon build main.ty` still needs no configuration and still produces one native binary:

1. **Files are modules**: The directory of the entry file is the root, and module `a.b` is the file `<root>/a/b.ty`. Imports form an acyclic graph.
2. **Python-style imports**: `import geo`, `import geo.shapes as sh`, and `from geo.shapes import Circle, total_area as sum_area`. `import a.b` binds `b`.
3. **Explicit `pub`**: Items are private to their module by default. `pub` exposes a `fn`, `struct`, `trait`, `const`, or inherent method, and a `pub struct` exposes its constructor and all of its fields.
4. **Coherent `impl` blocks**: Inherent impls stay in the struct's module. `impl Trait for S` follows Rust's orphan rule.
5. **Whole-program compilation**: All modules are checked into one program and emitted as one `.ll` file (or one user `.wasm` module). Entry-module symbols keep their current names, so existing single-file programs compile to byte-identical output. Design options are compared in §6 and listed as review questions in §7.

## 2. Motivation

Today a Typhoon program is a single file. `import` and `from` are reserved keywords that only report `is not supported yet`, and `as` is reserved but unused. Every helper, struct, and trait in a program shares one namespace, nothing can be hidden, and programs and tests cannot share code. Accepted RFCs already depend on modules: `RFC-0001` §4.9 leaves field visibility and cross-module `impl` coherence to this RFC, `RFC-0003` §4.9 anticipates `pub const`, and the IO library planned with `RFC-0004` needs a namespace.

The design must keep each of Typhoon's goals intact:

| Goal | Requirement on modules |
|---|---|
| Python-like readability | Python's `import` / `from` / `as` spelling, and `.` for qualified access, as already used for associated functions (`Point.origin()`). |
| Rust-like strong typing | Module boundaries that the compiler enforces: explicit `pub`, no leaking of private types, and impls whose location is checked. |
| `struct`, not `class` | Visibility rules for struct fields and keyword constructors, and a home for every `impl` block. |
| Compiled, single binary, fast builds | One `.ll` file, one `clang` run, and the same statically linked runtime and `libgc.a`. Each file is read and parsed once. |
| Zero configuration | No manifest and no `__init__` files: `typhoon build main.ty` finds the modules next to `main.ty`. |

## 3. Guide-level explanation

All examples use `RFC-0002` brace-delimited blocks, `RFC-0001` `struct`/`impl`/`@derive`, and `RFC-0003` `let`/`let mut`/`const`, following the recommended options in §4. Each subsection is a separate program; the first line of each listing names its file relative to the root, and `main.ty` is the entry file unless a command names another.

### 3.1 Importing modules and items

A module is a `.ty` file. Its path is its location under the root, with `.` in place of `/`:

```typhoon
# geo.ty
pub fn scale(x: float, k: float) -> float {
    return x * k
}
```

```typhoon
# geo/shapes.ty
pub trait Shape {
    fn area(self) -> float
}

@derive(Repr)
pub struct Circle {
    r: float
}

impl Shape for Circle {
    fn area(self) -> float {
        return 3.14159 * self.r * self.r
    }
}

pub fn total_area<T: Shape>(xs: list<T>) -> float {
    let mut total = 0.0
    for item in xs {
        total = total + item.area()
    }
    return total
}
```

```typhoon
# main.ty
import geo
import geo.shapes as sh
from geo.shapes import Circle, total_area as sum_area

fn main() {
    let cs = [Circle(r=1.0), sh.Circle(r=2.0)]
    print(cs[1], f"{sum_area(cs):.2f}")
    print(f"{geo.scale(sh.total_area(cs), 2.0):.2f}")
    # print(geo.shapes.Circle(r=1.0))      # error: module `geo` has no item `shapes`
}
```

Expected output:

```text
Circle(r=2.0) 15.71
31.42
```

`geo` (`geo.ty`) and `geo.shapes` (`geo/shapes.ty`) are two unrelated modules: a submodule is not a member of its parent. Each declaration binds exactly one name per imported module or item:

| Declaration | Binds | Python binds |
|---|---|---|
| `import geo` | `geo` | `geo` |
| `import geo.shapes` | `shapes` | `geo` (then `geo.shapes.Circle`) |
| `import geo.shapes as sh` | `sh` | `sh` |
| `from geo.shapes import Circle, total_area as sum_area` | `Circle`, `sum_area` | `Circle`, `sum_area` |

### 3.2 `pub` and private items

Everything is private to its module unless marked `pub`. A `pub struct` exposes its type, its keyword constructor, and all of its fields; methods in an inherent `impl` are marked `pub` one by one:

```typhoon
# bank.ty
pub const MIN_BALANCE: int = 10
const FEE: int = 2

@derive(Repr)
pub struct Account {
    owner: str
    balance: int
}

impl Account {
    pub fn open(owner: str) -> Self {
        return Self(owner=owner, balance=MIN_BALANCE)
    }

    pub fn deposit(self, amount: int) {
        self.balance = self.balance + amount - FEE
    }

    fn audit(self) -> bool {
        return self.balance >= MIN_BALANCE
    }
}

pub trait Labeled {
    fn label(self) -> str
}

impl Labeled for Account {
    fn label(self) -> str {
        return f"{self.owner}:{self.balance}"
    }
}

struct Audit { count: int }

# pub fn last_audit() -> Audit { ... }     # error: private struct `Audit` in the public interface of `last_audit`
```

```typhoon
# main.ty
import bank
from bank import Account

fn main() {
    let a = Account.open("ada")
    a.deposit(50)
    let b = Account(owner="bob", balance=500)   # public constructor and fields
    b.balance = b.balance + 1
    print(a, b.label(), bank.MIN_BALANCE)
    # print(bank.FEE)                       # error: constant `FEE` is private to module `bank`
    # a.audit()                             # error: method `audit` of `bank.Account` is private
}
```

Expected output:

```text
Account(owner="ada", balance=58) bob:501 10
```

`b.label()` works without importing `Labeled`: calling a method never requires its trait to be imported, but the trait must be visible (here it is `pub`).

### 3.3 Qualified types and generic associated functions

Qualified names work wherever a type is written, including generic arguments, and an associated function can be called on a qualified generic struct with explicit type arguments:

```typhoon
# collections.ty
pub struct Stack<T> {
    items: list<T>
}

impl<T> Stack<T> {
    pub fn empty() -> Self {
        let items: list<T> = []
        return Self(items=items)
    }

    pub fn push(self, value: T) {
        self.items.append(value)
    }

    pub fn pop(self) -> T {
        return self.items.pop()
    }
}
```

```typhoon
# geo.ty
@derive(Repr)
pub struct Point {
    x: float
    y: float
}

impl Point {
    pub fn origin() -> Self {
        return Self(x=0.0, y=0.0)
    }
}
```

```typhoon
# main.ty
import collections
import geo

fn farthest(points: list<geo.Point>) -> float {
    let mut best = 0.0
    for p in points {
        best = max(best, (p.x * p.x + p.y * p.y) ** 0.5)
    }
    return best
}

fn main() {
    let s: collections.Stack<int> = collections.Stack<int>.empty()
    s.push(10)
    let path: collections.Stack<geo.Point> = collections.Stack.empty()
    path.push(geo.Point(x=3.0, y=4.0))
    path.push(geo.Point.origin())
    print(s.pop(), path.pop(), farthest(path.items))
}
```

Expected output:

```text
10 Point(x=0.0, y=0.0) 5.0
```

### 3.4 Implementing traits across modules

A module may implement its own trait for a struct from another module, or a trait from another module for its own struct. It may not implement a foreign trait for a foreign struct, and inherent methods are always added in the struct's own module. A trait's default methods keep resolving names in the trait's module, so `describe` below can call `geo`'s private helper even when `main` supplies the implementation:

```typhoon
# geo.ty
pub trait Shape {
    fn area(self) -> float
    fn describe(self) -> str {
        return f"{size_word(self.area())} shape of area {self.area():.2f}"
    }
}

fn size_word(area: float) -> str {
    if area > 10.0 { return "large" }
    return "small"
}

pub struct Circle {
    r: float
}

impl Shape for Circle {
    fn area(self) -> float {
        return 3.14159 * self.r * self.r
    }
}
```

```typhoon
# main.ty
import geo

trait Perimeter {
    fn perimeter(self) -> float
}

impl Perimeter for geo.Circle {                 # local trait, foreign struct
    fn perimeter(self) -> float {
        return 2.0 * 3.14159 * self.r
    }
}

struct Square {
    side: float
}

impl geo.Shape for Square {                     # foreign trait, local struct
    fn area(self) -> float {
        return self.side * self.side
    }
}

# impl Eq for geo.Circle { ... }               # error: neither `Eq` nor `geo.Circle` is defined in this module
# impl geo.Circle { ... }                      # error: inherent `impl` for `geo.Circle` must be in module `geo`

fn largest<T: geo.Shape>(xs: list<T>) -> float {
    let mut best = 0.0
    for x in xs {
        best = max(best, x.area())
    }
    return best
}

fn main() {
    let c = geo.Circle(r=1.0)
    print(c.describe(), f"{c.perimeter():.2f}")
    print(Square(side=4.0).describe(), largest([Square(side=1.0), Square(side=2.0)]))
}
```

Expected output:

```text
small shape of area 3.14 6.28
large shape of area 16.00 4.0
```

### 3.5 `main` in other modules, and import cycles

Only the entry module's `fn main()` is the entry point. In any other module, `main` is an ordinary private function, so a module can carry a small self-test and be run on its own:

```typhoon
# stats.ty
pub fn average(a: float, b: float) -> float {
    return (a + b) / 2.0
}

fn main() {
    print(average(1.0, 2.0))
}
```

```typhoon
# main.ty
import stats

fn main() {
    print(stats.average(2.0, 5.0))
    # stats.main()                          # error: function `main` is private to module `stats`
}
```

```text
$ typhoon run main.ty
3.5
$ typhoon run stats.ty
1.5
```

Imports must not form a cycle. If `main.ty` contains `import a`, and:

```typhoon
# a.ty
import b

pub fn ping() -> int { return b.pong() + 1 }
```

```typhoon
# b.ty
import a

pub fn pong() -> int { return 1 }
```

then the compiler reports (primary label on `import a` in `b.ty`, secondary labels on the other imports in the chain):

```text
error: import cycle: main -> a -> b -> a
help: move the declarations that both modules need into a third module that both can import
```

## 4. Reference-level design

> This section specifies the **recommended** option for each design axis in §6–§7. Each rule is stated once.

### 4.1 Lexical changes, grammar, and AST

1. **Tokens (`crates/lexer`)**: Add `TokenKind::Pub` (`"pub"`), the only new keyword. `import`, `from`, and `as` are already reserved. No `.ty` file in the repository uses `pub` as an identifier.
2. **Grammar** (changed productions only; all others are unchanged from `RFC-0001`–`RFC-0003`):

```ebnf
module        ::= NEWLINE* (top_decl (NEWLINE+ top_decl)* NEWLINE*)? EOF
top_decl      ::= import_decl | item
import_decl   ::= 'import' mod_path ('as' IDENT)?
                | 'from' mod_path 'import' import_list
import_list   ::= import_name (',' import_name)*
                | '(' import_name (',' import_name)* ','? ')'
import_name   ::= IDENT ('as' IDENT)?
mod_path      ::= IDENT ('.' IDENT)*

item          ::= derive_attr? 'pub'? struct_decl
                | 'pub'? (fn_decl | trait_decl | const_decl)
                | impl_decl
impl_decl     ::= 'impl' generic_params? impl_target '{' inherent_body '}'
                | 'impl' generic_params? mod_path 'for' impl_target '{' impl_body '}'
impl_target   ::= mod_path ('<' type_arg_list '>')?
inherent_body ::= NEWLINE* (impl_fn (NEWLINE+ impl_fn)* NEWLINE*)?
impl_fn       ::= 'pub'? fn_decl
trait_bounds  ::= mod_path ('+' mod_path)*
type_name     ::= mod_path ('<' type_arg_list '>')?
assoc_call    ::= mod_path '<' type_arg_list '>' '.' IDENT '(' arg_list? ')'
```

   `derive_attr` moves from the start of `struct_decl` to `item`, so it precedes `pub`. Trait impls keep `RFC-0001`'s `impl_body` of plain `fn_decl`s, so `pub` cannot appear in them. `type_name` replaces the `IDENT ('<' type_arg_list '>')?` form of a named type inside `type_expr`.

3. **Grammar constraints**:
   - **Imports first**: Every `import_decl` precedes every `item`. A later one reports ``imports must come before other declarations`` (secondary label on the first item) and is still processed.
   - **Rejected forms**: `import a, b` (help: ``write one `import` per line``); `from m import *` (``wildcard imports are not supported``; help: ``name each item``); `from . import x`, `from .m import x`, and `import .m` (``relative imports are not supported``; help: ``write the module path from the root``); `import` or `from` inside a function body (``imports are only allowed at the top of a module``, replacing ``is not supported yet``).
   - **Line breaks**: The parenthesized `import_list` increments `expr_delim_depth` (`RFC-0002` §4.2), so newlines inside it are skipped. The unparenthesized form ends at the newline, because `,` is not a continuation token. Every `import_decl` ends with `expect_stmt_end`. No new construct puts `{` in expression position, so the `RFC-0002` §4.4 #1 header invariant holds.
   - **Misplaced `pub`**: `pub` is valid only where the grammar shows it. These misplacements get dedicated diagnostics: `pub impl` (``an `impl` block has no visibility``; help: ``mark individual methods `pub` ``); `pub` on a method in a `trait` body or an `impl Trait for S` block (``trait methods take the visibility of their trait``); `pub` on a struct field, as in `pub x: float` (``fields take the visibility of their struct``; help: ``remove `pub`; every field of a `pub struct` is public``); `pub` before `@derive` (``attributes come before `pub` ``); `pub import` and `pub from` (``re-exports are not supported``, §4.4 #5); and `pub` inside a function body.
   - **`impl` headers** (extends `RFC-0001` §4.3 #1, still without backtracking): After `impl` and optional `generic_params`, parse a `mod_path` and optional type arguments. If `for` follows, that path names the trait (type arguments on it report the existing ``generic traits are not supported``) and `impl_target` and an `impl_body` follow; otherwise the path is the target of an inherent impl.
   - **`assoc_call`** (extends `RFC-0001` §4.2 and §4.3 #2): `try_type_args` also applies when the base is a dotted name (`ExprKind::Attribute`s over an `ExprKind::Name`), so `collections.Stack<int>.empty()` parses; §4.3 #5 limits which paths resolve. `.` still cannot start the right operand of `>`, so comparison chains gain no ambiguity. Explicit generic calls such as `geo.max_of<int>(xs)` already parse under `docs/DESIGN.md` §3.9 #3.
   - **Recovery**: `sync_to_item` adds `Pub`, `Import`, and `From` as line-start anchors.
4. **AST (`crates/ast`)**: `Module` gains `imports: Vec<ImportDecl>`, where `ImportDecl` is `Module { path, alias }` or `From { path, names: Vec<(Ident, Option<Ident>)> }`, with spans. `FnDecl`, `StructDecl`, `TraitDecl`, and `ConstDecl` gain `is_pub: bool`. Named types, trait bounds, `ImplDecl`'s trait and target, and `ExprKind::AssocCall`'s target hold a `Path` (a non-empty `Vec<Ident>`) instead of a single `Ident`.

### 4.2 Modules, files, and the import graph

1. **Root and mapping**: The root is the directory that contains the entry file. Module `a.b.c` is the file `<root>/a/b/c.ty`, wherever the importing file is. `a.ty` (module `a`) and a directory `a/` (modules `a.b`, ...) may coexist and are unrelated; there is no `__init__.ty`, and `import a.b` does not require `a.ty`.
2. **Module names**: Every path segment must be an identifier other than a keyword, `self`, `Self`, or a built-in trait name (`Eq`, `Ord`, `Hash`, `Repr`, `Add`, `Sub`, `Mul`, `Div`, `FloorDiv`, `Mod`, `Neg`), so files such as `foo-bar.ty` cannot be imported. The first segment `std` is reserved for a future standard library: ``the `std` module namespace is reserved``.
3. **Exact case**: The loader resolves each segment by listing its directory and comparing names byte for byte, on every file system. With only `geo.ty` present, `import Geo` reports ``cannot find module `Geo` `` with help ``a file named `geo.ty` exists; module names are case-sensitive``, so a program that builds on macOS also builds on Linux.
4. **Discovery**: Starting at the entry file, the loader reads and parses every reachable module exactly once. An unresolvable path reports ``cannot find module `geo.shapes` `` on the import, with a note naming the file it looked for, relative to the root (and, when only a directory `geo/shapes/` exists, help naming a module inside it).
5. **No cycles**: The import graph must be acyclic. A cycle reports ``import cycle: main -> a -> b -> a``: the primary label marks the import that closes the cycle, secondary labels mark the other imports, and help suggests moving shared declarations into a separate module. Every module is reachable from the entry module, so importing the entry module always closes a cycle; that diagnostic adds the note ``the entry module cannot be imported``.
6. **Module order**: Modules are ordered by a depth-first post-order traversal from the entry module that visits imports in source order. Dependencies come before dependents and the entry module comes last. This order fixes constant evaluation (#7), the order of diagnostics, and the order in which functions are emitted, so output is deterministic. A module's top level holds only imports and declarations, and constants are compile-time values, so load order is otherwise unobservable at run time and no module initializer is generated.
7. **Constants**: The current rule that a constant may use only constants declared earlier in its file (`crates/sema/src/consts.rs`) extends across modules. A `const` initializer may use earlier constants of its own module and any visible constant of an imported module (`const TAU: float = 2.0 * geo.PI`); modules are evaluated in #6 order.
8. **Entry point**: The entry point is the `fn main()` declared in the entry module. It is looked up only there, and the missing-`main` diagnostic points at the entry file; an imported `main` does not count. In every other module, `fn main()` is an ordinary function with ordinary visibility.

### 4.3 Names and scopes

1. **Module namespaces**: Each module has one namespace, keyed by `(ModuleId, String)`. It holds the module's declared items (`fn`, `struct`, `trait`, and `const` share one namespace, as today) and its import bindings: module aliases from `import` and items from `from`. Names in it must be unique; a binding that collides with a declaration or another binding reports ``the name `shapes` is defined multiple times`` with both labels and help ``rename one with `as` ``. An import binding obeys the restrictions on path segments in §4.2 #2; for a built-in trait name it reports the existing ``is the name of a builtin trait``.
2. **What imports bind**: `import a.b` binds the last segment, `b`, to module `a.b`, and `import a.b as c` binds `c`. `from a.b import x as y` binds `y` (or `x`) to the item `x` declared in `a.b`, which must be `pub` (§4.4). `from` imports declared items only, never submodules and never the target module's own import bindings. When `geo` has no item `shapes` but `geo.shapes` is a module, `from geo import shapes` reports ``module `geo` has no item `shapes` `` with help ``import the module with `import geo.shapes` ``.
3. **Bare names**: In value position, a name resolves to a local (`RFC-0003` scopes), then to the current module's namespace, then to a built-in, so module-level names shadow built-in functions as user functions do today. In type and bound position, built-in type names resolve first, as today, then type parameters and `Self`, then the current module's namespace. Imported items follow exactly the rules of declared items, including shadowing by locals (`RFC-0003` §4.2 #2).
4. **Module aliases are not values**: Using an alias as a value (`let g = geo`, `print(geo)`) reports ``module `geo` is not a value`` (help: ``access an item with `geo.name` ``). Declaring a local, parameter, `for` or comprehension variable, or type parameter with the same name as a module alias of the current module reports ``the name `shapes` already refers to the module `geo.shapes` `` (help: ``rename the variable, or import the module under another name with `as` ``), so the meaning of `x.y` never depends on whether a local shadows a module.
5. **Qualified names**: When the base of an attribute expression, type name, trait bound, or `impl` path is a single identifier that resolves to a module alias, the next segment resolves among the declared items of that module. A qualified name is exactly `alias.Item`: `geo.shapes.Circle` reports ``module `geo` has no item `shapes` ``, as in #2. Segments after `alias.Item` are ordinary field, method, or associated-function access. Existing rules then apply to the resolved item: `geo.Point` used as a value is ``struct `geo.Point` is a type, not a value``, `geo.area` without a call is a function rather than a value, and `geo.PI = 1.0` assigns to a constant.
6. **Bodies resolve where they are declared**: Every body and default expression resolves names in the module that declares it, never at the site of use or instantiation: function and method bodies, trait default methods (including the copies added to implementing structs), every instance of an unbounded (template) generic, field defaults, and parameter defaults. This includes the visibility checks of §4.4: a template instance can use only members visible from the template's module. For trait defaults this is a semantic requirement, whatever mechanism expands them (`RFC-0001` §4.5.4): a default method that calls a private helper of the trait's module still works when another module implements the trait, and no name in the implementing module can capture a name in the default body.
7. **Display names**: A diagnostic names a struct or trait by its bare name when it belongs to the module that holds the diagnostic's primary label, and by its full path (`geo.shapes.Circle`) otherwise; a message about another module's function, constant, or method names that module or the struct's path (``constant `FEE` is private to module `bank` ``, ``method `audit` of `bank.Account` is private``). Diagnostics for single-file programs therefore do not change. Run-time text, both derived `Repr` and the `<Point object>` fallback, always uses the bare struct name on both backends, as Python dataclasses do.

### 4.4 Visibility

1. **Private by default**: Top-level items and the functions in inherent `impl` blocks are private to their module unless marked `pub`. Using a private item from another module reports, for example, ``constant `FEE` is private to module `bank` `` with a secondary label on the declaration and help ``mark it `pub` ``.
2. **What `pub` exposes**:
   - `pub fn`, `pub const`, and `pub trait` expose the item.
   - `pub struct` exposes the type, its keyword constructor, and **all of its fields** for reading and writing. Fields have no visibility of their own.
   - A `pub fn` in `impl S { ... }` exposes that method or associated function to every module that can see `S`.
   - Trait methods (required methods, default methods, and the methods of every `impl Trait for S`) take the visibility of the trait: a call `x.m()` that resolves to a method of trait `Tr` is allowed in a module only when `Tr` is declared in that module or is `pub`. Built-in traits (`Eq`, `Ord`, `Hash`, `Repr`, `Add`, `Sub`, `Mul`, `Div`, `FloorDiv`, `Mod`, `Neg`) and therefore all `@derive` methods are visible everywhere.
   - Operators and built-ins that dispatch to a dunder method (`a * b`, `==`, `<`, `print`, `hash`, `sorted`) follow the visibility of that method: an inherent `fn __mul__` without `pub` makes `v * 2.0` an error outside its module, while operators implemented through built-in traits work in every module.
3. **Trait methods need no import**: Because members share `RFC-0001`'s flat namespace, `c.describe()` resolves without importing `Shape` (unlike Rust, where the trait must be in scope). Only naming a trait, in a bound or an `impl` header, needs `geo.Shape` or a `from` import.
4. **No private types in public interfaces**: The interface of a `pub` item must not name a struct or trait that is private to its module. The interface is: the parameter types, return type, and generic bounds of a `pub fn`, and of a `pub fn` in the inherent `impl` of a `pub struct`; the field types and generic bounds of a `pub struct`; the method signatures of a `pub trait`; and the type of a `pub const`. A violation reports ``private struct `Audit` in the public interface of `last_audit` `` with a secondary label on `Audit` and help ``make `Audit` pub, or make `last_audit` private``. Bodies, default expressions, and private items are not restricted. Items of other modules can be named only if they are `pub`, so no public interface can expose a type that its users cannot name.
5. **No re-exports**: `pub` does not apply to `import` or `from` (§4.1 #3), and a module's import bindings are invisible to other modules (§4.3 #2). Every public item therefore has exactly one path, through the module that declares it, which keeps display names (§4.3 #7), symbols (§4.6 #3), and the orphan rule (§4.5) tied to a single home. A facade module can delegate with a `pub fn`. Adding `pub from m import x` later is backward compatible.

### 4.5 `impl` blocks across modules

1. **Inherent impls**: `impl S { ... }` must be in the module that declares `S`, whether the target is written `Circle` (through a `from` import) or `geo.Circle`; `impl geo.Circle { ... }` reports ``inherent `impl` for `geo.Circle` must be in module `geo` ``. Several inherent impls in that module merge as in `RFC-0001` §4.5.3.
2. **Orphan rule**: `impl Trait for S` requires `Trait` or `S` to be declared in the current module. Built-in traits are declared in no module, so `impl Eq for geo.Point` is rejected everywhere except in `geo` (``neither `Eq` nor `geo.Point` is defined in this module``; help: ``implement it in module `geo`, or wrap the struct in a local struct``). Built-in target types remain rejected (`RFC-0001` §4.5.2), and the generic-target rules of `RFC-0001` §4.5.2 apply unchanged to qualified targets such as `impl<T> Describe for collections.Stack<T>`.
3. **Coherence**: Duplicate implementations are found by `(TraitId, StructId)` across the whole program, with both locations labeled. The orphan rule limits each pair to two candidate modules. `@derive` appears only on a struct's declaration, so derived implementations always live in the struct's module.
4. **Member names across modules**: The flat member namespace of `RFC-0001` §4.5.3 is checked over every impl of `S` in the program, including private methods and impls in other modules; a conflict labels both declarations.
5. **Dunder methods stay in the struct's module**: Protocol dispatch (printing, `==`, ordering, hashing, `dict` and `set` keys, and operators) is registered per struct for the whole program (`docs/DESIGN.md` §3.11), so every dunder method of `S` (`__repr__`, `__eq__`, `__lt__`, `__hash__`, `__add__`, and the other operator methods) must come from the module that declares `S`: from `@derive`, an inherent `impl`, or an `impl Trait for S` in that module. An `impl Trait for S` elsewhere that writes or inherits a dunder method reports ``dunder method `__repr__` of `geo.K` must be defined in module `geo` ``. Without this rule, a private trait in another module could change how `geo` prints, compares, or hashes its own values.
6. **Generics**: A bounded generic item is checked once, in its declaring module. Monomorphized instances are keyed by item and type arguments across the program, so `geo.total_area<Circle>` used from two modules is emitted once.

### 4.6 Whole-program pipeline, symbols, and backends

1. **Loading**: A new crate, `crates/loader` (depending on `diag`, `ast`, and `parser`), defines a `SourceProvider` trait for reading a file and listing a directory (the listing serves §4.2 #3) and loads the module graph of §4.2 into a caller-owned `SourceMap`, so one diagnostic can label `main.ty` and `geo.ty` together; `crates/diag` already renders labels from several files. `driver` uses a file-system provider, and tests use an in-memory one.
2. **Checking**: `sema::check_program(&[ParsedModule])` takes the modules in §4.2 #6 order and produces a single `hir::Program`: it collects the items of all modules, then checks bodies. Type, struct, and function IDs are program-wide, so two structs named `Point` in different modules are distinct types. `check_module` remains for one file; there, an import reports ``cannot find module `geo` `` (help: ``compile the entry file by path to load its imports``).
3. **Symbols**: Entry-module items keep their current bare symbols (`ty_user_area`, `ty_method_Point.dist`), so the LLVM IR and WAT snapshots of every existing single-file program stay byte-identical. Items of a non-entry module `a.b` use the qualified name `a$b$Name` wherever a symbol contains an item name: `ty_user_geo$area`, `ty_method_geo$shapes$Circle.area`, `ty_builtin_hash.Lgeo$Point.G`, and type arguments inside instance symbols. `$` is valid in unquoted LLVM identifiers (`[-a-zA-Z$._][-a-zA-Z$._0-9]*`) and never appears in a Typhoon identifier, so qualified symbols cannot collide with each other or with bare ones.
4. **Backends**: Today `codegen` and `codegen-wasm` expose only source-text entry points (`compile_to_llvm_ir` and `compile_to_wasm`) that parse and check internally, and their emitters are private. Each gains a public entry that takes a checked `&hir::Program` (such as `emit_program`), and the existing entry points become single-file wrappers around it; emission itself is unchanged and takes every symbol from the HIR. A program still compiles to one `.ll` file and one `clang` invocation, linked with `libtyphoon_runtime.a`, the static `libgc.a`, and system libraries exactly as today; the wasm target still produces one user module plus the shared runtime module and loader.
5. **Build cost**: Front-end work stays linear in total source size. Compiling each module with its own `clang` run would multiply `clang`'s fixed start-up cost, which dominates build time today, and would lose cross-module inlining, so it is not done. At `-O0` every function of an imported module is emitted, including unused ones; at `-O2` unused `internal` functions are removed.

### 4.7 Tooling, tests, and the playground

1. **Driver and CLI**: `compile_path(entry, opts)` runs the loader, `check_program`, and the backends' HIR entry points; `typhoon build`, `run`, and `emit-ir` use it. `compile_source(name, src, opts)` remains for one in-memory file (§4.6 #2). `bench/<name>/main.ty` and `bench/compile_time.py` need no change.
2. **Golden tests**: A case is either a top-level `*.ty` file or a subdirectory containing `main.ty`, named after the subdirectory as a file case is named after its stem (`run/<dir>`, `wasm/run/<dir>`); other `.ty` files in that subdirectory are its modules, and `# error:` matches diagnostics from any of them. Because `collect_dir` currently ignores subdirectories, `manifest_check` rejects every layout in which a case could silently not run: a subdirectory of `tests/run`, `tests/fail`, or `examples` without `main.ty`; a `foo.ty` beside a `foo/` case; any golden directive (`# expect:`, `# error:`, `# milestone:`, and the others) outside a case's `main.ty`; a `.ty` file in a case directory that its `main.ty` does not reach; and an `import` in a top-level file case, whose root would be the shared test directory.
3. **New cases**: The §3 programs become `tests/run/<case>/` cases on both backends. `tests/fail` gains a case for each diagnostic in §4.1–§4.5, including case mismatch, `std`, importing the entry module, a local named like a module alias, `pub` on a field, a private dunder operator, a dunder in a foreign `impl`, private types in public interfaces, and a cross-module member conflict. IR and WAT snapshots of a two-module program pin the `$` symbols. The other suites that scan only top-level `.ty` files (IR and WAT snapshots, lexer and parser example tests, CLI and playground tests) stay single-file, so multi-file programs are covered by the golden suite and these two snapshots.
4. **Playground**: The playground keeps its single-file path (`parse_module`, `check_module`, and the backends' source-text entries) and does not use the loader. When the parsed file has imports, it reports ``the playground compiles a single file; `import` needs the command-line compiler`` instead of type-checking it. `pub` joins `TYPHOON_KEYWORDS` in `web/main.js`, verified with `web/build.sh`.
5. **Migration and gate**: No existing program changes meaning or output. The gate is full CI (`fmt`, `clippy`, native and wasmtime golden tests), zero diff in existing IR and WAT snapshots, a playground build, and the Go-comparison benchmarks (`bench/run.sh`) with no regression.

### 4.8 Superseded decisions in `docs/DESIGN.md` and `RFC-0001`

Upon acceptance, these sections are updated:

- **`docs/DESIGN.md` §3.3**: Top-level declarations gain `pub`, imports must precede them, and the entry-point rule of §4.2 #8 is added.
- **`docs/DESIGN.md` §3.10**: The staged-syntax row for modules (`import foo`, `from foo import bar`, M4) becomes this design, noting that `import a.b` binds `b`.
- **`docs/DESIGN.md` §3.11**: Rule 1's default methods copied into each implementing struct resolve names in the trait's module (§4.3 #6), and rule 5's exclusion of retroactive impls, with the note that only the declaring struct can implement a user trait, gives way to the orphan rule (§4.5 #2), which also resolves the retroactive-impl sub-question of §9 #1.
- **`docs/DESIGN.md` §4.5**: Name mangling gains the `$`-qualified names of non-entry modules.
- **`docs/DESIGN.md` §6.1**: The crate table adds `loader` (`SourceProvider` and module discovery), `check_program` in `sema`, HIR entry points in `codegen` and `codegen-wasm`, and entry paths in `driver` and `cli`; `playground` stays single-file.
- **`docs/DESIGN.md` §6.2.1 #5**: Differential wasm tests also run subdirectory cases (`wasm/run/<dir>`).
- **`docs/DESIGN.md` §6.3**: The pipeline starts with `loader (module graph, cycle check)`, then lexes and parses each file, then runs `sema` over the whole program.
- **`docs/DESIGN.md` §7.1**: Golden tests accept subdirectory cases with `main.ty`.
- **`docs/DESIGN.md` §8 (M4)**: The `import` item points to this RFC.
- **`RFC-0001`**: §4.2 and §4.3 #2 (`assoc_call` on a bare identifier only) and §4.3 #1 (`impl` headers) extend to paths (§4.1 #3); §4.3 #3's `sync_to_item` anchors gain `Pub`, `Import`, and `From`; §4.4's `Ident` fields for names become `Path`s; §4.5.2's requirement that `impl` targets be structs of the current module now applies to inherent impls only, with trait impls governed by §4.5 #2; and §4.6's statement that symbol mangling needs no change holds for the entry module only (§4.6 #3).

### 4.9 Interactions with future RFCs

- **Package manifest (`typhoon.toml`)**: A manifest found by searching upward from the entry file can later define the root, which is a non-breaking extension of §4.2 #1. Dependencies would appear as additional first path segments. The acyclic module graph also permits per-module caching later.
- **Standard library**: `std` (§4.2 #2) will hold the IO library anticipated by `RFC-0004`, as in `import std.io`.
- **`RFC-0004` (Error Handling)**: The built-ins it adds (`Result`, `Ok`, `Err`, `panic`, `int.parse`) are visible in every module without an import. An error struct keeps one identity across modules, so `?`'s requirement of an identical error type holds for `geo.ParseError` everywhere. The two RFCs can be implemented in either order.
- **Opt-in value structs (`@value struct`)**: Attributes precede `pub`, so the attribute composes as `@value` followed by `pub struct`. If per-field visibility is revisited together with value-struct invariants, moving from §6.4b Option F1 to F2 would be breaking, while an opt-in private-field marker would not.

## 5. Drawbacks

1. **`import a.b` differs from Python**: It binds `b`, where Python binds `a`, and `a.b.x` is not a valid path. Python users must learn the rule, and two imported modules with the same last segment need `as`.
2. **No import cycles**: Types that refer to each other (`a.Node` holding a `b.Edge | None`, and the reverse) must live in one file.
3. **No field encapsulation**: Fields are as visible as their struct, so a module cannot protect a struct's invariants from other modules. Adopting per-field visibility later (§6.4b Option F2) would break programs.
4. **Whole-program builds**: Every build checks every module, there is no separate compilation or incremental cache yet, and `-O0` builds emit unused functions from imported modules.
5. **Program-wide member namespace**: Because trait methods share a struct's flat namespace (`RFC-0001` §4.5.3), a trait impl in one module can conflict with a private method name in another.
6. **Running a nested module directly moves the root**: `typhoon run geo/shapes.ty` makes `geo/` the root, so that module's root-relative imports no longer resolve until a manifest can fix the root (§4.9).
7. **Single-file playground**: The browser playground cannot demonstrate modules yet.

## 6. Alternatives

The axes are independent except: §6.1 and §6.2b do not apply under §6.2 Option R3, which replaces module paths with file paths; §6.1b applies only under §6.1 Option A; §6.4b applies only under §6.4a Option V1; §6.6 Option E2 and the visibility wording of §6.9 assume V1 (under V2, a `main` without a leading underscore would be public); and §6.8 Option U2 would make a directory, not a file, the unit to which §6.2–§6.6 apply.

### 6.1 Import syntax

- **Option A (Recommended): Python style**: `import geo`, `import geo.shapes as sh`, `from geo.shapes import Circle, area as shape_area`, with `.` for qualified access. *Strengths*: All three keywords are already reserved; `docs/DESIGN.md` §3.10 and `RFC-0002` §4.8 already show this form; `.` matches `RFC-0001`'s `Point.origin()`; familiar to Python users. *Trade-offs*: `geo.area()`, `p.area()`, and `Point.origin()` look alike, so the compiler distinguishes them by resolving the base name, which requires the alias rule of §4.3 #4.
- **Option B: Rust style**: `use geo::shapes::{Circle, area}`, with `geo::area()` at use sites. *Strengths*: Paths are lexically distinct from values, and grouped imports are compact. *Trade-offs*: Adds a `::` token, path expressions, and a `use` keyword; contradicts `docs/DESIGN.md` §3.10 and `RFC-0002` §4.8; modules would use `::` while associated functions use `.`, unless `RFC-0001` changes too.
- **6.1b Binding of `import a.b`**: **Option B1 (Recommended): Bind the last segment, `b`**. *Strengths*: The bound name is the module that was asked for; qualified names stay short (`shapes.Circle`); matches Go's import of `geo/shapes` and Rust's `use geo::shapes`. *Trade-offs*: Differs from Python (§5 #1). **Option B2: Bind the first segment, `a` (Python)**. *Strengths*: Python muscle memory. *Trade-offs*: Submodules must become members of their parent's namespace, competing with the parent's items; every use needs the full path (`geo.shapes.Circle`), replacing the two-segment `alias.Item` rule (§4.3 #5) and the items-only `from` (§6.9) with nested module paths; a parent module must exist or be synthesized for every directory.

### 6.2 Root directory and `std`

- **Option R1 (Recommended): The entry file's directory is the root**, with a manifest-based root as a later extension. *Strengths*: Zero configuration; precedent in `rustc main.rs`, which resolves `mod` files without Cargo; the extension is non-breaking. *Trade-offs*: The root depends on which file is built (§5 #6).
- **Option R2: Require a `typhoon.toml` manifest**. *Strengths*: The root is fixed regardless of the entry file, and a package name is available for future dependencies. *Trade-offs*: A one-file program needs an extra file before it can import anything, as Go has required `go.mod` since 1.16.
- **Option R3: Import by relative file path** (Zig's `@import("geo.ty")`). *Strengths*: No root and the simplest loader. *Trade-offs*: Module identity depends on how and where a path is written (`../geo.ty` vs. `geo.ty`), requiring path canonicalization; adds string-literal import syntax.
- **6.2b Reserve `std`**: **Option S1 (Recommended): Reserve the first segment `std`**. *Strengths*: A standard library can later claim `std.io` without breaking a user's `std.ty`. *Trade-offs*: No user module can be named `std`. **Option S2: Do not reserve it**. *Strengths*: No restriction today. *Trade-offs*: The standard library later needs another name or breaks programs.

### 6.3 Import cycles

- **Option K1 (Recommended): Forbid cycles and report the chain**. *Strengths*: A deterministic module order matches the existing declared-earlier rule for constants, keeps the loader simple, and allows caching later; relaxing to K2 later is backward compatible. *Trade-offs*: Mutually referential types must share a file (§5 #2).
- **Option K2: Allow cycles**. *Strengths*: Mutually referential types can live in separate files, as within a Rust crate. *Trade-offs*: Requires collecting items across a cycle before checking any signature, evaluating constants on demand with cycle detection, and a separate rule against importing the entry module.

### 6.4 Visibility

These are two separate questions: visibility of top-level items (6.4a), and of struct fields (6.4b, which presupposes V1).

- **6.4a Top-level items**:
  - **Option V1 (Recommended): Explicit `pub`, private by default**. *Strengths*: API boundaries are visible and checked, consistent with strong typing; one new keyword with no conflicts in the corpus; `RFC-0003` §4.9 already anticipates `pub const`. *Trade-offs*: Every exported item needs `pub`, and Python users expect everything to be public.
  - **Option V2: Leading underscore means private** (Dart's model). *Strengths*: No new keyword; turns a Python convention into a checked rule. *Trade-offs*: Public by default, so APIs leak easily; changing an item's visibility means renaming it at every use.
  - **Option V3: Capitalization** (Go's model). *Strengths*: Visibility is visible at every use. *Trade-offs*: Conflicts with `snake_case` functions and `PascalCase` structs: a struct could never be private and a function never public without breaking naming conventions.
- **6.4b Struct fields** (under V1):
  - **Option F1 (Recommended): Fields are as visible as their struct**. *Strengths*: Data structs stay short; keyword constructors work across modules (`geo.Point(x=1.0, y=2.0)`); matches Python dataclasses. *Trade-offs*: No encapsulation of invariants; switching to F2 later is breaking (§5 #3).
  - **Option F2: Per-field `pub`, private by default (Rust)**. *Strengths*: Strongest encapsulation; invariants can be guarded by a `pub fn new`. *Trade-offs*: Data structs become `pub struct P { pub x: float, pub y: float }`, and a struct with any private field cannot be built with its keyword constructor outside its module.

### 6.5 Trait implementations across modules

- **Option O2 (Recommended): Rust's orphan rule**. *Strengths*: Supports both a local trait for a foreign struct and a foreign trait for a local struct (resolving the retroactive-impl question in `docs/DESIGN.md` §9 #1); each pair has at most two candidate modules, so future packages cannot introduce conflicting impls independently. *Trade-offs*: A foreign trait for a foreign struct needs a local wrapper struct.
- **Option O1: Every impl in the struct's module** (as written in `RFC-0001`). *Strengths*: All behavior of a struct is in one module. *Trade-offs*: No retroactive impls; `Perimeter for geo.Circle` in §3.4 is impossible.
- **Option O3: No location restriction, only a program-wide duplicate check**. *Strengths*: Maximum flexibility now. *Trade-offs*: Once packages exist, two dependencies can implement the same foreign pair and the program stops building without either being wrong; tightening to O2 later is breaking, while O1 and O2 can be relaxed compatibly.

### 6.6 `main` in a non-entry module

- **Option E2 (Recommended): An ordinary function, private under V1**. *Strengths*: A module can carry a self-test runnable with `typhoon run stats.ty`, replacing Python's `if __name__ == "__main__"` without any top-level code. *Trade-offs*: `main` has two roles depending on which file is built, and nested modules with root-relative imports cannot be run this way yet (§5 #6).
- **Option E1: A compile error**. *Strengths*: `main` has one meaning. *Trade-offs*: A self-test needs its own entry file.

### 6.7 Playground

- **Option P1 (Recommended): Single file, with a clear error on `import`**. *Strengths*: No UI or crate changes now; a later multi-file playground can adopt the loader with an in-memory `SourceProvider` without changing the language. *Trade-offs*: Modules cannot be demonstrated in the browser (§5 #7).
- **Option P2: A multi-tab editor now**. *Strengths*: Modules can be demonstrated immediately. *Trade-offs*: Editor, state, and sharing work, moving the playground onto the loader and the HIR entry points, and separate verification because the playground build is not part of PR CI.

### 6.8 Module unit

- **Option U1 (Recommended): One file is one module**. *Strengths*: Everything a module declares, private helpers included, is in one file; a one-file program is already a module; visibility, cycle detection, symbols (`geo$shapes$Circle`), and diagnostic paths (`geo.shapes.Circle`) all key on a file; each file can carry a self-test `main` (§6.6). *Trade-offs*: Mutually referential types must share a file (§5 #2), and a large module cannot be split across files without making its internals `pub`.
- **Option U2: One directory is one module** (Go packages). All `.ty` files directly in a directory share one namespace, including private items, and `import geo.shapes` names the directory `geo/shapes/`. *Strengths*: Files of one package can refer to each other freely, which eases §5 #2 without allowing cycles between packages, and a package can be split across files without widening visibility. *Trade-offs*: Visibility becomes per directory, so a private helper is visible to every file of its package; every `.ty` file beside `main.ty` joins the entry package, so two self-test `main`s in one directory collide; items within a package need cross-file collection and on-demand constant ordering, as K2 does across modules; symbols keep the `$` form but diagnostics must name the declaring file separately. Switching units later in either direction breaks programs.

### 6.9 Smaller fixed choices

Each choice below is backward compatible to relax later, while the reverse would break programs:

- **No re-exports (§4.4 #5)** instead of `pub from m import x`: one path per public item.
- **No wildcard or relative imports (§4.1 #3)**: every bound name is spelled out, and every module has one path.
- **A local named like a module alias is an error (§4.3 #4)** instead of shadowing the alias (as a local `int` shadows `int.parse` in `RFC-0004`): `shapes.area()` never silently switches from a module call to a method call.
- **`from` imports items only (§4.3 #2)** instead of also submodules: a module is always bound by `import`.
- **Trait methods take the trait's visibility (§4.4 #2)** instead of always being public: a module can implement a private helper trait for a public struct without exposing its methods.
- **Private types in public interfaces are an error (§4.4 #4)** instead of a warning or nothing: no public signature can expose a type that its users cannot name.
- **Inherent impls only in the struct's module (§4.5 #1)** instead of extension methods anywhere: every inherent method of a struct is found in one module.
- **Dunder methods only in the struct's module (§4.5 #5)** instead of resolving each protocol call by the visibility at its use site: a struct prints, compares, and hashes the same way in every module.

## 7. Unresolved questions

Each question has a recommended answer; trade-offs are in the referenced subsection.

1. **Import syntax (§6.1, applies unless R3)**: Option A Python style (Recommended) vs. B Rust style? **1b** (applies under A): bind the last segment `b` (B1, Recommended) vs. the first segment `a` (B2)?
2. **Root (§6.2)**: R1 entry directory with a later manifest-based root (Recommended) vs. R2 required manifest vs. R3 relative file paths? **2b** (applies under R1 or R2): reserve `std` (S1, Recommended) vs. not (S2)?
3. **Import cycles (§6.3)**: K1 forbid (Recommended) vs. K2 allow?
4. **Visibility (§6.4)**: **4a** V1 `pub` (Recommended) vs. V2 leading underscore vs. V3 capitalization? **4b** (applies under V1): F1 fields as visible as the struct (Recommended) vs. F2 per-field `pub`?
5. **Trait implementations (§6.5)**: O2 orphan rule (Recommended) vs. O1 struct module only vs. O3 unrestricted?
6. **`main` in a non-entry module (§6.6)**: E2 ordinary function, private under V1 (Recommended) vs. E1 error?
7. **Playground (§6.7)**: P1 single file (Recommended) vs. P2 multi-tab editor?
8. **Module unit (§6.8)**: U1 one file per module (Recommended) vs. U2 one directory per module?
9. **Smaller fixed choices (§6.9)**: Confirm all eight as written (Recommended), or name the ones to reopen?

## 8. Decision record

| Field | Value |
|---|---|
| **Date** | TBD |
| **Status** | Draft |
| **Outcome** | Pending review of §7 questions 1–9. |
| **Decision rationale** | Pending. |
