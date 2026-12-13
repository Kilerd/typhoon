# RFC-0012: Source-Written Standard Library Modules

- **RFC Number**: 0012
- **Title**: Source-Written Standard Library Modules
- **Status**: Accepted
- **Start Date**: 2026-12-13
- **Decision Date**: 2026-12-13
- **Depends on**: RFC-0005 (Accepted, [#60](https://github.com/Kilerd/typhoon/pull/60)), RFC-0006 (Accepted, [#69](https://github.com/Kilerd/typhoon/pull/69)), RFC-0007 (Accepted, [#70](https://github.com/Kilerd/typhoon/pull/70))
- **Related**: RFC-0009 (Bytes and Growable Buffers, Accepted, [#74](https://github.com/Kilerd/typhoon/pull/74)), RFC-0010 (Standard Library Services, Accepted, [#75](https://github.com/Kilerd/typhoon/pull/75)), RFC-0011 (Compound Assignment, Accepted, [#78](https://github.com/Kilerd/typhoon/pull/78))
- **Implementation Order**: After RFC-0005, RFC-0006, and RFC-0007 (all implemented); independent of RFC-0008, RFC-0009, RFC-0010, and RFC-0011. Scheduled in milestone `H2` of `docs/DESIGN.md` §8 as the foundation for later library RFCs (`std.json`, `std.http`, and reusable libraries shared with the self-hosted compiler in `B2`–`B5`).
- **Tracking**: [#82](https://github.com/Kilerd/typhoon/pull/82)

## 1. Summary

This RFC defines the compiler mechanism for writing standard library modules in Typhoon source code and embedding them inside the compiler binary, without adding any standard library APIs of its own:

1. **Embedded source modules**: Standard library `.ty` files live in `crates/std-sources/std/` and are embedded via `include_str!`, keeping version lockstep, single-binary distribution, and `cargo package` compatibility (§4.1).
2. **Exclusive `std` lookup and isolation**: `import std.*` resolves against the source table (module-first) then the virtual table (`RFC-0006`), never loading user `std/` files. Modules are purely source or purely virtual, acyclic, and cannot import non-`std` modules (§4.2).
3. **Virtual bridge, no `extern` in v1**: Source `std` modules import virtual `std` modules for runtime primitives and forbid `extern` blocks in v1 (narrowing `RFC-0007` §4.6 #4, §4.14 #3, and §4.15 #2). `RFC-0005` visibility/coherence rules apply, and every `std` generic is definition-checked (§4.3–§4.5).
4. **Diagnostics and native-only modules**: Embedded sources use `<std>/<rel>.ty` paths in `SourceMap`; `Targets::NativeOnly` modules are rejected on wasm and in the playground via `RFC-0007` §4.10 (§4.5–§4.6).
5. **Unified entry points and zero diff**: All five single-file `check_module` callers (including `playground`) move onto `typhoon-loader` + `MemoryProvider`, preserving existing diagnostics and keeping LLVM IR and user `.wasm` byte-identical when no source `std` module is imported (§4.7–§4.8).
6. **Injectable test table**: Production `STD_SOURCE_MODULES` starts empty until the first library RFC lands; an explicit `StdSources` value lets tests cover the full pipeline end-to-end (§4.9).

Design options are compared in §6, resolved questions and implementation verification items are in §7, and the decision record is in §8.

## 2. Motivation

Today every standard library module (`std.env`, `std.io`, `std.fs`) is *virtual* (`RFC-0006` §4.1): `crates/loader` skips every `std.*` path, `crates/sema/src/stdlib.rs` hardcodes each item in `STD_MODULES` / `STD_ITEMS`, both backends lower `ExprKind::StdCall`, and `crates/runtime` implements every function in Rust (plus WebAssembly host imports).

Virtual modules fit leaf OS and runtime operations (file descriptors, clocks, signals, sockets), but do not scale to higher-level libraries:

- **Pure-logic libraries** (JSON encoding, HTTP/1.1 framing and routing, reusable compiler helpers for `H2`–`H3` and `B2`–`B5` in `docs/DESIGN.md` §8) consist of structs, traits, methods, generics, and loops over `str` and `bytes`. Wiring every item through `sema` tables, both code generators, and `crates/runtime` duplicates language features the compiler already has.
- **Generic composition**: APIs such as a server parameterized by a user-implemented `pub trait` rely on Typhoon's monomorphization and trait checking, which virtual tables cannot express.
- **Self-hosting reuse**: Writing upper-layer standard libraries in Typhoon exercises the compiler's own module system and lets the self-hosted compiler (`B2`–`B5`) reuse the same `.ty` sources.

`RFC-0006` §6.7 (Option F3) anticipated this architecture: leaf primitives remain in virtual `std` modules backed by `crates/runtime`, while higher layers move into Typhoon source embedded in the compiler.

| Goal | Requirement on source-written `std` modules |
|---|---|
| Python-like readability | Imported with existing `import std.<mod>` / `import std.<mod>.<Item>` syntax (`RFC-0005`, `RFC-0006`). |
| Rust-like strong typing | Checked by whole-program `sema`: explicit `pub`, no leaked private types, definition-checked generics, coherent `impl`s. |
| `struct`, not `class` | Exports ordinary `pub struct`, `pub trait`, and `impl` blocks composable under `RFC-0005`'s orphan rule. |
| Compiled, single binary, fast builds | Embedded via `include_str!`; no external `std/` directory to install or ship; parsed on demand only when imported. |
| Performance close to Go | Emitted `internal` in the same LLVM IR module, enabling cross-module inlining and dead-code elimination under `clang -O2`. |
| Two backends, one behavior | Portable source `std` modules compile identically natively, on wasm, and in the playground; native-only modules fail at compile time on wasm. |

## 3. Guide-level explanation

> **Note**: This RFC defines only the compiler mechanism and introduces no standard library APIs. The module names `std.textfmt`, `std.textfmt.wrap`, and `std.native_demo` below are **illustrative only**; real modules are specified by their own later RFCs.

All examples use the accepted syntax of `RFC-0001`–`RFC-0006`.

### 3.1 Using a source-written standard library module

A source-written `std` module is ordinary Typhoon code that may import virtual `std` modules and export `pub` constants, structs, traits, functions, and methods:

```typhoon
# <std>/textfmt.ty  (compiler-embedded illustrative module)
import std.io
import std.fs

pub const DEFAULT_WIDTH: int = 8

pub trait Format {
    fn format(self) -> str
}

pub struct Boxed {
    label: str
    _pad: str
}

impl Boxed {
    pub fn new(label: str) -> Self {
        return Self(label=label, _pad=" ")
    }

    pub fn render(self) -> str {
        return surround(self.label, self._pad)
    }
}

fn surround(text: str, pad: str) -> str {
    return f"[{pad}{text}{pad}]"
}

pub fn read_trimmed(path: str) -> Result<str, io.IoError> {
    let raw = fs.read_text(path)?
    return Ok(raw.strip())
}
```

User code imports it like any other `std` module across the CLI (`typhoon run main.ty`), single-file in-memory compilation, and the browser playground:

```typhoon
# main.ty
import std.textfmt
import std.textfmt.Boxed
import std.textfmt.Format

struct Tag { name: str }

impl Format for Tag {
    fn format(self) -> str {
        return Boxed.new(self.name).render()
    }
}

fn main() {
    let t = Tag(name="ok")
    print(t.format(), textfmt.DEFAULT_WIDTH)
    # print(textfmt.surround("a", " "))   # error: function `surround` is private to module `std.textfmt`
}
```

Expected output (identical natively, under Node.js `--target wasm`, under `wasmtime`, and in the playground):

```text
[ ok ] 8
```

`std.textfmt` uses `std.io` and `std.fs` through ordinary `import`s without touching the runtime; `surround` remains private under `RFC-0005` §4.4; `Tag` implements `pub trait Format` under the orphan rule; and stateful internal fields like `_pad` follow the leading-underscore convention (§4.4 #3).

### 3.2 Standard submodules and namespace isolation

Source `std` modules may define submodules (`std/textfmt/wrap.ty` for `std.textfmt.wrap`) and import each other:

```typhoon
# <std>/textfmt/wrap.ty  (illustrative submodule)
pub fn bracket(s: str) -> str {
    return f"<{s}>"
}
```

```typhoon
# main.ty
import std.textfmt.wrap as w

fn main() {
    print(w.bracket("hi"))
}
```

Expected output:

```text
<hi>
```

A user's local `std.ty` or `std/` directory is never loaded by `import std.*`. Given `project/main.ty` containing `import std.custom` beside `project/std/custom.ty`, compiling `project/main.ty` ignores the local file and reports:

```text
error: cannot find module `std.custom`
 --> main.ty:1:8
  |
1 | import std.custom
  |        ^^^^^^^^^^ no standard library module at this path
  |
  = note: available standard library modules: `std.env`, `std.fs`, `std.io`, ...
```

Conversely, every `import` inside an embedded `std` module must start with `std`.

### 3.3 Native-only source `std` modules on WebAssembly and in the playground

Source `std` modules that depend on native-only OS capabilities are marked `Targets::NativeOnly` in the manifest. They compile and run natively, and are rejected at compile time on `--target wasm` and in the playground through `RFC-0007` §4.10:

```typhoon
# server.ty
import std.native_demo

pub fn start() {
    native_demo.run()
}
```

```typhoon
# main.ty
import server

fn main() {
    server.start()
}
```

Building `main.ty` with `typhoon build --target wasm main.ty` reports (matching `crates/diag`'s two-file rendering):

```text
error: `std.native_demo` is only available on the native target
 --> server.ty:1:8
  |
1 | import std.native_demo
  |        ^^^^^^^^^^^^^^^ native-only standard library module
  |
 ::: main.ty:1:1
  |
1 | import server
  | ------------- reached through this import
  |
  = note: the program uses native-only items at 1 more place
  = help: `std.native_demo` cannot run on WebAssembly; build a native binary with `typhoon build main.ty`
```

In the playground, `import std.native_demo` in `playground.ty` reports the same primary error on `playground.ty:1:8` with help:

```text
  = help: the playground runs WebAssembly; use the command-line compiler to use `std.native_demo`
```

## 4. Reference-level design

> This section specifies the accepted design (§8). Each rule is stated once.

### 4.1 Source layout, manifest crate, and embedding

1. **Shared zero-dependency manifest crate (`crates/std-sources`)**: Standard library `.ty` files live inside a dedicated workspace crate `crates/std-sources` under `crates/std-sources/std/`, using `RFC-0005` §4.2 #1's path-to-file mapping with the leading `std.` stripped (`std/<m>.ty` for `std.<m>`, `std/<m>/<sub>.ty` for `std.<m>.<sub>`, no `__init__.ty`, and no requirement for `std/<m>.ty` when `std/<m>/<sub>.ty` exists). Every path segment obeys `RFC-0005` §4.2 #2. Keeping `std/` inside `crates/std-sources` ensures every `include_str!` stays within the crate root so `cargo package` works cleanly (§6.1).
2. **Types and embedded table**: `crates/std-sources` has **zero** external or workspace dependencies and defines:

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Targets {
    Both,
    NativeOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StdSourceModule {
    /// Dotted module path, e.g. `"std.textfmt"` or `"std.textfmt.wrap"`.
    pub path: &'static str,
    /// Canonical virtual path for `SourceMap`, e.g. `"<std>/textfmt.ty"`.
    pub display_name: &'static str,
    /// Embedded Typhoon source text (`include_str!`).
    pub source: &'static str,
    /// Target availability.
    pub targets: Targets,
}

/// A table of embedded source `std` modules passed to `loader` and `sema`.
/// Does not derive `Default` so production callers cannot accidentally
/// construct an empty table; use [`StdSources::production`].
#[derive(Debug, Clone, Copy)]
pub struct StdSources(pub &'static [StdSourceModule]);

impl StdSources {
    /// Returns the production embedded standard library table.
    pub const fn production() -> StdSources {
        StdSources(STD_SOURCE_MODULES)
    }
}

/// The production embedded standard library table (sorted by `path`, unique).
pub const STD_SOURCE_MODULES: &[StdSourceModule] = &[];
```

   - `crates/sema/src/stdlib.rs` reuses `typhoon_std_sources::Targets` directly instead of maintaining its own `pub(crate) enum Targets`, and removes the `#[expect(dead_code)]` attribute on `Targets::NativeOnly` (so `clippy -- -D warnings` never fails with an unfulfilled expectation).
   - Both `typhoon-loader` and `typhoon-sema` depend on `typhoon-std-sources`, keeping one source of truth without creating a dependency from `sema` onto `parser` and without adding any third-party dependency to `loader` or `playground`.
3. **Version lockstep and single binary**: Because sources are embedded at compile time with `include_str!` (matching `crates/driver/src/wasm.rs`'s embedded-asset pattern), the standard library is locked to the compiler version, requires no external `std/` files on disk or in container images, and requires zero network fetches in the browser playground. There is **no** runtime environment variable or CLI override in production builds (§4.12).
4. **Manifest completeness invariant**: A workspace unit test walks `crates/std-sources/std/` and asserts a 1-to-1 bijection between `.ty` files on disk and entries in `STD_SOURCE_MODULES`, sorted unique `path`s, valid identifier segments, and exact `display_name`s (`"<std>/"` + relative path).

### 4.2 Module resolution, loader/sema division, and isolation

1. **`std` namespace exclusivity**: Continuing `RFC-0006` §4.1 #1, `import` paths whose first segment is `std` resolve exclusively against the compiler's built-in tables. The loader **never** calls `SourceProvider::read_file` or `SourceProvider::list_dir` to resolve any `import std.*` path; a user's `<root>/std.ty` or `<root>/std/` is never loaded by an import.
   - *Existing `RFC-0005` §4.2 #5 exception*: If a user explicitly compiles an **entry file named `std.ty`** (`typhoon run std.ty`), the loader still runs `submodules("std")` (`list_dir("<root>/std")`) for that user entry module's own one-meaning-per-path check. That entry file has `path = "std"`, `is_entry = true`, and `is_std = false`: it is an ordinary user module, cannot be imported via `import std`, and receives no `std` privileges.
2. **Lookup order and loader vs. `sema` diagnostic ownership**: To preserve exact diagnostic wording, order, and error counts for all existing programs across both path mode and single-file mode, responsibility for `std.*` paths is split explicitly by mode:
   - **Segment validation (`RFC-0005` §4.2 #2: `self`, `Self`, built-in trait names)**:
     - In **path mode** (`typhoon_loader::load`), `loader` continues to run `valid_segments` first on **every** import path, including `std.*` (reporting the error and leaving `import.kind = ImportKind::Unresolved`, so `check_path_with_sources` skips `sema` when `loader` reports errors—matching today's behavior for `import std.Eq` alongside another import or type error).
     - In **in-memory single-file mode** (`load_single_source`), `loader` still checks whether every segment of a `std.*` path is valid under `RFC-0005` §4.2 #2, but emits **no diagnostic**: any `std.*` path with an invalid segment is immediately marked `ImportKind::Std` without consulting `StdSources`, leaving it to `sema::resolve_std_import` in source order (preserving `import std.nope` followed by `import std.Eq` without reordering or duplicating diagnostics, and ensuring `import std.textfmt.Eq` is never misclassified as an item import).
   - **Source `std` lookup in `loader` (both modes)**: Only `std.*` paths whose segments are all valid are looked up in `StdSources`:
     - Bare `import std` (`k == 1`): `loader` sets `import.kind = ImportKind::Std` with **no diagnostic**, leaving it to `sema` (preserving `tests/fail/module_std`, `# errors: 2`).
     - Otherwise, `loader` checks the provided `StdSources` table using module-first lookup:
       1. Full path `p1...pk` is in `StdSources` -> `ImportKind::Module`; add the module to the graph and visit it if unseen.
       2. `k >= 3` and parent `p1...p(k-1)` is in `StdSources` -> `ImportKind::Item`; add the parent module to the graph (`sema` resolves item `pk` and checks `pub`).
       3. `k >= 4` and grandparent `p1...p(k-2)` is in `StdSources` -> `loader` reports ``cannot find module or item `std.a.T.m` `` with help ``methods and associated functions cannot be imported; write `import std.a.T` and call `T.m(...)` `` (matching `RFC-0005` §4.2 #4).
       4. Otherwise -> `loader` sets `import.kind = ImportKind::Std` with **no diagnostic**, delegating virtual and unknown `std.*` paths to `sema`.
   - **Virtual and unknown `std.*` handling in `sema` (`resolve_std_import`)**:
     - Rejects bare `import std`, validates segments (reached for single-file mode), resolves virtual `STD_MODULES` / `STD_ITEMS`, and reports unknown `std.*` paths.
     - **Unchanged diagnostics for virtual and unknown paths**: Existing `RFC-0006` §4.1 #4 diagnostics keep their exact text (for example, `import std.net.Socket` still reports ``cannot find module `std.net` ``).
     - **Additions when `StdSources` is non-empty**:
       - If an unknown `std.*` path is a prefix of one or more modules in `StdSources` (e.g., `std.textfmt` if only `std.textfmt.wrap` existed), attach help naming an available submodule: `` `std.textfmt` is a namespace containing submodules; import one, such as `import std.textfmt.wrap` ``.
       - The note on ``cannot find module `std.xxx` `` lists the alphabetically sorted union of virtual `STD_MODULES` and `StdSources` paths.
3. **No hybrid modules**: `StdSources` and virtual `STD_MODULES` MUST be strictly disjoint: no `std.xxx` path may appear in both. Enforced by a unit test over the production tables and checked for any `StdSources` passed to `sema`.
4. **One meaning per path across both tables**: Extending `RFC-0005` §4.2 #5 and `RFC-0006` §4.1 #3, no `std` module (virtual or source) may declare a top-level item `x` (public or private) while `std.<mod>.x` exists as a module in *either* table. Loaded source `std` modules populate `ParsedModule::submodules` from the union of both tables so `loader`'s `check_paths` enforces this rule, formatting the conflicting file path as `<std>/<mod>/<x>.ty` (not `std/<mod>/<x>.ty`). A workspace unit test also verifies this across the whole standard library.
5. **Std-to-std imports and cycle detection**: Source `std` modules may import other source or virtual `std` modules (or their `pub` items). Because `loader` visits source `std` modules in the same DFS walk (`crates/loader/src/graph.rs`), each imported module is parsed once, checked for import cycles (`RFC-0005` §4.2 #6), and placed in deterministic DFS post-order (`RFC-0005` §4.2 #7).
6. **No reverse imports into user code**: Inside a module with `is_std == true`, every `import` path MUST begin with `std`. Any non-`std` import is rejected by `loader` without consulting `SourceProvider`:

```text
error: standard library module `std.foo` cannot import non-`std` module `helper`
 --> <std>/foo.ty:1:8
  |
1 | import helper
  |        ^^^^^^ standard library modules may only import `std` modules
```

7. **`ParsedModule` metadata (`crates/ast`)**: `ParsedModule` gains `pub is_std: bool` and `pub native_only: bool` (both `false` for user modules), copied onto `sema::ModuleInfo`.

### 4.3 Virtual `std` bridge and forbidding `extern` in v1

1. **Virtual `std` modules as the sole runtime bridge**: Source `std` modules invoke OS, runtime, and host primitives strictly through ordinary `import`s of virtual `std` modules (`import std.io`, `import std.fs`, `import std.env`, and later `std.time`, `std.process`, `std.signal`, `std.net`), lowered via `ExprKind::StdCall` (`RFC-0006` §4.7 #5). This realizes `RFC-0006` §6.7 Option F3 directly.
2. **No `extern` blocks in source `std` modules in v1**: In this version, any `extern` block declaration inside a module with `is_std == true` is rejected by `sema`:

```text
error: `extern` blocks are not allowed in standard library modules
 --> <std>/foo.ty:1:1
  |
1 | extern libc {
  | ^^^^^^ standard library modules call runtime primitives through virtual `std` modules
```

   This intentionally narrows `RFC-0007` §4.6 #4, §4.14 #3, and §4.15 #2 (which left open the possibility of `std` modules declaring `ty_*` externs; see §4.11 and §6.3):
   - Source `std` modules never declare `ty_*` C symbols and never carry `@link` attributes, so `RFC-0007` §4.4 #6 (`resolve_active_links`) and `crates/sema/src/ffi.rs`'s `ty_*` ban require no changes.
   - User entry files named `std.ty` (`is_std == false`) remain subject to all `RFC-0007` §4.6 #3 restrictions.
   - Relaxing this restriction for a future native-only `std` RFC is backward compatible.

### 4.4 Visibility, coherence, and struct field conventions

1. **`RFC-0005` §4.4–§4.5 rules apply unchanged**: Top-level items and inherent `impl` methods in source `std` modules are private by default; private types cannot appear in `pub` interfaces; re-exports (`pub import`) remain disallowed; user code cannot write inherent `impl`s, foreign trait `impl`s, or dunder methods for `std` structs, but *can* implement a local trait for a `pub` `std` struct or a `pub` `std` trait for a local struct.
2. **No `fn main` in `std/`**: Embedded standard library files must not declare a top-level `fn main` (enforced by §4.9 #2's workspace test).
3. **Struct field visibility convention**: Because Typhoon `pub struct`s currently expose all fields (`RFC-0005` §4.4 #2), source `std` modules hide internal helper types as non-`pub` structs, expose normal public fields on plain-data `pub struct`s, and prefix internal state fields of stateful `pub struct`s with `_` (documented as unstable; callers use `pub fn new(...)` and `pub` methods). No special-case `_` enforcement is added to `sema`; if a later RFC adds opt-in private fields (`RFC-0005` §4.9), `_`-prefixed fields can become compiler-enforced private without breaking callers using the public API.

### 4.5 Diagnostics, source paths, and definition-checked generics

1. **Canonical virtual path (`<std>/<rel>.ty`)**: Every embedded source `std` module is registered in `SourceMap` under its manifest `display_name` (`<std>/<rel>.ty`), never a build-machine host path. Because the embedded text lives in `SourceMap`, `typhoon-diag` renders accurate line/column numbers and snippets across OSes and WebAssembly.
2. **User errors referencing a source `std` module**:
   - The **primary label** is on the user's code; secondary labels into `<std>/<rel>.ty` show the `std` declaration snippet.
   - When the referenced item's home module has `is_std == true`, user-edit help strings that cannot be acted on are adjusted:
     - `private_item` (`imports.rs`), `check_member`, and `visible_field` (`visibility.rs`): replace ``help: mark it `pub` `` / ``help: make `X` pub`` with ``note: this item is internal to the standard library``.
     - `impl_at_home` and `trait_impl_allowed` (`coherence.rs`): omit ``move this `impl` block into module `std.x` `` and ``implement it in module `std.x` `` (suggesting ``wrap the struct in a local struct`` instead); for a foreign dunder on a `std` struct, retain the error and note that dunders are fixed by the struct's own module without telling the user to edit `std.x`.
   - `no_such_item` (`imports.rs`) checks virtual `STD_ITEMS` (`find_item_elsewhere`), loaded `pub` items of other source `std` modules (never private helpers), and `submodules` for "did you mean" suggestions.
3. **Definition-time checking for every generic in `std`**: Unlike user modules—where unbounded generic functions and generic structs are templates whose bodies are only checked on instantiation (`crates/sema/src/generics.rs`)—`sema` performs **definition-time checking on every generic declaration inside a module with `is_std == true`**, including every generic free function and every generic struct together with all methods and associated functions in its `impl` blocks.
   - During definition-time checking, an unbounded type parameter `T` is treated as an opaque type that supports **no** operators, methods, or trait-requiring operations (only passing, assigning, returning, and storing in containers/optionals/tuples). Any invalid operation or typo inside an uninstantiated generic or method of `std/` is therefore caught immediately by §4.9 #2's test.
   - If an error still occurs during a user-requested instantiation of a `std` generic (for example, a trait bound violation or polymorphic recursion depth limit), the **primary label** is placed on the user's call/instantiation site, any `<std>/...` span appears only as a **secondary label**, and the compiler-bug note (#4) is **not** attached.
4. **Internal errors originating inside a source `std` module**: If a parse, load, or type error's **primary span** falls in a `<std>/<rel>.ty` file (which §4.9 #2 prevents in shipped compilers, and which occurs only during `std/` development or due to a compiler bug):
   - The primary label points to `<std>/<rel>.ty:<line>:<col>` so the developer sees the exact offending line.
   - When the entry module's `import` reaching that module is known (via `entry_import_of` or the loader's DFS stack), it is attached as a secondary label.
   - The diagnostic adds the note: ``this error occurred inside the built-in standard library; this is a bug in the Typhoon compiler``.
   - This note is added **only** when the primary span is inside `<std>/`, never for user errors or instantiation errors (#3).

### 4.6 Native-only source `std` modules

1. **Manifest classification**: Each source `std` module declares `targets: Targets` (`Both` or `NativeOnly`) in `StdSourceModule` (§4.1 #2); no new Typhoon syntax or attribute is added (§6.6).
2. **`NativeOnlyKind`, `source`, and division of labor**: Extend `hir::NativeOnlyUse` (`crates/sema/src/ffi.rs:121`) with `pub kind: NativeOnlyKind` and `pub source: String` (the extern block name for `ExternCall`, or the canonical standard module path `"std.<mod>"` unaffected by `as` aliases):

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeOnlyKind {
    /// Call to an `extern` C function (RFC-0007 §4.10 #1).
    ExternCall,
    /// Import or call of a native-only virtual `std` module/item (RFC-0010 §4.5 #6, RFC-0013 §4.8).
    StdVirtual,
    /// Import or call of a native-only source `std` module/item (this RFC).
    StdSource,
}
```

   **Division of labor (`RFC-0010` §4.5 #6–#7, `RFC-0013` §4.8)**: Whichever of `RFC-0010` ([#75](https://github.com/Kilerd/typhoon/pull/75)), this RFC, and `RFC-0013` (`std.net`, [#84](https://github.com/Kilerd/typhoon/pull/84)) lands first adds `NativeOnlyKind`, `source`, and `NativeOnlyContext` (updating the `native_only_diagnostic` and `emit_program` call sites); each later one adds only its own variant or `source` arm.
3. **Recording, sorting, and `Targets::Both` enforcement**:
   - **Who records**: Every module **except** modules marked `is_std && native_only` records native-only uses. Suppressing uses inside `is_std && native_only` modules prevents a `Targets::NativeOnly` source `std` module's internal imports/calls of `std.signal` or a future `std.net` from shadowing the user's own `import` boundary (since dependencies precede dependents in post-order).
   - **What counts as a use (matching `RFC-0007` §4.10 #1's name-only collection)**: For a `Targets::NativeOnly` source `std` module, `sema` records a `NativeOnlyKind::StdSource` use for:
     1. each `import` of the module or of any item from it (display: `"std.<mod>"` or `"std.<mod>.<Item>"`, span: `import.path.span()`), AND
     2. each **name-resolvable call** to an item of that module across every function body (including uninstantiated generics, trait defaults, and unreachable functions, collected by names alone without receiver type inference): qualified calls `alias.f(...)`, calls to an imported item `f(...)`, and associated calls `Item.f(...)` / `alias.Item.f(...)` (with or without explicit type arguments). Value-receiver method calls (`x.m(...)`) are **not** counted, because identifying them requires receiver types and cannot be determined inside uninstantiated templates; compile-time rejection on wasm and in the playground is already guaranteed unconditionally by recording the `import` in (1).
     Each use records `entry_import: self.modules.entry_import_of(using_module)`.
   - **Deterministic ordering**: Because `import` uses are collected during `bind_imports` while body uses are collected during body checking, `sema` sorts `program.native_only_uses` by `(module_index, span.start, span.end)` (module load order per `RFC-0005` §4.2 #7, then byte offset) and deduplicates by `span` before finalizing `hir::Program`. Because imports precede items (`RFC-0005` §4.1 #3), the earliest use in a module importing a native-only source `std` module is always its `import` statement.
   - **Compile error when `Targets::Both` depends on `Targets::NativeOnly`**: A portable source `std` module (`is_std && !native_only`) MUST NOT import any `Targets::NativeOnly` module (virtual or source) or call any native-only item. In addition to recording the native-only use, `sema` emits a compile error on that import/call (``portable standard library module `std.foo` cannot depend on native-only module or item `std.bar` ``), caught unconditionally by §4.9 #2's workspace test.
4. **Wasm and playground diagnostics (`crates/codegen-wasm`)**:
   - Replace the pre-formatted `help: &str` parameter of `native_only_diagnostic` (`crates/codegen-wasm/src/lib.rs:65`) with `NativeOnlyContext::Cli { entry: &str } | NativeOnlyContext::Playground` so the diagnostic derives its label, count note, and help line from `(first.kind, first.source, context)`:
     - Headline (all kinds, matching `RFC-0007` §4.10 #2 and `# wasm: error only available on the native target`): `` `<display>` is only available on the native target ``.
     - For `NativeOnlyKind::StdSource`: primary label ``native-only standard library module`` (or ``native-only standard library item`` / ``calls a native-only standard library function``); secondary label on `first.entry_import` (when `Some`): ``reached through this import``; CLI help `` `<source>` cannot run on WebAssembly; build a native binary with `typhoon build <entry>` ``; playground help ``the playground runs WebAssembly; use the command-line compiler to use `<source>` ``.
     - Count note (`rest > 0`): keep ``the program calls C functions at <rest> more place(s)`` when every use is `ExternCall` (preserving existing `RFC-0007` tests unchanged), and use ``the program uses native-only items at <rest> more place(s)`` otherwise (matching `RFC-0010` §4.5 #6 and `RFC-0013` §4.8 #2).
   - Update `typhoon_codegen_wasm::emit_program`'s fallback error string (`crates/codegen-wasm/src/lib.rs:96-101`) to format its help line from `(first.kind, first.source)` instead of hardcoding `"C functions"`.
5. **Two-backend parity**: Programs using a `Targets::NativeOnly` source `std` module are rejected on wasm under `RFC-0007` §4.10 #6; programs using only `Targets::Both` source `std` modules compile on both backends and obey `RFC-0006` §4.11 / `RFC-0010` §4.14.

### 4.7 Unified pipeline across all entry points

1. **CLI entry points**: `typhoon build`, `typhoon run`, `typhoon emit-ir`, and `typhoon check` (`crates/cli/src/main.rs`) already compile via `driver::compile_path` / `compile_path_to_ir` -> `typhoon_loader::load(&FsProvider, ...)` -> `check_program` -> `emit_program`, so they support source `std` modules automatically.
2. **Single-source loader and `sema` entry points**:
   - Add `load_single_source(name: &str, source: &str, sources: &mut SourceMap, diags: &mut Diagnostics) -> Vec<ParsedModule>` (and `_with_std_sources`, §4.9 #1) to `typhoon-loader`:
     - Registers the entry source in `SourceMap` under `name` **verbatim** (not `root.join(file_name)`, which alters paths such as `a//b.ty`), using `MemoryProvider` with zero filesystem access.
     - Resolves source `std` imports from `StdSources` (DFS walk, cycle check, post-order) and marks bare `std`, invalid-segment `std.*`, and virtual/unknown `std.*` imports `ImportKind::Std` without reporting diagnostics (§4.2 #2).
     - Leaves every non-`std` import as `ImportKind::Unresolved` **without** touching `SourceProvider` and **without** emitting a diagnostic.
   - Add `check_program_single_file(modules: &[ParsedModule], diags: &mut Diagnostics)` (and `_with_std_sources`) to `typhoon-sema`, which runs `check_modules(modules, ImportMode::SingleFile, diags)`.
   - **Exact preservation of existing single-file diagnostics**:
     - If parsing the entry module produces syntax errors, callers skip `sema` (just as today), so a non-`std` `import` next to a syntax error produces no extra error.
     - Otherwise `check_program_single_file` runs `ImportMode::SingleFile`, reporting non-`std` `ImportKind::Unresolved` imports with the exact existing text (``cannot find module `<path>` ``, label ``no modules are loaded``, help ``compile the entry file by path to load its imports``) in source order alongside all type errors.
3. **Unifying all five `check_module` bypasses**:

| Call site | Current path | New path |
|---|---|---|
| `crates/driver/src/program.rs:31` (`check_source_with_sources` / `compile_source`) | `parse_module` + `check_module` | `load_single_source` + `check_program_single_file` |
| `crates/codegen/src/lib.rs:65` (`compile_to_llvm_ir` / `driver::compile_to_ir`) | `parse_module` + `check_module` | `load_single_source` + `check_program_single_file` + `emit_program` |
| `crates/codegen-wasm/src/lib.rs:132` (`compile_to_wasm`, single-file golden wasm) | `parse_module` + `check_module` | `load_single_source` + `check_program_single_file` + `native_only_diagnostic` + `emit_program` |
| `crates/playground/src/lib.rs:121` (`compile_playground`) | `parse_module` + `reject_imports` + `check_module` + re-run `compile_to_llvm_ir` | `load_single_source` + `reject_imports` + `check_program_single_file` + `native_only_diagnostic` + `typhoon_codegen::emit_program` |
| `crates/playground/src/lib.rs:279` (`compile_wasm_playground`) | `parse_module` + `reject_imports` + `check_module` + `emit_program` | `load_single_source` + `reject_imports` + `check_program_single_file` + `native_only_diagnostic` + `typhoon_codegen_wasm::emit_program` |

   - `crates/codegen/Cargo.toml` and `crates/codegen-wasm/Cargo.toml` promote `typhoon-loader` from `[dev-dependencies]` to `[dependencies]`.
   - `crates/playground/Cargo.toml` adds `typhoon-loader = { path = "../loader" }`. `typhoon-loader` introduces zero new third-party dependencies (`typhoon-diag`'s `annotate-snippets` is already in `playground`), and `MemoryProvider` uses no OS calls, so `typhoon-playground` compiles cleanly to `wasm32-unknown-unknown` (`FsProvider` is stripped by LTO).
   - `typhoon_sema::check_module` remains only for `sema`'s direct-AST unit tests; no compiler, driver, golden, or playground entry point bypasses `loader`.
4. **Playground details**:
   - `playground` keeps `reject_imports` on the entry module immediately after `load_single_source` and skips `sema` if `reject_imports` or parsing reported errors—preserving the exact grouped non-`std` import diagnostic (`RFC-0005` §4.7 #4, `RFC-0006` §4.10 #1).
   - Calling `typhoon_codegen::emit_program(&program)` directly in `compile_playground` removes the redundant second parse + check (`crates/playground/src/lib.rs:138`).
   - `tokens` and `ast` continue dumping only the user's `playground.ty` (entry `ParsedModule`), while `hir` and `llvm_ir` dump the checked whole program (matching `typhoon emit-ir`); for programs without source `std` imports, all four outputs are unchanged.
   - `web/main.js`, `web/worker.js`, and `crates/driver/assets/loader.js` require no changes. Adding `typhoon-loader` and embedded `.ty` sources grows `typhoon_playground_bg.wasm` by the loader code plus raw `.ty` text (measured during implementation, §7).
5. **Single-file golden cases**: Moving `compile_source`, `compile_to_ir`, and `compile_to_wasm` onto `load_single_source` automatically enables source `std` imports in single-file golden cases (`tests/run/*.ty`, `tests/fail/*.ty`), which `crates/driver/tests/golden/layout.rs:85-104` already permits for `std.*`.

### 4.8 Compile-time cost, code generation, and zero-diff guarantee

1. **On-demand loading, no cache in v1**: `loader` parses and checks only source `std` modules imported (directly or transitively) by the program, once per build, straight from embedded `&'static str` slices in memory. There is no AST/HIR/disk cache in v1 (§6.7).
2. **Expected compile-time cost**: Programs without source `std` imports pay zero extra front-end work. Importing ~1,000–1,500 lines of Typhoon source `std` (the scale of planned JSON and HTTP libraries) adds a few milliseconds in the Rust front end—small next to `clang -O2`'s tens to hundreds of milliseconds (verified via `bench/compile_time.py`, §7).
3. **Byte-for-byte zero diff for non-users**: In single-file mode, the entry `ParsedModule::path` changes from `check_module`'s hardcoded `"main"` to the entry filename's stem, which does not affect entry symbols (always bare), HIR dumps, LLVM IR, or WebAssembly output. For every program that imports no source `std` module—single-file, multi-file, or virtual-`std`—both `codegen` and `codegen-wasm` emit **byte-for-byte identical** LLVM IR (`.ll`) and user `.wasm` modules. Existing IR and WAT snapshots are unchanged, and `libtyphoon_runtime.a` and `typhoon_rt.wasm` require zero changes.
4. **Symbols and native vs. WebAssembly DCE**:
   - Source `std` modules are non-entry modules and use `RFC-0005` §4.6 #3's `$`-qualified mangling (`ty_user_std$textfmt$read_trimmed`, `ty_method_std$textfmt$Boxed.render`), which cannot collide with entry symbols (bare) or user modules (first segment is never `std`).
   - **Native (`clang -O2`)**: Every Typhoon function is `internal`; LLVM inlines helpers and strips uncalled `std` functions (at `-O0`, all non-generic functions of imported modules are emitted, per `RFC-0005` §4.6 #5).
   - **WebAssembly (`codegen-wasm`)**: `codegen-wasm` performs **no function-level DCE** today, so importing a `Targets::Both` source `std` module emits all of its non-generic functions and methods into the user `.wasm` module (generics are still emitted only when instantiated). Portable source `std` modules should therefore stay modular and cohesive; whole-program reachability pruning before wasm emission is a compatible future optimization (§4.12).

### 4.9 Testing and verification

1. **Injectable `StdSources` test plumbing (production table starts empty)**:
   - Production `STD_SOURCE_MODULES` starts empty until the first library RFC lands (§6.4).
   - To let integration tests across crates exercise the full pipeline with synthetic `StdSources` tables (including error cases such as `std` cycles, reverse imports, internal errors, and `Targets::NativeOnly` rejection that shipped `std` modules can never contain):
     - `typhoon-loader` exposes `load_with_std_sources` and `load_single_source_with_std_sources`, and `typhoon-sema` exposes `check_program_with_std_sources` and `check_program_single_file_with_std_sources`, each taking `StdSources` so both crates see the identical table (including in `"available standard library modules"` notes, namespace help, and disjointness checks).
     - Public compiler crates (`driver`, `codegen`, `codegen-wasm`, `playground`) expose `#[doc(hidden)]` `*_with_std_sources` helpers (wrapping the same internal pipeline) for integration tests in `crates/driver/tests/source_std.rs` and `crates/playground`. Production CLI and wasm-bindgen entry points always pass `StdSources::production()` with no runtime override.
   - **Required integration and regression test matrix**:
     - **End-to-end portable source `std`**: a synthetic `Targets::Both` module exporting `pub const`, `pub struct`, `pub trait`, inherent `pub fn`, definition-checked generic `pub fn<T: Trait>` and unbounded `pub fn id<T>(x: T) -> T`, calling virtual `std.io`/`std.fs` and importing a source `std` submodule—compiled and run natively, under `wasmtime` (byte-identical output), through single-file `compile_source`/`compile_to_llvm_ir`/`compile_to_wasm`, and through `typhoon-playground`.
     - **Diagnostic-preservation regressions (§4.2 #2, §4.7 #2)**:
       1. Single-file `import helper` + a type error -> both diagnostics reported in source order (error count = 2).
       2. Single-file `import helper` + a syntax error -> only the syntax error reported (error count = 1).
       3. Single-file `import std.nope` + `import std.Eq` -> exact existing order preserved, and `std.Eq` reported exactly once.
       4. Path-mode `tests/fail/module_std` (`import std` + `import std.net`, `# errors: 2`) -> both diagnostics reported, plus `import std.net.Socket` preserving ``cannot find module `std.net` ``.
       5. Path-mode `import std.Eq` + `import nope` -> both diagnostics reported by `loader` (error count = 2).
       6. Path-mode `import std.Eq` + a type error -> only the `loader` segment error reported because `sema` is skipped (error count = 1).
     - **Isolation**: directory with local `std.ty` and `std/foo.ty` ignored by `import std.foo`; entry file named `std.ty` treated as a regular user module (cannot declare `ty_*` externs).
     - **Rules & error paths**: reverse import from `<std>/...` to user module; import cycle between two source `std` modules; `extern` block inside a source `std` module; `Targets::Both` source `std` importing a `Targets::NativeOnly` module (compile error); private item/method access and foreign `impl`/dunder on a `std` struct (verifying `<std>/...` secondary labels and adjusted help); unbounded generic in `std` performing an invalid operation (rejected at definition time even without instantiation); user instantiation error pointing primary label at the user call site without the compiler-bug note; deliberate type error inside `<std>/...` carrying `<std>/...` primary label, entry `import` secondary label, and the compiler-bug note.
     - **Native-only source `std`**: direct and indirect (via a user module) imports and name-resolvable calls (`alias.f(...)`, imported `f(...)`, `Item.f(...)`) of a `Targets::NativeOnly` source `std` module compiling and running natively, and failing on `--target wasm` and in `typhoon-playground` with `` `<name>` is only available on the native target ``, exact count note matching `import` + name-resolvable calls (confirming value-receiver method calls `x.m(...)` are not counted while compilation is still rejected via the `import`), entry `import` secondary label, and no `<std>/...` primary span.
     - **Zero-diff test**: compiling programs without source `std` imports under empty vs. populated `StdSources` yields byte-identical LLVM IR and `.wasm`.
2. **Permanent workspace invariant tests over production `STD_SOURCE_MODULES`**:
   - Bijection with `crates/std-sources/std/`, sorted unique paths, exact `<std>/...` display names (§4.1 #4).
   - Strict disjointness with virtual `STD_MODULES` and one-meaning-per-path across the union of both tables (§4.2 #3–#4).
   - Every embedded source `std` module compiles cleanly when imported by a synthetic entry module with **zero diagnostics of any severity** (no errors and no warnings, so `<std>/...` warnings never leak into user builds), no cycles, no reverse imports, no `extern`, no `fn main`, all generics definition-checked, and—for every `Targets::Both` module—`native_only_uses.is_empty()` and valid `typhoon_codegen_wasm::emit_program` output.
3. **Golden tests and milestone enforcement**:
   - Because `crates/driver/tests/golden/layout.rs:67-80` rejects any unreachable `.ty` file in a golden directory case, local-`std/` isolation tests live in `crates/driver/tests/source_std.rs` (using a temporary directory).
   - Every new golden case added by this RFC's implementation PR (or later source-`std` RFCs) MUST be tagged with the milestone enforced by `CURRENT_MILESTONE` at landing time (or raise `CURRENT_MILESTONE` in the same PR) and CI MUST report **`0 ignored`** in the golden summary.
4. **Implementation gate and PR CI**:
   - Add `cargo build -p typhoon-playground --target wasm32-unknown-unknown` to `.github/workflows/pr.yml` so PR CI continuously verifies that `typhoon-playground` + `typhoon-loader` builds for `wasm32-unknown-unknown` (since `web/build.sh` does not run in `pr.yml`).
   - Full PR CI (`fmt`, `clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` with `0 ignored` in golden, playground `wasm32` build), zero diff on existing IR and WAT snapshots, `web/build.sh`, and `bench/compile_time.py --check`.

### 4.10 Adding standard library modules in later RFCs

1. **Add Typhoon sources** under `crates/std-sources/std/` (e.g., `std/json.ty` for a later `std.json` RFC, or `std/http.ty` for a later `std.http` RFC) and register each module in `STD_SOURCE_MODULES` with `Targets::Both` or `Targets::NativeOnly`.
2. **Design reminders for library authors**:
   - **Error types**: `std.io.IoError` is opaque with no constructor (`RFC-0006` §4.5 #2). Source `std` modules may propagate `IoError` returned by virtual `std` calls, but cannot construct `IoError` values themselves; libraries needing their own errors define a `pub struct` or use `str`.
   - **Native-only module granularity**: `Targets::NativeOnly` applies to an entire module. When a library combines portable logic (such as protocol parsing or formatting) with native-only OS I/O, split the portable part into a separate `Targets::Both` submodule so it can run on WebAssembly and be tested on both backends.
   - **Generic structs and bounds**: Because every generic item in `std/` is definition-checked (§4.5 #3) and Typhoon has no conditional `impl` blocks (`docs/DESIGN.md` §3.11), a generic `std` struct cannot attach extra trait bounds to only a subset of its methods—either place the required bounds on the struct declaration itself or expose bounded free functions.
   - **Conventions**: Use ordinary `import std.<virtual>` for runtime primitives, `_`-prefixed fields on stateful `pub struct`s (§4.4 #3), and cohesive module boundaries for `Targets::Both` modules (§4.8 #4).
3. **Tests**: Add golden cases (tagged at `CURRENT_MILESTONE`, `0 ignored`; using `# wasm: error only available on the native target` for `Targets::NativeOnly` modules) and any OS/network driver integration tests; §4.9 #2's invariant suite guards every new module automatically. No changes to `crates/runtime`, `codegen`, `codegen-wasm`, `loader.js`, or `web/` are needed.
4. **Self-hosting (`B2`–`B5`)**: Reusable libraries follow the exact same process, and the future self-hosted `loader` (`B3`) reads the same `crates/std-sources/std/` tree directly.

### 4.11 Superseded decisions and documentation updates

Upon acceptance, these documents are updated:

- **`docs/DESIGN.md` §3.10**: Update the *files are modules* bullet (`std` now includes compiler-embedded source modules beside virtual modules) and the *tooling* bullet (`playground` uses `typhoon-loader` + `MemoryProvider` for source `std` modules while still rejecting non-`std` imports).
- **`docs/DESIGN.md` §6.1**: Add `std-sources` (zero-dependency crate holding `Targets` and embedded `std/*.ty` manifest), and update `loader`, `sema`, `codegen`, `codegen-wasm`, `driver`, and `playground`.
- **`docs/DESIGN.md` §6.2.1 & §6.3**: Note that portable source `std` modules run on both backends and the playground, native-only source `std` modules are rejected on wasm, and `loader` loads both user modules and imported source `std` modules in DFS post-order.
- **`docs/DESIGN.md` §8 (`H2`)**: Link the source-written `std` module item to this RFC.
- **`RFC-0005` §4.2 #2 & §4.7 #4**: Note that `std` includes embedded source modules and that `playground` now uses `typhoon-loader` + `MemoryProvider` while keeping non-`std` imports rejected.
- **`RFC-0006` §4.1 #1/#3/#4, §4.7 #4, §4.10 #1**: Note that `std` encompasses disjoint embedded source modules and virtual modules, and that single-file entry points and the playground resolve `std` through `typhoon-loader`.
- **`RFC-0007` §4.6 #4, §4.14 #3, and §4.15 #2 (narrowed) & §4.10 #1/#2/#4**: Narrow `RFC-0007` §4.6 #4, §4.14 #3, and §4.15 #2 in v1 by forbidding `extern` blocks in source `std` modules altogether (virtual `std` modules are the sole runtime bridge; §4.3 #2); note `NativeOnlyKind` generalization for source `std` modules in §4.10.

### 4.12 Future possibilities

Each item below is additive and backward compatible with this RFC:

- **Function-level DCE in `codegen-wasm`**: Whole-program reachability pruning over `hir::Program.functions` before wasm emission (§4.8 #4).
- **Opt-in private struct fields**: Converting `_`-prefixed internal fields of stateful `std` structs to compiler-enforced private fields once a private-field RFC lands (`RFC-0005` §4.9).
- **Developer override flag**: An opt-in development flag (e.g., `TYPHOON_STD_DIR`) to iterate on `std/*.ty` without recompiling `crates/std-sources`, never active in default builds.
- **Per-module front-end caching**: Caching parsed ASTs or checked module summaries across builds over the acyclic module graph.
- **Relaxing the v1 `extern` restriction in `std`**: Re-enabling `RFC-0007` §4.6 #4 for `is_std` modules if a future native-only library RFC demonstrates a need that virtual `std` modules cannot cleanly serve.

## 5. Drawbacks

1. **Compiler and playground binary size**: Embedding `std/*.ty` adds raw `.ty` text to `typhoon` and `typhoon_playground_bg.wasm` (§4.7 #4); negligible for early libraries (~tens of KiB raw), though a much larger future `std/` may warrant compression or lazy loading in the browser.
2. **No compiler-enforced private fields yet**: Stateful `std` structs rely on `_`-prefixed conventions until a private-field RFC lands (§4.4 #3).
3. **No wasm function-level DCE yet**: Importing a portable source `std` module emits all of its non-generic functions into the user `.wasm` binary (§4.8 #4).
4. **No caching and rebuild-on-edit**: Imported source `std` modules are reparsed on each build (§4.8 #1), and editing `std/*.ty` triggers an incremental Rust rebuild of `crates/std-sources`.
5. **Known pre-existing limitation — dotted entry stems**: Because `typhoon-loader` keys the entry module by its filename stem (`RFC-0005`), compiling an entry file literally named `std.foo.ty` assigns it entry path `"std.foo"`, which collides with `import std.foo` as a false import cycle (the same pre-existing behavior as `geo.shapes.ty` importing `geo.shapes`). Giving the entry module an internal key distinct from dotted module paths is a clean follow-up outside this RFC.

## 6. Alternatives

All design choices in §6.1–§6.8 are settled by this RFC (*Chosen*).

### 6.1 Packaging and directory location *(Chosen)*

- **Option P1 *(Chosen)*: Embed `crates/std-sources/std/*.ty` via `include_str!`** (§4.1). Stays inside the embedding crate root (`cargo package`-safe), preserves single-binary distribution, version lockstep, and zero-fetch playground builds.
- **Option P1b: Repo-root `std/` with `include_str!("../../../std/...")`**. Escapes the crate root and breaks `cargo package` without symlinks or a copying `build.rs`.
- **Option P2: Distribute a `std/` directory beside the binary**. Breaks single-binary/distroless deployment, risks version drift, and requires HTTP fetches in the playground.
- **Option P3: Precompile `std` to serialized HIR or `.a`**. Needs target-specific artifacts, still needs AST/HIR templates for generics, and loses single-`.ll` inlining without LTO.

### 6.2 Module-level separation vs. hybrid modules *(Chosen)*

- **Option M1 *(Chosen)*: Module-level separation** (§4.2 #3). Keeps `ModuleInfo` uniform; higher-level helpers for a virtual module live in a separate module/submodule (e.g., `std.io.buf`).
- **Option M2: Hybrid modules**. Forces every `sema` phase to merge AST items and `STD_ITEMS` for one `ModuleId`.

### 6.3 Runtime bridge and `extern` in source `std` *(Chosen; Question 2, §7)*

- **Option R1 *(Chosen)*: Forbid `extern` blocks in source `std` in v1; use virtual `std` exclusively** (§4.3 #2). Preserves Typhoon types and dual-backend host imports, avoids `@link`/native-only suppression conflicts, and leaves `RFC-0007` §4.4 #6 untouched; narrowing `RFC-0007` §4.6 #4, §4.14 #3, and §4.15 #2 is reversible later.
- **Option R2: Allow `extern` blocks (`ty_*`) in `is_std` modules now**. Splits the runtime bridge into two paths, restricts calls to native-only C ABI types, and has zero current consumers.

### 6.4 Testing before the first library RFC lands *(Chosen; Question 1, §7)*

- **Option T1 *(Chosen)*: Empty production table; test via injectable `StdSources`** (§4.9 #1). Avoids rushing a permanent public `std` API and is needed regardless to test cycles, reverse imports, internal errors, and `NativeOnly` rejection.
- **Option T2: Ship a minimal real source `std` module now**. Smuggles permanent API design into a mechanism RFC and still needs T1 for negative/native-only tests.
- **Option T3: Hidden `std._test` module**. Either leaks into release binaries or breaks `typhoon run` on golden files if feature-gated.

### 6.5 Single-file and playground integration *(Chosen)*

- **Option L1 *(Chosen)*: Move all five `check_module` callers onto `typhoon-loader` + `MemoryProvider`** (§4.7). Unifies loading, adds no new third-party dependencies to `playground`, and removes `compile_playground`'s duplicate parse+check.
- **Option L2: Parse source `std` in `sema::check_module`**. Forces `sema` to depend on `parser` and duplicates `loader`.
- **Option L3: Leave single-file APIs and playground virtual-only**. Blocks single-file golden tests and playground runs for portable source `std` modules.

### 6.6 Marking native-only source `std` modules *(Chosen)*

- **Option N1 *(Chosen)*: `Targets::NativeOnly` in `StdSourceModule`** (§4.6 #1). Mirrors `RFC-0006` §4.1 #6 with zero new syntax and lets `sema` reject `Targets::Both` -> `Targets::NativeOnly` dependencies at compile time.
- **Option N2: Source-level `@native_only` attribute**. Adds parser/AST surface and user-restriction rules for no user benefit.
- **Option N3: Purely transitive inference**. Loses the compile-time guardrail on portable `std` modules.

### 6.7 Caching compiled source `std` modules *(Chosen)*

- **Option C1 *(Chosen)*: On-demand parsing per build, no cache in v1** (§4.8 #1). Simple, deterministic, zero invalidation bugs.
- **Option C2: Persistent AST/HIR cache in v1**. Premature complexity before profiling indicates a front-end bottleneck.

### 6.8 Diagnostic display path for embedded `std` files *(Chosen)*

- **Option D1 *(Chosen)*: Canonical `<std>/<rel>.ty` virtual path in `SourceMap`** (§4.5 #1). Reproducible across machines, distinct from user `std/`, supports full snippet rendering.
- **Option D2: Build-machine host paths (`CARGO_MANIFEST_DIR`)**. Leaks host paths and breaks reproducible diagnostics.
- **Option D3: Suppress all `std` spans**. Removes helpful secondary declaration labels and hinders `std/` development.

## 7. Unresolved questions

Both questions below were resolved on 2026-12-13 (see §8; trade-offs in §6):

1. **Testing before the first library RFC lands (§6.4)**: **T1 (Accepted)** keep production `STD_SOURCE_MODULES` empty until the first library RFC lands and test end-to-end via an explicit `StdSources` table passed to `loader` and `sema` vs. **T2** ship a minimal real source `std` module in this RFC.
2. **Runtime bridge and `extern` in source `std` modules (§6.3)**: **R1 (Accepted)** forbid `extern` blocks in source `std` modules in v1 (narrowing `RFC-0007` §4.6 #4, §4.14 #3, and §4.15 #2) so virtual `std` modules are the sole runtime bridge vs. **R2** allow `extern` blocks and `ty_*` declarations in `is_std` modules now.

**To verify during implementation.** The following points have not been measured against the toolchain yet; the implementation PR reports them, and any finding that contradicts this RFC reopens the corresponding detail:

- Front-end and end-to-end compile-time overhead (`bench/compile_time.py --check`) when compiling a program importing a representative ~1,000-line source `std` module, compared with the `clang -O2` baseline (§4.8 #2).
- Size delta of the `typhoon` CLI binary and `typhoon_playground_bg.wasm` (raw and compressed via `web/build.sh`) after adding `typhoon-loader` and `typhoon-std-sources` to `crates/playground` (§4.7 #4).
- User `.wasm` module size impact from lacking function-level DCE in `codegen-wasm` when importing a multi-function portable source `std` module and calling a small subset of it (§4.8 #4, §4.12).

## 8. Decision record

| Field | Value |
|---|---|
| **Date** | 2026-12-13 |
| **Status** | Accepted |
| **Outcome** | Accepted as proposed, with **Option T1** for Question 1 (production `STD_SOURCE_MODULES` starts empty; end-to-end testing via injectable `StdSources`) and **Option R1** for Question 2 (`extern` blocks forbidden in source `std` modules in v1, narrowing `RFC-0007` §4.6 #4, §4.14 #3, and §4.15 #2). |
| **Decision rationale** | The project maintainer approved the design on 2026-12-13 with both choices intact: **Option T1** (§6.4) keeps this RFC strictly mechanism-only while verifying the complete pipeline through injectable `StdSources` tables, and **Option R1** (§6.3) keeps virtual `std` modules as the sole dual-backend runtime bridge and leaves `RFC-0007` §4.4 #6 unchanged. The points listed under *To verify during implementation* in §7 remain open: the implementation PR reports them, and a result that contradicts this RFC reopens the corresponding detail. |
