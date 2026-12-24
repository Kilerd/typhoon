# Typhoon

**Pythonic readability with brace blocks, Go/Nim's semantics, a Rust toolchain, one self-contained binary out.**
Typhoon pairs uniform `{ ... }` blocks, `;`-terminated statements, and
expression-oriented blocks (`fn`, `if`, `match`) with the parts of Python that
make code pleasant to read — unparenthesized control-flow headers,
`for x in ...`, comprehensions, f-strings, local type inference — and
puts entirely static semantics underneath them. Every type is fixed at compile
time, function signatures are explicit, local variables are inferred, and there
is no `Any`, no `eval`, no monkey-patching and no runtime type dispatch.
`typhoon build main.ty` produces a single native executable with the runtime
and garbage collector linked in: no interpreter, no virtual machine, no
`site-packages`. The performance target is not "faster than Python" — it is
parity with Go on single-threaded benchmarks. Typhoon deliberately borrows
Python's ergonomics without its dynamic semantics or ecosystem; see
[`docs/DESIGN.md`](docs/DESIGN.md) for the full design.

A program is a set of modules, one per file. Data lives in a `struct`,
behavior in `impl` blocks, and `@derive` writes equality, ordering, hashing
and printing field by field:

```typhoon
# stats.ty
@derive(Eq, Hash, Ord, Repr)
pub struct Route {
    method: str
    path: str
}

pub struct Counter<K: Hash + Ord> {
    counts: dict<K, int>
}

impl<K: Hash + Ord> Counter<K> {
    pub fn empty() -> Self {
        Self(counts={})
    }

    pub fn add(self, key: K) {
        self.counts[key] = self.counts.get(key, 0) + 1;
    }
}
```

Locals are `let` or `let mut`, the last expression of a block is its value
(`fn`, `if`, and `match`), and errors are values: a `Result` is returned,
propagated with `?`, or matched with `match`, and a `main` that returns `Err`
exits with code 1.

```typhoon
# main.ty — `typhoon run main.ty` compiles stats.ty along with it
import stats;
import stats.Route;

fn parse(line: str) -> Result<tuple<Route, int>, str> {
    let parts = line.split(" ");
    if len(parts) != 3 {
        return Err(f"expected 3 fields: `{line}`");
    }
    let status = int.parse(parts[2])?;
    Ok((Route(method=parts[0], path=parts[1]), status))
}

fn status_class(code: int) -> str {
    if code < 400 {
        "ok"
    } else if code < 500 {
        "client-err"
    } else {
        "server-err"
    }
}

fn main() -> Result<None, str> {
    let hits: stats.Counter<Route> = stats.Counter.empty();
    let mut failed = 0;
    for line in ["GET /users 200", "POST /orders 503", "GET /users 404"] {
        let (route, status) = parse(line)?;
        hits.add(route);
        if status_class(status) == "server-err" {
            failed += 1;
        }
    }
    print(hits.counts, f"{failed} failed");
    let summary = match parse("GET /users 2xx") {
        Ok(_) => { "parsed" }
        Err(msg) => { f"bad line: {msg}" }
    };
    print(summary);
    Ok(None)
}
```

```text
{Route(method="GET", path="/users"): 2, Route(method="POST", path="/orders"): 1} 1 failed
bad line: invalid digit
```

[`examples/prototype/`](examples/prototype/) puts the whole language together:
an access-log analyzer of about 600 lines across six modules, with traits and
default methods, generics, comprehensions, `T | None`, and errors carried
across module boundaries. It runs on both backends as part of the test suite.

## Playground

