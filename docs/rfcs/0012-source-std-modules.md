# RFC-0012: Source-Written Standard Library Modules

- **RFC Number**: 0012
- **Title**: Source-Written Standard Library Modules
- **Status**: Draft
- **Start Date**: 2026-12-13
- **Decision Date**: Pending
- **Depends on**: RFC-0005 (Accepted, [#60](https://github.com/Kilerd/typhoon/pull/60)), RFC-0006 (Accepted, [#69](https://github.com/Kilerd/typhoon/pull/69)), RFC-0007 (Accepted, [#70](https://github.com/Kilerd/typhoon/pull/70))
- **Related**: RFC-0009 (Bytes and Growable Buffers, Accepted, [#74](https://github.com/Kilerd/typhoon/pull/74)), RFC-0010 (Standard Library Services, Accepted, [#75](https://github.com/Kilerd/typhoon/pull/75)), RFC-0011 (Compound Assignment, Accepted, [#78](https://github.com/Kilerd/typhoon/pull/78))
- **Implementation Order**: After RFC-0005, RFC-0006, and RFC-0007 (all implemented); independent of RFC-0008, RFC-0009, RFC-0010, and RFC-0011. Scheduled in milestone `H2` of `docs/DESIGN.md` §8 as the foundation for later library RFCs (`std.json`, `std.http`, and reusable modules shared with the self-hosted compiler in `B2`–`B5`).
- **Tracking**: [#82](https://github.com/Kilerd/typhoon/pull/82)

## 1. Summary

This RFC defines the compiler mechanism for writing standard library modules in Typhoon source code and shipping them inside the compiler binary, without adding any standard library APIs of its own:

1. **Embedded source modules**: Standard library sources live under the repository's top-level `std/` directory (following `RFC-0005`'s path-to-file mapping, such as `std/foo.ty` for `std.foo` and `std/foo/bar.ty` for `std.foo.bar`) and are embedded directly into the compiler binary at compile time with `include_str!`. The standard library is version-locked to the compiler, and single-binary deployment is unchanged.
2. **Unified `std` lookup and strict isolation**: Any `import` whose first segment is `std` resolves exclusively against the compiler's built-in tables—source-written `std` modules first (module-first, as in `RFC-0005` §4.2 #4), then virtual `std` modules (`RFC-0006`)—and never consults a user's `std.ty` or `std/` directory. Each `std.*` module is either purely source-written or purely virtual (never split across both). Source `std` modules may import other source or virtual `std` modules (subject to cycle detection) and may never import user modules.
3. **Virtual modules as the runtime bridge**: Source `std` modules use low-level OS and runtime primitives through ordinary `import std.io`, `import std.fs`, and other virtual `std` modules—no new FFI syntax, no runtime exports, and no `ty_*` leakage. Ordinary `RFC-0005` visibility (`pub`, private-by-default, no re-exports, orphan rule) governs every source `std` module.
4. **Diagnostics and native-only classification**: Embedded `std` sources carry canonical virtual paths (`<std>/<rel>.ty`) in `SourceMap`. Native-only source `std` modules are declared `Targets::NativeOnly` in the embedded manifest table and rejected on WebAssembly and in the browser playground through `RFC-0007` §4.10's native-only mechanism, with the primary diagnostic on the user's `import` and secondary attribution on the entry module's `import`.
5. **Every compiler entry point unified**: All five single-file `check_module` bypasses—including `driver::compile_source`, `codegen::compile_to_llvm_ir`, `codegen-wasm::compile_to_wasm`, and `typhoon-playground`—move onto `typhoon-loader` with `MemoryProvider` and `check_program`, so CLI builds, single-file golden tests, and the browser playground all support source `std` modules identically.
6. **On-demand loading and byte-for-byte zero diff**: Only imported source `std` modules are parsed and checked (no cache in v1). Programs that import no source `std` modules produce byte-identical LLVM IR and user WebAssembly modules, and `libtyphoon_runtime.a` and `typhoon_rt.wasm` require zero changes.

Design options are compared in §6, open review questions are listed in §7, and the decision record is in §8.

## 2. Motivation

Today, every standard library module (`std.env`, `std.io`, `std.fs`) is *virtual* (`RFC-0006` §4.1): `crates/loader` skips every `std.*` path without entering the module graph, `crates/sema/src/stdlib.rs` hardcodes each function's signature in a Rust table (`STD_MODULES` / `STD_ITEMS`), both backends (`codegen` and `codegen-wasm`) lower `ExprKind::StdCall` to runtime symbols, and `crates/runtime` implements every function in Rust (plus WebAssembly host imports where needed).

That virtual model is the right home for leaf OS and runtime primitives—reading file descriptors, querying clocks, managing sockets, catching signals—where native and WebAssembly backends must cross into system calls or host imports. It does **not** scale to higher-level libraries written in pure logic:

- **Formatters, encoders, and protocol layers** (such as a JSON writer, an HTTP/1.1 parser and server, or reusable compiler utilities for milestones `H2`–`H3` and `B2`–`B5` in `docs/DESIGN.md` §8) consist of structs, traits, methods, generics, and loops over `str` and `bytes`. Implementing them as virtual `std` items would force every struct, method, and helper to be hand-wired into `sema` tables, both code generators, and `crates/runtime`, duplicating language features the compiler already supports.
- **Zero-cost generic composition**: Planned library APIs—such as a generic HTTP server entry point parameterized by a user's handler trait—rely on Typhoon's monomorphization and trait checking. Virtual `std` tables cannot express generic Typhoon structs, user-implementable `pub trait`s, or default trait methods.
- **Dogfooding and self-hosting**: Writing higher-level standard library modules in Typhoon exercises the language's own module system, visibility checks, generics, and both backends directly, and lets the future self-hosted compiler (`B2`–`B5`) share the exact same `std/` sources without maintaining two implementations.

`RFC-0006` §6.7 (Option F3) anticipated this split explicitly: leaf primitives stay in virtual `std` modules backed by `crates/runtime`, while upper layers move into Typhoon source embedded in the compiler. This RFC specifies that mechanism cleanly so subsequent library RFCs can focus strictly on their public APIs and behavior.

| Goal | Requirement on source-written `std` modules |
|---|---|
| Python-like readability | Imported with the exact `import std.<mod>` / `import std.<mod>.<Item>` syntax users already know (`RFC-0005`, `RFC-0006`). |
| Rust-like strong typing | Checked through the same whole-program `sema` pass as user modules: explicit `pub`, no leaked private types, checked generics, and coherent trait `impl`s. |
| `struct`, not `class` | Source `std` modules declare ordinary `pub struct`, `pub trait`, and `impl` blocks that user code can compose with under `RFC-0005`'s orphan rule. |
| Compiled, single binary, fast builds | Embedded into the compiler binary with `include_str!`; no external `std/` directory to install or ship in containers; parsed on demand only when imported. |
| Performance close to Go | Lowered into the same LLVM IR module as user code (`define internal`), enabling full cross-module inlining and dead-code elimination under `clang -O2`. |
| Two backends, one behavior | Portable source `std` modules compile identically to native and WebAssembly—including in the browser playground with zero network fetches—and native-only ones are rejected at compile time on wasm through `RFC-0007`'s mechanism. |

## 3. Guide-level explanation

> **Note**: This RFC defines only the compiler mechanism for source-written standard library modules; it does **not** propose or stabilize any standard library API. The module names `std.textfmt`, `std.textfmt.wrap`, and `std.native_demo` in the examples below are **illustrative only** to show how source-written standard library modules behave from a user's and library author's point of view. Real standard library modules will be introduced and specified by their own later RFCs.

All examples use the accepted syntax of `RFC-0001`–`RFC-0006`.

### 3.1 Using a source-written standard library module

From a caller's perspective, a source-written `std` module looks identical to any other `std` module—except that it can export ordinary Typhoon `struct`s, `trait`s, constants, generic functions, and methods:

```typhoon
# std/textfmt.ty  (compiler-embedded illustrative module)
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

A user program imports `std.textfmt` the same way it imports `std.io` or `std.fs`, whether built from disk (`typhoon run main.ty`), compiled as a single in-memory source, or run in the browser playground:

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

Expected output (identical natively, under Node.js `--target wasm`, under `wasmtime`, and in the browser playground):

```text
[ ok ] 8
```

Notice three properties shown here:

1. `std.textfmt` calls virtual standard library modules (`std.io` and `std.fs`) via normal `import` declarations; it needs no `extern` block and adds nothing to the runtime.
2. Private helpers like `surround` stay hidden from user code under `RFC-0005` §4.4, while `pub trait Format` can be implemented for the user's own `Tag` struct under `RFC-0005`'s orphan rule.
3. Because Typhoon `pub struct`s currently expose all of their fields (`RFC-0005` §4.4 #2), internal state fields such as `_pad` follow a leading-underscore convention (§4.4 #3).

### 3.2 Standard submodules and isolation from user files

Source-written `std` modules may be organized into submodules using `RFC-0005`'s path mapping (`std/textfmt/wrap.ty` for `std.textfmt.wrap`) and may import one another:

```typhoon
# std/textfmt/wrap.ty  (illustrative submodule)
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

The `std` namespace belongs exclusively to the compiler. Even if a user places a local `std.ty` or `std/textfmt.ty` next to `main.ty`, the compiler never reads it:

```text
project/
├── main.ty            # contains `import std.custom`
└── std/
    └── custom.ty      # completely ignored by the compiler
```

Compiling `project/main.ty` reports:

```text
error: cannot find module `std.custom`
 --> main.ty:1:8
  |
1 | import std.custom
  |        ^^^^^^^^^^ no standard library module at this path
  |
  = note: available standard library modules: `std.env`, `std.fs`, `std.io`, ...
```

Conversely, a source `std` module can never import a file from the user's directory: every `import` inside `std/` must begin with `std`.

### 3.3 Native-only source `std` modules on WebAssembly and in the playground

Some future source `std` modules (such as a server built on native sockets) depend on OS capabilities that do not exist on WebAssembly. Those modules are marked `Targets::NativeOnly` in the compiler's embedded manifest.

Importing a native-only source `std` module succeeds on the native target (`typhoon build main.ty`, `typhoon run main.ty`), and is rejected at compile time on WebAssembly and in the browser playground with the diagnostic pinned by `RFC-0007` §4.10:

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

Building `main.ty` with `typhoon build --target wasm main.ty` reports:

```text
error: `std.native_demo` is only available on the native target
 --> server.ty:1:8
  |
1 | import std.native_demo
  |        ^^^^^^^^^^^^^^^ native-only standard library module
 --> main.ty:1:1
  |
1 | import server
  | ^^^^^^^^^^^^^ reached through this import
  |
  = help: `std.native_demo` cannot run on WebAssembly; build a native binary with `typhoon build main.ty`
```

In the browser playground, directly importing `std.native_demo` reports the same primary error on `playground.ty:1:8` with playground-specific help:

```text
error: `std.native_demo` is only available on the native target
 --> playground.ty:1:8
  |
1 | import std.native_demo
  |        ^^^^^^^^^^^^^^^ native-only standard library module
  |
  = help: the playground runs WebAssembly; use the command-line compiler to use `std.native_demo`
```

The diagnostic always points at the user's `import` boundary (and the entry module's `import` when reached indirectly), never exposing internal lines of `<std>/native_demo.ty` just to report that the module is native-only.

## 4. Reference-level design

> This section specifies the proposed design. Each rule is stated once.

### 4.1 Source layout and compiler embedding

1. **Repository directory**: Every source-written standard library module lives under the top-level `std/` directory at the repository root, using `RFC-0005` §4.2 #1's path-to-file mapping with the leading `std.` stripped:
   - Module `std.<m>` is `std/<m>.ty`.
   - Submodule `std.<m>.<sub>` is `std/<m>/<sub>.ty` (and deeper paths `std.<p2>...<pk>` are `std/<p2>/.../<pk>.ty`).
   - There is no `__init__.ty`, and `std/<m>/<sub>.ty` does not require `std/<m>.ty` to exist.
   - Every path segment obeys `RFC-0005` §4.2 #2 (plain ASCII Typhoon identifier; no keywords, `self`, `Self`, or built-in trait names).
2. **Compile-time embedding**: Source `std` modules are embedded directly into the compiler binary at Rust compile time with `include_str!` (following the embedded-asset pattern in `crates/driver/src/wasm.rs` for `LOADER_JS` and `RUNTIME_WASM`). A single static manifest table lists every embedded module:

```rust
pub struct StdSourceModule {
    /// Dotted module path, e.g. `"std.textfmt"` or `"std.textfmt.wrap"`.
    pub path: &'static str,
    /// Canonical virtual path for `SourceMap`, e.g. `"<std>/textfmt.ty"`.
    pub display_name: &'static str,
    /// Embedded Typhoon source text (`include_str!`).
    pub source: &'static str,
    /// Target availability (`Targets::Both` or `Targets::NativeOnly`).
    pub targets: Targets,
}
```

   Entries are kept sorted by `path` with no duplicates.
3. **Single source of truth without crate cycles**: Today `typhoon-loader` depends on `ast`, `diag`, and `parser` (with zero third-party dependencies so it compiles cleanly to `wasm32-unknown-unknown`), while `typhoon-sema` depends only on `ast` and `diag`. Both `loader` (which parses embedded sources and resolves `std.*` paths) and `sema` (which lists all available `std` modules in diagnostics and enforces cross-table invariants) need access to the manifest without introducing a dependency from `sema` onto `parser` or duplicating the list in two crates. The manifest therefore lives in one dependency-free place shared by `loader` and `sema`—for example, a small zero-dependency workspace crate (such as `crates/std-sources`) or an equivalent shared module—leaving `loader`'s third-party dependency count at zero and `sema` decoupled from `parser`.
4. **Version lockstep and single binary**: Because the sources are compiled into both the `typhoon` CLI binary and `typhoon-playground`'s `.wasm`, the standard library always matches the compiler's exact syntax, semantics, and runtime ABI. Running `typhoon` or a compiled user binary never searches for a `std/` directory on disk, preserving single-binary distribution and distroless container images, and the browser playground requires zero extra HTTP fetches.
5. **Manifest completeness invariant**: A workspace unit test walks `std/` in the repository and asserts a 1-to-1 bijection between `.ty` files under `std/` and entries in the embedded manifest table, plus sorted unique `path`s and matching `display_name`s (`"<std>/"` + relative path). No `.ty` file can be left unembedded and no manifest entry can become stale.

### 4.2 Module resolution, precedence, and isolation

1. **`std` namespace exclusivity**: Continuing `RFC-0006` §4.1 #1, any `import` path whose first segment is `std` is resolved **exclusively** against the compiler's built-in standard library tables. The loader **never** calls `SourceProvider::read_file` or `SourceProvider::list_dir` for any path starting with `std`. A user file `<root>/std.ty` or directory `<root>/std/` is always ignored by `import std...`.
2. **Entry file named `std.ty` is not a `std` module**: If a user runs `typhoon run std.ty`, the loader produces a `ParsedModule` with `path = "std"`, `is_entry = true`, and `is_std = false`. It is an ordinary user entry module: it cannot be imported by `import std` (which always reports ``the standard library is not a module``) and receives none of the compiler-internal flags of an embedded `std` module (§4.3 #2, §4.5 #3).
3. **Lookup order for `std` imports**: For any import path `p1.p2...pk` with `p1 == "std"`:
   - **Segment validation**: Validate every segment under `RFC-0005` §4.2 #2 (`self`, `Self`, built-in trait names rejected first).
   - **Single segment (`k == 1`, `import std`)**: Reject with `RFC-0006` §4.1 #4's existing diagnostic: ``the standard library is not a module`` (help: ``import one of its modules, such as `import std.io` ``).
   - **Source `std` table checked first (module-first)**:
     - If `p1.p2...pk` matches a module in the embedded source `std` table -> **module import** (`ImportKind::Module`); the loader adds that source `std` module to the module graph and visits it if unseen.
     - Else if `k >= 3` and `p1.p2...p(k-1)` matches a module in the embedded source `std` table -> **item import** (`ImportKind::Item`); the loader adds the parent source `std` module to the graph, and `sema` resolves item `pk` and checks its `pub` visibility under `RFC-0005` §4.3 #2 and §4.4 #1.
     - Else if `k >= 4` and `p1.p2...p(k-2)` matches a module in the embedded source `std` table -> report ``cannot find module or item `std.a.T.m` `` with help ``methods and associated functions cannot be imported; write `import std.a.T` and call `T.m(...)` `` (matching `RFC-0005` §4.2 #4 and `RFC-0006` §4.1 #3).
   - **Virtual `std` table checked second**:
     - If not matched by the source `std` table, mark `ImportKind::Std` and hand it to `sema`'s virtual table (`crates/sema/src/stdlib.rs`), which resolves virtual modules (`std.env`, `std.io`, `std.fs`, ...) and their items under `RFC-0006` §4.1 #3–#4.
   - **Unknown `std` path**:
     - If `p1.p2...pk` matches neither table, report the unknown module or item:
       - If one or more modules in either table have prefix `p1.p2...pk.` (a virtual directory without a parent file, e.g., `std.foo` when only `std.foo.bar` exists), attach help naming an available submodule: `` `std.foo` is a namespace containing submodules; import one, such as `import std.foo.bar` ``.
       - Otherwise, report ``cannot find module `std.xxx` `` (or ``cannot find module or item `std.xxx.yyy` `` when `k >= 3` and the parent is not a module) with a note listing **every** available standard library module: the alphabetically sorted union of virtual and source `std` module paths.
4. **No hybrid (half-source, half-virtual) modules**: A module path `std.xxx` MUST NOT appear in both the source `std` table and the virtual `std` table (`STD_MODULES`). Every standard library module is either purely virtual or purely source-written. This keeps `sema`'s `ModuleInfo` model uniform (`crates/sema/src/modules.rs:220-250`) and avoids splitting one module's items across two resolution and lowering mechanisms. A unit test in `crates/sema/src/stdlib_tests.rs` enforces strict disjointness across the two tables.
5. **One meaning per path across both tables**: Extending `RFC-0005` §4.2 #5 and `RFC-0006` §4.1 #3, no standard library module `std.m` (virtual or source-written) may declare a top-level item `x` (public or private) while `std.m.x` exists as a module in *either* table. Every loaded source `std` module populates `ParsedModule::submodules` from the union of both tables so the loader's existing `check_paths` enforces this rule, and a workspace unit test verifies it across the entire standard library even when modules are not imported by a user program.
6. **Imports between source `std` modules and cycle detection**: Source `std` modules may import other source `std` modules (or their `pub` items) and virtual `std` modules (or their items) using ordinary `import` declarations. Because the loader loads source `std` modules through the exact same DFS walk (`crates/loader/src/graph.rs:78-125`), every imported source `std` module is parsed once, checked for import cycles under `RFC-0005` §4.2 #6 (`import cycle: ...`), and emitted into `order: Vec<ParsedModule>` in deterministic DFS post-order (`RFC-0005` §4.2 #7)—dependencies before dependents, entry module last. A workspace unit test verifies that the full embedded standard library graph is acyclic.
7. **No reverse imports into user code**: Inside a source `std` module (`is_std == true`), every `import` path MUST have `std` as its first segment. Any import whose first segment is not `std` is rejected immediately by the loader without consulting `SourceProvider`, reporting:

```text
error: standard library module `std.foo` cannot import non-`std` module `helper`
 --> <std>/foo.ty:1:8
  |
1 | import helper
  |        ^^^^^^ standard library modules may only import `std` modules
```

   Standard library behavior is therefore completely independent of files in the user's project directory.
8. **`ParsedModule` metadata (`crates/ast`)**: `ParsedModule` gains two boolean fields (defaulting to `false` for user modules):
   - `pub is_std: bool`: `true` only for modules loaded from the compiler's embedded source `std` table (never for a user entry file named `std.ty`).
   - `pub native_only: bool`: `true` only for embedded source `std` modules declared `Targets::NativeOnly` in the manifest (§4.6 #1).
   `sema::Modules` copies both flags onto `ModuleInfo`.

### 4.3 Interaction with virtual `std` modules and `RFC-0007` FFI

1. **Ordinary `import` bridge to virtual `std` modules**: Source `std` modules invoke OS, runtime, and host primitives by importing virtual `std` modules (`import std.io`, `import std.fs`, `import std.env`, and later `std.time`, `std.process`, `std.signal`, `std.net`) exactly as user modules do. `sema` resolves those imports against `STD_MODULES` / `STD_ITEMS` and lowers calls to `hir::ExprKind::StdCall` (`RFC-0006` §4.7 #5). This realizes `RFC-0006` §6.7 Option F3 directly: leaf operations stay in `crates/runtime` behind virtual `std` modules (shared by native and WebAssembly), while higher-level logic lives in Typhoon source under `std/`.
2. **`ty_*` reserved C symbol names (`RFC-0007` §4.6 #3–#4)**:
   - In all user modules—including a user entry file named `std.ty` (`is_std == false`)—`RFC-0007` §4.6 #3 remains strictly enforced: `extern` declarations of `main`, `ty_*`, `GC_*`, `__*`, and `_[A-Z]*` are compile errors.
   - Under the recommended option for Question 2 (§6.3 Option R1, §7), `ty_*` also remains forbidden in `extern` blocks inside source `std` modules: virtual `std` modules are the sole supported bridge to `crates/runtime`, because `extern` is native-only (`RFC-0007` §4.10 #1) and restricted to C ABI boundary types (`int`, `float`, `bool`, `c_int`, `c_str`, `c_ptr`), whereas virtual `std` modules support both backends and Typhoon types (`str`, `bytes`, `list`, `Result`, opaque types). Because `ModuleInfo` now carries `is_std: bool`, enabling `RFC-0007` §4.6 #4's `ty_*` exemption for a future native-only `std` RFC remains a one-line, backward-compatible change if it is ever needed.
3. **No file-based `@link` in embedded source `std` modules**: Embedded source `std` modules have no directory on the user's file system against which to resolve relative `@link("helper.c")` / `@link("libfoo.a")` paths (`crates/driver/src/link.rs:142-152`). Any `@link` attribute specifying a `.c`, `.a`, or `.o` file inside a module with `is_std == true` is rejected by `sema` with ``embedded standard library modules cannot use file-based `@link` inputs``.

### 4.4 Visibility, coherence, and struct field conventions

1. **`RFC-0005` visibility applies unchanged**:
   - Every top-level `fn`, `struct`, `trait`, `const`, and inherent `impl` method in a source `std` module is **private by default**. Only items marked `pub` are accessible from user modules or from other `std` modules.
   - `RFC-0005` §4.4 #4 (**no private types in public interfaces**) applies to every source `std` module: no `pub` function, method, trait signature, constant, or `pub struct` field may expose a private helper struct or private trait.
   - `RFC-0005` §4.4 #5 (**no re-exports**) applies unchanged: a source `std` module's own `import std.io` does not expose `io` as an item of that module, and `pub import` remains disallowed.
   - `RFC-0005` §4.5 (**coherence, orphan rule, and dunder home rule**) applies unchanged: user code cannot write an inherent `impl` for a `std` struct, cannot implement a built-in trait (`Eq`, `Ord`, `Hash`, `Repr`, `Add`, ...) or a foreign trait for a `std` struct, and cannot define dunder methods for a `std` struct outside its declaring `std` module. User code *can* implement a local trait for a `pub` `std` struct and *can* implement a `pub` `std` trait for a local struct.
2. **No `main` in standard library files**: Although `RFC-0005` §4.2 #9 treats `main` in non-entry modules as an ordinary function, embedded standard library source files must not declare a top-level `fn main` (enforced by a workspace unit test so no dead self-test entry points ship inside `std/`).
3. **Internal helpers and the struct-field visibility limitation**:
   - Helper functions, helper constants, helper traits, and internal helper structs that do not appear in public signatures are declared without `pub` and are strictly hidden by `sema`.
   - Under `RFC-0005` §4.4 #2 (`crates/sema/src/modules/visibility.rs:140-162`), Typhoon currently has **no per-field visibility**: every field of a `pub struct` is public for reading and writing, and its keyword constructor is public.
   - Until a later RFC introduces private fields (`RFC-0005` §4.9), source `std` modules follow two explicit rules:
     1. **Plain data structs** whose fields are part of the documented public API (for example, a request/response record or configuration struct) use ordinary public field names and support keyword construction directly.
     2. **Stateful structs** that guard internal invariants (for example, a streaming encoder or buffer cursor) prefix internal fields with a leading underscore (`_buf`, `_state`, `_depth`), document them as internal and unstable, and provide `pub fn new(...)` (or equivalent constructors) and `pub` methods as their supported interface. Users accessing `_`-prefixed fields of `std` structs do so without stability guarantees; if a later RFC adds opt-in private fields, those `_`-prefixed fields can become compiler-enforced private without breaking callers that use the public API.
   - This RFC does **not** add special-case private-field syntax or `_`-prefix enforcement in `sema` for `std` structs; `std` modules obey the exact same language rules as user modules.

### 4.5 Diagnostics and source paths

1. **Canonical virtual file name in `SourceMap`**: Every embedded source `std` module is added to `SourceMap` under its manifest `display_name`: `<std>/<rel>.ty` (for example, `<std>/textfmt.ty` or `<std>/textfmt/wrap.ty`).
   - It never embeds a build-machine host path (such as `/Users/.../std/json.ty` or `/home/runner/.../std/json.ty`), so rendered diagnostics are deterministic across Linux, macOS, and WebAssembly.
   - The `<std>/` prefix distinguishes embedded standard library files from any user file or local `std/` directory.
   - Because the embedded source text is stored in `SourceMap`, `typhoon-diag` (`annotate-snippets`) can render line numbers, columns, and code snippets for `<std>/<rel>.ty` spans wherever a diagnostic includes one.
2. **User errors referencing a source `std` module**:
   - The **primary label** is always on the user's code (call site, `import`, type annotation, `impl` header, etc.).
   - Secondary labels that point at a declaration inside a source `std` module (such as ``declared here`` on a private item or a mismatched trait method signature) display `<std>/<rel>.ty:<line>:<col>` with its snippet, letting the user inspect the exact standard library declaration.
   - Help messages that would instruct the user to edit standard library source are adjusted when the target module has `is_std == true`:
     - In `private_item` (`crates/sema/src/modules/imports.rs:193-209`) and `check_member` / `visible_field` (`crates/sema/src/modules/visibility.rs:108-160`), replace ``help: mark it `pub` `` / ``help: make `X` pub`` with ``note: this item is internal to the standard library``.
     - In `impl_at_home` (`crates/sema/src/modules/coherence.rs:27-34`), omit ``move this `impl` block into module `std.xxx` `` (or suggest wrapping the struct in a local struct).
   - **Checked generics rule for `std`**: Public generic functions and structs in source `std` modules MUST use checked generics (explicit trait bounds, or parametric operations that require no bounds) rather than unconstrained templates, so invalid type arguments are always diagnosed at the user's call site rather than inside `<std>/<rel>.ty`.
   - **Cross-module "did you mean"**: `no_such_item` (`crates/sema/src/modules/imports.rs:212-236`) continues to check virtual `std` items via `find_item_elsewhere` when the target is a `std` module, and also checks `pub` items of any loaded source `std` modules (and `submodules` for suggesting `import std.a.b` when a user writes `a.b` for a submodule).
3. **Errors originating inside a source `std` module itself**:
   - Shipped compilers must never trigger parse, load, or type errors inside `<std>/<rel>.ty` (guaranteed by the workspace compilation test of §4.9 #2).
   - If an error's **primary span** falls in a `<std>/<rel>.ty` file (for example, during compiler development while editing `std/*.ty`, or due to a compiler bug):
     - The primary label stays at the exact `<std>/<rel>.ty:<line>:<col>` location so the developer immediately sees the offending line and snippet.
     - When `entry_import_of` (or the loader's DFS stack for load/parse errors) knows the entry module's `import` that pulled the module in, the diagnostic attaches a secondary label on that entry `import` (``imported here`` / ``reached through this import``).
     - The diagnostic carries the note: ``this error occurred inside the built-in standard library; this is a bug in the Typhoon compiler``.
   - This note is added **only** when the primary span is inside a `<std>/` file, never when a user error merely carries a secondary label in `<std>/`.

### 4.6 Native-only source `std` modules

1. **Manifest classification**: Each source `std` module declares `targets: Targets` (`Both` or `NativeOnly`, sharing `RFC-0006` §4.1 #6's `Targets` enum from `crates/sema/src/stdlib.rs:16`). No new Typhoon syntax or source-level attribute is added (§6.6).
2. **Extending `RFC-0007` §4.10's native-only mechanism**: `hir::NativeOnlyUse` (`crates/sema/src/ffi.rs:121-129`) is generalized from C-FFI-only to carry a `kind`:

```rust
pub enum NativeOnlyKind {
    /// A call to an `extern` C function (RFC-0007 §4.10 #1).
    ExternCall,
    /// An import or call of a native-only virtual `std` module/item (RFC-0010 §4.5 #6).
    StdVirtual,
    /// An import of a native-only source `std` module or one of its items (this RFC).
    StdSource,
}
```

   (If `RFC-0010` lands first and already introduces `NativeOnlyKind`, this RFC adds `StdSource` to that enum.)
3. **Boundary recording and suppression of internal `std` noise**:
   - When any **non-`std` module** (`!importing.is_std`) has an `import` that resolves to a `Targets::NativeOnly` source `std` module (either `import std.native_demo` or an item import `import std.native_demo.Item`), `sema` records a `NativeOnlyUse` in module order then source order with:
     - `kind: NativeOnlyKind::StdSource`;
     - `display`: the module path (`"std.native_demo"`) for a module import, or the qualified item path (`"std.native_demo.Item"`) for an item import;
     - `span`: the span of `import.path`;
     - `entry_import`: `self.modules.entry_import_of(importing_module)` (`None` when `importing_module` is the entry module; `Some(entry_import_span)` when reached indirectly through a user module).
   - **No duplicate internal spans**: Because `RFC-0005` §4.2 #7 orders dependencies before dependents, a `Targets::NativeOnly` source `std` module appears in `modules` *before* the user module that imports it. If `sema` also recorded that `NativeOnly` std module's internal imports/calls of native-only virtual modules (such as `std.signal` or a future `std.net`) or of another `NativeOnly` source `std` module, `native_only_uses.first()` would point inside `<std>/...` instead of at the user's `import`. Therefore, native-only uses occurring inside a module already marked `is_std && native_only` are **not** pushed to `program.native_only_uses`; the user-boundary import(s) represent them cleanly.
   - **Portable `std` modules cannot smuggle native-only uses**: A module marked `is_std && !native_only` (`Targets::Both`) is NOT suppressed: if it ever imported a `Targets::NativeOnly` virtual or source `std` module or called a native-only item, `sema` would still record that use (with `entry_import_of` attributing it to the entry `import`), and the mandatory workspace unit test (§4.9 #2) fails CI if any `Targets::Both` source `std` module produces a non-empty `native_only_uses`.
4. **Wasm and playground diagnostics**: `typhoon_codegen_wasm::native_only_diagnostic` (`crates/codegen-wasm/src/lib.rs:65-85`) keeps `RFC-0007` §4.10 #2's headline verbatim—`` `<display>` is only available on the native target ``—and chooses the label, count note, and help text from `first.kind` (and whether multiple kinds are present):
   - For `NativeOnlyKind::StdSource`:
     - Primary label: ``native-only standard library module`` (or ``native-only standard library item`` for an item import).
     - Secondary label (when `first.entry_import` is `Some`): ``reached through this import``.
     - Note (when `rest > 0`): ``the program uses native-only items at <rest> more place(s)`` (matching `RFC-0010` §4.5 #6; when every use is `ExternCall`, existing `RFC-0007` wording stays unchanged so no existing FFI diagnostic test changes).
     - CLI help: `` `<display>` cannot run on WebAssembly; build a native binary with `typhoon build <entry>` ``.
     - Playground help: ``the playground runs WebAssembly; use the command-line compiler to use `<display>` ``.
5. **Interaction with `RFC-0007` `@link` activation**: `resolve_active_links` (`crates/driver/src/link.rs:49-57`) activates user `@link` inputs only when `program.native_only_uses` contains at least one `NativeOnlyKind::ExternCall` (rather than any native-only use). Thus importing a native-only `std` module never unexpectedly activates `@link` inputs on an unrelated uncalled `extern` block, while every program that calls a C function keeps `RFC-0007` §4.4 #6's exact behavior.
6. **Two-backend parity rule**: Under `RFC-0007` §4.10 #6, programs importing a `Targets::NativeOnly` source `std` module are excluded from wasm compilation by the fixed compile-time diagnostic above. Programs importing only `Targets::Both` source `std` modules compile on both backends and obey `RFC-0006` §4.11 / `RFC-0010` §4.14's byte-identical output rule in full.

### 4.7 Unified pipeline across all entry points

1. **CLI entry points (already loader-backed)**: `typhoon build`, `typhoon run`, `typhoon emit-ir`, and `typhoon check` (`crates/cli/src/main.rs:165-247`) all call `driver::compile_path` or `driver::compile_path_to_ir`, which already run `typhoon_loader::load(&FsProvider, ...)` -> `sema::check_program` -> `emit_program`. They gain source `std` modules automatically with no CLI interface changes.
2. **Single-source loader helper (`crates/loader`)**: Add a single-source entry point to `typhoon-loader` (such as `load_single_source(name: &str, source: &str, non_std_error: SingleFilePolicy, sources: &mut SourceMap, diags: &mut Diagnostics) -> Vec<ParsedModule>`):
   - Loads `(name, source)` as the entry module via `MemoryProvider` (no filesystem access).
   - Resolves `std.*` source modules from the embedded source `std` table (running the full DFS walk, cycle detection, and post-order sort) and classifies virtual `std.*` imports as `ImportKind::Std`.
   - Rejects any non-`std` import without touching the filesystem, preserving the caller's existing single-file diagnostic:
     - Standard in-memory callers (`driver::compile_source`, `codegen::compile_to_llvm_ir`, `codegen-wasm::compile_to_wasm`): ``cannot find module `<path>` `` with help ``compile the entry file by path to load its imports`` (preserving `RFC-0005` §4.6 #2).
     - Browser playground (`typhoon-playground`): ``the playground compiles a single file; `import` needs the command-line compiler`` with help ``run `typhoon run main.ty` next to the module files`` (preserving `RFC-0005` §4.7 #4 and `RFC-0006` §4.10 #1, including grouping multiple non-`std` imports as secondary labels on one diagnostic).
3. **Unifying all five `check_module` bypasses**: Today five call sites bypass `typhoon-loader` and call `typhoon_sema::check_module` directly:

| Call site | Current path | New path |
|---|---|---|
| `crates/driver/src/program.rs:31` (`check_source_with_sources`, used by `compile_source`) | `parse_module` + `check_module` | `loader::load_single_source` + `check_program` |
| `crates/codegen/src/lib.rs:65` (`compile_to_llvm_ir`, also wrapped by `driver::compile_to_ir`) | `parse_module` + `check_module` | `loader::load_single_source` + `check_program` + `emit_program` |
| `crates/codegen-wasm/src/lib.rs:132` (`compile_to_wasm`, also used by `driver::wasm::compile_to_wasm` and single-file golden wasm runs) | `parse_module` + `check_module` | `loader::load_single_source` + `check_program` + `native_only_diagnostic` + `emit_program` |
| `crates/playground/src/lib.rs:121` (`compile_playground`) | `parse_module` + `reject_imports` + `check_module` + re-run `compile_to_llvm_ir` | `loader::load_single_source` + `check_program` + `native_only_diagnostic` + `typhoon_codegen::emit_program` |
| `crates/playground/src/lib.rs:279` (`compile_wasm_playground`) | `parse_module` + `reject_imports` + `check_module` + `emit_program` | `loader::load_single_source` + `check_program` + `native_only_diagnostic` + `typhoon_codegen_wasm::emit_program` |

   - `crates/codegen/Cargo.toml` and `crates/codegen-wasm/Cargo.toml` move `typhoon-loader` from `[dev-dependencies]` to `[dependencies]`.
   - `crates/playground/Cargo.toml` adds `typhoon-loader = { path = "../loader" }`. Because `typhoon-loader` has zero third-party dependencies (`ast`, `diag`, `parser` only) and `MemoryProvider` uses no OS calls, it compiles directly to `wasm32-unknown-unknown`.
   - `typhoon_sema::check_module` remains in `crates/sema` for `sema`'s own unit tests that construct an AST directly without invoking `loader`; no compiler, driver, golden, or playground entry point bypasses `loader`.
4. **Playground-specific effects**:
   - **Eliminates duplicate parse & sema**: `compile_playground` previously called `typhoon_codegen::compile_to_llvm_ir(FILE_NAME, source)` at `crates/playground/src/lib.rs:138`, re-parsing and re-checking the file a second time just to emit LLVM IR. Switching to `typhoon_codegen::emit_program(&program)` removes that duplicate pass and makes `Timings::codegen` measure emission alone.
   - **Inspection panes**: `tokens` and `ast` continue to dump only the user's `playground.ty` (extracted from the entry `ParsedModule` rather than concatenating `std` ASTs). `hir` and `llvm_ir` dump the whole checked `hir::Program` (matching `typhoon emit-ir`). For programs that import no source `std` module, all four dumps are identical to today.
   - **Zero JS or UI changes**: `web/main.js`, `web/worker.js`, and `crates/driver/assets/loader.js` require no changes; `web/build.sh` verifies that `typhoon-playground` builds cleanly for `wasm32-unknown-unknown`.
   - **Bundle size**: Adding `typhoon-loader` and embedded `std/*.ty` sources increases `typhoon_playground_bg.wasm` by the loader's small code size plus the raw `.ty` text (which compresses tightly under gzip/brotli). Exact size deltas are measured during implementation (§7).
5. **Single-file golden cases**: Because `crates/driver/tests/golden.rs` compiles single-file cases through `compile_source`, `compile_to_ir`, and `typhoon_codegen_wasm::compile_to_wasm`, moving those entry points onto `load_single_source` makes single-file golden cases (`tests/run/*.ty` and `tests/fail/*.ty`) support source `std` modules automatically. `crates/driver/tests/golden/layout.rs:85-104` already permits `std.*` imports in single-file cases and rejects all other imports.

### 4.8 Compile-time cost, code generation, and zero-diff guarantee

1. **On-demand loading only**: The loader visits a source `std` module only when the entry module or another loaded module imports it (or an item of it). Unimported source `std` modules are never lexed, parsed, type-checked, or emitted. Each imported source `std` module is processed once per build regardless of how many modules import it.
2. **No caching in v1**: There is no pre-parsed AST cache, serialized HIR cache, or cross-invocation disk cache in this version (§6.7). Every build lexes and parses the imported source `std` modules directly from their embedded `&'static str` slices in memory (zero disk I/O).
3. **Expected compile-time cost**:
   - Programs importing no source `std` modules pay zero extra lex/parse/sema/codegen/link time.
   - Programs importing ~1,000–1,500 lines of Typhoon source `std` modules (the expected scale of upcoming JSON and HTTP libraries) add only a few milliseconds in the Rust front end—negligible compared to `clang -O2`'s fixed invocation and optimization cost (tens to hundreds of milliseconds). Actual timings will be measured against `bench/compile_time.py` during implementation (§7).
4. **Byte-for-byte zero diff for non-users**: A program that imports no source `std` module (including every existing single-file program, multi-file user program, and virtual-`std` program in the repository) produces the exact same `Vec<ParsedModule>`, `hir::Program`, textual LLVM IR (`crates/codegen/src/emit.rs:209-215`), and binary user `.wasm` module (`crates/codegen-wasm/src/emit.rs:75-82`), **byte for byte**. Existing IR and WAT snapshots do not change, and `libtyphoon_runtime.a` and `typhoon_rt.wasm` have zero changes and zero new exports.
5. **Symbol mangling and native vs. WebAssembly dead-code elimination**:
   - Imported source `std` modules are non-entry modules, so their functions, methods, and generic instances use `RFC-0005` §4.6 #3's `$`-qualified mangling (`crates/sema/src/symbols.rs:23-37`), e.g. `ty_user_std$textfmt$read_trimmed` and `ty_method_std$textfmt$Boxed.render`.
   - **Native (`codegen` + `clang -O2`)**: Every Typhoon function is emitted `internal`. Under `-O2`, LLVM inlines small `std` helpers across module boundaries and strips all unreachable functions from the imported `std` module, so unused items cost zero bytes in the final native binary. (At `-O0`, all non-generic functions of imported modules are emitted, as in `RFC-0005` §4.6 #5.)
   - **WebAssembly (`codegen-wasm`)**: `codegen-wasm` emits every function in `hir::Program.functions` in order and currently performs **no function-level dead-code elimination (DCE)**. Importing a portable (`Targets::Both`) source `std` module therefore includes all non-generic functions and methods of that module (and any source `std` modules it imports) in the emitted user `.wasm` module, even if only one function is called; generic functions and methods are still emitted only for instantiated type arguments. Portable source `std` modules should therefore stay modular and cohesive rather than grouping unrelated APIs into one large file; whole-program reachability pruning before wasm emission is a compatible future optimization (§4.12).

### 4.9 Testing and verification

1. **Testing the mechanism before the first library RFC lands** (see Question 1 in §6.4 and §7):
   - Under the recommended design (**Option T1**), `typhoon-loader` exposes a test-scoped hook (such as `load_with_std_sources` / `load_single_source_with_std_sources`, accepting `&[StdSourceModule]`) that `driver` and `playground` integration tests can supply with synthetic source `std` tables, while production builds default to the real embedded `STD_SOURCE_MODULES` table (which starts empty until the next library RFC adds the first real `std/*.ty` module).
   - Why injectable test tables are required regardless: several critical invariants—import cycles between two source `std` modules, a source `std` module attempting to import a user module, a syntax/type error inside `<std>/...`, a `Targets::Both` module attempting to import a native-only module, and a `Targets::NativeOnly` source `std` module rejected on wasm and playground—*cannot* be tested with valid shipped standard library modules alone.
   - Using injected tables, `crates/driver/tests/source_std.rs`, `crates/loader` unit tests, `crates/sema` unit tests, and `crates/playground` unit tests exercise the complete end-to-end pipeline:
     - **Portable source `std` execution on both backends**: a synthetic `Targets::Both` source `std` module exporting `pub const`, `pub struct`, `pub trait`, inherent `pub fn`, checked generic `pub fn<T: Trait>`, calling virtual `std.io` / `std.fs` and importing a second source `std` submodule—compiled and executed both natively and under `wasmtime` with byte-identical output, plus compiled and executed through `typhoon-playground`.
     - **Single-file in-memory entry points**: `driver::compile_source`, `driver::compile_to_ir`, `codegen::compile_to_llvm_ir`, and `codegen_wasm::compile_to_wasm` all resolving injected source `std` modules while still rejecting non-`std` imports with their existing diagnostics.
     - **Namespace isolation**: a program whose directory contains both `std.ty` and `std/foo.ty` confirming that `import std.foo` ignores local files and resolves strictly from the embedded table (or reports unknown `std` module when absent), and an entry file named `std.ty` confirming it is treated as a regular user module and cannot declare `extern` `ty_*` functions.
     - **Visibility, coherence, and diagnostics**: accessing a private function/struct/method of a source `std` module (verifying `<std>/...` secondary label and adjusted help without `mark it pub`), attempting an inherent `impl` or foreign dunder on a `std` struct, attempting a reverse import from `<std>/...` to a user module, an import cycle across two source `std` modules, a file-based `@link` inside a source `std` module, and a deliberate type error inside `<std>/...` (verifying `<std>/...` primary label, entry `import` secondary label, and compiler-bug note).
     - **Native-only source `std` modules**: a synthetic `Targets::NativeOnly` source `std` module (both standalone and internally importing a native-only virtual/source module) compiling and running natively, and failing on `--target wasm` and in `typhoon-playground` with `` `<name>` is only available on the native target `` pointing at the user's `import` (and the entry module's `import` when reached indirectly through a user module), with no leaked `<std>/...` primary spans.
     - **Zero-diff verification**: compiling a program without source `std` imports with an empty vs. populated source `std` table produces byte-identical LLVM IR and user `.wasm` bytes.
2. **Permanent workspace invariant tests over production `std/`**: Added once in this RFC's implementation and automatically guarding every future library RFC:
   - **Bijection test**: `std/` files on disk match the embedded manifest 1-to-1, with sorted unique paths and valid `<std>/...` display names (§4.1 #5).
   - **Disjointness & one-meaning test**: No path appears in both virtual `STD_MODULES` and embedded `STD_SOURCE_MODULES`; no item of any virtual or source `std` module collides with a submodule path in either table (§4.2 #4–#5).
   - **Whole-stdlib compilation test**: Every embedded source `std` module parses and type-checks cleanly when imported by a synthetic entry module, contains no import cycles, contains no reverse imports, declares no `fn main`, has no file-based `@link`, and—for every `Targets::Both` module—produces `native_only_uses.is_empty()` and validates cleanly through `typhoon_codegen_wasm::emit_program` (§4.6 #3).
3. **Golden tests and milestone enforcement**:
   - Notice a subtle interaction with `crates/driver/tests/golden/layout.rs:67-80`: `check_case_dir` rejects any `.ty` file in a golden directory case that `main.ty` does not reach via `typhoon_loader::load`. Therefore, tests that place an intentionally unreachable `std/foo.ty` file beside `main.ty` to verify namespace isolation live in `crates/driver/tests/source_std.rs` (using a temporary directory), while golden `tests/fail/` covers single-file diagnostics (such as `import std`, unknown `std.xxx` listing available modules, and a `tests/fail/` entry file attempting `ty_*` externs). When the first real library RFC (e.g., `std.json`) lands, its `tests/run/` and `tests/fail/` golden cases exercise the production embedded table directly on both native and `wasmtime`.
   - **Milestone tagging rule**: Because `crates/driver/tests/golden.rs` ignores cases whose `# milestone:` ranks above `CURRENT_MILESTONE` (`"M3"` today) and CI does not set `TYPHOON_MILESTONE`, any new golden case added by this RFC's implementation PR (or by later source-`std` RFCs) MUST be tagged with the milestone enforced by `CURRENT_MILESTONE` at landing time (or raise `CURRENT_MILESTONE` in the same PR)—never with an un-enforced milestone that silently skips it. Acceptance verification MUST confirm **`0 ignored`** in the golden test summary.
4. **Implementation gate**: Full CI (`cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` with `0 ignored` in golden), zero diff on every existing LLVM IR and WAT snapshot, `web/build.sh` succeeding, and `bench/compile_time.py --check` passing with no regression.

### 4.10 Adding standard library modules in later RFCs

Once this RFC is implemented, later RFCs add source-written standard library modules with a small, uniform checklist:

1. **Write the Typhoon module(s)** under `std/` (for example, `std/json.ty` for a later `std.json` RFC, or `std/http.ty` and any submodules defined by a later `std.http` RFC). Use ordinary `import std.<virtual>` for any OS or runtime primitives (such as `std.io`, `std.fs`, `std.time`, `std.signal`, or a future `std.net`), `pub` for the public API, checked generics for any public generic items, and `_`-prefixed fields for stateful `pub struct`s.
2. **Register each module** in the single embedded source-`std` manifest table with its dotted path, `include_str!` path, and `Targets::Both` or `Targets::NativeOnly`.
3. **Add tests**:
   - Portable (`Targets::Both`) modules add golden cases under `tests/run/` and `tests/fail/` (tagged at `CURRENT_MILESTONE`, `0 ignored`), automatically verified on both native and `wasmtime`, plus playground checks.
   - Native-only (`Targets::NativeOnly`) modules add golden cases with `# wasm: error only available on the native target` and driver integration tests (`crates/driver/tests/`) for OS/network behavior.
   - The workspace invariant suite (§4.9 #2) automatically validates every new module for disjointness, one-meaning-per-path, acyclicity, zero `main`, and (for `Both`) zero native-only uses and valid wasm emission.
4. **Zero runtime or codegen churn**: Adding a source-written `std` module requires no changes to `crates/runtime`, `crates/codegen`, `crates/codegen-wasm`, `crates/driver/assets/loader.js`, or `web/`.
5. **Self-hosting (`B2`–`B5`)**: Reusable standard library modules developed alongside web services or the self-hosted compiler follow the exact same layout. Because `std/` consists of plain Typhoon files at the repository root, the future self-hosted `loader` (`B3`) can read or embed the identical `std/` tree without reimplementing standard library code.

### 4.11 Superseded decisions and documentation updates

Upon acceptance, these documents are updated:

- **`docs/DESIGN.md` §6.1**: Update `loader` (resolves embedded source `std` modules alongside user modules and enforces `std` isolation), `sema` (checks source `std` modules as part of `check_program` alongside virtual `STD_MODULES`, enforces `is_std` rules and `NativeOnlyKind`), `codegen` / `codegen-wasm` (single-source wrappers delegate to `loader`), `driver` (`compile_source` uses `loader`), and `playground` (depends on `loader` with `MemoryProvider` to load embedded source `std` modules while still rejecting non-`std` imports).
- **`docs/DESIGN.md` §6.2.1**: Note that portable source `std` modules run identically on WebAssembly and in the playground, while native-only source `std` modules are rejected at compile time under the existing native-only rule.
- **`docs/DESIGN.md` §6.3**: Note that `loader` loads both user modules and imported embedded source `std` modules in DFS post-order.
- **`docs/DESIGN.md` §8 (`H2`)**: Link the source-written `std` module item to this RFC.
- **`RFC-0005` §4.7 #4**: Note that `playground` now uses `typhoon-loader` with `MemoryProvider` for embedded source `std` modules while continuing to reject non-`std` imports.
- **`RFC-0006` §4.1 #1/#3/#4, §4.7 #4, §4.10 #1**: Note that `std` now encompasses both compiler-embedded source modules and virtual modules (strictly disjoint), and that single-file entry points and the playground resolve `std` through `typhoon-loader`.
- **`RFC-0007` §4.6 #4, §4.10 #1/#2/#4**: Note the `is_std` distinction from a user entry file named `std.ty`, the generalization of `NativeOnlyUse` to `NativeOnlyKind` (including native-only source `std` modules), and the scoping of `@link` activation to `ExternCall` uses.

### 4.12 Future possibilities

Each item below is additive and backward compatible with this RFC:

- **Function-level DCE in `codegen-wasm`**: Reaching-set pruning over `hir::Program.functions` before emitting WebAssembly would strip unused functions from imported portable source `std` modules, reducing `.wasm` output size without changing program behavior.
- **Opt-in private struct fields**: Once a future RFC adds private fields (for example, `priv` fields or per-field visibility as anticipated in `RFC-0005` §4.9), stateful `std` structs can make their `_`-prefixed internal fields compiler-enforced private.
- **Developer override flag for `std/`**: A compiler development flag or environment variable (e.g., `TYPHOON_STD_DIR`) to load `std/*.ty` from disk instead of the embedded slices while iterating on the standard library—strictly opt-in and never enabled in default builds so single-binary determinism is preserved.
- **Per-module / incremental front-end caching**: Because the module graph (including source `std` modules) is acyclic, caching parsed ASTs or checked module summaries across builds can be added later without changing language or import semantics.
- **Direct sharing with the self-hosted compiler**: In milestones `B2`–`B5`, the self-hosted Typhoon compiler can embed or bundle the same `std/` directory, keeping stage0 and stage1+ standard libraries byte-for-byte aligned.

## 5. Drawbacks

1. **Compiler binary and playground `.wasm` grow with `std/`**: Embedding every `.ty` file in `std/` adds its raw text to the `typhoon` executable and `typhoon_playground_bg.wasm`. At the scale of early standard libraries (a few tens of KiB raw, ~10–15 KiB compressed) this is tiny, though a very large standard library years from now would warrant compression or lazy loading for the browser bundle.
2. **No per-field encapsulation in `std` structs yet**: Because Typhoon `pub struct`s expose all fields (`RFC-0005` §4.4 #2), stateful source `std` structs rely on `_`-prefixed naming conventions rather than compiler-enforced field privacy until a private-field RFC lands (§4.4 #3).
3. **Wasm output size without function-level DCE**: Importing a portable source `std` module emits every non-generic function in that module into the user `.wasm` binary (§4.8 #5). Until `codegen-wasm` gains reachability pruning, portable source `std` modules must avoid bundling unrelated functionality into one file.
4. **Reparsing imported `std` modules on every build**: Without caching in v1 (§4.8 #2), every compilation that imports a source `std` module lexes, parses, and type-checks it from scratch. For ~1,000–1,500 lines this is a few milliseconds, but compile-time budgets must be watched as `std/` grows.
5. **Rebuilding the compiler to test edits to `std/`**: Because `std/*.ty` is embedded via `include_str!`, changing a file in `std/` triggers recompiling the crate that embeds it (fast incremental Rust rebuild, but not zero-rebuild unless a future dev override flag is added, §4.12).
6. **Increased dependency surface on `codegen`, `codegen-wasm`, and `playground`**: Moving single-file entry points onto `typhoon-loader` adds `typhoon-loader` (and the embedded `std` manifest) as a dependency of those three crates, though `typhoon-loader` introduces zero third-party dependencies.

## 6. Alternatives

§6.3 and §6.4 correspond to the two review questions in §7. The other subsections record choices settled by this RFC (*Chosen*).

### 6.1 Packaging and distribution of source `std` modules *(Chosen)*

- **Option P1 *(Chosen)*: Embed `std/*.ty` in the compiler binary with `include_str!`** (§4.1 #2).
  - *Strengths*: Preserves single-binary distribution and distroless containers; guarantees exact version lockstep between compiler and standard library; works identically in the browser playground with zero network fetches; zero filesystem I/O when loading `std`.
  - *Trade-offs*: Compiler and playground binaries include the `.ty` source text (§5 #1), and editing `std/` requires recompiling the embedding crate (§5 #5).
- **Option P2: Ship a `std/` directory alongside the compiler binary** (like Go's `GOROOT/src` or Python's `Lib/`).
  - *Strengths*: Keeps `.ty` text out of the compiler binary and lets developers edit `std/` without recompiling Rust.
  - *Trade-offs*: Breaks single-binary installation and complicates Docker/CI packaging; introduces search-path rules and version-mismatch bugs when a binary finds the wrong `std/`; the browser playground would have to fetch `.ty` files over HTTP asynchronously before compiling.
- **Option P3: Precompile `std` modules into serialized HIR or a static `.a` archive**.
  - *Strengths*: Skips front-end lex/parse/sema on each user build.
  - *Trade-offs*: Requires target-specific artifacts (native LLVM vs. wasm32), breaks cross-module LLVM `-O2` inlining unless bitcode/LTO is added, cannot monomorphize generic functions or structs without still storing AST/HIR templates, and adds substantial serialization and invalidation complexity far beyond current compile-time needs.

### 6.2 Module-level separation vs. hybrid modules *(Chosen)*

- **Option M1 *(Chosen)*: Module-level separation**—each `std.*` module is either purely source-written or purely virtual, and source modules call virtual modules via ordinary `import` (§4.2 #4, §4.3 #1).
  - *Strengths*: Keeps `sema`'s `ModuleInfo` simple (one source of truth per module); requires no special merging of AST items with `STD_ITEMS`; keeps virtual modules minimal and focused on OS/runtime boundaries while higher-level APIs live in clean Typhoon files.
  - *Trade-offs*: A single module name such as `std.io` cannot mix runtime-backed functions (`read_line`) and Typhoon-written helpers in the same module without either keeping helpers virtual or placing higher-level wrappers in a separate module or submodule (e.g., `std.io.buf`).
- **Option M2: Hybrid modules** allowing one `std.xxx` module to declare both virtual `STD_ITEMS` and Typhoon source items.
  - *Strengths*: Can incrementally add Typhoon helpers directly inside existing virtual modules like `std.io` or `std.fs`.
  - *Trade-offs*: Complicates `register_std_module`, duplicate-name checks, visibility, `no_such_item` diagnostics, and `ParsedModule` loading—every phase would have to merge two namespaces for one `ModuleId`. Can be revisited later if a concrete module genuinely requires it, without breaking M1.

### 6.3 Runtime bridge from source `std` modules *(Question 2)*

- **Option R1 *(Recommended)*: Virtual `std` modules are the sole runtime bridge; keep `ty_*` forbidden in `extern` everywhere** (§4.3 #2).
  - *Strengths*: Guarantees every runtime primitive is typed cleanly in Typhoon (supporting `str`, `bytes`, `list`, `Result`, opaque types, and dual-backend wasm host imports) rather than squeezed through C ABI types; eliminates any temptation to write native-only raw FFI shims inside `std/`; keeps `crates/sema/src/ffi.rs` simple with zero special cases; **fully reversible** to R2 in one line via `is_std` if a future native-only `std` RFC ever needs direct `ty_*` binding.
  - *Trade-offs*: Adding a new low-level runtime operation requires adding a row to `crates/sema/src/stdlib.rs` (in a virtual `std` module) in addition to the Rust runtime function.
- **Option R2: Activate `RFC-0007` §4.6 #4's `ty_*` `extern` exemption for `is_std == true` modules now**.
  - *Strengths*: Allows a future native-only source `std` module to call a `ty_*` runtime symbol without adding a virtual `std` item (while still rejecting `ty_*` in all user modules, including an entry file named `std.ty`, and rejecting file-based `@link` in `std`).
  - *Trade-offs*: Creates two competing ways for `std` to call `crates/runtime`; any `extern` call is automatically native-only and limited to C ABI types, making it unusable for portable modules or runtime functions returning Typhoon `Result` / `bytes` / opaque values; currently has zero consumers.

### 6.4 Testing the mechanism before the first library RFC lands *(Question 1)*

- **Option T1 *(Recommended)*: Injectable test-only source-`std` table in unit, driver, and playground integration tests + golden isolation/diagnostic cases** (§4.9 #1). Production `STD_SOURCE_MODULES` starts empty until the first library RFC lands.
  - *Strengths*: Keeps this RFC strictly mechanism-only without rushing a permanent public `std.*` API into the language; exercises the full end-to-end pipeline (native execution, `wasmtime` execution, playground compilation, diagnostics, zero-diff) inside `cargo test --workspace`; uniquely able to test error conditions inside `std` (cycles, reverse imports, broken syntax/types, native-only rejection) that real shipped modules must never contain.
  - *Trade-offs*: No golden `tests/run/*.ty` file imports a real source `std` module until the next library RFC lands (golden `tests/run/` exercises the production embedded table).
- **Option T2: Ship one minimal real source `std` module in this RFC** (for example, a small 20–40 line `std.math` or `std.text` helper module).
  - *Strengths*: Golden `tests/run/` and the live browser playground can import a real source `std` module in the same PR.
  - *Trade-offs*: Mixes permanent public standard library API design into a mechanism RFC, risking hasty API choices; still requires Option T1's injectable table anyway to test cycles, reverse imports, internal errors, and native-only rejection.
- **Option T3: Embed a hidden `std._test` module** (either always present but omitted from error notes, or gated behind a Cargo feature).
  - *Strengths*: Lets `tests/run/` golden files import `std._test` immediately.
  - *Trade-offs*: If always embedded, leaks an undocumented magic module into release binaries; if gated behind a Cargo feature or `cfg(test)`, golden files in `tests/run/` fail when compiled by the real `typhoon` CLI. Rejected.

### 6.5 Single-file and playground integration *(Chosen)*

- **Option L1 *(Chosen)*: Unify all five `check_module` callers onto `typhoon-loader` + `MemoryProvider` + `check_program`** (§4.7 #2–#4).
  - *Strengths*: One module-loading implementation across CLI, in-memory driver APIs, single-file golden tests, and the browser playground; `typhoon-loader` has zero third-party dependencies so it compiles cleanly to `wasm32-unknown-unknown`; eliminates the duplicate parse+sema pass in `compile_playground`.
  - *Trade-offs*: Adds `typhoon-loader` to `[dependencies]` of `codegen`, `codegen-wasm`, and `playground`.
- **Option L2: Teach `sema::check_module` to parse and check source `std` modules without `typhoon-loader`**.
  - *Strengths*: Keeps `playground`, `codegen`, and `codegen-wasm` free of a `typhoon-loader` dependency.
  - *Trade-offs*: Forces `typhoon-sema` to depend on `typhoon-parser` (breaking `docs/DESIGN.md` §6.1's crate separation) and duplicates `loader`'s DFS walk, cycle detection, and path resolution in a second place.
- **Option L3: Support source `std` modules only in `compile_path` (CLI and directory golden cases), leaving single-file APIs and the playground virtual-only**.
  - *Strengths*: Smallest diff.
  - *Trade-offs*: Breaks single-file golden tests (`tests/run/*.ty`) for every future portable source `std` module (such as `std.json`) and prevents the browser playground from running them—directly violating the playground parity expected by users.

### 6.6 Marking native-only source `std` modules *(Chosen)*

- **Option N1 *(Chosen)*: Declare `targets: Targets::NativeOnly` in the embedded manifest table** (§4.6 #1).
  - *Strengths*: Mirrors `RFC-0006` §4.1 #6's virtual table; adds zero new language syntax, keywords, or attributes; lets `sema` diagnose native-only imports cleanly at the user's `import` boundary; enables a workspace unit test to assert that every `Targets::Both` module is genuinely portable.
  - *Trade-offs*: Target availability lives in the Rust manifest next to the `include_str!` entry rather than at the top of the `.ty` file (though a doc comment at the top of the `.ty` file documents it for readers).
- **Option N2: Add a source-level attribute such as `@native_only` in `.ty` files**.
  - *Strengths*: Self-contained inside the `.ty` file.
  - *Trade-offs*: Requires lexer/parser/AST changes and a rule forbidding user modules from writing it (or defining user-level `@native_only` semantics, which is out of scope).
- **Option N3: Infer native-only status solely from transitive imports without a manifest flag**.
  - *Strengths*: Zero per-module annotation.
  - *Trade-offs*: Loses the safety net that catches accidental native-only imports inside a supposedly portable module, and makes it harder to point the primary wasm diagnostic at the user's `import std.http` instead of an internal `import std.net` inside `<std>/http.ty`.

### 6.7 Caching compiled source `std` modules *(Chosen)*

- **Option C1 *(Chosen)*: On-demand parsing and checking per build, no cache in v1** (§4.8 #1–#2).
  - *Strengths*: Zero cache-invalidation bugs, guaranteed determinism, simplest implementation; front-end cost for ~1,300 lines is a few milliseconds next to `clang -O2`.
  - *Trade-offs*: Repeats front-end checking of imported `std` modules on each build (§5 #4).
- **Option C2: Persistent on-disk or serialized HIR cache in v1**.
  - *Trade-offs*: Premature complexity (target keying, compiler-version hashing, generic instantiation across cache boundaries) before compile-time profiling shows a bottleneck.

### 6.8 Diagnostic display path for embedded `std` files *(Chosen)*

- **Option D1 *(Chosen)*: Canonical `<std>/<rel>.ty` virtual path in `SourceMap`** (§4.5 #1).
  - *Strengths*: Reproducible across OSes and CI runners; never leaks build-machine paths; visually distinct from local `std/` files; enables full `annotate-snippets` rendering for secondary declaration labels and compiler-development diagnostics.
  - *Trade-offs*: Not a file path the user can open directly on disk (true of any embedded standard library).
- **Option D2: Record build-machine paths (`CARGO_MANIFEST_DIR`)**.
  - *Trade-offs*: Leaks developer/CI host paths into binaries and diagnostics; breaks cross-machine reproducibility and golden tests.
- **Option D3: Suppress all spans into `std` files and point only at the user's `import`**.
  - *Trade-offs*: Removes helpful secondary labels showing standard library signatures/declarations, and makes debugging `std/*.ty` itself during development much harder.

## 7. Unresolved questions

Two questions are open for maintainer decision (trade-offs in §6):

1. **Testing the mechanism before the first library RFC lands (§6.4)**: **T1 (Recommended)** keep the production `STD_SOURCE_MODULES` table empty in this RFC and test the entire mechanism end-to-end (native, `wasmtime`, playground, diagnostics, zero-diff) via an injectable test-only table in `loader`/`driver`/`playground` tests plus golden isolation/diagnostic cases vs. **T2** ship a minimal real source `std` module in this RFC so golden `tests/run/` exercises the production table immediately (while still needing T1's injectable table for cycle/error/native-only tests)?
2. **Runtime bridge from source `std` modules (§6.3)**: **R1 (Recommended)** require source `std` modules to call runtime primitives exclusively through virtual `std` modules (`import std.io`, etc.) and keep `ty_*` forbidden in `extern` everywhere (reversible to R2 in one line via `is_std` if a future native-only `std` RFC ever needs it) vs. **R2** activate `RFC-0007` §4.6 #4's `ty_*` `extern` exemption now for compiler-embedded `is_std` modules (never for an entry file named `std.ty`, and never with file-based `@link`)?

**To verify during implementation.** The following points have not been measured against the toolchain yet; the implementation PR reports them, and any finding that contradicts this RFC reopens the corresponding detail:

- Front-end and end-to-end compile-time overhead (`bench/compile_time.py --check`) when compiling a program that imports a representative ~1,000-line source `std` module, compared with the `clang -O2` baseline (§4.8 #3).
- Size delta of the compiled `typhoon` CLI binary and `typhoon-playground` `.wasm` bundle (raw and compressed via `web/build.sh`) after adding `typhoon-loader` to `crates/playground` and embedding source `std` modules (§4.7 #4, §5 #1).
- User `.wasm` module size impact from lacking function-level DCE in `codegen-wasm` when importing a multi-function portable source `std` module and calling only a small subset of its functions, to gauge whether whole-program reachability pruning should be prioritized (§4.8 #5, §4.12).

## 8. Decision record

| Field | Value |
|---|---|
| **Date** | Pending |
| **Status** | Draft |
| **Outcome** | Pending review |
| **Decision rationale** | Pending maintainer decision on the design and the unresolved questions in §7. |