> **Maintenance paused.** Since `v0.1.0`, development is about the self-hosted
> native compiler ([Self-hosting](#self-hosting-bootstrap)), and the browser
> playground is not maintained. It may be picked up again later, on top of the
> self-hosted compiler. What follows describes it as it is.

Write and run Typhoon in your browser: <https://kilerd.github.io/typhoon/>.
The real compiler runs as WebAssembly in the page: it shows diagnostics,
tokens, AST, HIR and LLVM IR as you type, and the Run button compiles your
program with the WebAssembly backend and executes it in a Web Worker.
The playground compiles a single file, so user-module `import`s need the
command-line compiler, while the portable members of `std.env`, `std.io`,
`std.fs`, `std.process` and `std.time`, such as `process.exit`, work directly in
the browser. Native-only ones are rejected at compile time: `process.command`,
`env.current_exe`, the calls of `std.fs` that create or remove directories,
remove files or resolve paths, and all of `std.signal`, `std.net` and
`std.http`. An arguments field (split on whitespace) and a standard-input box
feed `std.env.args()`, `std.io.read_line()`, `std.io.read_stdin()`, and
`std.io.read_stdin_bytes()`; standard output and standard error appear in one
output pane in program order. Because the browser has no environment variables
or file system, `std.env.get()` always returns `None`, `std.fs.exists()` /
`is_file()` / `is_dir()` return `False`, and `std.fs.read_*` / `write_*` /
`list_dir()` return a deterministic `Err` (`not supported on this host`).

### Website server

[`site/server.ty`](site/server.ty) serves the playground with Typhoon itself:
the files `web/build.sh` builds, `/healthz`, and read-only JSON APIs over the
examples (`/api/examples`, `/api/examples/<name>`, `/api/version`), on the
single-threaded event loop of `std.http`. The page asks `/api/examples` for its
examples and falls back to the static `examples/index.json`, so the same build
also works on a static host. After `cargo build --release --workspace` and
`web/build.sh`:

```sh
target/release/typhoon run site/server.ty     # http://localhost:8080/
```

It listens on `$PORT`, 8080 by default. The [`Dockerfile`](Dockerfile)
packages it as a distroless image that runs as a non-root user on a read-only
root file system:

```sh
docker build --build-arg GIT_SHA="$(git rev-parse HEAD)" -t typhoon-site .
docker run --rm -p 8080:8080 typhoon-site
```

## WebAssembly target

> **Maintenance paused.** Since `v0.1.0`, development is about the self-hosted
> native compiler ([Self-hosting](#self-hosting-bootstrap)), and the WebAssembly
> backend (`--target wasm`) is not maintained. It may be picked up again later,
> on top of the self-hosted compiler. What follows describes it as it is.

Besides native binaries, `typhoon build --target wasm main.ty` emits
`main.wasm`, the runtime module `typhoon_rt.wasm` and a small ES-module
loader `main.js` that works in Node and browsers (`node main.js arg1 arg2 < in.txt`).
Under Node, `main.js` forwards `process.argv.slice(2)` and `process.env`, writes
raw stdout and stderr bytes to descriptors 1 and 2, reads standard input
synchronously, and reads, writes, lists, and queries files relative to the
current working directory.
The wasm backend shares the runtime and the type checker with the native
backend. Every golden case of `tests/run` and `examples` that both backends
compile also runs under wasmtime, with the same inputs and against the same
expectations as the native binary; `crates/driver/tests/wasm_vs_native.rs`
compares the output of the two backends directly, on programs of its own. A
native-only case (one that calls C through `extern`, or uses a native-only part
of the standard library such as `std.signal`, `std.net` or `process.command`)
instead asserts the wasm backend's compile-time diagnostic with `# wasm: error`.
A case may skip the wasm comparison only for a resource limit, with a
`# wasm: skip` reason that begins with `memory` or `stack` (such as the lack of
a collector on wasm).
Requires `rustup target add wasm32-unknown-unknown` when building the compiler.
v1 has no garbage collector on wasm.

## Status

Typhoon is under active development and is **not usable yet**. Progress is
tracked by milestone; each one has a measurable exit criterion
(`docs/DESIGN.md` §8).

| Milestone | Scope | Exit criterion | Status |
|---|---|---|---|
| **M0** Reset | Workspace skeleton, toolchain, runtime + Boehm GC linkage, golden test harness | `hello.ty` compiles and runs in CI | **Done** |
| **M1** Numeric core | lexer/parser, `fn`, `int`/`float`/`bool`, operators, `if`/`while`/`for range`, recursion, `print`, type checking | fib / nbody / mandelbrot / spectral-norm ≤ 1.0x Go | **Done** — `fib` 0.82x, `nbody` 0.68x, `mandelbrot` 0.99x and `spectral-norm` 0.81x all meet the target. `loops` sits at 1.04x and is accepted as an LLVM-vs-`gc` codegen gap rather than a defect: `clang -O2` on the identical C loop is no faster than the emitted IR |
| **M2** Data | `struct` / `impl` (`class` before RFC-0001), `str`, `list<T>`, `tuple`, `for-in`, Boehm GC in anger | binary-trees ≤ 2.0x, fannkuch ≤ 1.0x | **Done** — `binary_trees` 1.06x (target ≤ 2.0x) and `fannkuch` 0.99x. Includes an early slice of M3's `T \| None`: a struct reference may be written `C \| None` and is narrowed by `is None` |
| **W1** WebAssembly backend | HIR → wasm (`codegen-wasm`), shared runtime, CLI `--target wasm`, browser playground | Every golden case that both backends compile matches native output byte for byte under `wasmtime`; native-only cases assert compile-time rejection via `# wasm: error` | **Done** |
| **M3** Generics & inference | Monomorphised generics, `dict`/`set`, comprehensions, `T \| None`, comparison chains, nominal traits and operator overloading | k-nucleotide ≤ 1.5x | **Done** — `k_nucleotide` 0.91x–1.07x across runs, with output byte-identical to Go's |
| **M4** Errors & modules | `Result<T, E>` + `?` ([RFC-0004](docs/rfcs/0004-error-handling.md)), modules and `import` ([RFC-0005](docs/rfcs/0005-modules-and-imports.md)), standard library I/O `std.env` / `std.io` / `std.fs` ([RFC-0006](docs/rfcs/0006-standard-library-io.md)), C FFI ([RFC-0007](docs/rfcs/0007-c-ffi.md)), string runtime optimization | fasta / k-nucleotide ≤ 1.0x | **Done** — `k_nucleotide` 0.65x and `fasta` 0.88x (interleaved `--runs 9`, byte-identical output to Go) |
| **H1** Runtime services | `bytes` and growable buffers ([RFC-0009](docs/rfcs/0009-bytes-and-buffers.md)), service stdlib ([RFC-0010](docs/rfcs/0010-standard-library-services.md): stderr/`flush`, `exit`, env, time, signals, file writes, directories, file-type queries), compound assignment `+=` ([RFC-0011](docs/rfcs/0011-compound-assignment.md)) | Golden coverage for `bytes`, service stdlib, and `+=`; long-running output visible within 1 s | **Done** |
| **H2** Networking & HTTP | Source-written stdlib module packaging and loading ([RFC-0012](docs/rfcs/0012-source-std-modules.md)), native TCP and `poll` event loop (`std.net`), HTTP/1.1 server, static files, and JSON writer (`std.http`, `std.json`) (via RFCs) | Source stdlib modules package and load; native HTTP server passes robustness tests (400/404/405/431, path traversal, slow-client isolation, 30 s idle timeout) | **Done** |
| **H3** Website launch | Website server (static playground, `/healthz`, read-only JSON APIs, access logs), distroless Docker image and CI build, load and soak tests | Distroless image ≤ 40 MB, `/healthz` 200 within 1 s, graceful stop ≤ 2 s; 1-core 50-concurrency `/healthz` ≥ 3,000 rps (p99 ≤ 20 ms) and 50 KB static ≥ 1,000 rps (p99 ≤ 50 ms) with 0 errors; 1 h soak RSS flat and ≤ 64 MB; public E2E playground check passes | **Done** — live at <https://typhoon.kilerd.me>. Distroless image ~20.6 MB uncompressed; `/healthz` returns 200 at p99 ~0.21 s after start; all 120 SIGTERM stops exit 0 within 2 s (max 0.94 s). 1-core 50-concurrency 30 s: `/healthz` 73,685 rps (p99 0.88 ms) and 50 KB static 44,253 rps (p99 1.47 ms) with 0 errors. 1 h soak RSS flat at ~7 MB. A headless browser runs the playground `fib` example over the public internet with correct output |
| **B1** Self-hosting prerequisites | Tagged `union` & pure `enum` + `match` ([RFC-0008](docs/rfcs/0008-enums-and-match.md), [RFC-0018](docs/rfcs/0018-tagged-unions-and-pure-enums.md)), `std.process` ([RFC-0017](docs/rfcs/0017-std-process.md)), compile-time reflection ([RFC-0016](docs/rfcs/0016-compile-time-reflection.md)); module-layout trial for `sema`; `clang -O2` compile-time benchmark at ~30k LOC | Golden coverage for `union`/`enum` + `match`, `std.process`, and compile-time reflection; `sema` layout decided; ~30k LOC `clang -O2` time and memory measured | **Done** — RFC-0008, RFC-0016, RFC-0017 and RFC-0018 are implemented. Splitting `sema` over many modules through extension traits works without a new module system. Measured once during B1, on x86-64 Linux: `clang -O2` took about 4.1 s, with a peak of about 171 MiB RSS, on a generated program of 30,291 lines, which is not in the repository |
| **B2** Frontend port | Port `lexer`, `parser`, and `ast` to Typhoon; canonical token/AST dump differential testing | Canonical token and AST dumps match the Rust compiler on all golden sources | **Done** — token and AST dumps are byte-identical to the Rust compiler's for all 1,037 `.ty` files in the repository at the time, those with errors included |
| **B3** Sema port | Port `loader` and `sema` to Typhoon; canonical HIR dump and diagnostic differential testing | Canonical HIR dumps match the Rust compiler and all fail-case diagnostic substrings match | **Done** — `dump-hir` gives the same exit code, stdout and stderr as the Rust compiler, byte for byte, for each of the 960 `.ty` files under `tests/` and `examples/` at the time, rejected ones included |
| **B4** Backend & driver | Port native `codegen`, `diag`, `driver`, and `cli` to Typhoon (runtime stays in Rust; excludes wasm/playground); external-compiler golden mode | Stage1 passes all native golden tests | **Done** — [`compiler/`](compiler/) is a complete native compiler, and stage1 passes the whole native golden suite: 898 tests when B5 closed, 884 programs and 14 checks of the harness itself |
| **B5** Self-hosting closure | Stage0 → stage1 → stage2 → stage3 bootstrap pipeline, CI integration, documentation | Stage2 and stage3 `emit-ir` match byte for byte (and Linux CI binaries match byte for byte); stage2 passes all native golden tests; CI runs stage0 → stage3 | **Done** — the `bootstrap` job runs stage0 → stage3 on Linux for every pull request. It requires that stage1, stage2 and stage3 emit byte-identical IR for the compiler itself (as did stage0, then the Rust compiler, when this milestone closed), that stage2 and stage3 are byte-identical executables, and that stage1 and stage2 each pass the whole native golden suite (898 tests when this milestone closed); it also reports whether stage1 and stage2 are the same executable |
| M5 Performance & UX | Escape analysis, GC replacement study, JIT `run`, diagnostics, formatter | binary-trees ≤ 1.0x | Not started |
| M6 Concurrency | Model undecided | TBD | Not started |

The whole pipeline is in place for the language up to B1; B2–B5 port the
compiler and add nothing to the language. It runs `lexer` → `parser` → `sema`
(name resolution, type checking, definite assignment, `is None` / `is Ok` /
`is Err` narrowing) → `codegen` (textual LLVM IR) → `clang -O2` → native
binary, and exists twice: in Rust (`crates/`) and in Typhoon (`compiler/`). On top
of M1's numeric core — `int`, `float`, `bool`, functions with default and
keyword arguments, top-level `const` constants, `if`/`while`/`for range`, recursion,
f-strings — M2 adds:

* **`struct`** with annotated fields, constant field defaults, a generated
  keyword-only constructor, field read and write, and reference semantics
  (`p is q`); behavior lives in `impl` blocks: methods taking `self` and
  associated functions called on the type (`Point.origin()`, `Self(...)`).
  Plus `C | None` for a nullable struct reference, narrowed by `is None`
  inside an `if`.
* **`list<T>`**: literals, Python-style negative indexing with a bounds check,
  `append` / `pop` / `insert` / `clear`, `+`, `==`, `in`, `len`, `for x in xs`,
  nesting, and a Python-style repr from `print`.
* **`str`**: `len` in code points (O(1)), `byte_len`, `encode`, ordering comparisons, `in` as a
  substring test, `upper` / `lower` / `strip` / `split` / `join` /
  `startswith` / `endswith` / `find` / `replace`, `for c in s` over code
  points, and `str(x)`.
* **`tuple<A, B, …>`** as a by-value aggregate: literals, constant indexing,
  destructuring (`let (a, b) = t`), simultaneous assignment (`a, b = b, a`),
  parameters and return values, `==` and `print`.

M3 adds:

* **Generics** with `<>` type parameters on functions and structs
  (`fn max<T>`, `struct Stack<T>` with `impl<T> Stack<T>`), monomorphised, with
  type arguments inferred from the arguments or the expected type, or written
  explicitly (`max<float>(…)`, `Stack<int>.empty()`).
* **Nominal traits** (`trait Shape {}`, `impl Shape for Circle {}`) with
  default methods, `Self`, and bounds (`fn f<T: Eq + Hash>`); bounded generics
  are checked once at their definition. Everything is statically dispatched.
* **Operator overloading** through dunder methods (`__add__`, `__lt__`,
  `__eq__`, …), and `@derive(Eq, Ord, Hash, Repr)` to derive those traits
  field by field, which enables `print(obj)`, `obj == obj`, `sorted`, and
  struct keys in `dict` / `set`.
* **`dict<K, V>` and `set<T>`**: insertion-ordered hash tables with literals,
  indexing, `in`, `get` / `pop` / `keys` / `values` / `items`, `add` /
  `remove` / `discard`, iteration, and a Python-style repr.
* **`T | None` for every `T`**, narrowed by `is None` / `is not None`; a
  value type such as `int | None` is a tag plus the value, never boxed.
* **Comprehensions** for lists, dicts and sets, **comparison chains**
  (`a < b < c`), `sorted`, and **string slicing** (`s[a:b]`, by code point).

M4 adds error handling ([RFC-0004](docs/rfcs/0004-error-handling.md)):

* **`Result<T, E>`** with `Ok(x)` / `Err(e)`, postfix **`?`** to return an
  `Err` early (or a `None`, in a function returning `U | None`), and
  **`is Ok` / `is Err`** narrowing, under which `r` reads as its payload. A
  `Result` is a by-value aggregate, `?` exits through the ordinary return
  path on both backends, and discarding a `Result` is a compile error.
* `is_ok` / `is_err` / `unwrap` / `expect` / `unwrap_or` / `unwrap_err`,
  `int.parse` / `float.parse`, and `panic(msg)` for bugs, which stays
  uncatchable (exit code 101).
* `fn main() -> Result<None, E>` reports an `Err` as `error: <repr(e)>` on
  stderr and exits with code 1.

```typhoon
fn port(raw: str) -> Result<int, str> {
    let n = int.parse(raw)?;
    if n < 1 or n > 65535 {
        Err("port out of range")
    } else {
        Ok(n)
    }
}

fn main() -> Result<None, str> {
    print(port("8080"), port("x"));    # Ok(8080) Err("invalid digit")
    let p = port("443")?;
    print(p + 1);
    Ok(None)
}
```

M4 also adds modules ([RFC-0005](docs/rfcs/0005-modules-and-imports.md)), standard library I/O (`std.env`, `std.io`, `std.fs` — [RFC-0006](docs/rfcs/0006-standard-library-io.md)), and C FFI ([RFC-0007](docs/rfcs/0007-c-ffi.md)):

* **One file per module**, rooted at the entry file's directory: module
  `geo.shapes` is `geo/shapes.ty`. `import geo.shapes` binds `shapes` (or
  the name after `as`) and items are used as `shapes.Circle`;
  `import geo.shapes.Circle` imports one `pub` item by name. There is no
  `from ... import`.
* **Private by default**: top-level items and inherent methods need `pub` to
  be used from another module; a `pub struct` exposes all of its fields.
  Inherent `impl` blocks live in the struct's module and trait impls follow
  Rust's orphan rule. Import cycles are compile errors.
* Bodies resolve names where they are declared, so trait default methods and
  generic templates never see the names of the module that uses them.
* A program is still one `.ll` file and one `clang` run (or one wasm
  module); items of other modules get `$`-qualified symbols
  (`ty_user_geo$area`), and single-file programs compile exactly as before. A
  program that calls C compiles its `@link` C sources in that same run (or in
  one extra `clang` run per `.c` file if needed), and every native build ends
  with a dynamic-dependency check against the allowed system libraries.

```typhoon
# geo.ty
pub struct Point {
    x: float
    y: float
}

pub fn norm(p: Point) -> float {
    (p.x * p.x + p.y * p.y) ** 0.5
}
```

```typhoon
# main.ty — `typhoon run main.ty` loads geo.ty from the same directory
import geo;
import geo.Point;

fn main() {
    print(geo.norm(Point(x=3.0, y=4.0)));    # 5.0
}
```

H1, H2 and B1 add:

* **`bytes`** ([RFC-0009](docs/rfcs/0009-bytes-and-buffers.md)): mutable growable byte buffers with `b"..."` / `b'...'` literals, `bytes()`, indexing/slicing/iteration/comprehensions, `append` / `extend` / `clear` / `find` / `startswith` / `endswith` / `decode` / `decode_lossy`, `ord` / `chr`, `float.to_bits` / `float.from_bits`, and `std.fs.read_bytes`.
* **Compound assignment** ([RFC-0011](docs/rfcs/0011-compound-assignment.md)):
  `+=`, `-=`, `*=`, `/=`, `//=`, `%=`, `**=`, `&=`, `|=`, `^=`, `<<=` and `>>=`,
  as statements only.
* **`union`, `enum` and `match`** ([RFC-0008](docs/rfcs/0008-enums-and-match.md),
  [RFC-0018](docs/rfcs/0018-tagged-unions-and-pure-enums.md)): a `union` has
  variants with payloads and may be generic, an `enum` is a plain set of names
  with optional `int` or `str` values, and `match` must cover every case.
* **Compile-time reflection** ([RFC-0016](docs/rfcs/0016-compile-time-reflection.md)):
  `const if`, `const for`, `const match` and `const build` inspect types and
  build values field by field; all of it is expanded before code generation.
* **More of the standard library**: standard error, exit codes, time, signals
  and directories ([RFC-0010](docs/rfcs/0010-standard-library-services.md)),
  non-blocking TCP in `std.net` ([RFC-0013](docs/rfcs/0013-std-net.md)),
  `std.json` and `std.http` ([RFC-0014](docs/rfcs/0014-std-json-http.md)), and
  subprocesses in `std.process` ([RFC-0017](docs/rfcs/0017-std-process.md)).
  Signals, TCP, the HTTP server, subprocesses, and the calls that RFC-0017 adds
  to `std.env` and `std.fs` are native-only.

Local variables are declared explicitly
([RFC-0003](docs/rfcs/0003-explicit-variable-bindings.md)): `let x = v` is
immutable and `let mut x = v` may be assigned again, every `{ ... }` block is
a lexical scope, `let` may shadow an outer name, a typed `let x: T` may be
initialized later as long as every path assigns it exactly once, and
parameters and `for` variables are immutable unless written `mut`. Assigning
to an undeclared name is a compile-time error rather than a new variable.
Statements end with `;`, and a block's final expression without `;` is its
value ([RFC-0015](docs/rfcs/0015-semicolons-and-block-values.md)): function
bodies, `if` / `else`, and `match` arms produce values in whole-statement
positions (`let`, assignment, `return`, and block tails), while a block
without a tail has no value and never widens silently to `None`.

The hot paths are emitted inline, never as a runtime call per element: the
bounds check, element load and store, `len`, the `append` fast path, field
access and the `str` header reads. The runtime only handles the slow paths
(growth, allocation, string algorithms, formatting), and the emitter attaches
TBAA metadata so LLVM can keep a list's length and data pointer in registers
across a loop that stores into its elements.

Everything else (trait objects, `s[i]`, `from ... import`) is
rejected at compile time with a diagnostic; `try` / `except` / `finally` / `raise` stay
reserved and point at `Result` and `?`.

## Building

Typhoon shells out to the system `clang` to optimise and link the LLVM IR it
emits, and links Boehm GC into every binary, so both must be installed.

```sh
# macOS
brew install llvm bdw-gc go        # go is only used for the benchmark baselines

# Debian / Ubuntu
sudo apt-get install -y clang llvm libgc-dev golang-go
```

Then:

```sh
cargo build --workspace
cargo test  --workspace
```

`cargo test --workspace` runs the unit tests, the driver's link-and-run tests
against hand-written LLVM IR fixtures, and the golden harness described below.

## Using the CLI

```sh
typhoon build   main.ty [-o OUT] [-O 0..3] [--emit-ir] [--keep-temps]
typhoon run     main.ty [-O 0..3] [-- ARGS...]
typhoon emit-ir main.ty [-o OUT]
typhoon check   main.ty
```

| Command | Does |
|---|---|
| `build` | Compiles to a native executable (defaults to the source file's stem) |
| `run` | Compiles to a temporary directory, runs it, and propagates its exit code |
| `emit-ir` | Stops after codegen and prints the textual LLVM IR (`docs/DESIGN.md` §6.3) |
| `check` | Runs the frontend only; prints diagnostics and produces no binary |

The file given is the program's entry file: every module it imports is
loaded from that file's directory (`import geo.shapes` reads
`geo/shapes.ty`), and its `fn main()` is the entry point. Any module can be
compiled as an entry file on its own; its own `main` then runs.

Exit codes: `0` success, `1` compile or link error (diagnostics on stderr),
`2` usage error — including an input file that cannot be read.

On Unix, a compilation that would take more memory than a limit that grows
with the size of the program stops with
`error: compiling this program would take more than N MiB of memory` and exit
code `1`, before it has written anything or started `clang`: the limit covers
loading, checking and generating code, not linking. `TYPHOON_MEMORY_LIMIT`
changes the limit (`docs/DESIGN.md` §6.4). Other platforms compile without a
memory limit.

## Environment variables

The driver locates its external pieces automatically; every lookup can be
overridden.

| Variable | Overrides | Default |
|---|---|---|
| `TYPHOON_CLANG` | The `clang` used to optimise and link | `clang` from `PATH` |
| `TYPHOON_RUNTIME_LIB` | Path of `libtyphoon_runtime.a` | Searched next to the running executable and one directory up (covers `target/debug/` and `target/debug/deps/`) |
| `TYPHOON_GC_LIB_DIR` | Directory holding Boehm GC (`libgc`) | `brew --prefix bdw-gc`/lib, then the usual system library directories |
| `TYPHOON_MEMORY_LIMIT` | The most memory one compilation may take, on Unix: a positive whole number of MiB in plain digits, or `off` in any case; anything else is a usage error (on every platform) | Unset or empty: 256 MiB plus 1 KiB per byte of the program's source (`docs/DESIGN.md` §6.4); no limit on other platforms |
| `TYPHOON_MILESTONE` | Milestone the golden harness enforces | The `CURRENT_MILESTONE` constant in `crates/driver/tests/golden.rs` |
| `TYPHOON_LLVM_AS` | `llvm-as` used by the codegen tests to verify the emitted IR | `llvm-as` if present, otherwise `clang -c -x ir` |
| `TYPHOON_GC_STRESS` | GC pressure mode of native programs, for testing: `<N>`, a positive whole number, collects before every `N`th allocation, and `<N>,poison` also overwrites unreachable blocks; anything else ends the program with a panic. The golden harness passes its own value on to every native case that does not set the variable with `# env:` (`docs/DESIGN.md` §5.1.1) | Unset or empty: off |
| `TYPHOON_COMPILER` | Compiler executable the golden harness runs for the native cases (`build` for `tests/run` and `examples`, `check` for `tests/fail`); there are no `wasm/` cases in this mode. A relative path with a separator that does not exist from the working directory is taken from the repository root | Unset or empty: the Rust driver, inside the test process |
| `TYPHOON_COMPILER_GC_STRESS` | Whether the golden harness lets `TYPHOON_GC_STRESS` reach the compiler named by `TYPHOON_COMPILER`: `0` keeps it away from the compiler, and only the programs it builds get it; `1` gives it to both; anything else fails the cases | Unset or empty: the same as `1` |

## Tests

Golden tests are plain Typhoon programs that declare their own expectations in
comments (`docs/DESIGN.md` §7.1). Each case has a name of its own. A case that
must run is checked twice against the same expectations, as a native binary and,
unless a `# wasm:` line makes an exception, as a wasm module (`wasm/<name>`); a
case that must fail is only compiled. With `TYPHOON_COMPILER` set, the suite
covers the native backend alone.

| Directory | Must | Declares |
|---|---|---|
| `tests/run/*.ty` | Compile, run, exit 0 unless `# exit:` says otherwise | `# expect: <line>` — one per line of stdout, in order, compared exactly; optionally `# exit: <code>` and `# stderr: <substring>` |
| `examples/*.ty` | Compile, run, exit 0 unless `# exit:` says otherwise | Same as `tests/run` — so the documentation examples can never rot |
| `tests/fail/*.ty` | Fail to compile | `# error: <substring>` — every substring must appear in the diagnostics |

A case can also be a directory holding a `main.ty` (`tests/run/modules_imports/`):
`main.ty` is the entry file and carries the directives, the other `.ty` files
are its modules, and the case is named after the directory. The harness
rejects layouts in which a case could silently not run, such as a directory
without `main.ty` or a module that `main.ty` never imports.

A running case may also declare `# exit: <code>` (the expected exit status,
`0` when absent) and `# stderr: <substring>`, which is how runtime panics are
tested: `tests/run/panic_div_zero.ty` expects exit 101 and
`panic: integer division by zero`, and `tests/run/result_main_err.ty` expects
exit 1 and `error: "invalid digit"` from a `main` that returned an `Err`.

Every file also declares `# milestone: <name>` using a milestone from the
ordered roadmap table in `docs/DESIGN.md` §8 (`M0`, `M1`, `M2`, `W1`, `M3`,
`M4`, `H1`–`H3`, `B1`–`B5`, `M5`, `M6`). Unknown milestone names are rejected
with an error. `TYPHOON_MILESTONE` accepts any exact name from that table
(shorthands such as `TYPHOON_MILESTONE=3` or lowercase `m3` are not accepted).
Cases above the harness's current milestone are reported as **ignored** rather
than failed, so the suite can carry future milestones' cases from day one:

```sh
cargo test --workspace                          # enforce the current milestone
TYPHOON_MILESTONE=M1 cargo test -p typhoon-driver --test golden
cargo test -p typhoon-driver --test golden -- --ignored   # run the future cases
```

## Self-hosting (bootstrap)

[`compiler/`](compiler/) is the native compiler written in Typhoon itself
(`docs/DESIGN.md` §6.5). The Rust compiler built the first release of it,
`v0.1.0`. From then on it is built with the compiler of an earlier release, the
seed, and `v0.1.0` is the first one: the seed (stage0) builds the sources into
stage1, stage1 builds the same sources into stage2, and stage2 builds stage3. To
reproduce the whole chain, with Python 3.9 or later besides what
[Building](#building) asks for:

```sh
cargo build --release --locked -p typhoon-runtime
python3 .github/scripts/bootstrap.py --seed
```

[`.github/bootstrap-seed.json`](.github/bootstrap-seed.json) names the release
and pins the SHA-256 of its archives, for Linux on x86-64 and macOS on Apple
silicon. The script downloads the archive over HTTPS once, and checks it in
every run.

The script fails unless stage1, stage2 and stage3 emit the same LLVM IR for
`compiler/main.ty`, byte for byte; stage2 and stage3 are the same executable
(on Linux); stage1, stage2 and stage3 pass their own `--self-test`; and stage1
and stage2 pass the native golden suite. Whether stage1 and stage2 are the same
executable is only reported. The `bootstrap` job of the pull request workflow
runs it on Linux.

| Option | Effect |
|---|---|
| `--seed` | Starts from the release in `.github/bootstrap-seed.json` |
| `--seed-cache-dir DIR` | Where `--seed` keeps the archive; `$TYPHOON_SEED_CACHE_DIR`, or else `~/.cache/typhoon/seed`, by default. An archive in it with another SHA-256 is an error, and is not replaced |
| `--stage0 PATH` | Starts from this compiler instead. Without `--seed`, the default is the Rust compiler, `target/release/typhoon` (`cargo build --release --locked -p typhoon`) |
| `--stage0-ir`, `--no-stage0-ir` | Whether the IR that stage0 emits must be that of stage1 as well. By default it must with `--stage0`, and with `--seed` stage0 is not asked for it: `compiler/` goes on after a release, and a change to its code generator changes the IR |
| `--skip-golden` | Leaves out the golden suite: only the stages, their IR and executables, and `--self-test` |
| `--observe-binary` | Reports whether stage2 and stage3 are the same executable without requiring it. Always in effect on systems other than Linux, such as macOS |
| `--work-dir DIR` | Where the stages, their IR and the logs go; `/tmp/typhoon-bootstrap` by default |

The self-hosted compiler links the same Rust-built `libtyphoon_runtime.a`. It
has no WebAssembly backend (`--target wasm` is a usage error), and it checks the
value of `TYPHOON_MEMORY_LIMIT` without limiting its memory. To run the golden
suite against one stage by hand:

```sh
TYPHOON_COMPILER=/tmp/typhoon-bootstrap/stage2 cargo test -p typhoon-driver --test golden
```

## Repository layout

| Path | Contents |
|---|---|
| `crates/diag` | Spans, diagnostics and the renderer |
| `crates/lexer` | Hand-written lexer (tokens with spans and line-start marks) |
| `crates/ast` | AST data structures |
| `crates/parser` | Hand-written recursive-descent + Pratt parser |
| `crates/loader` | Module discovery: resolves `import` paths from the entry file, checks for cycles, and loads each module once |
| `crates/sema` | Name resolution, type inference and checking, definite assignment; produces the typed HIR |
| `crates/codegen` | Typed HIR → textual LLVM IR |
| `crates/codegen-wasm` | Typed HIR → WebAssembly module |
| `crates/std-sources` | The standard library modules written in Typhoon (`crates/std-sources/std/`) and their manifest |
| `crates/runtime` | `staticlib` runtime: `ty_alloc`, `ty_print_*`, `ty_panic`, `ty_int_parse` / `ty_float_parse`, `ty_main_error` |
| `crates/driver` | Compile → link → run pipeline, plus the golden test harness |
| `crates/cli` | The `typhoon` binary |
| `crates/memlimit` | The counting global allocator behind the compiler's memory limit, shared by the CLI and the playground |
| `crates/playground` | The compiler as a WebAssembly module for the browser playground |
| `compiler/` | The self-hosted native compiler, written in Typhoon; `compiler/main.ty` is its entry file |
| `tests/run/`, `tests/fail/` | Golden cases that must run, and cases that must be rejected |
| `examples/` | Runnable, tested example programs; `examples/prototype/` is the multi-module showcase |
| `bench/` | Benchmarks, each in Typhoon and in Go |
| `site/` | The website server, written in Typhoon |
| `web/` | The playground page and its build script |
| `docs/DESIGN.md` | The authoritative design document |
| `docs/rfcs/` | Accepted language and library RFCs |
| `.github/bootstrap-seed.json` | The release that the bootstrap starts from, with the SHA-256 of its archives |
| `.github/scripts/bootstrap.py` | Builds and checks stage0 → stage3 |
| `.github/scripts/gen_stdsrc.py` | Generates the standard library table of `compiler/` from `crates/std-sources` |

## License

See [LICENSE](LICENSE).
